//! Client-side HTTP facts. Resolution is lexical, bounded, and never executes code.
use std::collections::{BTreeMap, BTreeSet};

use marco_graph::{Confidence, Edge, EdgeKind, Graph, Node as GraphNode, NodeKind, Provenance, Source};
use serde_json::json;
use tree_sitter::Node;

use crate::recognize::Facts;
use crate::source::SourceFile;
use crate::syntax::{is_function, loc, named_children, property_name, text, unwrap_expr, walk};

/// Find the nearest lexical binding, including parameters that shadow constants.
fn binding<'a>(at: Node<'a>, name: &str, src: &str) -> Option<Node<'a>> {
    let mut scope = at.parent();
    while let Some(s) = scope {
        if matches!(s.kind(), "program" | "statement_block") || is_function(s) {
            if is_function(s) && s.child_by_field_name("parameter").is_some_and(|p| text(p, src) == name) {
                return Some(s);
            }
            let mut found = None;
            fn visit<'a>(n: Node<'a>, root: Node<'a>, name: &str, src: &str, found: &mut Option<Node<'a>>) {
                if n != root && (is_function(n) || matches!(n.kind(), "statement_block" | "class_declaration")) {
                    if n.child_by_field_name("name").is_some_and(|v| text(v, src) == name) {
                        *found = Some(n);
                    }
                    return;
                }
                if n.kind() == "variable_declarator" {
                    if n.child_by_field_name("name").is_some_and(|v| text(v, src) == name) {
                        *found = Some(n);
                    }
                    return;
                }
                if matches!(n.kind(), "required_parameter" | "optional_parameter")
                    && n.child_by_field_name("pattern").is_some_and(|v| text(v, src) == name)
                {
                    *found = Some(n);
                    return;
                }
                if n.kind() == "identifier" && text(n, src) == name && n.parent().is_some_and(|p| p.kind() == "formal_parameters") {
                    *found = Some(n);
                    return;
                }
                if n.kind() == "import_statement"
                    && named_children(n).into_iter().filter(|c| c.kind() == "import_clause").flat_map(named_children).any(|c| match c.kind() {
                        "identifier" => text(c, src) == name,
                        "namespace_import" => named_children(c).last().is_some_and(|i| text(*i, src) == name),
                        "named_imports" => named_children(c)
                            .iter()
                            .any(|i| i.child_by_field_name("alias").or_else(|| i.child_by_field_name("name")).is_some_and(|v| text(v, src) == name)),
                        _ => false,
                    })
                {
                    *found = Some(n);
                    return;
                }
                for c in named_children(n) {
                    visit(c, root, name, src, found);
                }
            }
            visit(s, s, name, src, &mut found);
            if found.is_some() {
                return found;
            }
        }
        scope = s.parent();
    }
    None
}

fn constant<'a>(n: Node<'a>, src: &str) -> Option<Node<'a>> {
    if !matches!(n.kind(), "identifier" | "shorthand_property_identifier") {
        return None;
    }
    let b = binding(n, text(n, src), src)?;
    if b.kind() != "variable_declarator" || !b.parent().is_some_and(|p| text(p, src).starts_with("const ")) {
        return None;
    }
    b.child_by_field_name("value")
}

fn resolve_object<'a>(n: Node<'a>, src: &str, depth: usize) -> Option<Node<'a>> {
    if depth > 16 {
        return None;
    }
    let n = unwrap_expr(n);
    if n.kind() == "object" { Some(n) } else { resolve_object(constant(n, src)?, src, depth + 1) }
}

fn property<'a>(n: Node<'a>, key: &str, src: &str) -> Option<Node<'a>> {
    let obj = resolve_object(n, src, 0)?;
    let mut value = None;
    for p in named_children(obj) {
        if p.kind() == "spread_element" {
            value = None;
        }
        if p.kind() == "pair" && p.child_by_field_name("key").is_some_and(|k| property_name(k, src) == key) {
            value = p.child_by_field_name("value");
        }
        if p.kind() == "shorthand_property_identifier" && text(p, src) == key {
            value = Some(p);
        }
    }
    value
}

/// Unknown interpolation names are retained; arbitrary expressions are {?}.
fn value(n: Node<'_>, src: &str, depth: usize) -> String {
    if depth > 16 {
        return "{?}".into();
    }
    let n = unwrap_expr(n);
    match n.kind() {
        "string" => {
            let raw = text(n, src);
            // Decode double-quoted JavaScript strings where JSON syntax suffices.
            serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw[1..raw.len() - 1].replace("\\'", "'").replace("\\\\", "\\"))
        }
        "number" => text(n, src).to_string(),
        "identifier" | "shorthand_property_identifier" => constant(n, src).map(|v| value(v, src, depth + 1)).unwrap_or_else(|| "{?}".into()),
        "template_string" => {
            let mut out = String::new();
            for c in named_children(n) {
                if c.kind() == "template_substitution" {
                    let expr = c.named_child(0);
                    let resolved = expr.map(|e| value(e, src, depth + 1)).unwrap_or_else(|| "{?}".into());
                    if resolved == "{?}" && expr.is_some_and(|e| matches!(e.kind(), "identifier" | "member_expression")) {
                        out.push_str(&format!("{{{}}}", text(expr.unwrap(), src)));
                    } else {
                        out.push_str(&resolved);
                    }
                } else {
                    out.push_str(text(c, src));
                }
            }
            out
        }
        "binary_expression" if n.child_by_field_name("operator").is_some_and(|o| text(o, src) == "+") => {
            format!(
                "{}{}",
                value(n.child_by_field_name("left").unwrap(), src, depth + 1),
                value(n.child_by_field_name("right").unwrap(), src, depth + 1)
            )
        }
        _ => "{?}".into(),
    }
}

fn axios_root(n: Node<'_>, src: &str) -> bool {
    if n.kind() != "identifier" {
        return false;
    }
    let name = text(n, src);
    match binding(n, name, src) {
        None => name == "axios",
        Some(b) if b.kind() == "import_statement" => {
            b.child_by_field_name("source").is_some_and(|s| value(s, src, 0) == "axios")
                && named_children(b)
                    .iter()
                    .any(|c| c.kind() == "import_clause" && named_children(*c).iter().any(|i| i.kind() == "identifier" && text(*i, src) == name))
        }
        _ => false,
    }
}

fn args(n: Node<'_>) -> Vec<Node<'_>> {
    n.child_by_field_name("arguments").map(named_children).unwrap_or_default().into_iter().filter(|n| n.kind() != "comment").collect()
}

/// A client is axios itself, or a const initialized by axios.create(config).
fn client<'a>(n: Node<'a>, src: &str) -> Option<Option<Node<'a>>> {
    if axios_root(n, src) {
        return Some(None);
    }
    let init = constant(n, src)?;
    let f = init.child_by_field_name("function")?;
    if init.kind() != "call_expression" || f.kind() != "member_expression" {
        return None;
    }
    if text(f.child_by_field_name("property")?, src) != "create" || !axios_root(f.child_by_field_name("object")?, src) {
        return None;
    }
    Some(args(init).first().copied())
}

fn owner(call: Node<'_>, file: &SourceFile) -> (String, String, marco_graph::Location, NodeKind) {
    let mut p = call.parent();
    while let Some(n) = p {
        if is_function(n) {
            let name = n
                .child_by_field_name("name")
                .or_else(|| n.parent().and_then(|p| p.child_by_field_name("name").or_else(|| p.child_by_field_name("key"))))
                .map(|n| text(n, &file.text).to_string())
                .unwrap_or_else(|| "anonymous".into());
            return (format!("fn:{}:{}@{}", file.rel, name, n.start_byte()), name, loc(file, n), NodeKind::Function);
        }
        p = n.parent();
    }
    (format!("file:{}", file.rel), file.rel.clone(), loc(file, file.tree_root()), NodeKind::File)
}

pub(crate) fn append(graph: &mut Graph, files: &[SourceFile], facts: &Facts) {
    // Most calls are unrelated to HTTP. Filter their receiver names before doing
    // lexical lookup, which would otherwise repeatedly scan large module scopes.
    let candidates: Vec<BTreeSet<String>> = files
        .iter()
        .map(|file| {
            let mut names = BTreeSet::from(["axios".into()]);
            walk(file.tree_root(), &mut |n| {
                if n.kind() == "import_statement" && n.child_by_field_name("source").is_some_and(|s| value(s, &file.text, 0) == "axios") {
                    for clause in named_children(n).into_iter().filter(|n| n.kind() == "import_clause") {
                        for c in named_children(clause).into_iter().filter(|n| n.kind() == "identifier") {
                            names.insert(text(c, &file.text).into());
                        }
                    }
                }
                if n.kind() == "variable_declarator"
                    && n.child_by_field_name("value")
                        .and_then(|v| v.child_by_field_name("function"))
                        .and_then(|f| f.child_by_field_name("property"))
                        .is_some_and(|p| text(p, &file.text) == "create")
                    && let Some(name) = n.child_by_field_name("name")
                {
                    names.insert(text(name, &file.text).into());
                }
            });
            names
        })
        .collect();
    for (fi, range, library) in &facts.http {
        let file = &files[*fi];
        let src = &file.text;
        let Some(call) = file.tree_root().descendant_for_byte_range(range.0, range.1) else { continue };
        if call.kind() != "call_expression" {
            continue;
        }
        let Some(f) = call.child_by_field_name("function") else { continue };
        let arguments = args(call);
        let mut base = None;
        let mut default_method = None;
        let (url, method, config) = if library == "fetch" {
            if binding(f, "fetch", src).is_some() {
                continue;
            }
            let config = arguments.get(1).copied();
            (arguments.first().copied(), None, config)
        } else {
            let (receiver, method) = if f.kind() == "member_expression" {
                (f.child_by_field_name("object").unwrap(), Some(text(f.child_by_field_name("property").unwrap(), src)))
            } else {
                (f, None)
            };
            if receiver.kind() != "identifier" || !candidates[*fi].contains(text(receiver, src)) {
                continue;
            }
            let Some(defaults) = client(receiver, src) else { continue };
            default_method = defaults.and_then(|c| property(c, "method", src));
            base = defaults.and_then(|c| property(c, "baseURL", src));
            match method {
                Some("get" | "post" | "put" | "patch" | "delete" | "head" | "options") => {
                    let offset = if matches!(method, Some("post" | "put" | "patch")) { 2 } else { 1 };
                    (arguments.first().copied(), method.map(str::to_uppercase), arguments.get(offset).copied())
                }
                None | Some("request") => {
                    let config = arguments.first().copied();
                    (config.and_then(|c| property(c, "url", src)), None, config)
                }
                _ => continue,
            }
        };
        let method = method.unwrap_or_else(|| {
            if let Some(m) = config.and_then(|c| property(c, "method", src)) {
                return value(m, src, 0).to_uppercase();
            }
            if config.is_some_and(|c| resolve_object(c, src, 0).is_none_or(|o| named_children(o).iter().any(|p| p.kind() == "spread_element"))) {
                return "{?}".into();
            }
            default_method.map(|m| value(m, src, 0).to_uppercase()).unwrap_or_else(|| "GET".into())
        });
        let raw = url.or(config).map(|n| text(n, src)).unwrap_or("{?}");
        let mut url = url.map(|n| value(n, src, 0)).unwrap_or_else(|| "{?}".into());
        if library == "axios" {
            base = config.and_then(|c| property(c, "baseURL", src)).or(base);
        }
        if let Some(base) = base.filter(|_| !url.contains("://") && !url.starts_with("//")) {
            url = format!("{}/{}", value(base, src, 0).trim_end_matches('/'), url.trim_start_matches('/'));
        }
        let confidence = if url == "{?}" || method == "{?}" {
            Confidence::Low
        } else if url.contains('{') {
            Confidence::Medium
        } else {
            Confidence::High
        };
        let provenance = Provenance {
            source: Source::Recognizer,
            rule: Some(format!("http/{library}")),
            confidence,
            reason: Some("Static HTTP client syntax; unresolved URL parts are placeholders".into()),
        };
        let route = format!("{method} {url}");
        let endpoint = format!("endpoint:http:{route}");
        let location = loc(file, call);
        let (from, name, definition, kind) = owner(call, file);
        for (id, name, kind, location, attrs) in [
            (from.clone(), name, kind, definition, BTreeMap::new()),
            (
                endpoint.clone(),
                route,
                NodeKind::Endpoint,
                location.clone(),
                BTreeMap::from([("method".into(), json!(method)), ("url".into(), json!(url))]),
            ),
        ] {
            if !graph.nodes.iter().any(|n| n.id == id) {
                graph.nodes.push(GraphNode { id, name, kind, locations: vec![location], attrs, provenance: provenance.clone() });
            }
        }
        graph.edges.push(Edge {
            id: format!("requests:{}:{}", file.rel, call.start_byte()),
            kind: EdgeKind::Requests,
            from,
            to: endpoint,
            locations: vec![location],
            attrs: BTreeMap::from([("rawUrl".into(), json!(raw)), ("code".into(), json!(text(call, src)))]),
            provenance,
        });
    }
    graph.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
}

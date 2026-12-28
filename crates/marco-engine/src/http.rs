//! Client-side HTTP facts. Resolution is lexical, bounded, and never executes code.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use marco_graph::{Confidence, Edge, EdgeKind, Graph, Node as GraphNode, NodeKind, Provenance, Source};
use serde_json::json;
use tree_sitter::Node;

use crate::angular::{Names, reassigned};
use crate::callers::CallIndex;
use crate::recognize::Facts;
use crate::source::SourceFile;
use crate::syntax::{args, is_function, loc, named_children, property_name, text, unwrap_expr, walk};

/// What a scope declares by itself, each with its name: variables, functions,
/// classes, parameters and imports, but not what a scope inside of it does.
pub(crate) fn declared<'a>(scope: Node<'a>, src: &'a str, found: &mut dyn FnMut(&'a str, Node<'a>)) {
    fn visit<'a>(n: Node<'a>, root: Node<'a>, src: &'a str, found: &mut dyn FnMut(&'a str, Node<'a>)) {
        if n != root && (is_function(n) || matches!(n.kind(), "statement_block" | "class_declaration")) {
            if let Some(name) = n.child_by_field_name("name") {
                found(text(name, src), n);
            }
            return;
        }
        match n.kind() {
            "variable_declarator" => {
                if let Some(name) = n.child_by_field_name("name") {
                    found(text(name, src), n);
                }
                return;
            }
            "required_parameter" | "optional_parameter" => {
                if let Some(name) = n.child_by_field_name("pattern") {
                    found(text(name, src), n);
                }
            }
            "identifier" if n.parent().is_some_and(|p| p.kind() == "formal_parameters") => found(text(n, src), n),
            "import_statement" => {
                for c in named_children(n).into_iter().filter(|c| c.kind() == "import_clause").flat_map(named_children) {
                    match c.kind() {
                        "identifier" => found(text(c, src), n),
                        "namespace_import" => named_children(c).last().iter().for_each(|i| found(text(**i, src), n)),
                        "named_imports" => {
                            for i in named_children(c) {
                                if let Some(name) = i.child_by_field_name("alias").or_else(|| i.child_by_field_name("name")) {
                                    found(text(name, src), n);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        for c in named_children(n) {
            visit(c, root, src, found);
        }
    }
    visit(scope, scope, src, found);
}

/// Does a node have names of its own?
pub(crate) fn is_scope(n: Node) -> bool {
    matches!(n.kind(), "program" | "statement_block") || is_function(n)
}

/// Find the nearest lexical binding, including parameters that shadow constants.
pub(crate) fn binding<'a>(at: Node<'a>, name: &str, src: &'a str) -> Option<Node<'a>> {
    let mut scope = at.parent();
    while let Some(s) = scope {
        if is_scope(s) {
            if is_function(s) && s.child_by_field_name("parameter").is_some_and(|p| text(p, src) == name) {
                return Some(s);
            }
            let mut found = None;
            declared(s, src, &mut |n, d| {
                if n == name {
                    found = Some(d);
                }
            });
            if found.is_some() {
                return found;
            }
        }
        scope = s.parent();
    }
    None
}

fn constant<'a>(n: Node<'a>, src: &'a str) -> Option<Node<'a>> {
    if !matches!(n.kind(), "identifier" | "shorthand_property_identifier") {
        return None;
    }
    constant_at(binding(n, text(n, src), src)?, src)
}

fn constant_at<'a>(b: Node<'a>, src: &str) -> Option<Node<'a>> {
    if b.kind() != "variable_declarator" || !b.parent().is_some_and(|p| text(p, src).starts_with("const ")) {
        return None;
    }
    b.child_by_field_name("value")
}

fn resolve_object<'a>(n: Node<'a>, src: &'a str, depth: usize) -> Option<Node<'a>> {
    if depth > 16 {
        return None;
    }
    let n = unwrap_expr(n);
    if n.kind() == "object" { Some(n) } else { resolve_object(constant(n, src)?, src, depth + 1) }
}

pub(crate) fn property<'a>(n: Node<'a>, key: &str, src: &'a str) -> Option<Node<'a>> {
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

/// A string known without running code: a literal, or a `const` (followed
/// through other constants and concatenation) that resolves fully.
pub(crate) fn static_string(n: Node<'_>, src: &str) -> Option<String> {
    let v = value(n, src, 0);
    (!v.contains('{')).then_some(v)
}

/// Unknown interpolation names are retained; arbitrary expressions are {?}.
pub(crate) fn value(n: Node<'_>, src: &str, depth: usize) -> String {
    value_in(n, src, depth, &HashMap::new(), None)
}

/// `value`, with some names bound: a wrapper's parameters to what one caller passes.
/// With `names`, class members and what other files declare are followed too.
pub(crate) fn value_in<'a>(n: Node<'a>, src: &'a str, depth: usize, bound: &HashMap<&'a str, String>, names: Option<(&Names<'a>, usize)>) -> String {
    if depth > 16 {
        return "{?}".into();
    }
    let n = unwrap_expr(n);
    let elsewhere = || names.and_then(|(names, fi)| names.text_of(fi, n, depth, bound)).unwrap_or_else(|| "{?}".into());
    match n.kind() {
        "string" => {
            let raw = text(n, src);
            // Decode double-quoted JavaScript strings where JSON syntax suffices.
            serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw[1..raw.len() - 1].replace("\\'", "'").replace("\\\\", "\\"))
        }
        "number" => text(n, src).to_string(),
        "identifier" | "shorthand_property_identifier" => match bound.get(text(n, src)) {
            Some(v) => v.clone(),
            None if names.is_some_and(|(names, fi)| names.hidden(fi, n)) => "{?}".into(),
            None => match names {
                Some((names, fi)) => names.binding(fi, n, text(n, src)).and_then(|b| constant_at(b, src)),
                None => constant(n, src),
            }
            .map(|v| value_in(v, src, depth + 1, &HashMap::new(), names))
            .unwrap_or_else(elsewhere),
        },
        "template_string" => {
            let mut out = String::new();
            for c in named_children(n) {
                if c.kind() == "template_substitution" {
                    let expr = c.named_child(0);
                    let resolved = expr.map(|e| value_in(e, src, depth + 1, bound, names)).unwrap_or_else(|| "{?}".into());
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
                value_in(n.child_by_field_name("left").unwrap(), src, depth + 1, bound, names),
                value_in(n.child_by_field_name("right").unwrap(), src, depth + 1, bound, names)
            )
        }
        // `import.meta.env.API_URL ?? "http://localhost:8000"`: the variable, with its default.
        "binary_expression" if n.child_by_field_name("operator").is_some_and(|o| matches!(text(o, src), "??" | "||")) => {
            let Some(name) = n.child_by_field_name("left").and_then(|l| env_var(unwrap_expr(l), src)) else { return "{?}".into() };
            let fallback = value_in(n.child_by_field_name("right").unwrap(), src, depth + 1, bound, names);
            if fallback.contains(['{', '}']) { format!("{{env:{name}}}") } else { format!("{{env:{name}={fallback}}}") }
        }
        "member_expression" | "subscript_expression" => env_var(n, src).map(|name| format!("{{env:{name}}}")).unwrap_or_else(elsewhere),
        "call_expression" => elsewhere(),
        _ => "{?}".into(),
    }
}

/// The variable `process.env.NAME`, `process.env["NAME"]` or `import.meta.env.NAME` reads.
fn env_var(n: Node, src: &str) -> Option<String> {
    let (object, name) = match n.kind() {
        "member_expression" => (n.child_by_field_name("object")?, text(n.child_by_field_name("property")?, src).to_string()),
        "subscript_expression" => (n.child_by_field_name("object")?, crate::syntax::string_value(n.child_by_field_name("index")?, src)?),
        _ => return None,
    };
    let object: String = text(object, src).chars().filter(|c| !c.is_whitespace()).collect();
    (matches!(object.as_str(), "process.env" | "import.meta.env") && crate::config::env_name(&name)).then_some(name)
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

/// A client is axios itself, or a const initialized by axios.create(config).
fn client<'a>(n: Node<'a>, src: &'a str) -> Option<Option<Node<'a>>> {
    if axios_root(n, src) {
        return Some(None);
    }
    let init = constant(n, src)?;
    let f = crate::syntax::callee(init)?;
    if init.kind() != "call_expression" || f.kind() != "member_expression" {
        return None;
    }
    if text(f.child_by_field_name("property")?, src) != "create" || !axios_root(f.child_by_field_name("object")?, src) {
        return None;
    }
    Some(args(init).first().copied())
}

/// The config files of Next.js apps served under a `basePath`, and that path. The code
/// of an app writes it in front of the app's own routes.
fn base_paths<'a>(files: &'a [SourceFile], names: &Names<'a>) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (fi, file) in files.iter().enumerate() {
        if !file.rel.rsplit('/').next().is_some_and(|name| name.starts_with("next.config.")) {
            continue;
        }
        walk(file.tree_root(), &mut |n| {
            let set = match n.kind() {
                "pair" if n.child_by_field_name("key").is_some_and(|k| property_name(k, &file.text) == "basePath") => n.child_by_field_name("value"),
                "shorthand_property_identifier" if text(n, &file.text) == "basePath" => Some(n),
                _ => None,
            };
            // One of the config itself, not `env: { basePath }` in it.
            let inner = n.parent().and_then(|o| o.parent()).is_some_and(|p| matches!(p.kind(), "pair" | "array"));
            let path = set.filter(|_| !inner).map(|v| names.value(fi, v)).unwrap_or_default();
            if path.len() > 1 && path.starts_with('/') && !path.contains('{') {
                out.push((fi, path));
            }
        });
    }
    out
}

pub(crate) fn append(
    graph: &mut Graph,
    files: &[SourceFile],
    facts: &Facts,
    calls: &CallIndex,
    installed: &BTreeSet<String>,
    packages: &[crate::source::Package],
) {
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
                        .and_then(|v| crate::syntax::callee(v))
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
    let shared = Names::new(files, calls, installed, packages);
    let base_paths = base_paths(files, &shared);
    for (fi, range, library) in &facts.http {
        let file = &files[*fi];
        let src = &file.text;
        let Some(call) = file.tree_root().descendant_for_byte_range(range.0, range.1) else { continue };
        if call.kind() != "call_expression" {
            continue;
        }
        let Some(f) = crate::syntax::callee(call) else { continue };
        let arguments = args(call);
        let mut base = None;
        let mut default_method = None;
        let mut angular = false;
        shared.take_guessed();
        let (url, method, config) = if library == "fetch" {
            if shared.binding(*fi, f, "fetch").is_some() {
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
            let verb = matches!(method, Some("get" | "post" | "put" | "patch" | "delete" | "head" | "options" | "jsonp" | "request"));
            angular = verb && shared.is_client(*fi, receiver);
            if !angular && (receiver.kind() != "identifier" || !candidates[*fi].contains(text(receiver, src))) {
                continue;
            }
            let defaults = if angular { None } else { client(receiver, src) };
            if !angular && defaults.is_none() {
                continue;
            }
            let defaults = defaults.flatten();
            default_method = defaults.and_then(|c| property(c, "method", src));
            base = defaults.and_then(|c| property(c, "baseURL", src));
            match method {
                Some("request") if angular => {
                    let Some((method, url)) = shared.request(*fi, call) else { continue };
                    (Some(url), Some(if method.contains('{') { "{?}".into() } else { method }), None)
                }
                _ if angular => (arguments.first().copied(), method.map(|m| if m == "jsonp" { "GET".into() } else { m.to_uppercase() }), None),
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
        let library = if angular { "angular" } else { library.as_str() };
        let read = |fi: usize, n| shared.value(fi, n);
        let raw = url.or(config).map(|n| text(n, src)).unwrap_or("{?}");
        if library == "axios" {
            base = config.and_then(|c| property(c, "baseURL", src)).or(base);
        }
        let base = base.map(|b| read(*fi, b));
        // Inside a wrapper (`const api = (path) => fetch(`/api${path}`)`), each caller names
        // its own URL: the first parameter the URL uses is bound to what each caller passes.
        let mut sites = Vec::new();
        if let Some(u) = url {
            let mut names: Vec<Node> = Vec::new();
            walk(u, &mut |n| {
                if n.kind() == "identifier" && !names.iter().any(|m| text(*m, src) == text(n, src)) {
                    names.push(n);
                }
            });
            for ident in names {
                let name = text(ident, src);
                if angular && reassigned(ident, src) {
                    continue;
                }
                let mut passed = calls.passed(*fi, ident);
                if angular {
                    passed.extend(shared.passed(*fi, ident));
                }
                if passed.is_empty() {
                    continue;
                }
                // Only callers whose value is known; the wrapper keeps its own reading for the rest.
                let mut unknown = false;
                let own = read(*fi, u);
                for (cf, c, a) in passed {
                    let v = read(cf, a);
                    if v.contains("{?}") {
                        unknown = true;
                        continue;
                    }
                    let partly = v.contains('{');
                    let url = value_in(u, src, 0, &HashMap::from([(name, v)]), Some((&shared, *fi)));
                    // What is known of it is lost on the way: `encodeURIComponent(name)`.
                    if partly && url == own && url.contains("{?}") {
                        unknown = true;
                        continue;
                    }
                    sites.push((cf, c, url));
                }
                if unknown && !sites.is_empty() {
                    sites.push((*fi, call, own));
                }
                break;
            }
        }
        if sites.is_empty() {
            sites.push((*fi, call, url.map(|n| read(*fi, n)).unwrap_or_else(|| "{?}".into())));
        }
        let guessed = shared.take_guessed();
        for (site, at, mut url) in sites {
            if let Some(base) = base.as_ref().filter(|_| !url.contains("://") && !url.starts_with("//")) {
                url = format!("{}/{}", base.trim_end_matches('/'), url.trim_start_matches('/'));
            }
            let file = &files[site];
            if let Some((_, path)) = base_paths.iter().find(|(config, _)| shared.in_app(*config, site))
                && let Some(rest) = url.strip_prefix(path.as_str()).filter(|r| r.is_empty() || r.starts_with(['/', '?', '{']))
            {
                url = format!("{{basePath}}{rest}");
            }
            if !url.is_empty() && url.replace("{?}", "").is_empty() {
                url = "{?}".into();
            }
            let confidence = if url == "{?}" || method == "{?}" {
                Confidence::Low
            } else if url.contains('{') || guessed {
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
            let location = loc(file, at);
            let (from, name, definition, kind) = crate::flow::owner(at, file, &facts.entries_for(site));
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
                // A wrapper's caller can name several of its requests, so those ids also carry the
                // request inside the wrapper.
                id: if at.id() == call.id() {
                    format!("requests:{}:{}", file.rel, at.start_byte())
                } else {
                    format!("requests:{}:{}:{}:{}", file.rel, at.start_byte(), files[*fi].rel, call.start_byte())
                },
                kind: EdgeKind::Requests,
                from,
                to: endpoint,
                locations: vec![location],
                attrs: BTreeMap::from([
                    ("rawUrl".into(), json!(raw)),
                    ("code".into(), json!(crate::secrets::code::hide_in_code(text(at, &file.text)))),
                ]),
                provenance,
            });
        }
    }
    graph.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
}

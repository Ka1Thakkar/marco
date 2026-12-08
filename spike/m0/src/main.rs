//! marco M0 spike: infer state machines from TypeScript/JavaScript source.
//!
//! Throwaway code to test the core idea before building the real engine:
//! find closed value sets (Convex `v.union(v.literal(..))` validators and TS
//! string-literal unions), collect every place a field of that type is
//! written, find the guards that dominate each write, and print the result as
//! JSON or Markdown with Mermaid diagrams. Everything runs offline.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;
use tree_sitter::{Node, Parser, Tree};

mod shape;

// ---------------------------------------------------------------- model ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Realm {
    Convex,
    Typescript,
}

#[derive(Debug, Clone, Serialize)]
struct Location {
    file: String,
    line: usize,
}

#[derive(Debug, Clone, Serialize)]
struct Holder {
    owner: String,
    field: String,
    location: Location,
}

#[derive(Debug, Clone, Serialize)]
struct Domain {
    id: String,
    name: String,
    realm: Realm,
    values: Vec<String>,
    location: Location,
    holders: Vec<Holder>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    initial: Vec<String>,
    transitions: Vec<Transition>,
    /// The structure of the value that holds the state (table document, interface).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    shapes: Vec<shape::ShapeOut>,
}

/// "*" in `from` means the prior state could not be narrowed;
/// "*" in `to` means the written value is dynamic (any state of the domain).
#[derive(Debug, Clone, Serialize)]
struct Transition {
    from: Vec<String>,
    to: Vec<String>,
    initial: bool,
    trigger: String,
    /// "create" (new record or initial value), "update" (changes an existing value),
    /// or "produce" (a value built and handed on, e.g. returned).
    kind: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    guards: Vec<Guard>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    excludes_self_loop: bool,
    write: Location,
    code: String,
    confidence: &'static str,
}

#[derive(Debug, Clone, Serialize)]
struct Guard {
    text: String,
    /// The condition narrows the state field itself.
    about_state: bool,
}

impl Domain {
    /// Declared states that no write ever produces (dynamic writes count as all).
    fn never_written(&self) -> Vec<String> {
        if self.transitions.iter().any(|t| t.to.iter().any(|v| v == "*")) {
            return Vec::new();
        }
        self.values.iter().filter(|v| !self.transitions.iter().any(|t| t.to.contains(v))).cloned().collect()
    }
    fn update_count(&self) -> usize {
        self.transitions.iter().filter(|t| t.kind == "update").count()
    }
    /// A lifecycle is a field that is changed after it is first set. Fields only
    /// ever set at creation (kinds, roles, discriminators) are value kinds.
    fn is_lifecycle(&self) -> bool {
        self.update_count() > 0
    }
    fn name_hint(&self) -> bool {
        self.holders.iter().any(|h| {
            let f = h.field.to_ascii_lowercase();
            ["status", "state", "phase", "stage", "step", "lifecycle"].iter().any(|k| f.contains(k))
        })
    }
}

struct SourceFile {
    rel: String,
    text: String,
    tree: Tree,
}

// ----------------------------------------------------------------- main ---

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut root: Option<PathBuf> = None;
    let mut json = false;
    let mut all = false;
    let mut only: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json = true,
            "--all" => all = true,
            "--only" => {
                i += 1;
                only.push(args.get(i).context("--only needs a domain name")?.clone());
            }
            "-h" | "--help" => {
                eprintln!("usage: marco-spike <root> [--json] [--all] [--only <domain-name>]...");
                return Ok(());
            }
            other => root = Some(PathBuf::from(other)),
        }
        i += 1;
    }
    let root = root.context("usage: marco-spike <root> [--json] [--only <domain-name>]")?;
    let files = load_files(&root)?;

    let mut domains = discover_domains(&files);
    collect_writes(&files, &mut domains);
    shape::attach_shapes(&files, &mut domains);
    domains.retain(|d| only.is_empty() || only.iter().any(|o| o == &d.name || o == &d.id));
    domains.sort_by(|a, b| {
        b.is_lifecycle()
            .cmp(&a.is_lifecycle())
            .then(b.name_hint().cmp(&a.name_hint()))
            .then(b.update_count().cmp(&a.update_count()))
            .then(a.id.cmp(&b.id))
    });

    if json {
        let shown: Vec<&Domain> = domains.iter().filter(|d| all || d.is_lifecycle()).collect();
        println!("{}", serde_json::to_string_pretty(&shown)?);
    } else {
        print!("{}", render_markdown(&root, files.len(), &domains, all));
    }
    Ok(())
}

fn load_files(root: &Path) -> Result<Vec<SourceFile>> {
    let mut parser_ts = Parser::new();
    parser_ts.set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())?;
    let mut parser_tsx = Parser::new();
    parser_tsx.set_language(&tree_sitter_typescript::LANGUAGE_TSX.into())?;

    let mut out = Vec::new();
    for entry in ignore::WalkBuilder::new(root).build() {
        let entry = entry?;
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else { continue };
        if !matches!(ext, "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs") {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
        if is_excluded(&rel) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        if text.len() > 1_000_000 {
            continue;
        }
        let parser = if matches!(ext, "tsx" | "jsx" | "js" | "mjs" | "cjs") { &mut parser_tsx } else { &mut parser_ts };
        let Some(tree) = parser.parse(&text, None) else { continue };
        out.push(SourceFile { rel, text, tree });
    }
    Ok(out)
}

fn is_excluded(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.ends_with(".d.ts")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.contains(".min.")
        || lower.contains(".stories.")
        || lower.contains("mock")
        || ["node_modules/", "_generated/", "dist/", "build/", "release/", "out/", "coverage/", "tests/", "__tests__/", "e2e/", ".next/", "mocks/", "__mocks__/", "fixtures/"]
            .iter()
            .any(|d| lower.starts_with(d) || lower.contains(&format!("/{d}")))
}

// ------------------------------------------------------------- helpers ---

fn text<'a>(node: Node, src: &'a str) -> &'a str {
    node.utf8_text(src.as_bytes()).unwrap_or("")
}

fn loc(file: &SourceFile, node: Node) -> Location {
    Location { file: file.rel.clone(), line: node.start_position().row + 1 }
}

fn children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}

fn named_children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

fn walk<'t>(node: Node<'t>, f: &mut dyn FnMut(Node<'t>)) {
    f(node);
    for child in named_children(node) {
        walk(child, f);
    }
}

/// The unquoted value of a string literal node.
fn string_value(node: Node, src: &str) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let raw = text(node, src);
    Some(raw.trim_matches(|c| c == '"' || c == '\'').to_string())
}

/// Strip wrappers that don't change the value: parentheses, `as const`, `satisfies`, `!`.
fn unwrap_expr(mut node: Node) -> Node {
    loop {
        match node.kind() {
            "parenthesized_expression" | "as_expression" | "satisfies_expression" | "non_null_expression" => {
                match node.named_child(0) {
                    Some(inner) => node = inner,
                    None => return node,
                }
            }
            _ => return node,
        }
    }
}

fn property_name(key: Node, src: &str) -> String {
    string_value(key, src).unwrap_or_else(|| text(key, src).to_string())
}

fn one_line(s: &str, max: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > max {
        format!("{}…", collapsed.chars().take(max).collect::<String>())
    } else {
        collapsed
    }
}

// ----------------------------------------------------- domain discovery ---

/// Values of a Convex validator: `v.union(v.literal("a"), ...)`, possibly in `v.optional(...)`.
fn convex_union_values(node: Node, src: &str) -> Option<Vec<String>> {
    let node = unwrap_expr(node);
    if node.kind() != "call_expression" {
        return None;
    }
    let callee = text(node.child_by_field_name("function")?, src);
    let args = node.child_by_field_name("arguments")?;
    match callee {
        "v.optional" => convex_union_values(named_children(args).into_iter().next()?, src),
        "v.union" => {
            let mut values = Vec::new();
            for arg in named_children(args) {
                let arg = unwrap_expr(arg);
                if arg.kind() != "call_expression" || text(arg.child_by_field_name("function")?, src) != "v.literal" {
                    return None;
                }
                let lit = named_children(arg.child_by_field_name("arguments")?).into_iter().next()?;
                values.push(string_value(lit, src)?);
            }
            (values.len() >= 2).then_some(values)
        }
        _ => None,
    }
}

/// Values of a TS type that is a union of string literals: `"a" | "b"`.
fn ts_union_values(node: Node, src: &str) -> Option<Vec<String>> {
    let mut node = node;
    if node.kind() == "type_annotation" {
        node = node.named_child(0)?;
    }
    if node.kind() != "union_type" {
        return None;
    }
    let mut values = Vec::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if n.kind() == "union_type" {
            let mut kids = named_children(n);
            kids.reverse();
            stack.extend(kids);
        } else if n.kind() == "literal_type" {
            values.push(string_value(n.named_child(0)?, src)?);
        } else {
            return None;
        }
    }
    (values.len() >= 2).then_some(values)
}

/// Literal values of a property type: `"a"` or `"a" | "b"`.
fn ts_literal_values(ty: Node, src: &str) -> Option<Vec<String>> {
    let mut node = ty;
    if node.kind() == "type_annotation" {
        node = node.named_child(0)?;
    }
    if node.kind() == "literal_type" {
        return Some(vec![string_value(node.named_child(0)?, src)?]);
    }
    let mut values = Vec::new();
    if node.kind() != "union_type" {
        return None;
    }
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "union_type" => {
                let mut kids = named_children(n);
                kids.reverse();
                stack.extend(kids);
            }
            "literal_type" => values.push(string_value(n.named_child(0)?, src)?),
            _ => return None,
        }
    }
    Some(values)
}

/// Members of a union type, flattened (`A | B | C`).
fn union_members<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "union_type" => {
                let mut kids = named_children(n);
                kids.reverse();
                stack.extend(kids);
            }
            "parenthesized_type" => stack.extend(n.named_child(0)),
            _ => out.push(n),
        }
    }
    out
}

/// A discriminated union `type S = { status: "a" | "b" } | { status: "c"; x: X }`:
/// fields that every variant declares with literal values, and all their values.
fn discriminated_fields<'t>(value: Node<'t>, src: &str) -> Vec<(String, Vec<String>, Node<'t>)> {
    if value.kind() != "union_type" {
        return Vec::new();
    }
    let members = union_members(value);
    if members.len() < 2 || members.iter().any(|m| m.kind() != "object_type") {
        return Vec::new();
    }
    let mut per_field: BTreeMap<String, (Vec<String>, usize, Node<'t>)> = BTreeMap::new();
    for m in &members {
        for prop in named_children(*m) {
            if prop.kind() != "property_signature" {
                continue;
            }
            let (Some(name), Some(ty)) = (prop.child_by_field_name("name"), prop.child_by_field_name("type")) else { continue };
            let Some(vals) = ts_literal_values(ty, src) else { continue };
            let entry = per_field.entry(property_name(name, src)).or_insert((Vec::new(), 0, prop));
            for v in vals {
                if !entry.0.contains(&v) {
                    entry.0.push(v);
                }
            }
            entry.1 += 1;
        }
    }
    per_field
        .into_iter()
        .filter(|(_, (vals, count, _))| *count == members.len() && vals.len() >= 2)
        .map(|(f, (vals, _, node))| (f, vals, node))
        .collect()
}

/// True when a property signature is one variant's field in a discriminated union.
fn in_discriminated_variant(node: Node) -> bool {
    let Some(obj) = node.parent().filter(|p| p.kind() == "object_type") else { return false };
    let mut cur = obj.parent();
    let mut in_union = false;
    while let Some(n) = cur {
        match n.kind() {
            "union_type" => {
                in_union = true;
                cur = n.parent();
            }
            "parenthesized_type" => cur = n.parent(),
            "type_alias_declaration" => return in_union,
            _ => return false,
        }
    }
    false
}

/// Name of the table when `node` sits inside `<table>: defineTable({...})`.
fn enclosing_table(node: Node, src: &str) -> Option<String> {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if n.kind() == "call_expression" {
            if let Some(f) = n.child_by_field_name("function") {
                if text(f, src) == "defineTable" {
                    // defineTable(...) may be followed by .index(...) chains.
                    let mut up = n.parent();
                    while let Some(p) = up {
                        match p.kind() {
                            "pair" => return Some(property_name(p.child_by_field_name("key")?, src)),
                            "variable_declarator" => return Some(text(p.child_by_field_name("name")?, src).to_string()),
                            _ => up = p.parent(),
                        }
                    }
                    return Some("table".into());
                }
            }
        }
        cur = n.parent();
    }
    None
}

/// Name of the interface or type alias that declares a property signature.
fn enclosing_type_name(node: Node, src: &str) -> String {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if matches!(n.kind(), "interface_declaration" | "type_alias_declaration") {
            if let Some(name) = n.child_by_field_name("name") {
                return text(name, src).to_string();
            }
        }
        cur = n.parent();
    }
    "(anonymous type)".into()
}

fn discover_domains(files: &[SourceFile]) -> Vec<Domain> {
    // Pass 1: named domains (`const x = v.union(...)`, `type X = "a" | "b"`).
    let mut named: BTreeMap<String, usize> = BTreeMap::new();
    let mut domains: Vec<Domain> = Vec::new();
    for file in files {
        let src = file.text.as_str();
        walk(file.tree.root_node(), &mut |node| match node.kind() {
            "variable_declarator" => {
                let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) else { return };
                if let Some(values) = convex_union_values(value, src) {
                    let name = text(name, src).to_string();
                    named.insert(name.clone(), domains.len());
                    domains.push(new_domain(&name, Realm::Convex, values, loc(file, node)));
                }
            }
            "type_alias_declaration" => {
                let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) else { return };
                if let Some(values) = ts_union_values(value, src) {
                    let name = text(name, src).to_string();
                    named.insert(name.clone(), domains.len());
                    domains.push(new_domain(&name, Realm::Typescript, values, loc(file, node)));
                }
            }
            _ => {}
        });
    }

    // Pass 2: holders (fields typed with a domain) and inline anonymous domains.
    for file in files {
        let src = file.text.as_str();
        walk(file.tree.root_node(), &mut |node| match node.kind() {
            "pair" => {
                let Some(table) = enclosing_table(node, src) else { return };
                let (Some(key), Some(value)) = (node.child_by_field_name("key"), node.child_by_field_name("value")) else { return };
                let field = property_name(key, src);
                let holder = Holder { owner: table.clone(), field: field.clone(), location: loc(file, node) };
                let value = unwrap_expr(value);
                // `status: readingStatus` or `status: v.optional(readingStatus)`
                let ident = if value.kind() == "identifier" {
                    Some(text(value, src).to_string())
                } else if value.kind() == "call_expression"
                    && value.child_by_field_name("function").map(|f| text(f, src)) == Some("v.optional")
                {
                    value
                        .child_by_field_name("arguments")
                        .and_then(|a| a.named_child(0))
                        .filter(|a| a.kind() == "identifier")
                        .map(|a| text(a, src).to_string())
                } else {
                    None
                };
                if let Some(idx) = ident.and_then(|i| named.get(&i).copied()) {
                    domains[idx].holders.push(holder);
                } else if let Some(values) = convex_union_values(value, src) {
                    let mut d = new_domain(&format!("{table}.{field}"), Realm::Convex, values, loc(file, node));
                    d.holders.push(holder);
                    domains.push(d);
                }
            }
            "type_alias_declaration" => {
                let (Some(alias), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) else { return };
                let alias = text(alias, src).to_string();
                for (field, values, prop) in discriminated_fields(value, src) {
                    let mut d = new_domain(&format!("{alias}.{field}"), Realm::Typescript, values, loc(file, node));
                    d.holders.push(Holder { owner: alias.clone(), field, location: loc(file, prop) });
                    domains.push(d);
                }
            }
            "property_signature" => {
                if in_discriminated_variant(node) {
                    return;
                }
                let (Some(name), Some(ty)) = (node.child_by_field_name("name"), node.child_by_field_name("type")) else { return };
                let field = property_name(name, src);
                let owner = enclosing_type_name(node, src);
                let holder = Holder { owner: owner.clone(), field: field.clone(), location: loc(file, node) };
                let inner = ty.named_child(0);
                if let Some(idx) = inner
                    .filter(|t| t.kind() == "type_identifier")
                    .and_then(|t| named.get(text(t, src)).copied())
                {
                    domains[idx].holders.push(holder);
                } else if let Some(values) = ts_union_values(ty, src) {
                    let mut d = new_domain(&format!("{owner}.{field}"), Realm::Typescript, values, loc(file, node));
                    d.holders.push(holder);
                    domains.push(d);
                }
            }
            _ => {}
        });
    }

    domains.retain(|d| !d.holders.is_empty());
    merge_duplicate_domains(domains)
}

fn new_domain(name: &str, realm: Realm, values: Vec<String>, location: Location) -> Domain {
    Domain {
        id: format!("{}:{}", match realm { Realm::Convex => "convex", Realm::Typescript => "ts" }, name),
        name: name.to_string(),
        realm,
        values,
        location,
        holders: Vec::new(),
        initial: Vec::new(),
        transitions: Vec::new(),
        shapes: Vec::new(),
    }
}

/// The same union is often declared twice (a Convex validator and a matching
/// TS type in a contracts package). Merge anonymous domains whose field name
/// and value set match, keeping every holder.
fn merge_duplicate_domains(domains: Vec<Domain>) -> Vec<Domain> {
    let mut out: Vec<Domain> = Vec::new();
    for d in domains {
        let key: BTreeSet<&String> = d.values.iter().collect();
        if let Some(existing) = out.iter_mut().find(|e| {
            e.values.iter().collect::<BTreeSet<_>>() == key
                && e.realm == d.realm
                && e.holders.iter().any(|h| d.holders.iter().any(|g| g.field == h.field))
        }) {
            existing.holders.extend(d.holders);
        } else {
            out.push(d);
        }
    }
    out
}

// ----------------------------------------------------- write collection ---

/// The set of literal values an expression can evaluate to, or None if dynamic.
fn eval_values(node: Node, file: &SourceFile, depth: usize) -> Option<BTreeSet<String>> {
    let src = file.text.as_str();
    let node = unwrap_expr(node);
    match node.kind() {
        "string" => Some(BTreeSet::from([string_value(node, src)?])),
        "ternary_expression" => {
            let mut a = eval_values(node.child_by_field_name("consequence")?, file, depth)?;
            a.extend(eval_values(node.child_by_field_name("alternative")?, file, depth)?);
            Some(a)
        }
        // `state()` where `const state = () => cond ? "idle" : "off"` lives in the same file.
        "call_expression" if depth < 3 => {
            let callee = node.child_by_field_name("function")?;
            if callee.kind() != "identifier" {
                return None;
            }
            let body = find_local_function_body(file, text(callee, src))?;
            eval_function_body(body, file, depth + 1)
        }
        _ => None,
    }
}

fn find_local_function_body<'t>(file: &'t SourceFile, name: &str) -> Option<Node<'t>> {
    let src = file.text.as_str();
    let mut found = None;
    walk(file.tree.root_node(), &mut |node| {
        if found.is_some() {
            return;
        }
        match node.kind() {
            "variable_declarator" => {
                if node.child_by_field_name("name").map(|n| text(n, src)) == Some(name) {
                    if let Some(v) = node.child_by_field_name("value") {
                        if matches!(v.kind(), "arrow_function" | "function_expression" | "function") {
                            found = v.child_by_field_name("body");
                        }
                    }
                }
            }
            "function_declaration" => {
                if node.child_by_field_name("name").map(|n| text(n, src)) == Some(name) {
                    found = node.child_by_field_name("body");
                }
            }
            _ => {}
        }
    });
    found
}

fn eval_function_body(body: Node, file: &SourceFile, depth: usize) -> Option<BTreeSet<String>> {
    if body.kind() != "statement_block" {
        return eval_values(body, file, depth);
    }
    let mut out = BTreeSet::new();
    let mut ok = true;
    let mut any = false;
    walk(body, &mut |n| {
        if n.kind() == "return_statement" {
            any = true;
            match n.named_child(0).and_then(|e| eval_values(e, file, depth)) {
                Some(v) => out.extend(v),
                None => ok = false,
            }
        }
    });
    (ok && any).then_some(out)
}

fn is_function(node: Node) -> bool {
    matches!(
        node.kind(),
        "function_declaration" | "function_expression" | "function" | "arrow_function" | "method_definition" | "generator_function_declaration"
    )
}

/// `ctx.db.insert(...)`, `ctx.db.patch(...)`, `ctx.db.replace(...)` enclosing the node, if any.
fn enclosing_convex_write<'t>(node: Node<'t>, src: &str) -> Option<(&'static str, Node<'t>)> {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if is_function(n) {
            return None;
        }
        if n.kind() == "call_expression" {
            if let Some(f) = n.child_by_field_name("function") {
                let t = text(f, src);
                if t.ends_with("db.insert") {
                    return Some(("insert", n));
                }
                if t.ends_with("db.patch") {
                    return Some(("patch", n));
                }
                if t.ends_with("db.replace") {
                    return Some(("replace", n));
                }
            }
        }
        cur = n.parent();
    }
    None
}

/// True when the object literal is a variable's initial value (`let s: T = { ... }`).
fn is_initializer(node: Node) -> bool {
    let mut cur = node.parent();
    while let Some(n) = cur {
        match n.kind() {
            "object" | "pair" | "parenthesized_expression" | "as_expression" | "satisfies_expression" => cur = n.parent(),
            "variable_declarator" => return true,
            _ => return false,
        }
    }
    false
}

/// A readable name for the code that performs a write: the chain of named
/// enclosing functions, and the Convex function name when there is one.
fn trigger_name(node: Node, src: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = node.parent();
    while let Some(n) = cur {
        let name = match n.kind() {
            "function_declaration" | "method_definition" | "generator_function_declaration" => {
                n.child_by_field_name("name").map(|x| text(x, src).to_string())
            }
            "variable_declarator" => {
                let value = n.child_by_field_name("value");
                let is_fn = value.map(|v| is_function(v) || v.kind() == "call_expression").unwrap_or(false);
                if is_fn {
                    let name = n.child_by_field_name("name").filter(|x| x.kind() == "identifier").map(|x| text(x, src).to_string());
                    // Convex: `export const updateStatus = mutation({...})`
                    match value.filter(|v| v.kind() == "call_expression").and_then(|v| v.child_by_field_name("function")) {
                        Some(f) if ["mutation", "internalMutation", "action", "internalAction", "query"].contains(&text(f, src)) => {
                            name.map(|x| format!("{}:{x}", text(f, src)))
                        }
                        _ => name,
                    }
                } else {
                    None
                }
            }
            "pair" => {
                let is_fn = n.child_by_field_name("value").map(is_function).unwrap_or(false);
                if is_fn { n.child_by_field_name("key").map(|k| property_name(k, src)) } else { None }
            }
            _ => None,
        };
        if let Some(name) = name {
            if parts.last() != Some(&name) {
                parts.push(name);
            }
        }
        cur = n.parent();
    }
    if parts.is_empty() {
        return "(module scope)".into();
    }
    parts.reverse();
    parts.join(" > ")
}

/// Facts a condition gives about the state field when it holds.
#[derive(Default, Debug, Clone)]
struct Constraint {
    /// Allowed prior values; None means unconstrained.
    allowed: Option<BTreeSet<String>>,
    /// The condition compares the field with a dynamic value (e.g. `book.status === args.status`):
    /// Some(true) when they are equal under the assumption, Some(false) when they differ.
    dynamic_eq: Option<bool>,
}

/// What `cond` (assumed true when `positive`) says about `<x>.<field>`.
fn constraint_from(cond: Node, field: &str, positive: bool, domain: &[String], src: &str) -> Constraint {
    let cond = unwrap_expr(cond);
    let all: BTreeSet<String> = domain.iter().cloned().collect();
    match cond.kind() {
        "unary_expression" if text(cond.child_by_field_name("operator").unwrap_or(cond), src) == "!" => {
            match cond.child_by_field_name("argument") {
                Some(arg) => constraint_from(arg, field, !positive, domain, src),
                None => Constraint::default(),
            }
        }
        "binary_expression" => {
            let op = cond.child_by_field_name("operator").map(|o| text(o, src)).unwrap_or("");
            let (Some(l), Some(r)) = (cond.child_by_field_name("left"), cond.child_by_field_name("right")) else {
                return Constraint::default();
            };
            match op {
                "&&" | "||" => {
                    let a = constraint_from(l, field, positive, domain, src);
                    let b = constraint_from(r, field, positive, domain, src);
                    // (A && B) true, or !(A || B) true: both hold, so intersect.
                    let both = (op == "&&") == positive;
                    let allowed = match (a.allowed, b.allowed) {
                        (Some(x), Some(y)) => Some(if both { &x & &y } else { &x | &y }),
                        (Some(x), None) | (None, Some(x)) => if both { Some(x) } else { None },
                        (None, None) => None,
                    };
                    Constraint { allowed, dynamic_eq: if both { a.dynamic_eq.or(b.dynamic_eq) } else { None } }
                }
                "===" | "==" | "!==" | "!=" => {
                    let eq = matches!(op, "===" | "==") == positive;
                    let is_field = |n: Node| {
                        let n = unwrap_expr(n);
                        n.kind() == "member_expression"
                            && n.child_by_field_name("property").map(|p| text(p, src)) == Some(field)
                    };
                    let other = if is_field(l) { r } else if is_field(r) { l } else { return Constraint::default() };
                    match string_value(unwrap_expr(other), src) {
                        Some(v) if all.contains(&v) => {
                            let allowed = if eq { BTreeSet::from([v]) } else { all.iter().filter(|x| **x != v).cloned().collect() };
                            Constraint { allowed: Some(allowed), dynamic_eq: None }
                        }
                        Some(_) => Constraint::default(),
                        None => Constraint { allowed: None, dynamic_eq: Some(eq) },
                    }
                }
                _ => Constraint::default(),
            }
        }
        _ => Constraint::default(),
    }
}

/// True if a statement always leaves the function (return/throw, or a block ending in one).
fn exits(stmt: Node) -> bool {
    match stmt.kind() {
        "return_statement" | "throw_statement" => true,
        "statement_block" => named_children(stmt).last().map(|n| exits(*n)).unwrap_or(false),
        "expression_statement" => false,
        _ => false,
    }
}

/// Conditions that must hold for `node` to run, from enclosing `if`/ternary
/// branches and earlier `if (...) return/throw` statements, up to the function.
fn dominating_conditions<'t>(node: Node<'t>) -> Vec<(Node<'t>, bool)> {
    let mut out = Vec::new();
    let mut child = node;
    let mut cur = node.parent();
    while let Some(n) = cur {
        if is_function(n) {
            break;
        }
        match n.kind() {
            "if_statement" => {
                if let Some(cond) = n.child_by_field_name("condition") {
                    if n.child_by_field_name("consequence").map(|c| c.id()) == Some(child.id()) {
                        out.push((cond, true));
                    } else if n.child_by_field_name("alternative").map(|c| c.id()) == Some(child.id()) {
                        out.push((cond, false));
                    }
                }
            }
            "ternary_expression" => {
                if let Some(cond) = n.child_by_field_name("condition") {
                    if n.child_by_field_name("consequence").map(|c| c.id()) == Some(child.id()) {
                        out.push((cond, true));
                    } else if n.child_by_field_name("alternative").map(|c| c.id()) == Some(child.id()) {
                        out.push((cond, false));
                    }
                }
            }
            "statement_block" | "program" | "switch_body" => {
                for sib in children(n) {
                    if sib.id() == child.id() {
                        break;
                    }
                    if sib.kind() == "if_statement"
                        && sib.child_by_field_name("alternative").is_none()
                        && sib.child_by_field_name("consequence").map(exits).unwrap_or(false)
                    {
                        if let Some(cond) = sib.child_by_field_name("condition") {
                            out.push((cond, false));
                        }
                    }
                }
            }
            _ => {}
        }
        child = n;
        cur = n.parent();
    }
    out
}

/// The table a Convex write targets: the first argument of `insert`, or for
/// `patch(x._id, ...)` the table `x` was queried from in the same function.
fn convex_table(kind: &str, call: Node, src: &str, files: &[SourceFile]) -> Option<String> {
    let first = call.child_by_field_name("arguments")?.named_child(0)?;
    if kind == "insert" {
        return string_value(first, src);
    }
    let first = unwrap_expr(first);
    let var = if first.kind() == "member_expression" {
        first.child_by_field_name("object").filter(|o| o.kind() == "identifier").map(|o| text(o, src))?
    } else if first.kind() == "identifier" {
        text(first, src)
    } else {
        return None;
    };
    // Find `const <var> = await ctx.db.query("table")...` in an enclosing function.
    let mut scope = call.parent();
    while let Some(n) = scope {
        if is_function(n) {
            let mut table = None;
            walk(n, &mut |d| {
                if table.is_none() && d.kind() == "variable_declarator" && d.child_by_field_name("name").map(|x| text(x, src)) == Some(var) {
                    if let Some(v) = d.child_by_field_name("value") {
                        // `const book = await ctx.db.get(args.id)` with `id: v.id("books")`.
                        let mut get_arg = None;
                        walk(v, &mut |c| {
                            if get_arg.is_none() && c.kind() == "call_expression" && c.child_by_field_name("function").map(|f| text(f, src).ends_with("db.get")).unwrap_or(false) {
                                get_arg = c.child_by_field_name("arguments").and_then(|a| a.named_child(0));
                            }
                        });
                        if let Some(arg) = get_arg {
                            if let Some((validator, vsrc)) = convex_arg_validator(arg, src, files) {
                                table = convex_id_table(validator, vsrc);
                                if table.is_some() {
                                    return;
                                }
                            }
                        }
                        let t = text(v, src);
                        if let Some(i) = t.find(".query(") {
                            let rest = &t[i + 7..];
                            let rest = rest.trim_start();
                            if let Some(q) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') {
                                table = rest[1..].split(q).next().map(|x| x.to_string());
                            }
                        }
                    }
                }
            });
            if table.is_some() {
                return table;
            }
        }
        scope = n.parent();
    }
    None
}

/// For a dynamic value `args.<f>`, the validator of `<f>` in the enclosing
/// Convex function's `args: { ... }`: a named domain or inline literal values.
enum ArgType {
    Named(String),
    Values(BTreeSet<String>),
}

/// The `args: { ... }` object of the Convex function enclosing `node`. Follows an
/// identifier (`args: setBookReadingStatusArgs`) to its declaration in any file.
fn convex_args_object<'t>(node: Node<'t>, src: &str, files: &'t [SourceFile]) -> Option<(Node<'t>, &'t str)> {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if n.kind() == "call_expression" {
            let callee = n.child_by_field_name("function").map(|f| text(f, src)).unwrap_or("");
            if CONVEX_FUNCTIONS.contains(&callee) {
                let config = unwrap_expr(n.child_by_field_name("arguments")?.named_child(0)?);
                for pair in named_children(config) {
                    if pair.kind() != "pair" || pair.child_by_field_name("key").map(|k| property_name(k, src)).as_deref() != Some("args") {
                        continue;
                    }
                    let value = unwrap_expr(pair.child_by_field_name("value")?);
                    if value.kind() == "object" {
                        // `src` belongs to the file of `node`; find that file to return a 't str.
                        let file = files.iter().find(|f| std::ptr::eq(f.text.as_str(), src))?;
                        return Some((value, file.text.as_str()));
                    }
                    if value.kind() == "identifier" {
                        let name = text(value, src);
                        for f in files {
                            let mut found = None;
                            walk(f.tree.root_node(), &mut |d| {
                                if found.is_none() && d.kind() == "variable_declarator" && d.child_by_field_name("name").map(|x| text(x, &f.text)) == Some(name) {
                                    found = d.child_by_field_name("value").map(unwrap_expr).filter(|v| v.kind() == "object");
                                }
                            });
                            if let Some(obj) = found {
                                return Some((obj, f.text.as_str()));
                            }
                        }
                    }
                    return None;
                }
                return None;
            }
        }
        cur = n.parent();
    }
    None
}

const CONVEX_FUNCTIONS: [&str; 6] = ["mutation", "internalMutation", "action", "internalAction", "query", "internalQuery"];

/// The validator node for `args.<field>`, if `value` is that member expression.
fn convex_arg_validator<'t>(value: Node<'t>, src: &str, files: &'t [SourceFile]) -> Option<(Node<'t>, &'t str)> {
    let value = unwrap_expr(value);
    if value.kind() != "member_expression" || value.child_by_field_name("object").map(|o| text(o, src)) != Some("args") {
        return None;
    }
    let field = text(value.child_by_field_name("property")?, src);
    let (obj, osrc) = convex_args_object(value, src, files)?;
    for fp in named_children(obj) {
        if fp.kind() == "pair" && fp.child_by_field_name("key").map(|k| property_name(k, osrc)).as_deref() == Some(field) {
            return Some((unwrap_expr(fp.child_by_field_name("value")?), osrc));
        }
    }
    None
}

fn convex_arg_type(value: Node, src: &str, files: &[SourceFile]) -> Option<ArgType> {
    let (v, vsrc) = convex_arg_validator(value, src, files)?;
    if v.kind() == "identifier" {
        return Some(ArgType::Named(text(v, vsrc).to_string()));
    }
    convex_union_values(v, vsrc).map(|vals| ArgType::Values(vals.into_iter().collect()))
}

/// `v.id("books")` -> "books".
fn convex_id_table(v: Node, src: &str) -> Option<String> {
    let v = unwrap_expr(v);
    if v.kind() == "call_expression" && v.child_by_field_name("function").map(|f| text(f, src)) == Some("v.id") {
        return string_value(v.child_by_field_name("arguments")?.named_child(0)?, src);
    }
    None
}

/// Classify a write by its context. `owners` are the types or tables that hold the field.
fn write_kind(write_node: Node, convex: Option<&str>, src: &str, owners: &[String]) -> &'static str {
    match convex {
        Some("insert") => return "create",
        Some(_) => return "update",
        None => {}
    }
    if write_node.kind() == "assignment_expression" {
        return "update";
    }
    let Some(obj) = write_node.parent() else { return "produce" };
    // `{ ...status, state: "syncing" }` copies the old value and changes one field.
    // Only when the spread looks like the same kind of value (`...status` for
    // `SyncStatus`), not a bag of defaults such as `...EMPTY_COUNTS`.
    // The spread must come before the field, so the field overrides the old value.
    let siblings = named_children(obj);
    let pos = siblings.iter().position(|c| c.id() == write_node.id()).unwrap_or(0);
    let same_kind_spread = siblings[..pos].iter().any(|c| {
        if c.kind() != "spread_element" {
            return false;
        }
        let Some(inner) = c.named_child(0) else { return false };
        let name = text(inner, src).rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        !name.is_empty()
            && owners.iter().any(|o| {
                let o = o.to_ascii_lowercase();
                o.contains(&name) || (name.len() > 3 && name.contains(&o))
            })
    });
    if same_kind_spread {
        return "update";
    }
    // The object is passed to a setter: `set({...})`, `setStatus({...})`, `dispatch({...})`.
    let mut cur = obj.parent();
    while let Some(n) = cur {
        match n.kind() {
            "arguments" | "parenthesized_expression" | "as_expression" | "satisfies_expression" => cur = n.parent(),
            "call_expression" => {
                let callee = n.child_by_field_name("function").map(|f| text(f, src)).unwrap_or("");
                let last = callee.rsplit('.').next().unwrap_or(callee);
                let argc = n.child_by_field_name("arguments").map(|a| a.named_child_count()).unwrap_or(0);
                // `set({...})` with one argument (a store setter), not `map.set(key, value)`.
                if ["useState", "useReducer", "createContext", "useRef"].contains(&last) {
                    return "create";
                }
                if (last == "set" && argc == 1)
                    || last.starts_with("set") && last.chars().nth(3).is_some_and(|c| c.is_ascii_uppercase())
                    || ["dispatch", "update", "patch", "replace", "setState"].contains(&last)
                {
                    return "update";
                }
                return "produce";
            }
            "variable_declarator" => return "create",
            _ => return "produce",
        }
    }
    "produce"
}

fn collect_writes(files: &[SourceFile], domains: &mut [Domain]) {
    for file in files {
        let src = file.text.as_str();
        walk(file.tree.root_node(), &mut |node| {
            let (field, value, write_node) = match node.kind() {
                "pair" => {
                    let (Some(k), Some(v)) = (node.child_by_field_name("key"), node.child_by_field_name("value")) else { return };
                    if node.parent().map(|p| p.kind()) != Some("object") {
                        return;
                    }
                    (property_name(k, src), v, node)
                }
                "assignment_expression" => {
                    let (Some(l), Some(r)) = (node.child_by_field_name("left"), node.child_by_field_name("right")) else { return };
                    if l.kind() != "member_expression" {
                        return;
                    }
                    let Some(p) = l.child_by_field_name("property") else { return };
                    (text(p, src).to_string(), r, node)
                }
                _ => return,
            };
            if enclosing_table(write_node, src).is_some() {
                return; // schema definitions, not writes
            }
            let values = eval_values(value, file, 0);
            let convex_write = enclosing_convex_write(write_node, src);
            let convex_kind = convex_write.map(|(k, _)| k);
            let table = convex_write.and_then(|(k, call)| convex_table(k, call, src, files));
            let arg_type = if values.is_none() { convex_arg_type(value, src, files) } else { None };
            // Which domains this write could belong to, and the values it writes.
            let mut candidates: Vec<(usize, Vec<String>)> = Vec::new();
            for (di, d) in domains.iter().enumerate() {
                if !d.holders.iter().any(|h| h.field == field) {
                    continue;
                }
                // Database writes belong to Convex domains, not to look-alike TS types.
                if convex_write.is_some() && d.realm == Realm::Typescript {
                    continue;
                }
                // A Convex write to a known table only touches that table's holders.
                if d.realm == Realm::Convex {
                    if let Some(t) = &table {
                        if !d.holders.iter().any(|h| &h.owner == t && h.field == field) {
                            continue;
                        }
                    }
                }
                let domain_set: BTreeSet<String> = d.values.iter().cloned().collect();
                let to: Vec<String> = match &values {
                    Some(v) if v.is_subset(&domain_set) => v.iter().cloned().collect(),
                    Some(_) => continue,
                    // Dynamic values only count inside a Convex write, and only when the
                    // table or the argument's validator ties them to this domain.
                    None if d.realm == Realm::Convex && convex_write.is_some() => {
                        let by_arg = match &arg_type {
                            Some(ArgType::Named(n)) => *n == d.name,
                            Some(ArgType::Values(v)) => *v == domain_set,
                            None => false,
                        };
                        if !(by_arg || table.is_some()) {
                            continue;
                        }
                        vec!["*".into()]
                    }
                    None => continue,
                };
                if d.realm == Realm::Convex && convex_write.is_none() && node.kind() == "pair" {
                    // A literal in an object that is not written to the database is a
                    // value shape, not a state change. Keep it only for TS domains.
                    continue;
                }
                candidates.push((di, to));
            }
            // Without types we can't tell `Opening.state` from `UpdateStatus.state` when
            // both allow "failed". Prefer a domain declared in the same file; the real
            // engine will use type information (SCIP) instead.
            if candidates.len() > 1 {
                let local: Vec<(usize, Vec<String>)> = candidates
                    .iter()
                    .filter(|(di, _)| domains[*di].holders.iter().any(|h| h.location.file == file.rel))
                    .cloned()
                    .collect();
                if !local.is_empty() {
                    candidates = local;
                }
            }
            let ambiguous = candidates.len() > 1;
            for (di, to) in candidates {
                let d = &mut domains[di];
                let owners: Vec<String> = d.holders.iter().map(|h| h.owner.clone()).collect();
                let kind = write_kind(write_node, convex_kind, src, &owners);
                let initial = kind == "create" || (d.realm == Realm::Typescript && is_initializer(write_node));

                let mut allowed: Option<BTreeSet<String>> = None;
                let mut excludes_self_loop = false;
                let mut guards = Vec::new();
                for (cond, positive) in dominating_conditions(write_node) {
                    let c = constraint_from(cond, &field, positive, &d.values, src);
                    let shown = one_line(text(cond, src).trim_start_matches('(').trim_end_matches(')'), 90);
                    let about_state = c.allowed.is_some() || c.dynamic_eq.is_some();
                    guards.push(Guard { text: if positive { shown } else { format!("not ({shown})") }, about_state });
                    if let Some(a) = c.allowed {
                        allowed = Some(match allowed { Some(prev) => &prev & &a, None => a });
                    }
                    // `if (x.status === args.status) return` before a dynamic write: no self loop.
                    if c.dynamic_eq == Some(false) {
                        excludes_self_loop = true;
                    }
                }
                let from = if initial {
                    vec![]
                } else {
                    match allowed {
                        Some(a) => a.into_iter().collect(),
                        None => vec!["*".into()],
                    }
                };
                let confidence = if to == ["*"] || ambiguous { "low" } else if from == ["*"] { "medium" } else { "high" };
                if initial {
                    for t in &to {
                        if !d.initial.contains(t) {
                            d.initial.push(t.clone());
                        }
                    }
                }
                d.transitions.push(Transition {
                    from,
                    to,
                    initial,
                    trigger: trigger_name(write_node, src),
                    kind,
                    guards,
                    excludes_self_loop,
                    write: loc(file, write_node),
                    code: one_line(text(write_node, src), 100),
                    confidence,
                });
            }
        });
    }
}

// -------------------------------------------------------------- output ---

fn mermaid_id(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
}

fn render_markdown(root: &Path, file_count: usize, domains: &[Domain], all: bool) -> String {
    let mut out = String::new();
    let lifecycles: Vec<&Domain> = domains.iter().filter(|d| d.is_lifecycle()).collect();
    let others: Vec<&Domain> = domains.iter().filter(|d| !d.is_lifecycle()).collect();
    out.push_str(&format!("# State machines in {}\n\n", root.display()));
    out.push_str(&format!(
        "Scanned {file_count} files and found {} closed value sets with holders: {} look like lifecycles (changed after they are first set), {} are value kinds (only ever set when a record or value is created).\n\n",
        domains.len(),
        lifecycles.len(),
        others.len()
    ));
    out.push_str("How to read: `*` as a source means no guard narrowed the prior state; `*` as a target means the written value is dynamic. Kinds: create (new record or initial value), update (changes an existing value), produce (a value built and handed on; listed, not drawn).\n\n");
    let shown: Vec<&Domain> = if all { domains.iter().collect() } else { lifecycles.clone() };
    for d in shown {
        render_domain(&mut out, d);
    }
    if !all && !others.is_empty() {
        out.push_str("## Value kinds (not drawn; use --all)\n\n");
        let names: Vec<String> = others.iter().map(|d| format!("`{}` ({})", d.name, d.values.join("/"))).collect();
        out.push_str(&names.join(", "));
        out.push_str("\n\n");
        let unreachable: Vec<String> = others
            .iter()
            .filter(|d| !d.transitions.is_empty() && !d.never_written().is_empty())
            .map(|d| format!("`{}`: {}", d.name, d.never_written().join(", ")))
            .collect();
        if !unreachable.is_empty() {
            out.push_str("Values with no write found (either unused, or written through a value the spike cannot follow): ");
            out.push_str(&unreachable.join("; "));
            out.push_str("\n");
        }
    }
    out
}

fn render_domain(out: &mut String, d: &Domain) {
    out.push_str(&format!("## {} ({})\n\n", d.name, match d.realm { Realm::Convex => "Convex validator", Realm::Typescript => "TypeScript union" }));
    out.push_str(&format!("States: {}. Declared at `{}:{}`.\n\n", d.values.join(", "), d.location.file, d.location.line));
    let holders: Vec<String> = d.holders.iter().map(|h| format!("`{}.{}` ({}:{})", h.owner, h.field, h.location.file, h.location.line)).collect();
    out.push_str(&format!("Held by: {}\n\n", holders.join(", ")));
    for sh in &d.shapes {
        out.push_str(&format!("Shape of `{}` (`{}:{}`):\n\n", sh.owner, sh.location.file, sh.location.line));
        if sh.examples.len() == 1 && sh.examples.contains_key("*") {
            out.push_str(&format!("```json\n{}\n```\n\n", serde_json::to_string_pretty(&sh.examples["*"]).unwrap_or_default()));
        } else {
            // Each state carries its own fields: one example per state.
            for value in &d.values {
                if let Some(ex) = sh.examples.get(value) {
                    out.push_str(&format!("When `{value}`:\n\n```json\n{}\n```\n\n", serde_json::to_string_pretty(ex).unwrap_or_default()));
                }
            }
        }
        if !sh.optional_fields.is_empty() {
            out.push_str(&format!("Optional fields: {}.\n\n", sh.optional_fields.join(", ")));
        }
        // Nested fields with several possible shapes: list every shape, one per line.
        for alt in &sh.alternatives {
            let by = alt.discriminator.as_ref().map(|d| format!(", told apart by `{d}`")).unwrap_or_default();
            out.push_str(&format!("`{}` has {} possible shapes{by}.", alt.path, alt.variants.len()));
            // Print the fields every shape shares once, then only what each shape adds.
            let shared: Vec<(String, serde_json::Value)> = match alt.variants.first().map(|(_, v)| v) {
                Some(serde_json::Value::Object(first)) => first
                    .iter()
                    .filter(|(k, v)| alt.variants.iter().all(|(_, ex)| ex.get(k.as_str()) == Some(*v)))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                _ => Vec::new(),
            };
            if !shared.is_empty() {
                let obj: serde_json::Map<String, serde_json::Value> = shared.iter().cloned().collect();
                out.push_str(&format!(" Every shape has `{}`; each adds:", serde_json::to_string(&obj).unwrap_or_default()));
            }
            out.push_str("\n\n");
            for (label, ex) in &alt.variants {
                let own: serde_json::Value = match ex {
                    serde_json::Value::Object(m) => serde_json::Value::Object(
                        m.iter().filter(|(k, _)| !shared.iter().any(|(s, _)| s == *k)).map(|(k, v)| (k.clone(), v.clone())).collect(),
                    ),
                    other => other.clone(),
                };
                out.push_str(&format!("- `{label}`: `{}`\n", serde_json::to_string(&own).unwrap_or_default()));
            }
            out.push('\n');
        }
    }
    let never = d.never_written();
    if !never.is_empty() && !d.transitions.is_empty() {
        out.push_str(&format!("No write found for: {}\n\n", never.join(", ")));
    }
    if d.transitions.is_empty() {
        out.push_str("No writes found.\n\n");
        return;
    }
    out.push_str("```mermaid\nstateDiagram-v2\n");
    let mut needs_any = false;
    let mut edges: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let node_id = |v: &str, needs_any: &mut bool| if v == "*" { *needs_any = true; "ANY".to_string() } else { mermaid_id(v) };
    for t in d.transitions.iter().filter(|t| t.kind != "produce") {
        // Prefer the Convex function name (`mutation:setStatus`) over an inner `handler`.
        let label = t
            .trigger
            .split(" > ")
            .find(|p| p.contains(':'))
            .map(|p| p.split(':').nth(1).unwrap_or(p))
            .or_else(|| t.trigger.rsplit(" > ").next())
            .unwrap_or(&t.trigger)
            .to_string();
        let froms: Vec<String> = if t.initial { vec!["[*]".into()] } else { t.from.iter().map(|f| node_id(f, &mut needs_any)).collect() };
        for f in &froms {
            for to in &t.to {
                let g = node_id(to, &mut needs_any);
                edges.entry((f.clone(), g)).or_default().insert(label.clone());
            }
        }
    }
    for v in &d.values {
        out.push_str(&format!("    state \"{v}\" as {}\n", mermaid_id(v)));
    }
    if needs_any {
        out.push_str("    state \"any state\" as ANY\n");
    }
    for ((f, g), labels) in edges {
        let labels: Vec<String> = labels.into_iter().collect();
        out.push_str(&format!("    {f} --> {g}: {}\n", labels.join(", ").replace(':', " ")));
    }
    out.push_str("```\n\n");
    out.push_str("| Kind | From | To | Trigger | State guards | Write | Confidence |\n|---|---|---|---|---|---|---|\n");
    for t in &d.transitions {
        let from = if t.initial { "(initial)".to_string() } else { t.from.join(", ") };
        let mut parts: Vec<String> = t.guards.iter().filter(|g| g.about_state).map(|g| g.text.clone()).collect();
        if t.excludes_self_loop {
            parts.push("no self loop".into());
        }
        let other = t.guards.iter().filter(|g| !g.about_state).count();
        if other > 0 {
            parts.push(format!("+{other} other condition{}", if other == 1 { "" } else { "s" }));
        }
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | `{}:{}` | {} |\n",
            t.kind,
            from,
            t.to.join(", "),
            t.trigger.replace('|', "\\|"),
            parts.join("; ").replace('|', "\\|").replace('`', "'"),
            t.write.file,
            t.write.line,
            t.confidence
        ));
    }
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analyze(sources: &[(&str, &str)]) -> Vec<Domain> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_typescript::LANGUAGE_TSX.into()).unwrap();
        let files: Vec<SourceFile> = sources
            .iter()
            .map(|(rel, text)| SourceFile { rel: rel.to_string(), text: text.to_string(), tree: parser.parse(text, None).unwrap() })
            .collect();
        let mut domains = discover_domains(&files);
        collect_writes(&files, &mut domains);
    shape::attach_shapes(&files, &mut domains);
        domains
    }

    fn domain<'a>(ds: &'a [Domain], name: &str) -> &'a Domain {
        ds.iter().find(|d| d.name == name).unwrap_or_else(|| panic!("no domain {name}"))
    }

    #[test]
    fn convex_guard_narrows_prior_state() {
        let schema = r#"
            export const tables = { conflicts: defineTable({ status: v.union(v.literal("pending"), v.literal("kept"), v.literal("accepted")) }) };
        "#;
        let code = r#"
            export const open = mutation({ args: {}, handler: async (ctx) => { await ctx.db.insert("conflicts", { status: "pending" }); } });
            export const resolve = mutation({ args: { id: v.id("conflicts"), keep: v.boolean() }, handler: async (ctx, args) => {
                const c = await ctx.db.get(args.id);
                if (!c || c.status !== "pending") throw new Error("gone");
                await ctx.db.patch(c._id, { status: args.keep ? "kept" : "accepted" });
            } });
        "#;
        let ds = analyze(&[("schema.ts", schema), ("conflicts.ts", code)]);
        let d = domain(&ds, "conflicts.status");
        assert_eq!(d.initial, vec!["pending"]);
        let update = d.transitions.iter().find(|t| t.kind == "update").unwrap();
        assert_eq!(update.from, vec!["pending"]);
        assert_eq!(update.to, vec!["accepted", "kept"]);
        assert_eq!(update.trigger, "mutation:resolve > handler");
        assert_eq!(update.confidence, "high");
        let sh = &d.shapes[0];
        assert_eq!(sh.owner, "conflicts");
        assert_eq!(sh.examples["*"], serde_json::json!({ "status": "pending" }));
        assert_eq!(sh.schema["properties"]["status"]["enum"], serde_json::json!(["pending", "kept", "accepted"]));
    }

    #[test]
    fn dynamic_write_typed_by_args_validator_excludes_self_loop() {
        let code = r#"
            const readingStatus = v.union(v.literal("unread"), v.literal("reading"), v.literal("finished"));
            export const tables = { books: defineTable({ status: readingStatus }) };
            export const setStatus = mutation({ args: { id: v.id("books"), status: readingStatus }, handler: async (ctx, args) => {
                const book = await ctx.db.get(args.id);
                if (book.status === args.status) return;
                await ctx.db.patch(book._id, { status: args.status });
            } });
        "#;
        let ds = analyze(&[("library.ts", code)]);
        let t = &domain(&ds, "readingStatus").transitions[0];
        assert_eq!((t.from.clone(), t.to.clone()), (vec!["*".to_string()], vec!["*".to_string()]));
        assert!(t.excludes_self_loop);
    }

    #[test]
    fn discriminated_union_with_react_state() {
        let code = r#"
            type Load = { status: "idle" | "loading" } | { status: "done"; data: string } | { status: "failed"; error: string };
            export function View() {
                const [s, setS] = useState<Load>({ status: "idle" });
                useEffect(() => {
                    setS({ status: "loading" });
                    fetchIt().then((data) => setS({ status: "done", data }), (error) => setS({ status: "failed", error }));
                }, []);
                return null;
            }
        "#;
        let ds = analyze(&[("view.tsx", code)]);
        let d = domain(&ds, "Load.status");
        assert_eq!(d.values, vec!["idle", "loading", "done", "failed"]);
        assert_eq!(d.initial, vec!["idle"]);
        assert_eq!(d.update_count(), 3);
        assert!(d.is_lifecycle());
        // Each state has its own shape.
        let sh = &d.shapes[0];
        assert_eq!(sh.examples["idle"], serde_json::json!({ "status": "idle" }));
        assert_eq!(sh.examples["done"], serde_json::json!({ "status": "done", "data": "text" }));
        assert_eq!(sh.examples["failed"], serde_json::json!({ "status": "failed", "error": "text" }));
    }

    #[test]
    fn nested_unions_list_every_shape_and_recursion_stops() {
        let code = r#"
            type Outcome = { kind: "ok"; count: number } | { kind: "error"; message: string };
            type Node = { name: string; children: Node[] };
            interface Job { state: "queued" | "running" | "done"; last?: Outcome; tree: Node }
            export function run(job: Job) { job.state = "running"; }
        "#;
        let ds = analyze(&[("job.ts", code)]);
        let sh = &domain(&ds, "Job.state").shapes[0];
        let alt = &sh.alternatives[0];
        assert_eq!(alt.path, "last");
        assert_eq!(alt.discriminator.as_deref(), Some("kind"));
        let labels: Vec<&str> = alt.variants.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, vec!["ok", "error"]);
        assert_eq!(sh.examples["*"]["tree"]["children"][0], serde_json::json!("<Node, recursive>"));
    }

    #[test]
    fn creation_only_fields_are_value_kinds() {
        let code = r#"
            type Change = { kind: "book" | "note"; id: string };
            export function make(): Change[] { return [{ kind: "book", id: "1" }, { kind: "note", id: "2" }]; }
        "#;
        let ds = analyze(&[("change.ts", code)]);
        assert!(!domain(&ds, "Change.kind").is_lifecycle());
    }
}

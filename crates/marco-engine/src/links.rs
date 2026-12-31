//! Links across layers: code in one layer that calls code running in another.
//! A client references an endpoint (`requests`), and the endpoint is handled by
//! a function (`serves`), so a flow can be followed from a button in the UI to
//! the backend function that writes a state.
//!
//! Endpoints come from what the server side declares, never from guesses:
//! Convex functions (`api.books.add`), HTTP routes (Express-style routers,
//! Next.js route files, Convex `http.route`), Electron IPC channels, Tauri
//! commands and tRPC procedures. Names must be static (a literal or a `const`);
//! anything computed at runtime is left unlinked.
//!
//! Discovery runs before writes are collected, so anonymous handlers
//! (`app.post("/books", async (req) => ...)`) get entry names (`POST /books`)
//! that the writes inside them share.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use marco_graph::{Confidence, Edge, EdgeKind, Graph, Location, Node as GraphNode, NodeKind, Provenance, Source};
use serde_json::{Value, json};
use tree_sitter::Node;

use crate::angular::targets;
use crate::callers::CallIndex;
use crate::flow::owner;
use crate::grpc::{Protos, Service};
use crate::http::{declared, is_scope, static_string};
use crate::model::Domain;
use crate::recognize::Facts;
use crate::source::SourceFile;
use crate::syntax::{args, is_function, loc, named_children, property_name, string_value, text, unwrap_expr, walk};

type Range = (usize, usize);

const CONVEX_KINDS: [&str; 7] = ["query", "mutation", "action", "internalQuery", "internalMutation", "internalAction", "httpAction"];
const HTTP_METHODS: [&str; 6] = ["get", "post", "put", "patch", "delete", "all"];
const NEXT_METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
const TRPC_CLIENT: [&str; 17] = [
    "useQuery",
    "useSuspenseQuery",
    "useInfiniteQuery",
    "useSuspenseInfiniteQuery",
    "useMutation",
    "useSubscription",
    "query",
    "mutate",
    "mutation",
    "subscribe",
    "fetch",
    "prefetch",
    "ensureData",
    "invalidate",
    "queryOptions",
    "mutationOptions",
    "infiniteQueryOptions",
];

/// Where an endpoint's handler is: code inside it (a function body or the
/// entry's scope), in a source file, or a Rust function.
#[derive(Clone)]
enum Handler {
    Code { file: usize, at: Range },
}

struct Endpoint {
    id: String,
    name: String,
    protocol: &'static str,
    location: Location,
    /// Where other servers are given a gRPC method.
    more: Vec<Location>,
    attrs: BTreeMap<String, Value>,
    /// One per declaration: an HTTP route several services declare has each one's handler.
    handlers: Vec<Handler>,
}

struct Request {
    file: usize,
    at: Range,
    endpoint: String,
    /// The call that makes the request (`useMutation`, `ipcRenderer.invoke`).
    via: String,
    confidence: Confidence,
}

/// An HTTP route a server declares, and where.
struct Route {
    method: String,
    path: Vec<String>,
    endpoint: String,
    at: Location,
    /// Segments a client's unknown base may hold (`lang::HttpRoute`).
    base: usize,
}

#[derive(Default)]
pub(crate) struct Links {
    endpoints: BTreeMap<String, Endpoint>,
    requests: Vec<Request>,
    routes: Vec<Route>,
}

/// The syntax the link passes look at, collected in one walk per file.
struct Nodes<'t> {
    calls: Vec<Node<'t>>,
    /// `new Thing(...)`.
    news: Vec<Node<'t>>,
    /// Outermost member chains (`api.books.add`, not `api.books`).
    members: Vec<Node<'t>>,
    /// String literals passed directly as call arguments.
    strings: Vec<Node<'t>>,
    /// Local name → the module it is imported from.
    imports: HashMap<String, String>,
}

impl<'t> Nodes<'t> {
    fn new(file: &'t SourceFile) -> Self {
        let mut nodes = Nodes { calls: Vec::new(), news: Vec::new(), members: Vec::new(), strings: Vec::new(), imports: import_sources(file) };
        walk(file.tree_root(), &mut |n| match n.kind() {
            "call_expression" => nodes.calls.push(n),
            "new_expression" => nodes.news.push(n),
            "member_expression" if n.parent().is_none_or(|p| p.kind() != "member_expression") => nodes.members.push(n),
            "string" if n.parent().is_some_and(|p| p.kind() == "arguments") => nodes.strings.push(n),
            _ => {}
        });
        nodes
    }
}

/// Find endpoints and the code that requests them, and name anonymous handlers
/// as entries in `facts`.
pub(crate) fn discover(files: &[SourceFile], facts: &mut Facts, calls: &CallIndex, protos: &Protos) -> Links {
    let mut links = Links::default();
    let mut entries: Vec<(usize, Range, String)> = Vec::new();
    let nodes: Vec<Nodes> = files.iter().map(Nodes::new).collect();
    convex_functions(files, facts, &mut links);
    convex_references(files, &nodes, &mut links);
    http_routes(files, &nodes, calls, &mut links, &mut entries);
    next_routes(files, &mut links);
    remix(files, &nodes, &mut links, &mut entries);
    ipc(files, &nodes, calls, &mut links, &mut entries);
    tauri(files, &nodes, calls, &mut links);
    trpc(files, &nodes, calls, &mut links, &mut entries);
    grpc(files, &nodes, calls, protos, &mut links, &mut entries);
    for (file, range, name) in entries {
        facts.add_entry(file, range, name);
    }
    links
}

fn endpoint(
    links: &mut Links,
    protocol: &'static str,
    key: &str,
    name: String,
    location: Location,
    attrs: BTreeMap<String, Value>,
    handler: Option<Handler>,
) -> String {
    let id = format!("endpoint:{protocol}:{key}");
    match links.endpoints.get_mut(&id) {
        // The same route in another service (or file) keeps its own handler.
        Some(e) if protocol == "http" => e.handlers.extend(handler),
        Some(e) if protocol == "grpc" => {
            e.handlers.extend(handler);
            e.more.push(location);
        }
        Some(_) => {}
        None => {
            links.endpoints.insert(
                id.clone(),
                Endpoint { id: id.clone(), name, protocol, location, more: Vec::new(), attrs, handlers: handler.into_iter().collect() },
            );
        }
    }
    id
}

/// The handler of a function-valued argument: its own body, or the function an
/// identifier names (in this file or through a relative import).
fn handler_of(file: usize, arg: Node, calls: &CallIndex) -> Option<Handler> {
    let arg = unwrap_expr(arg);
    if is_function(arg) {
        let body = arg.child_by_field_name("body").unwrap_or(arg);
        return Some(Handler::Code { file, at: (body.start_byte(), body.end_byte()) });
    }
    if matches!(arg.kind(), "identifier" | "member_expression") {
        let (f, node) = calls.function_for(file, arg)?;
        let body = node.child_by_field_name("body").unwrap_or(node);
        return Some(Handler::Code { file: f, at: (body.start_byte(), body.end_byte()) });
    }
    None
}

/// `receiver.method(...)`: the receiver's text and the method name.
fn method_call<'t>(call: Node<'t>, src: &'t str) -> Option<(Node<'t>, &'t str)> {
    let f = crate::syntax::callee(call).filter(|f| f.kind() == "member_expression")?;
    Some((f.child_by_field_name("object")?, text(f.child_by_field_name("property")?, src)))
}

/// The module each imported name comes from (`import { invoke } from "@tauri-apps/api/core"`).
fn import_sources(file: &SourceFile) -> HashMap<String, String> {
    let src = file.text.as_str();
    let mut out = HashMap::new();
    for stmt in named_children(file.tree_root()).into_iter().filter(|n| n.kind() == "import_statement") {
        let Some(module) = stmt.child_by_field_name("source").and_then(|s| string_value(s, src)) else { continue };
        for c in named_children(stmt).into_iter().filter(|c| c.kind() == "import_clause").flat_map(named_children) {
            let names = match c.kind() {
                "identifier" => vec![c],
                "namespace_import" => named_children(c).last().copied().into_iter().collect(),
                "named_imports" => {
                    named_children(c).iter().filter_map(|i| i.child_by_field_name("alias").or_else(|| i.child_by_field_name("name"))).collect()
                }
                _ => Vec::new(),
            };
            for n in names {
                out.insert(text(n, src).to_string(), module.clone());
            }
        }
    }
    // CommonJS: `const routes = require("./routes")`, `const { Router } = require("express")`.
    for decl in named_children(file.tree_root()).into_iter().filter(|n| matches!(n.kind(), "lexical_declaration" | "variable_declaration")) {
        for d in named_children(decl).into_iter().filter(|d| d.kind() == "variable_declarator") {
            let (Some(name), Some(value)) = (d.child_by_field_name("name"), d.child_by_field_name("value")) else { continue };
            let Some(module) = required(value, src) else { continue };
            let names = match name.kind() {
                "identifier" => vec![name],
                "object_pattern" => named_children(name)
                    .into_iter()
                    .filter_map(|p| match p.kind() {
                        "shorthand_property_identifier_pattern" => Some(p),
                        "pair_pattern" => p.child_by_field_name("value"),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            for n in names {
                out.entry(text(n, src).to_string()).or_insert_with(|| module.clone());
            }
        }
    }
    out
}

/// The module a `require("module")` call loads.
fn required(n: Node, src: &str) -> Option<String> {
    let n = unwrap_expr(n);
    if n.kind() != "call_expression" || crate::syntax::callee(n).is_none_or(|f| text(f, src) != "require") {
        return None;
    }
    args(n).first().and_then(|a| string_value(*a, src))
}

/// Names a file binds to an Express app or router: `const app = express()`,
/// `const router = express.Router()`, `Router()`.
fn express_routers(file: &SourceFile) -> BTreeSet<String> {
    let src = file.text.as_str();
    let mut out = BTreeSet::new();
    if !src.contains("express") && !src.contains("Router") {
        return out;
    }
    walk(file.tree_root(), &mut |n| {
        if n.kind() == "variable_declarator"
            && let (Some(name), Some(value)) = (n.child_by_field_name("name"), n.child_by_field_name("value"))
            && name.kind() == "identifier"
        {
            let v: String = text(unwrap_expr(value), src).chars().filter(|c| !c.is_whitespace()).collect();
            let callee = v.split('(').next().unwrap_or("");
            if matches!(callee, "express" | "express.Router" | "Router")
                || v.starts_with("require(\"express\").Router(")
                || v.starts_with("require('express').Router(")
            {
                out.insert(text(name, src).to_string());
            }
        }
    });
    out
}

/// The enclosing call's callee, shown as how a reference is used (`useQuery`).
fn via(node: Node, src: &str) -> String {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if n.kind() == "call_expression"
            && let Some(f) = crate::syntax::callee(n)
        {
            return crate::syntax::one_line(text(f, src), 40);
        }
        if is_function(n) || n.kind().ends_with("statement") {
            break;
        }
        cur = n.parent();
    }
    String::new()
}

// Convex ----------------------------------------------------------------------

fn imports(file: &SourceFile) -> Vec<String> {
    let src = file.text.as_str();
    named_children(file.tree_root())
        .into_iter()
        .filter(|n| n.kind() == "import_statement")
        .filter_map(|n| n.child_by_field_name("source").and_then(|s| string_value(s, src)))
        .collect()
}

/// Convex functions folders: where the generated code lives, found from the
/// files that import `./_generated/server` (or `../_generated/server`).
fn convex_roots(files: &[SourceFile]) -> BTreeSet<String> {
    let mut roots = BTreeSet::new();
    for file in files {
        for import in imports(file).into_iter().filter(|s| s.starts_with('.') && s.ends_with("_generated/server")) {
            let mut root: Vec<&str> = file.rel.split('/').collect();
            root.pop();
            let ok = import.trim_end_matches("_generated/server").split('/').all(|part| match part {
                ".." => root.pop().is_some(),
                "." | "" => true,
                _ => false,
            });
            if ok {
                roots.insert(root.join("/"));
            }
        }
    }
    roots
}

/// The Convex module path of a file in a functions folder (`convex/books.ts` -> `books`).
fn convex_module(file: &SourceFile, roots: &BTreeSet<String>) -> Option<String> {
    let root = roots.iter().filter(|r| r.is_empty() || file.rel.starts_with(&format!("{r}/"))).max_by_key(|r| r.len())?;
    let rel = file.rel[root.len()..].trim_start_matches('/');
    let module = rel.rsplit_once('.').map(|(m, _)| m).unwrap_or(rel);
    (!module.is_empty()).then(|| module.to_string())
}

fn convex_functions(files: &[SourceFile], facts: &Facts, links: &mut Links) {
    let roots = convex_roots(files);
    for (fi, file) in files.iter().enumerate() {
        let Some(module) = convex_module(file, &roots) else { continue };
        for ((a, b), name) in facts.entries_for(fi) {
            let Some((kind, function)) = name.split_once(':') else { continue };
            if !CONVEX_KINDS.contains(&kind) {
                continue;
            }
            let Some(scope) = file.tree_root().descendant_for_byte_range(a, b) else { continue };
            let key = format!("{}.{function}", module.replace('/', "."));
            let attrs = BTreeMap::from([("kind".into(), json!(kind))]);
            // The function given to the wrapper (`handler: async (ctx) => ...`), where
            // writes inside are attributed; the whole declaration if there is none.
            let src = file.text.as_str();
            let mut functions = Vec::new();
            walk(scope, &mut |n| {
                if is_function(n) {
                    let named_handler = n
                        .parent()
                        .is_some_and(|p| p.kind() == "pair" && p.child_by_field_name("key").is_some_and(|k| property_name(k, src) == "handler"));
                    functions.push((!named_handler, n.start_byte(), n));
                }
            });
            functions.sort_by_key(|(not_handler, start, _)| (*not_handler, *start));
            let at = functions.first().map(|(_, _, f)| f.child_by_field_name("body").unwrap_or(*f)).map(|b| (b.start_byte(), b.end_byte()));
            let handler = Handler::Code { file: fi, at: at.unwrap_or((a, b)) };
            endpoint(links, "convex", &key, format!("api.{key}"), loc(file, scope), attrs, Some(handler));
        }
    }
}

/// `api.books.add` and `internal.books.add`, imported from Convex's generated
/// API, and the string form `"books:add"` (`makeFunctionReference("books:add")`,
/// `client.mutation("books:add")`) when it names a function the server declares.
fn convex_references(files: &[SourceFile], nodes: &[Nodes], links: &mut Links) {
    let any_convex = links.endpoints.keys().any(|k| k.starts_with("endpoint:convex:"));
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        let roots: Vec<&str> =
            ["api", "internal"].into_iter().filter(|r| nodes[fi].imports.get(*r).is_some_and(|s| s.contains("_generated/api"))).collect();
        if any_convex {
            for &n in &nodes[fi].strings {
                if n.kind() != "string" || n.parent().is_none_or(|p| p.kind() != "arguments") {
                    continue;
                }
                let Some((module, function)) = string_value(n, src).and_then(|s| s.split_once(':').map(|(m, f)| (m.to_string(), f.to_string())))
                else {
                    continue;
                };
                let id = format!("endpoint:convex:{}.{function}", module.replace('/', "."));
                if links.endpoints.contains_key(&id) {
                    links.requests.push(Request {
                        file: fi,
                        at: (n.start_byte(), n.end_byte()),
                        endpoint: id,
                        via: via(n, src),
                        confidence: Confidence::High,
                    });
                }
            }
        }
        if roots.is_empty() {
            continue;
        }
        for &n in &nodes[fi].members {
            if n.kind() != "member_expression" || n.parent().is_some_and(|p| p.kind() == "member_expression") {
                continue;
            }
            let path = text(n, src);
            let mut parts = path.split('.');
            if !parts.next().is_some_and(|r| roots.contains(&r)) {
                continue;
            }
            let key: Vec<&str> = parts.collect();
            if key.len() < 2 || key.iter().any(|p| p.is_empty() || !p.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')) {
                continue;
            }
            let id = format!("endpoint:convex:{}", key.join("."));
            if links.endpoints.contains_key(&id) {
                links.requests.push(Request {
                    file: fi,
                    at: (n.start_byte(), n.end_byte()),
                    endpoint: id,
                    via: via(n, src),
                    confidence: Confidence::High,
                });
            }
        }
    }
}

// HTTP routes -----------------------------------------------------------------

/// Split a route or URL path into segments; `:id`, `[id]` and `{id}` become `:`.
fn segments(path: &str) -> Vec<String> {
    path.split('/').filter(|s| !s.is_empty()).map(String::from).collect()
}

/// The path of a client URL: scheme and host, query and fragment removed, and a
/// leading unresolved base (`{API_URL}/books`) dropped.
fn client_path(url: &str) -> Option<Vec<String>> {
    // `{?}` marks an unknown value; its `?` is not where a query starts.
    let url = url.replace("{?}", "{_}");
    let mut rest = url.as_str();
    let split;
    if let Some(i) = crate::services::unknown_after_port(rest) {
        split = format!("/{}", &rest[i..]);
        rest = &split;
    } else if let Some((_, after)) = rest.split_once("://") {
        rest = after.find('/').map(|i| &after[i..]).unwrap_or("/");
    } else if let Some(after) = rest.strip_prefix("//") {
        rest = after.find('/').map(|i| &after[i..]).unwrap_or("/");
    }
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    // A URL that is only an unknown value (`{?}`, `{base}`) names no path at all.
    if !rest.contains('/') {
        return None;
    }
    let mut parts = segments(rest);
    if !rest.starts_with('/') {
        // `{base}/books`: only an unresolved base may come before the first slash.
        // `{base}api/books`: a base that ends with its own slash.
        let after = parts.first().filter(|p| p.starts_with('{')).and_then(|p| p.rsplit_once('}'))?.1.to_string();
        if after.is_empty() {
            parts.remove(0);
        } else if after.contains(['{', ':', '.']) || !after.starts_with(char::is_alphanumeric) {
            return None;
        } else {
            parts[0] = after;
        }
    }
    // `/books{query}&sort=name`: what follows the unknown value shows that it is a query.
    if let Some(last) = parts.last_mut()
        && let Some(i) = last.find("}&")
    {
        last.truncate(i + 1);
    }
    Some(parts)
}

/// The method and URL of a call a client makes, from its node.
pub(crate) fn client_call(n: &GraphNode) -> Option<(String, String)> {
    let given = |k: &str| n.attrs.get(k)?.as_str().map(String::from);
    (n.kind == NodeKind::Endpoint && n.id.starts_with("endpoint:http:")).then(|| Some((given("method")?, given("url")?))).flatten()
}

/// The path of a client URL that may be of this workspace: not one of another
/// site (`https://api.example.com/books`); `http://books:8080` may be a service.
pub(crate) fn own_path(url: &str) -> Option<Vec<String>> {
    if names_host(url) && host(url).is_some_and(|h| h.contains('.')) {
        return None;
    }
    client_path(url)
}

/// Can a segment with unknown parts (`report-{id}.pdf`) be this one?
fn may_be(partial: &str, segment: &str) -> bool {
    let mut rest = segment;
    let mut from = partial;
    let mut first = true;
    while let Some(open) = from.find('{') {
        let known = &from[..open];
        let Some(at) = (if first { rest.starts_with(known).then_some(0) } else { rest.find(known) }) else { return false };
        rest = &rest[at + known.len()..];
        first = false;
        let Some(close) = from[open..].find('}') else { return true };
        from = &from[open + close + 1..];
    }
    rest.ends_with(from)
}

/// How well a client path fits a route: the number of literal segments that
/// match exactly, or `None` when it does not fit.
fn fit(route: &[String], client: &[String]) -> Option<(usize, bool)> {
    let mut exact = 0;
    let mut certain = true;
    // Since the last word in common: a fixed word on a parameter, an unknown value on a word.
    let (mut fixed_on_param, mut unknown_on_literal) = (false, false);
    for (i, r) in route.iter().enumerate() {
        // `/customers/{id}/edges` is not `/customers/devices/:name`: the words are in other places.
        if fixed_on_param && unknown_on_literal {
            return None;
        }
        if r.starts_with(':') && r.ends_with('*') {
            // A catch-all fits anything, so it counts only after a literal match.
            return (client.len() > i && exact > 0).then_some((exact, false));
        }
        let c = client.get(i)?;
        // `{**}`: a gateway forwards every path under here, which no single route is.
        if c == "{**}" {
            return None;
        }
        if r.starts_with(':') {
            // `42` is a value, not a word of another route.
            fixed_on_param |= !c.contains(|x: char| x == '{' || x.is_ascii_digit());
            continue;
        }
        if let Some((known, unknown)) = c.split_once('{') {
            certain = false;
            // `/books{query}`: an unknown value after the last word is a query, not more of the
            // word. In `export.{format}` the word goes on.
            let only_unknown = unknown.ends_with('}') && unknown.split('}').skip(1).all(|p| p.is_empty() || p.starts_with('{'));
            if i + 1 == client.len() && known.ends_with(char::is_alphanumeric) && only_unknown {
                if known != r {
                    return None;
                }
                exact += 1;
                continue;
            }
            if !may_be(c, r) {
                return None;
            }
            unknown_on_literal |= known.is_empty();
        } else if c == r {
            exact += 1;
            (fixed_on_param, unknown_on_literal) = (false, false);
        } else {
            return None;
        }
    }
    if fixed_on_param && unknown_on_literal {
        return None;
    }
    // Only unknowns lined up against the route's literals: nothing says it is this route.
    if exact == 0 && !certain {
        return None;
    }
    (route.len() == client.len()).then_some((exact, certain))
}

/// `/books/[id]` -> `/books/:id`; `[...slug]` -> `:slug*`; `(group)` and `@slot` folders vanish.
fn next_path(dir: &str) -> String {
    let mut out = String::new();
    for part in dir.split('/').filter(|p| !p.is_empty()) {
        if (part.starts_with('(') && part.ends_with(')')) || part.starts_with('@') {
            continue;
        }
        out.push('/');
        let inner = part.trim_start_matches('[').trim_end_matches(']');
        if part.starts_with('[') {
            match inner.strip_prefix("...") {
                Some(rest) => out.push_str(&format!(":{rest}*")),
                None => out.push_str(&format!(":{inner}")),
            }
        } else {
            out.push_str(part);
        }
    }
    if out.is_empty() { "/".into() } else { out }
}

fn add_route(links: &mut Links, method: &str, path: &str, location: Location, handler: Option<Handler>, framework: &str) {
    let method = method.to_ascii_uppercase();
    let method = if method == "ALL" { "*".to_string() } else { method };
    let route = format!("{method} {path}");
    let attrs = BTreeMap::from([("method".into(), json!(method)), ("path".into(), json!(path)), ("framework".into(), json!(framework))]);
    let id = endpoint(links, "http", &route, route.clone(), location.clone(), attrs, handler);
    links.routes.push(Route { method, path: segments(path), endpoint: id, at: location, base: 0 });
}

/// Express-style routers (Express, Fastify, Hono, Koa Router): `app.get("/x", handler)`,
/// with prefixes from `app.use("/api", router)`. A route must name a handler
/// function, which tells it apart from a client call such as `axios.get("/x", config)`,
/// or be registered on an Express app or router.
fn http_routes(files: &[SourceFile], nodes: &[Nodes], calls: &CallIndex, links: &mut Links, entries: &mut Vec<(usize, Range, String)>) {
    // Prefixes: a router mounted from another module applies to every route in
    // that module; a local router only to routes registered on its own name.
    let mut file_prefix: HashMap<usize, Vec<(usize, String)>> = HashMap::new();
    let mut local_prefix: HashMap<(usize, String), String> = HashMap::new();
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        for &n in &nodes[fi].calls {
            let Some((_, "use")) = (n.kind() == "call_expression").then(|| method_call(n, src)).flatten() else { continue };
            let a = args(n);
            let (Some(path), Some(router)) = (a.first().and_then(|p| string_value(*p, src)), a.last()) else { continue };
            if a.len() < 2 || !path.starts_with('/') || router.kind() != "identifier" {
                continue;
            }
            let name = text(*router, src);
            match nodes[fi].imports.get(name).and_then(|m| calls.relative_file(fi, m)) {
                Some(target) => file_prefix.entry(target).or_default().push((fi, path)),
                None => {
                    local_prefix.insert((fi, name.to_string()), path);
                }
            }
        }
    }
    let prefix_of = |file: usize| -> String {
        // Follow mounts upward; a module mounted more than once keeps its first mount.
        let (mut out, mut cur, mut seen) = (String::new(), file, BTreeSet::new());
        while let Some((parent, p)) = file_prefix.get(&cur).and_then(|v| v.first()) {
            if !seen.insert(cur) {
                break;
            }
            out = format!("{}{out}", p.trim_end_matches('/'));
            cur = *parent;
        }
        out
    };

    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        let routers = express_routers(file);
        let mut found: Vec<(String, String, Node, Option<Handler>, &'static str)> = Vec::new();
        for &n in &nodes[fi].calls {
            if n.kind() != "call_expression" {
                continue;
            }
            let Some((receiver, method)) = method_call(n, src) else { continue };
            let a = args(n);
            // `http.route({ path: "/x", method: "POST", handler })` (Convex HTTP actions).
            if method == "route" && imports(file).iter().any(|s| s.ends_with("_generated/server") || s == "convex/server") {
                let Some(&config) = a.first() else { continue };
                let get = |key: &str| crate::http::property(config, key, src);
                let (Some(path), Some(m)) = (get("path").and_then(|p| string_value(p, src)), get("method").and_then(|m| string_value(m, src))) else {
                    continue;
                };
                let handler = get("handler").and_then(|h| handler_of(fi, h, calls));
                found.push((m, path, n, handler, "convex"));
                continue;
            }
            if !HTTP_METHODS.contains(&method) || a.len() < 2 {
                continue;
            }
            let Some(path) = string_value(a[0], src).filter(|p| p.starts_with('/')) else { continue };
            let name = text(receiver, src);
            // A handler that cannot be followed (a CommonJS module's export) still
            // makes a route when the receiver is an Express app or router.
            let last = *a.last().unwrap();
            let handler = handler_of(fi, last, calls);
            if handler.is_none() && !(matches!(unwrap_expr(last).kind(), "identifier" | "member_expression") && routers.contains(name)) {
                continue;
            }
            let prefix = local_prefix.get(&(fi, name.to_string())).cloned().unwrap_or_default();
            found.push((method.to_string(), format!("{}{path}", prefix.trim_end_matches('/')), n, handler, "router"));
        }
        let base = prefix_of(fi);
        for (method, path, call, handler, framework) in found {
            let path = format!("{}{}", base, path);
            let path = if path.len() > 1 { path.trim_end_matches('/').to_string() } else { path };
            if let Some(Handler::Code { file: hf, at }) = &handler
                && *hf == fi
                && call.start_byte() <= at.0
                && at.1 <= call.end_byte()
            {
                entries.push((fi, *at, format!("{} {path}", method.to_ascii_uppercase())));
            }
            add_route(links, &method, &path, loc(file, call), handler, framework);
        }
    }
}

/// Next.js route handlers (`app/**/route.ts` exporting `GET`, `POST`, ...) and
/// API routes (`pages/api/**`, any method).
fn next_routes(files: &[SourceFile], links: &mut Links) {
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        let rel = file.rel.as_str();
        let stem = rel.rsplit_once('.').map(|(s, _)| s).unwrap_or(rel);
        let app = stem.strip_suffix("/route").and_then(|d| d.rsplit_once("app/").filter(|(b, _)| b.is_empty() || b.ends_with('/')).map(|(_, a)| a));
        let app = app.or_else(|| (stem == "app/route" || stem.ends_with("/app/route")).then_some(""));
        let pages = stem.rsplit_once("pages/api").filter(|(b, _)| b.is_empty() || b.ends_with('/')).map(|(_, a)| a);
        if let Some(dir) = app {
            let path = next_path(dir);
            for stmt in named_children(file.tree_root()).into_iter().filter(|n| n.kind() == "export_statement") {
                let Some(decl) = stmt.child_by_field_name("declaration") else { continue };
                let mut named: Vec<(String, Node)> = Vec::new();
                if decl.kind() == "function_declaration" {
                    named.extend(decl.child_by_field_name("name").map(|n| (text(n, src).to_string(), decl)));
                } else if decl.kind() == "lexical_declaration" {
                    for d in named_children(decl).into_iter().filter(|d| d.kind() == "variable_declarator") {
                        if let (Some(n), Some(v)) = (d.child_by_field_name("name"), d.child_by_field_name("value")) {
                            named.push((text(n, src).to_string(), v));
                        }
                    }
                }
                for (name, f) in named.into_iter().filter(|(n, _)| NEXT_METHODS.contains(&n.as_str())) {
                    let body = f.child_by_field_name("body").unwrap_or(f);
                    add_route(links, &name, &path, loc(file, f), Some(Handler::Code { file: fi, at: (body.start_byte(), body.end_byte()) }), "next");
                }
            }
        } else if let Some(rest) = pages {
            let path = format!("/api{}", next_path(rest.strip_suffix("/index").unwrap_or(rest)).trim_end_matches('/'));
            let path = if path == "/api/" { "/api".to_string() } else { path };
            for stmt in named_children(file.tree_root()).into_iter().filter(|n| n.kind() == "export_statement") {
                if !text(stmt, src).starts_with("export default") {
                    continue;
                }
                let target = stmt.child_by_field_name("declaration").or_else(|| stmt.child_by_field_name("value"));
                let handler = target.filter(|t| is_function(*t)).map(|t| {
                    let body = t.child_by_field_name("body").unwrap_or(t);
                    Handler::Code { file: fi, at: (body.start_byte(), body.end_byte()) }
                });
                add_route(links, "all", &path, loc(file, stmt), handler, "next");
            }
        }
    }
}

// Remix and React Router -----------------------------------------------------

/// A Remix route file's URL path: `app/routes/api.v1.runs.$runId.ts` ->
/// `/api/v1/runs/:runId`. Pathless layouts (`_app`) and indexes vanish, a
/// trailing `_` only stops nesting, `$` alone is a splat and `[.]` escapes.
/// In a folder route only `route.tsx` is the route; other files are helpers.
fn remix_path(rest: &str) -> Option<String> {
    let (stem, ext) = rest.rsplit_once('.')?;
    if !matches!(ext, "ts" | "tsx" | "js" | "jsx") {
        return None;
    }
    let mut parts: Vec<&str> = stem.split('/').collect();
    if parts.len() > 1 {
        if parts.last() == Some(&"route") {
            parts.pop();
        } else if parts[..parts.len() - 1].iter().any(|p| p.contains('.') || p.starts_with('_')) {
            return None;
        }
    }
    let mut out = String::new();
    for part in parts {
        // Split on dots outside `[...]`.
        let mut segs: Vec<String> = vec![String::new()];
        let mut depth = 0;
        for ch in part.chars() {
            match ch {
                '[' => depth += 1,
                ']' => depth -= 1,
                '.' if depth == 0 => segs.push(String::new()),
                c => segs.last_mut().unwrap().push(c),
            }
        }
        for seg in segs {
            let seg = seg.trim_end_matches('_');
            let seg = seg.strip_prefix('(').and_then(|s| s.strip_suffix(')')).unwrap_or(seg);
            if seg.is_empty() || seg == "index" || seg.starts_with('_') {
                continue;
            }
            out.push('/');
            match seg.strip_prefix('$') {
                Some("") => out.push_str(":splat*"),
                Some(name) => out.push_str(&format!(":{name}")),
                None => out.push_str(seg),
            }
        }
    }
    Some(if out.is_empty() { "/".into() } else { out })
}

/// A JSX attribute's value: the expression inside `{...}`, or the string.
fn jsx_value(v: Node<'_>) -> Option<Node<'_>> {
    if v.kind() == "jsx_expression" { named_children(v).first().copied() } else { Some(v) }
}

/// Remix (and React Router framework) routes: a `loader` answers GET, an
/// `action` every other method. Then the calls into them: `fetcher.load(url)`,
/// `fetcher.submit(data, { action, method })`, `useSubmit()`, and `<Form>` or
/// `<fetcher.Form>`; a submit or form without an `action` goes to its own route.
fn remix(files: &[SourceFile], nodes: &[Nodes], links: &mut Links, entries: &mut Vec<(usize, Range, String)>) {
    if !nodes.iter().any(|n| n.imports.values().any(|m| m.starts_with("@remix-run/") || m.starts_with("react-router"))) {
        return;
    }
    let mut own: HashMap<usize, String> = HashMap::new();
    for (fi, file) in files.iter().enumerate() {
        let Some((_, rest)) = file.rel.rsplit_once("app/routes/") else { continue };
        let Some(path) = remix_path(rest) else { continue };
        let src = file.text.as_str();
        for stmt in named_children(file.tree_root()).into_iter().filter(|n| n.kind() == "export_statement") {
            let Some(decl) = stmt.child_by_field_name("declaration") else { continue };
            let mut named: Vec<(String, Node)> = Vec::new();
            if decl.kind() == "function_declaration" {
                named.extend(decl.child_by_field_name("name").map(|n| (text(n, src).to_string(), decl)));
            } else if decl.kind() == "lexical_declaration" {
                for d in named_children(decl).into_iter().filter(|d| d.kind() == "variable_declarator") {
                    if let (Some(n), Some(v)) = (d.child_by_field_name("name"), d.child_by_field_name("value")) {
                        named.push((text(n, src).to_string(), unwrap_expr(v)));
                    }
                }
            }
            for (name, value) in named {
                let method = match name.as_str() {
                    "loader" => "GET",
                    "action" => "ACTION",
                    _ => continue,
                };
                own.insert(fi, path.clone());
                // `createLoaderApiRoute({...}, async () => ...)`: the function argument handles it.
                let (function, wrapped) = if is_function(value) {
                    (Some(value), false)
                } else if value.kind() == "call_expression" {
                    (args(value).into_iter().rev().map(unwrap_expr).find(|a| is_function(*a)), true)
                } else {
                    (None, false)
                };
                let handler = function.map(|f| {
                    let body = f.child_by_field_name("body").unwrap_or(f);
                    (body.start_byte(), body.end_byte())
                });
                if let (Some(at), true) = (handler, wrapped) {
                    entries.push((fi, at, format!("{method} {path}")));
                }
                add_route(links, method, &path, loc(file, value), handler.map(|at| Handler::Code { file: fi, at }), "remix");
            }
        }
    }
    if own.is_empty() {
        return;
    }
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        if !src.contains("Fetcher") && !src.contains("Submit") && !src.contains("Form") {
            continue;
        }
        // Names bound to `useFetcher()` and `useSubmit()` (and typed variants).
        let mut fetchers: BTreeSet<&str> = BTreeSet::new();
        let mut submits: BTreeSet<&str> = BTreeSet::new();
        for &n in &nodes[fi].calls {
            let Some(callee) = crate::syntax::callee(n).map(|f| text(f, src)) else { continue };
            let Some(name) = n.parent().filter(|p| p.kind() == "variable_declarator").and_then(|p| p.child_by_field_name("name")) else { continue };
            if name.kind() != "identifier" || !callee.starts_with("use") {
                continue;
            }
            if callee.ends_with("Fetcher") {
                fetchers.insert(text(name, src));
            } else if callee.ends_with("Submit") {
                submits.insert(text(name, src));
            }
        }
        let mut found: Vec<(Node, Option<Node>, String, &'static str)> = Vec::new();
        for &n in &nodes[fi].calls {
            let a = args(n);
            if let Some((receiver, method)) = method_call(n, src)
                && receiver.kind() == "identifier"
                && fetchers.contains(text(receiver, src))
            {
                match method {
                    "load" => found.push((n, a.first().copied(), "GET".into(), "fetcher.load")),
                    "submit" => {
                        let opts = a.get(1).copied();
                        let m =
                            opts.and_then(|o| crate::http::property(o, "method", src)).map(|m| crate::http::value(m, src, 0).to_ascii_uppercase());
                        found.push((
                            n,
                            opts.and_then(|o| crate::http::property(o, "action", src)),
                            m.unwrap_or_else(|| "GET".into()),
                            "fetcher.submit",
                        ));
                    }
                    _ => {}
                }
            } else if crate::syntax::callee(n).is_some_and(|f| f.kind() == "identifier" && submits.contains(text(f, src))) {
                let opts = a.get(1).copied();
                let m = opts.and_then(|o| crate::http::property(o, "method", src)).map(|m| crate::http::value(m, src, 0).to_ascii_uppercase());
                found.push((n, opts.and_then(|o| crate::http::property(o, "action", src)), m.unwrap_or_else(|| "GET".into()), "submit"));
            }
        }
        if src.contains("Form") {
            walk(file.tree_root(), &mut |n| {
                if !matches!(n.kind(), "jsx_opening_element" | "jsx_self_closing_element") {
                    return;
                }
                let Some(name) = n.child_by_field_name("name").map(|t| text(t, src)) else { return };
                if name != "Form" && !name.ends_with(".Form") {
                    return;
                }
                let attr = |key: &str| {
                    named_children(n).into_iter().filter(|a| a.kind() == "jsx_attribute").find_map(|a| {
                        let kids = named_children(a);
                        (kids.first().is_some_and(|k| text(*k, src) == key)).then(|| kids.get(1).copied()).flatten()
                    })
                };
                let method =
                    attr("method").and_then(jsx_value).map(|m| crate::http::value(m, src, 0).to_ascii_uppercase()).unwrap_or_else(|| "GET".into());
                let target = n.parent().filter(|_| n.kind() == "jsx_opening_element").unwrap_or(n);
                found.push((target, attr("action").and_then(jsx_value), method, if name == "Form" { "Form" } else { "fetcher.Form" }));
            });
        }
        for (at, url, method, via) in found {
            let url = match url {
                Some(u) => crate::http::value(u, src, 0),
                None => match own.get(&fi) {
                    Some(p) => p.clone(),
                    None => continue,
                },
            };
            if url == "{?}" || !url.starts_with('/') {
                continue;
            }
            let Some((r, certain)) = best_route(links.routes.iter(), &method, &url, false) else { continue };
            let endpoint = r.endpoint.clone();
            links.requests.push(Request {
                file: fi,
                at: (at.start_byte(), at.end_byte()),
                endpoint,
                via: via.to_string(),
                confidence: if certain { Confidence::High } else { Confidence::Medium },
            });
        }
    }
}

// Electron IPC and Tauri ------------------------------------------------------

fn ipc(files: &[SourceFile], nodes: &[Nodes], calls: &CallIndex, links: &mut Links, entries: &mut Vec<(usize, Range, String)>) {
    // Handlers first, so requests only link to channels something handles.
    let mut pending: Vec<(usize, Range, String, String)> = Vec::new();
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        for &n in &nodes[fi].calls {
            if n.kind() != "call_expression" {
                continue;
            }
            let Some((receiver, method)) = method_call(n, src) else { continue };
            let receiver = text(receiver, src);
            let main = receiver == "ipcMain" || receiver.ends_with(".ipcMain");
            let renderer = receiver == "ipcRenderer" || receiver.ends_with(".ipcRenderer");
            if !main && !renderer && !receiver.ends_with("webContents") {
                continue;
            }
            let a = args(n);
            let Some(&first) = a.first() else { continue };
            if (main && matches!(method, "handle" | "handleOnce" | "on" | "once")) || (renderer && matches!(method, "on" | "once")) {
                let Some(channel) = static_string(first, src) else { continue };
                let handler = a.get(1).and_then(|h| handler_of(fi, *h, calls));
                if let Some(Handler::Code { file: hf, at }) = &handler
                    && *hf == fi
                    && n.start_byte() <= at.0
                    && at.1 <= n.end_byte()
                {
                    entries.push((fi, *at, format!("ipc:{channel}")));
                }
                let process = if main { "main" } else { "renderer" };
                let attrs = BTreeMap::from([("channel".into(), json!(channel)), ("process".into(), json!(process))]);
                endpoint(links, "ipc", &format!("{process}:{channel}"), channel.clone(), loc(file, n), attrs, handler);
            } else if (renderer && matches!(method, "invoke" | "send" | "sendSync")) || receiver.ends_with("webContents") && method == "send" {
                // The renderer sends to the main process; `webContents.send` to a renderer.
                let to = if renderer { "main" } else { "renderer" };
                for (file, call, channel) in named(files, calls, fi, n, first) {
                    pending.push((file, (call.start_byte(), call.end_byte()), format!("{to}:{channel}"), format!("{receiver}.{method}")));
                }
            }
        }
    }
    for (file, at, channel, via) in pending {
        let id = format!("endpoint:ipc:{channel}");
        if links.endpoints.contains_key(&id) {
            links.requests.push(Request { file, at, endpoint: id, via, confidence: Confidence::High });
        }
    }
}

/// The names a channel or command argument takes: a literal or constant at the call, or, when
/// the call sits in a wrapper that takes the name as a parameter, the name each caller of the
/// wrapper passes. Each is (file, call that names it, name).
fn named<'a>(files: &'a [SourceFile], calls: &CallIndex<'a>, fi: usize, call: Node<'a>, arg: Node<'a>) -> Vec<(usize, Node<'a>, String)> {
    let src = files[fi].text.as_str();
    if let Some(s) = static_string(arg, src) {
        return vec![(fi, call, s)];
    }
    let arg = unwrap_expr(arg);
    if arg.kind() != "identifier" {
        return Vec::new();
    }
    calls.passed(fi, arg).into_iter().filter_map(|(f, c, a)| static_string(a, &files[f].text).map(|s| (f, c, s))).collect()
}

/// Calls to Tauri's `invoke("name")` (from `@tauri-apps/api` or `window.__TAURI__`). The Rust
/// adapter declares the `#[tauri::command]` endpoints they name.
fn tauri(files: &[SourceFile], nodes: &[Nodes], calls: &CallIndex, links: &mut Links) {
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        let imports = &nodes[fi].imports;
        let tauri_invoke = |callee: Node| match callee.kind() {
            "identifier" => imports.get(text(callee, src)).is_some_and(|s| s.starts_with("@tauri-apps/api")),
            "member_expression" => {
                callee.child_by_field_name("property").is_some_and(|p| text(p, src) == "invoke")
                    && callee.child_by_field_name("object").is_some_and(|o| {
                        let o = text(o, src);
                        o.contains("__TAURI__") || imports.get(o.split('.').next().unwrap_or(o)).is_some_and(|s| s.starts_with("@tauri-apps/api"))
                    })
            }
            _ => false,
        };
        for &n in &nodes[fi].calls {
            if n.kind() != "call_expression" {
                continue;
            }
            let Some(callee) = crate::syntax::callee(n) else { continue };
            let named_invoke = callee.kind() == "identifier" && text(callee, src) == "invoke" || callee.kind() == "member_expression";
            if !named_invoke || !tauri_invoke(callee) {
                continue;
            }
            let Some(&first) = args(n).first() else { continue };
            // The commands are declared in Rust, so these are checked against the Rust
            // adapter's endpoints when the links are appended.
            for (file, call, command) in named(files, calls, fi, n, first) {
                links.requests.push(Request {
                    file,
                    at: (call.start_byte(), call.end_byte()),
                    endpoint: format!("endpoint:tauri:{command}"),
                    via: text(callee, src).into(),
                    confidence: Confidence::High,
                });
            }
        }
    }
}

// tRPC ------------------------------------------------------------------------

struct Router<'t> {
    file: usize,
    name: Option<String>,
    object: Node<'t>,
}

/// Routers (`createTRPCRouter({...})`, `t.router({...})`), their procedures
/// (`add: publicProcedure.input(...).mutation(fn)`) and nested routers, joined
/// into dotted paths, then the client calls that name them
/// (`api.books.add.useMutation()`).
fn trpc(files: &[SourceFile], nodes: &[Nodes], calls: &CallIndex, links: &mut Links, entries: &mut Vec<(usize, Range, String)>) {
    let mut routers: Vec<Router> = Vec::new();
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        for &n in &nodes[fi].calls {
            if n.kind() != "call_expression" {
                continue;
            }
            let Some(f) = crate::syntax::callee(n) else { continue };
            let callee = text(f, src);
            let last = callee.rsplit('.').next().unwrap_or(callee);
            if !(last == "router" || last.ends_with("Router")) || last == "Router" {
                continue;
            }
            let Some(object) = args(n).first().copied().filter(|o| o.kind() == "object") else { continue };
            let name = n
                .parent()
                .filter(|p| p.kind() == "variable_declarator")
                .and_then(|p| p.child_by_field_name("name"))
                .map(|v| text(v, src).to_string());
            routers.push(Router { file: fi, name, object });
        }
    }
    if routers.is_empty() {
        return;
    }
    // Children of each router: nested routers by index, and procedures.
    let by_name: HashMap<(usize, &str), usize> =
        routers.iter().enumerate().filter_map(|(i, r)| r.name.as_deref().map(|n| ((r.file, n), i))).collect();
    // A router a name refers to: declared in this file, or imported from
    // another (under the same name, or the only router that file declares).
    let named = |fi: usize, name: &str| -> Option<usize> {
        if let Some(&i) = by_name.get(&(fi, name)) {
            return Some(i);
        }
        let target = nodes[fi].imports.get(name).and_then(|m| calls.relative_file(fi, m))?;
        let mut there = routers.iter().enumerate().filter(|(_, r)| r.file == target && r.name.is_some());
        match (there.next(), there.next()) {
            (Some((i, _)), None) => Some(i),
            _ => by_name.get(&(target, name)).copied(),
        }
    };
    let by_node: HashMap<usize, usize> = routers.iter().enumerate().map(|(i, r)| (r.object.id(), i)).collect();
    let mut nested: Vec<Vec<(String, usize)>> = vec![Vec::new(); routers.len()];
    let mut procedures: Vec<Vec<(String, Node, &'static str)>> = vec![Vec::new(); routers.len()];
    let mut mounted = vec![false; routers.len()];
    for (ri, r) in routers.iter().enumerate() {
        let src = files[r.file].text.as_str();
        for pair in named_children(r.object) {
            let (key, v) = match pair.kind() {
                "pair" => {
                    let (Some(k), Some(v)) = (pair.child_by_field_name("key"), pair.child_by_field_name("value")) else { continue };
                    (property_name(k, src), unwrap_expr(v))
                }
                "shorthand_property_identifier" => (text(pair, src).to_string(), pair),
                _ => continue,
            };
            let child = match v.kind() {
                "identifier" | "shorthand_property_identifier" => named(r.file, text(v, src)),
                "call_expression" => args(v).first().and_then(|o| by_node.get(&o.id()).copied()),
                _ => None,
            };
            if let Some(c) = child {
                nested[ri].push((key, c));
                mounted[c] = true;
                continue;
            }
            if v.kind() == "call_expression"
                && let Some((object, method)) = method_call(v, src)
                && let Some(kind) = ["query", "mutation", "subscription"].into_iter().find(|m| *m == method)
                && text(object, src).to_ascii_lowercase().contains("procedure")
            {
                procedures[ri].push((key, v, kind));
            }
        }
    }
    let mut paths: Vec<(String, usize, Node, &'static str)> = Vec::new();
    let mut stack: Vec<(usize, String, usize)> = (0..routers.len()).filter(|i| !mounted[*i]).map(|i| (i, String::new(), 0)).collect();
    while let Some((ri, prefix, depth)) = stack.pop() {
        for (key, proc_, kind) in &procedures[ri] {
            paths.push((format!("{prefix}{key}"), routers[ri].file, *proc_, kind));
        }
        if depth < 8 {
            for (key, child) in &nested[ri] {
                stack.push((*child, format!("{prefix}{key}."), depth + 1));
            }
        }
    }
    for (path, fi, proc_, kind) in paths {
        let file = &files[fi];
        let handler = args(proc_).last().copied().filter(|h| is_function(unwrap_expr(*h))).map(|h| {
            let body = unwrap_expr(h).child_by_field_name("body").unwrap_or(h);
            (body.start_byte(), body.end_byte())
        });
        if let Some(at) = handler {
            entries.push((fi, at, format!("{kind}:{path}")));
        }
        let attrs = BTreeMap::from([("kind".into(), json!(kind))]);
        endpoint(links, "trpc", &path, path.clone(), loc(file, proc_), attrs, handler.map(|at| Handler::Code { file: fi, at }));
    }

    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        for &n in &nodes[fi].calls {
            if n.kind() != "call_expression" {
                continue;
            }
            let Some((object, method)) = method_call(n, src) else { continue };
            if !TRPC_CLIENT.contains(&method) || object.kind() != "member_expression" {
                continue;
            }
            let chain = text(object, src);
            if !chain.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == '.') {
                continue;
            }
            let parts: Vec<&str> = chain.split('.').collect();
            // Drop the client's own name (`api`, `trpc`, `utils.client`).
            for skip in 1..parts.len().min(3) {
                let id = format!("endpoint:trpc:{}", parts[skip..].join("."));
                if links.endpoints.contains_key(&id) {
                    links.requests.push(Request {
                        file: fi,
                        at: (n.start_byte(), n.end_byte()),
                        endpoint: id,
                        via: method.into(),
                        confidence: Confidence::Medium,
                    });
                    break;
                }
            }
        }
    }
}

// gRPC ------------------------------------------------------------------------

/// The service a generated name (`shop.CartService`, `CartServiceClient`) is for.
fn grpc_service<'p>(protos: &'p Protos, name: &str, suffixes: &[&str]) -> Option<&'p Service> {
    let last = name.rsplit('.').next().unwrap_or(name);
    protos.find(last, name).or_else(|| suffixes.iter().find_map(|s| last.strip_suffix(s).and_then(|n| protos.find(n, name))))
}

/// The function a gRPC handler is: `h`, `h.bind(this)`, `Server.h`.
fn grpc_handler(fi: usize, file: &SourceFile, value: Node, calls: &CallIndex) -> Option<Handler> {
    let src = file.text.as_str();
    let mut value = unwrap_expr(value);
    if value.kind() == "call_expression" {
        value = method_call(value, src).filter(|(_, m)| *m == "bind")?.0;
    }
    handler_of(fi, value, calls).or_else(|| {
        // A method of a class in this file, by its name when only one has it.
        let name = text(value.child_by_field_name("property")?, src);
        let mut found = Vec::new();
        walk(file.tree_root(), &mut |n| {
            if n.kind() == "method_definition" && n.child_by_field_name("name").is_some_and(|x| text(x, src) == name) {
                found.push(n);
            }
        });
        let [one] = found.as_slice() else { return None };
        let body = one.child_by_field_name("body")?;
        Some(Handler::Code { file: fi, at: (body.start_byte(), body.end_byte()) })
    })
}

/// The names a file's scopes declare, each scope read once.
struct Bound<'t> {
    src: &'t str,
    scopes: RefCell<HashMap<usize, Rc<HashMap<&'t str, Node<'t>>>>>,
}

impl<'t> Bound<'t> {
    fn new(file: &'t SourceFile) -> Self {
        Bound { src: &file.text, scopes: RefCell::default() }
    }

    /// What a scope declares by itself, by name. Of several, a variable first.
    fn scope(&self, s: Node<'t>) -> Rc<HashMap<&'t str, Node<'t>>> {
        if let Some(known) = self.scopes.borrow().get(&s.id()) {
            return known.clone();
        }
        let (mut variables, mut others) = (HashMap::new(), HashMap::new());
        declared(s, self.src, &mut |name, d| match d.child_by_field_name("name").filter(|_| d.kind() == "variable_declarator") {
            Some(pattern) => {
                for t in targets(pattern) {
                    variables.entry(text(t, self.src)).or_insert(d);
                }
            }
            None => _ = others.entry(name).or_insert(d),
        });
        others.extend(variables);
        let scope = Rc::new(others);
        self.scopes.borrow_mut().insert(s.id(), scope.clone());
        scope
    }

    /// What declares `name` where `n` uses it: the nearest declarator, parameter, import,
    /// pattern, loop or `catch` that binds it.
    fn of(&self, n: Node<'t>, name: &str) -> Option<Node<'t>> {
        let binds = |p: &Node| targets(p.child_by_field_name("pattern").unwrap_or(*p)).iter().any(|t| text(*t, self.src) == name);
        let mut at = n.parent();
        while let Some(s) = at {
            let taken = match s.kind() {
                "for_in_statement" => s.child_by_field_name("left").filter(binds),
                "catch_clause" => s.child_by_field_name("parameter").filter(binds),
                _ if is_function(s) => match s.child_by_field_name("parameters") {
                    Some(all) => named_children(all).into_iter().find(binds),
                    None => s.child_by_field_name("parameter").filter(binds),
                },
                _ => None,
            };
            let taken = taken.or_else(|| is_scope(s).then(|| self.scope(s).get(name).copied()).flatten());
            if taken.is_some() {
                return taken;
            }
            at = s.parent();
        }
        None
    }

    /// Whether a declaration brings its name in from another module.
    fn imports(&self, d: Node) -> bool {
        d.kind() == "import_statement" || (d.kind() == "variable_declarator" && text(d, self.src).contains("require("))
    }
}

/// What holds a client: the declaration of the variable (or the class, for `this.client`)
/// an expression starts with, and the expression.
type Holder = (usize, usize, String);

fn holder<'t>(fi: usize, n: Node<'t>, names: &Bound<'t>) -> Option<Holder> {
    let root = root_of(n);
    let of = match root.kind() {
        "identifier" => names.of(root, text(root, names.src))?.id(),
        "this" => class_of(root),
        _ => return None,
    };
    Some((fi, of, text(n, names.src).to_string()))
}

/// What a member expression starts with.
fn root_of(n: Node) -> Node {
    let mut root = n;
    while let Some(o) = root.child_by_field_name("object").filter(|_| root.kind() == "member_expression") {
        root = o;
    }
    root
}

/// `b` of `a || b` and `a ?? b`, with `a`.
fn fallback(n: Node) -> Option<(Node, Node)> {
    let operator = n.child_by_field_name("operator").filter(|_| n.kind() == "binary_expression")?;
    matches!(operator.kind(), "||" | "??").then(|| Some((n.child_by_field_name("left")?, n.child_by_field_name("right")?))).flatten()
}

/// The class around a node; 0 when there is none.
fn class_of(n: Node) -> usize {
    let mut at = n.parent();
    while let Some(p) = at.filter(|p| !matches!(p.kind(), "class_declaration" | "class" | "abstract_class_declaration")) {
        at = p.parent();
    }
    at.map_or(0, |p| p.id())
}

/// The files, as the search for clients looks at them.
struct Grpc<'t, 'c> {
    files: &'t [SourceFile],
    nodes: &'c [Nodes<'t>],
    calls: &'c CallIndex<'t>,
    protos: &'c Protos,
}

impl<'t, 'c> Grpc<'t, 'c> {
    /// The file of the project a name declared by `d` comes from.
    fn source(&self, fi: usize, d: Node, name: &str, names: &Bound<'t>) -> Option<usize> {
        self.nodes[fi].imports.get(name).filter(|_| names.imports(d)).and_then(|m| self.calls.relative_file(fi, m))
    }

    /// Is `name` a module of generated code, or an object grpc-js loaded from a `.proto` file?
    fn loaded(&self, fi: usize, at: Node<'t>, name: &str, names: &Bound<'t>, depth: usize) -> bool {
        let Some(d) = names.of(at, name).filter(|_| depth < 5) else { return false };
        let loads = |code: &str| code.contains("loadPackageDefinition(") || code.contains("grpc.load(");
        if loads(text(d, names.src)) {
            return true;
        }
        if let Some(module) = self.nodes[fi].imports.get(name).filter(|_| names.imports(d)) {
            let words = |w: &str| ["gen", "generated", "pb", "grpc", "proto", "protos"].contains(&w) || w.ends_with("pb");
            return module.split(|c: char| !c.is_alphanumeric()).any(|w| words(&w.to_lowercase()))
                || self.source(fi, d, name, names).is_some_and(|f| loads(&self.files[f].text));
        }
        let Some(value) = d.child_by_field_name("value").filter(|_| d.kind() == "variable_declarator") else { return false };
        // `const shop = loaded.shop`, `const shop = loadProto(path).shop`: what the value starts with.
        let mut root = unwrap_expr(value);
        loop {
            let next = match root.kind() {
                "member_expression" | "subscript_expression" => root.child_by_field_name("object"),
                "call_expression" => root.child_by_field_name("function"),
                "await_expression" => named_children(root).into_iter().next(),
                _ => None,
            };
            match next {
                Some(n) => root = unwrap_expr(n),
                None => break,
            }
        }
        root.kind() == "identifier" && self.loaded(fi, root, text(root, names.src), names, depth + 1)
    }

    /// Is a constructor a class the project wrote itself, in this file or the one it is imported from?
    fn own_class(&self, fi: usize, constructor: Node<'t>, names: &Bound<'t>) -> bool {
        let root = root_of(constructor);
        let Some(d) = names.of(root, text(root, names.src)).filter(|_| root.kind() == "identifier") else { return false };
        if d.kind() == "class_declaration" {
            return true;
        }
        let Some(from) = self.source(fi, d, text(root, names.src), names) else { return false };
        let code = self.files[from].text.as_str();
        let class = format!("class {}", text(constructor, names.src).rsplit('.').next().unwrap_or(""));
        let declares = code.match_indices(&class).any(|(i, _)| !code[i + class.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_'));
        // How the usual generators mark their files, or write their classes.
        let generated = ["protoc", "@generated", "GENERATED CODE", "grpcWeb", "extends grpc.", "ClientConstructor"];
        declares && !generated.iter().any(|g| code.contains(g))
    }

    /// The service that `new shop.CartService(address, credentials)` or a generated
    /// `new CartServiceClient(..)` makes a client of. A class of the project's own can have the
    /// name of a service, so something has to say it is gRPC's.
    fn client(&self, fi: usize, n: Node<'t>, names: &Bound<'t>) -> Option<&'c Service> {
        let constructor = n.child_by_field_name("constructor")?;
        let service = grpc_service(self.protos, text(constructor, names.src), &["Client"])?;
        let given = args(n);
        let credentials = given.iter().any(|a| ["createInsecure(", "createSsl("].iter().any(|c| text(*a, names.src).contains(c)));
        let root = root_of(constructor);
        let loaded = || match root.kind() {
            "identifier" => self.loaded(fi, root, text(root, names.src), names, 0),
            "this" => names.src.contains("loadPackageDefinition("),
            _ => false,
        };
        (!given.is_empty() && (credentials || loaded()) && !self.own_class(fi, constructor, names)).then_some(service)
    }
}

/// Services a grpc-js server is given (`server.addService(shop.CartService.service,
/// { getCart })`), and calls through clients (`new shop.CartService(address, ..)`,
/// or a generated `new CartServiceClient(..)`), kept in a variable, `this.client`
/// or an exported constant.
fn grpc(files: &[SourceFile], nodes: &[Nodes], calls: &CallIndex, protos: &Protos, links: &mut Links, entries: &mut Vec<(usize, Range, String)>) {
    if protos.is_empty() {
        return;
    }
    let cx = Grpc { files, nodes, calls, protos };
    let bound: Vec<Bound> = files.iter().map(Bound::new).collect();
    // What holds a client → its service; `None` when it holds something else too.
    let mut clients: HashMap<Holder, Option<&Service>> = HashMap::new();
    // Those declared at the top of a file, which others can import.
    let mut top: HashMap<(usize, String), Holder> = HashMap::new();
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        for &n in &nodes[fi].calls {
            let Some((_, "addService")) = method_call(n, src) else { continue };
            let given = args(n);
            let [definition, implementation, ..] = given.as_slice() else { continue };
            let definition = text(*definition, src).trim_end_matches(".service");
            let Some(service) = grpc_service(protos, definition, &["Service", "Definition"]) else { continue };
            let mut object = unwrap_expr(*implementation);
            if object.kind() == "identifier"
                && let Some(value) = file.declarations(text(object, src)).find_map(|d| d.child_by_field_name("value"))
            {
                object = unwrap_expr(value);
            }
            let mut found: HashMap<&str, (Node, Option<Handler>)> = HashMap::new();
            for p in named_children(object).into_iter().filter(|_| object.kind() == "object") {
                let (key, handler) = match p.kind() {
                    "pair" => {
                        let (Some(k), Some(v)) = (p.child_by_field_name("key"), p.child_by_field_name("value")) else { continue };
                        (property_name(k, src), grpc_handler(fi, file, v, calls))
                    }
                    "shorthand_property_identifier" => {
                        let body = file.function_body(text(p, src)).map(|b| Handler::Code { file: fi, at: (b.start_byte(), b.end_byte()) });
                        (text(p, src).to_string(), body)
                    }
                    "method_definition" => {
                        let (Some(k), Some(b)) = (p.child_by_field_name("name"), p.child_by_field_name("body")) else { continue };
                        (property_name(k, src), Some(Handler::Code { file: fi, at: (b.start_byte(), b.end_byte()) }))
                    }
                    _ => continue,
                };
                if let Some(rpc) = service.rpc(&key) {
                    if let Some(Handler::Code { file, at }) = &handler
                        && *file == fi
                        && p.start_byte() <= at.0
                        && at.1 <= p.end_byte()
                    {
                        entries.push((fi, *at, format!("rpc {}", service.shown(rpc))));
                    }
                    found.insert(&rpc.name, (p, handler));
                }
            }
            for rpc in &service.rpcs {
                let (at, handler) = found.remove(rpc.name.as_str()).unwrap_or((n, None));
                endpoint(links, "grpc", &service.key(rpc), service.shown(rpc), loc(file, at), service.attrs(rpc), handler);
            }
        }
        if !file.text.contains("grpc") {
            continue;
        }
        for &n in &nodes[fi].news {
            let Some(service) = cx.client(fi, n, &bound[fi]) else { continue };
            let mut parent = n.parent();
            // `client || new ..`: what may be there already has to be the client itself.
            let mut before = None;
            while let Some(p) = parent {
                match fallback(p) {
                    Some((left, _)) if left.end_byte() <= n.start_byte() => before = Some(text(left, src)),
                    _ if matches!(p.kind(), "as_expression" | "satisfies_expression" | "parenthesized_expression") => {}
                    _ => break,
                }
                parent = p.parent();
            }
            let Some(parent) = parent else { continue };
            let key = match parent.kind() {
                "variable_declarator" => {
                    parent.child_by_field_name("name").filter(|n| n.kind() == "identifier").map(|n| (fi, parent.id(), text(n, src).to_string()))
                }
                "assignment_expression" | "augmented_assignment_expression" => {
                    parent.child_by_field_name("left").and_then(|l| holder(fi, l, &bound[fi]))
                }
                "public_field_definition" | "field_definition" => {
                    let name = parent.child_by_field_name("name").or_else(|| parent.child_by_field_name("property"));
                    name.map(|n| (fi, class_of(n), format!("this.{}", text(n, src))))
                }
                _ => None,
            };
            let Some(key) = key.filter(|k| before.is_none_or(|b| b == k.2)) else { continue };
            clients
                .entry(key)
                .and_modify(|s| {
                    if s.map(Service::full) != Some(service.full()) {
                        *s = None;
                    }
                })
                .or_insert(Some(service));
        }
        if clients.keys().all(|k| k.0 != fi) {
            continue;
        }
        walk(file.tree_root(), &mut |n| match n.kind() {
            // Another value it may hold.
            "assignment_expression" => {
                let (Some(left), Some(mut right)) = (n.child_by_field_name("left"), n.child_by_field_name("right").map(unwrap_expr)) else {
                    return;
                };
                if let Some((_, after)) = fallback(right).filter(|(b, _)| text(*b, src) == text(left, src)) {
                    right = unwrap_expr(after);
                }
                let same = matches!(right.kind(), "null" | "undefined")
                    || text(right, src) == "undefined"
                    || (right.kind() == "new_expression" && cx.client(fi, right, &bound[fi]).is_some());
                if !same && let Some(held) = holder(fi, left, &bound[fi]).and_then(|h| clients.get_mut(&h)) {
                    *held = None;
                }
            }
            "variable_declarator" => {
                let outer = n.parent().and_then(|p| p.parent()).is_some_and(|p| matches!(p.kind(), "program" | "export_statement"));
                if let Some(name) = n.child_by_field_name("name").filter(|_| outer) {
                    let key = (fi, n.id(), text(name, src).to_string());
                    if clients.contains_key(&key) {
                        top.insert((fi, key.2.clone()), key);
                    }
                }
            }
            _ => {}
        });
    }
    // What the clients are called, to look no further into calls on anything else.
    let called: BTreeSet<String> = clients.keys().map(|k| k.2.clone()).collect();
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        for &n in &nodes[fi].calls {
            let Some((object, method)) = method_call(n, src) else { continue };
            if !called.contains(text(object, src)) || !protos.has(method) {
                continue;
            }
            let Some(key) = holder(fi, object, &bound[fi]) else { continue };
            let imported = || {
                let d = bound[fi].of(object, &key.2).filter(|_| object.kind() == "identifier")?;
                let from = cx.source(fi, d, &key.2, &bound[fi])?;
                clients.get(top.get(&(from, key.2.clone()))?)
            };
            let Some(Some(service)) = clients.get(&key).or_else(imported) else { continue };
            let Some(rpc) = service.rpc(method) else { continue };
            links.requests.push(Request {
                file: fi,
                at: (n.start_byte(), n.end_byte()),
                endpoint: service.endpoint(rpc),
                via: "grpc".into(),
                confidence: Confidence::High,
            });
        }
    }
}

// Graph -----------------------------------------------------------------------

fn provenance(rule: String, confidence: Confidence, reason: &str) -> Provenance {
    Provenance { source: Source::Recognizer, rule: Some(rule), confidence, reason: Some(reason.into()) }
}

fn add_node(graph: &mut Graph, ids: &mut BTreeSet<String>, node: GraphNode) {
    if ids.insert(node.id.clone()) {
        graph.nodes.push(node);
    }
}

/// Add endpoints, `requests` and `serves` edges; link the HTTP calls found by
/// the client recognizer to the routes that serve them.
/// `declared` holds the endpoints other languages' adapters declare (Rust's Tauri commands), which
/// requests from TypeScript may name.
pub(crate) fn append(
    graph: &mut Graph,
    files: &[SourceFile],
    facts: &Facts,
    mut links: Links,
    other: &[&crate::lang::HttpRoute],
    declared: &BTreeSet<&str>,
) -> Routes {
    // Routes other languages declare take clients too.
    for r in other {
        let (method, endpoint, at) = (r.method.clone(), r.endpoint.clone(), r.location.clone());
        links.routes.push(Route { method, path: segments(&r.path), endpoint, at, base: r.base });
    }
    let mut ids: BTreeSet<String> = graph.nodes.iter().map(|n| n.id.clone()).collect();
    let mut entries: HashMap<usize, BTreeMap<Range, String>> = HashMap::new();
    let mut owner_at = |file: usize, at: Range| {
        let f = &files[file];
        let node = f.tree_root().descendant_for_byte_range(at.0, at.1)?;
        // Start inside the range, so an entry whose scope is exactly `at` names it.
        let inside = node.child(0).unwrap_or(node);
        Some(owner(inside, f, entries.entry(file).or_insert_with(|| facts.entries_for(file))))
    };

    for e in links.endpoints.values() {
        add_node(
            graph,
            &mut ids,
            GraphNode {
                id: e.id.clone(),
                kind: NodeKind::Endpoint,
                name: e.name.clone(),
                locations: std::iter::once(&e.location).chain(&e.more).cloned().collect(),
                attrs: {
                    let mut a = e.attrs.clone();
                    a.insert("protocol".into(), json!(e.protocol));
                    a
                },
                provenance: provenance(format!("links/{}", e.protocol), Confidence::High, "declared by the server side"),
            },
        );
        let mut served = BTreeSet::new();
        for Handler::Code { file, at } in &e.handlers {
            let Some((id, name, location, kind)) = owner_at(*file, *at) else { continue };
            // Two declarations with one handler serve it once.
            if !served.insert(id.clone()) {
                continue;
            }
            add_node(
                graph,
                &mut ids,
                GraphNode {
                    id: id.clone(),
                    kind,
                    name,
                    locations: vec![location.clone()],
                    attrs: BTreeMap::new(),
                    provenance: provenance(format!("links/{}", e.protocol), Confidence::High, "found in syntax"),
                },
            );
            graph.edges.push(Edge {
                id: format!("serves:{}->{id}", e.id),
                kind: EdgeKind::Serves,
                from: e.id.clone(),
                to: id,
                locations: vec![location],
                attrs: BTreeMap::new(),
                provenance: provenance(format!("links/{}", e.protocol), Confidence::High, "the server registers this function for the endpoint"),
            });
        }
    }

    let mut seen = BTreeSet::new();
    for r in links.requests.iter().filter(|r| {
        links.endpoints.contains_key(&r.endpoint) || declared.contains(r.endpoint.as_str()) || r.endpoint.starts_with(crate::grpc::PREFIX)
    }) {
        let Some((from, name, location, kind)) = owner_at(r.file, r.at) else { continue };
        let file = &files[r.file];
        let Some(at) = file.tree_root().descendant_for_byte_range(r.at.0, r.at.1) else { continue };
        let id = format!("requests:{}:{}", file.rel, r.at.0);
        if !seen.insert(id.clone()) {
            continue;
        }
        add_node(
            graph,
            &mut ids,
            GraphNode {
                id: from.clone(),
                kind,
                name,
                locations: vec![location],
                attrs: BTreeMap::new(),
                provenance: provenance("links".into(), Confidence::High, "found in syntax"),
            },
        );
        let protocol = r.endpoint.split(':').nth(1).unwrap_or("");
        graph.edges.push(Edge {
            id,
            kind: EdgeKind::Requests,
            from,
            to: r.endpoint.clone(),
            locations: vec![loc(file, at)],
            attrs: BTreeMap::from([("via".into(), json!(r.via)), ("code".into(), json!(crate::syntax::one_line(text(at, &file.text), 100)))]),
            provenance: provenance(
                format!("links/{protocol}"),
                r.confidence,
                if protocol == "grpc" {
                    "calls a method of a gRPC client, declared in a .proto file"
                } else {
                    "the name matches an endpoint the server declares"
                },
            ),
        });
    }

    graph.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
    Routes(links.routes)
}

/// The HTTP routes servers declare, in every language, for clients to be matched to.
pub(crate) struct Routes(Vec<Route>);

/// The host of a URL, without user and port.
fn host(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map(|(_, r)| r).or_else(|| url.strip_prefix("//"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    host.rsplit('@').next().unwrap_or(host).split(':').next()
}

/// A URL with a literal host (`https://api.example.com/books`) may be another
/// service's API; a local or unresolved one (`{API_URL}`, `localhost`) is ours.
fn names_host(url: &str) -> bool {
    let Some(host) = host(url) else { return false };
    !(host.is_empty() || host.contains('{') || matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0"))
}

/// The one route a client call fits best (the most literal segments in common;
/// ties are left alone), and whether the fit is certain. `host_known` says the
/// URL's host was resolved to the service the routes belong to.
fn best_route<'r>(routes: impl Iterator<Item = &'r Route>, method: &str, url: &str, host_known: bool) -> Option<(&'r Route, bool)> {
    // `https://api.example.com:8443{path}`: another host, and nothing known of the path.
    if !host_known && names_host(url) && crate::services::unknown_after_port(url).is_some() {
        return None;
    }
    let path = client_path(url)?;
    let mut best: Vec<(usize, bool, &Route)> = Vec::new();
    let accepts = |r: &Route| {
        r.method == "*" || method == "{?}" || method == "*" || r.method == method || (r.method == "ACTION" && method != "GET" && method != "HEAD")
    };
    for r in routes.filter(|r| accepts(r)) {
        let based = || (r.base > 0 && url.starts_with('{')).then(|| fit(&r.path[r.base..], &path)).flatten();
        if let Some((exact, certain)) = fit(&r.path, &path).or_else(based) {
            match best.first().map(|b| b.0) {
                Some(e) if e > exact => {}
                Some(e) if e == exact => best.push((exact, certain, r)),
                _ => best = vec![(exact, certain, r)],
            }
        }
    }
    // `/books/{id}` is `/books/:id` sooner than `/books/latest`, which it only might be.
    if best.iter().any(|b| b.1) {
        best.retain(|b| b.1);
    }
    // The same route declared twice (two files, or nested layouts) is still one match.
    let first = best.first()?;
    if best.iter().any(|b| b.2.endpoint != first.2.endpoint) {
        return None;
    }
    // An unknown value right after the port may hold more than one segment.
    let certain = best.iter().all(|b| b.1) && crate::services::unknown_after_port(url).is_none();
    Some((first.2, certain && method != "{?}" && (host_known || !names_host(url))))
}

/// A route several services declare (`GET /health` in each) becomes one
/// endpoint per service, `endpoint:http:{service}:GET /health`, so each keeps
/// its own handler and clients can be matched to the service they call. Which
/// service a declaration belongs to comes from where its handler is.
pub(crate) fn split_shared_routes(graph: &mut Graph, routes: &mut Routes, services: &crate::services::Services) {
    let mut declared: BTreeMap<String, BTreeMap<usize, Vec<Location>>> = BTreeMap::new();
    for r in &routes.0 {
        if let Some(s) = services.owner(&r.at.file) {
            declared.entry(r.endpoint.clone()).or_default().entry(s).or_default().push(r.at.clone());
        }
    }
    for (id, by_service) in declared {
        let Some(rest) = id.strip_prefix("endpoint:http:") else { continue };
        if by_service.len() < 2 {
            continue;
        }
        let Some(node) = graph.nodes.iter().find(|n| n.id == id).cloned() else { continue };
        let mut made = Vec::new();
        for (s, locations) in &by_service {
            let name = &services.list[*s].name;
            let split = format!("endpoint:http:{name}:{rest}");
            let mut n = node.clone();
            n.id = split.clone();
            n.name = format!("{} ({name})", node.name);
            n.attrs.insert("service".into(), json!(name));
            n.locations = locations.clone();
            // Each handler serves the declaration in its own service.
            for e in graph.edges.iter_mut().filter(|e| e.kind == EdgeKind::Serves && e.from == id) {
                if e.locations.first().and_then(|l| services.owner(&l.file)) == Some(*s) {
                    e.from = split.clone();
                    e.id = format!("serves:{split}->{}", e.to);
                }
            }
            for r in routes.0.iter_mut().filter(|r| r.endpoint == id && services.owner(&r.at.file) == Some(*s)) {
                r.endpoint = split.clone();
            }
            made.push(n);
        }
        // Declarations outside every service, and handlers elsewhere, stay on the shared node.
        if !graph.edges.iter().any(|e| e.from == id || e.to == id) && !routes.0.iter().any(|r| r.endpoint == id) {
            graph.nodes.retain(|n| n.id != id);
        }
        graph.nodes.extend(made);
    }
    graph.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
}

/// What one way of reading a client URL leads to.
struct Reading<'r> {
    url: String,
    /// The URL with its secrets hidden.
    shown: String,
    via: Vec<(String, crate::services::Setting)>,
    /// The service the host names, and whether by name (not just a localhost port).
    target: Option<(String, bool)>,
    route: Option<(&'r Route, bool)>,
}

/// The service a call that fits no route is for: the one that every reading of
/// its URL leads to, by name or by a port on the machine itself that a setting
/// gives. Such a port in the code alone says too little.
fn all_name<'a>(readings: &'a [Reading]) -> Option<&'a (String, bool)> {
    let mut found: Option<&(String, bool)> = None;
    let mut sure = false;
    for r in readings {
        match (&r.target, found) {
            (None, _) if crate::services::local(&r.url) => {}
            (None, _) => return None,
            (Some(t), Some(f)) if t.0 != f.0 => return None,
            (Some(t), f) => {
                sure |= t.1 || !r.via.is_empty();
                found = f.filter(|f| f.1).or(Some(t));
            }
        }
    }
    found.filter(|_| sure)
}

/// Point each client HTTP call at the declared route it fits. When the URL's
/// host is set in configuration (`{env:PRODUCT_URL}` is
/// `http://product_service:8008` for the caller's service), only routes of the
/// service that host names are candidates; otherwise every route is, and the
/// one with the most literal segments in common wins. Ties are left alone. A
/// call that fits no route keeps its URL, and records the service it calls when
/// every reading of the URL names that one.
pub(crate) fn link_http_calls(graph: &mut Graph, routes: &Routes, services: &crate::services::Services) {
    let routes = &routes.0;
    let route_ids: BTreeSet<&str> = routes.iter().map(|r| r.endpoint.as_str()).collect();
    let clients: HashMap<String, (String, String)> = graph
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Endpoint && n.id.starts_with("endpoint:http:") && !route_ids.contains(n.id.as_str()))
        .filter_map(|n| Some((n.id.clone(), (n.attrs.get("method")?.as_str()?.to_string(), n.attrs.get("url")?.as_str()?.to_string()))))
        .collect();
    if clients.is_empty() {
        return;
    }
    let service_of: HashMap<&str, Option<usize>> = routes.iter().map(|r| (r.endpoint.as_str(), services.owner(&r.at.file))).collect();
    // Gateway routes forward what reaches them from outside; code in the gateway's own service does not call them.
    let forwarding: BTreeSet<String> = graph
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Requests && e.attrs.get("via").and_then(|v| v.as_str()) == Some("gateway"))
        .map(|e| e.from.clone())
        .collect();
    // (edge, the route it moves to and whether that is certain, how its URL was read)
    type Change<'r> = (usize, Option<(String, bool)>, Vec<Reading<'r>>);
    let mut changes: Vec<Change> = Vec::new();
    for (i, e) in graph.edges.iter().enumerate().filter(|(_, e)| e.kind == EdgeKind::Requests) {
        let Some((method, url)) = clients.get(&e.to) else { continue };
        let file = e.locations.first().map(|l| l.file.as_str()).unwrap_or("");
        let caller = services.owner(file);
        let callable = |r: &&Route| {
            r.endpoint != e.from
                && !(forwarding.contains(&r.endpoint) && caller.is_some() && service_of.get(r.endpoint.as_str()).copied().flatten() == caller)
        };
        let readings: Vec<Reading> = services
            .expand(file, url)
            .into_iter()
            .map(|x| match services.target_in(&x.url, &services.scope(caller, x.via.last().map_or(file, |(_, s)| s.at.file.as_str()))) {
                Some(t) => {
                    let index = services.list.iter().position(|s| std::ptr::eq(s, t.service));
                    let own = routes.iter().filter(callable).filter(|r| service_of.get(r.endpoint.as_str()).copied().flatten() == index);
                    let route = best_route(own, method, &x.url, true).map(|(r, certain)| (r, certain && t.by_name));
                    Reading { target: Some((t.service.id(), t.by_name)), route, url: x.url, shown: x.shown, via: x.via }
                }
                // A gateway route never forwards to itself.
                None => Reading {
                    target: None,
                    route: best_route(routes.iter().filter(callable), method, &x.url, false),
                    url: x.url,
                    shown: x.shown,
                    via: x.via,
                },
            })
            .collect();
        // Every reading that fits a route must fit the same one.
        let mut fitted: Vec<&str> = readings.iter().filter_map(|r| r.route.map(|(r, _)| r.endpoint.as_str())).collect();
        fitted.dedup();
        let to = match fitted.as_slice() {
            [one] => Some((one.to_string(), readings.iter().all(|r| r.route.is_none_or(|(_, c)| c)))),
            _ => None,
        };
        if to.is_some() || readings.iter().any(|r| r.target.is_some() || !r.via.is_empty()) {
            changes.push((i, to, readings));
        }
    }
    for (i, to, readings) in changes {
        let e = &mut graph.edges[i];
        let mut reasons = Vec::new();
        let mut settings = Vec::new();
        for r in &readings {
            for (name, s) in &r.via {
                let value = crate::secrets::shown(name, &s.value);
                let shown = format!("{name} is {value} in {}:{}", s.at.file, s.at.line);
                if !reasons.contains(&shown) {
                    reasons.push(shown);
                    settings.push(json!({"variable": name, "value": value, "file": s.at.file, "line": s.at.line}));
                }
            }
        }
        if !settings.is_empty() {
            e.attrs.insert("config".into(), json!(settings));
            let urls: BTreeSet<&str> = readings.iter().map(|r| r.shown.as_str()).collect();
            e.attrs.insert("resolvedUrl".into(), json!(urls.into_iter().collect::<Vec<_>>().join(" | ")));
        }
        let targets: BTreeSet<&(String, bool)> = readings.iter().filter_map(|r| r.target.as_ref()).collect();
        let target = match (&to, targets.into_iter().collect::<Vec<_>>().as_slice()) {
            (Some(_), [one]) => Some(*one),
            (Some(_), _) => None,
            (None, _) => all_name(&readings),
        };
        if let Some((service, by_name)) = target {
            e.attrs.insert("service".into(), json!(service));
            if !by_name {
                reasons.push(format!("the port is the one {} publishes", service.trim_start_matches("service:")));
            }
        }
        match to {
            Some((route, certain)) => {
                e.attrs.insert("url".into(), json!(e.to.trim_start_matches("endpoint:http:")));
                e.to = route;
                if !certain && e.provenance.confidence == Confidence::High {
                    e.provenance.confidence = Confidence::Medium;
                }
                reasons.insert(0, "matched to the route the server declares".into());
            }
            None if !reasons.is_empty() => reasons.insert(0, "no declared route fits".into()),
            None => {}
        }
        if !reasons.is_empty() {
            e.provenance.reason = Some(format!("{}; {}", e.provenance.reason.clone().unwrap_or_default(), reasons.join("; ")));
        }
    }
    let used: BTreeSet<String> = graph.edges.iter().map(|e| e.to.clone()).collect();
    graph.nodes.retain(|n| !clients.contains_key(&n.id) || used.contains(&n.id));
}

/// `mirrors` edges between state domains in different layers that declare the
/// same states: a Convex validator and the TypeScript union the client uses,
/// a Prisma enum and a frontend copy of it.
pub(crate) fn mirrors(graph: &mut Graph, domains: &[Domain]) {
    let mut groups: HashMap<BTreeSet<&str>, Vec<&Domain>> = HashMap::new();
    for d in domains.iter().filter(|d| !d.explicit && d.values.len() >= 2) {
        groups.entry(d.values.iter().map(String::as_str).collect()).or_default().push(d);
    }
    let mut groups: Vec<Vec<&Domain>> = groups.into_values().filter(|g| g.len() > 1).collect();
    groups.sort_by(|a, b| a[0].id.cmp(&b[0].id));
    for group in &groups {
        for (i, a) in group.iter().enumerate() {
            for b in &group[i + 1..] {
                if a.realm == b.realm {
                    continue;
                }
                let (from, to) = if a.id < b.id { (a, b) } else { (b, a) };
                let normalize = |s: &str| s.rsplit('.').next().unwrap_or(s).replace('_', "").to_ascii_lowercase();
                let same_name =
                    normalize(&from.name) == normalize(&to.name) || from.holders.iter().any(|h| to.holders.iter().any(|g| g.field == h.field));
                let confidence = if same_name { Confidence::High } else { Confidence::Medium };
                graph.edges.push(Edge {
                    id: format!("mirrors:domain:{}->domain:{}", from.id, to.id),
                    kind: EdgeKind::Mirrors,
                    from: format!("domain:{}", from.id),
                    to: format!("domain:{}", to.id),
                    locations: vec![from.location.clone(), to.location.clone()],
                    attrs: BTreeMap::from([("values".into(), json!(from.values))]),
                    provenance: Provenance {
                        source: Source::Inference,
                        rule: None,
                        confidence,
                        reason: Some(if same_name {
                            "the same states under the same name, declared in two layers".into()
                        } else {
                            "the same states, declared in two layers under different names".into()
                        }),
                    },
                });
            }
        }
    }
    graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
}

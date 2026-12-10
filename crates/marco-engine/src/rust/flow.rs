//! Rust flow: HTTP routes (Rocket, Actix, Axum), scheduled jobs, and calls resolved
//! between functions, so a route or a job reaches the functions that write state.

use std::collections::{BTreeMap, HashMap, HashSet};

use marco_graph::{Confidence, Graph};
use serde_json::json;
use tree_sitter::Node;

use crate::lang::{Flow, join};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

use super::domains::{Index, function, has_self, impl_type, last_segment};
use super::in_test;

const METHODS: &[&str] = &["get", "post", "put", "delete", "patch", "head", "options"];

struct Def<'t> {
    fi: usize,
    node: Node<'t>,
    name: &'t str,
    /// The `impl` type, for methods and associated functions.
    owner: Option<String>,
    /// `api::core::emergency_access` for `src/api/core/emergency_access.rs`.
    module: String,
}

struct Cx<'a, 't> {
    files: &'t [SourceFile],
    ix: &'a Index<'t>,
    defs: Vec<Def<'t>>,
    by_name: HashMap<&'t str, Vec<usize>>,
    /// `pub use path::name as alias;` across the workspace: alias → path.
    reexports: HashMap<&'t str, &'t str>,
    /// (file, function node id) → definition.
    at: HashMap<(usize, usize), usize>,
}

pub(super) fn flow(files: &[SourceFile], graph: &Graph) -> Flow {
    let mut flow = Flow::default();
    let ix = Index::new(files);
    let mut defs = Vec::new();
    let mut reexports = HashMap::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| match n.kind() {
            "function_item" if !in_test(n, src) => {
                if let Some(name) = n.child_by_field_name("name") {
                    defs.push(Def { fi, node: n, name: text(name, src), owner: impl_type(n, src), module: module(&f.rel) });
                }
            }
            "use_as_clause" => {
                if let (Some(path), Some(alias)) = (n.child_by_field_name("path"), n.child_by_field_name("alias")) {
                    reexports.entry(text(alias, src)).or_insert(text(path, src));
                }
            }
            _ => {}
        });
    }
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, d) in defs.iter().enumerate() {
        by_name.entry(d.name).or_default().push(i);
    }
    let at = defs.iter().enumerate().map(|(i, d)| ((d.fi, d.node.id()), i)).collect();
    let cx = Cx { files, ix: &ix, defs, by_name, reexports, at };
    cx.attribute_routes(&mut flow);
    cx.axum_routes(&mut flow);
    cx.actix_routes(&mut flow);
    cx.jobs(&mut flow);
    cx.commands(&mut flow);
    cx.calls(&mut flow);
    flow.prune(graph);
    flow
}

/// `src/api/core/emergency_access.rs` → `api::core::emergency_access`; `mod.rs`, `lib.rs` and
/// `main.rs` are their folder's module.
fn module(rel: &str) -> String {
    let rel = rel.trim_end_matches(".rs");
    let rel = rel.rsplit_once("src/").map_or(rel, |(_, r)| r);
    let rel = rel.trim_end_matches("/mod").trim_end_matches("mod").trim_end_matches("lib").trim_end_matches("main");
    rel.trim_end_matches('/').replace('/', "::")
}

/// A string literal's text, or the strings of `[a, "/api"].concat()` and `concat!(..)` joined
/// (names left out).
fn string(n: Node, src: &str) -> Option<String> {
    match n.kind() {
        "string_literal" | "raw_string_literal" => {
            let inner = named_children(n).into_iter().filter(|c| c.kind() == "string_content").map(|c| text(c, src)).collect::<String>();
            Some(inner)
        }
        "call_expression" => {
            let f = n.child_by_field_name("function")?;
            let recv = f
                .child_by_field_name("value")
                .filter(|_| f.child_by_field_name("field").is_some_and(|x| matches!(text(x, src), "concat" | "join")))?;
            (recv.kind() == "array_expression").then(|| named_children(recv).into_iter().filter_map(|c| string(c, src)).collect())
        }
        "macro_invocation" if n.child_by_field_name("macro").is_some_and(|m| text(m, src) == "concat") => {
            let tt = named_children(n).into_iter().find(|c| c.kind() == "token_tree")?;
            Some(named_children(tt).into_iter().filter_map(|c| string(c, src)).collect())
        }
        "reference_expression" => named_children(n).into_iter().next().and_then(|c| string(c, src)),
        _ => None,
    }
}

impl<'t> Cx<'_, 't> {
    fn src(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    /// The function's graph id and display name: `Type.name` for a method.
    fn id(&self, d: usize) -> (String, String) {
        let def = &self.defs[d];
        let owner = crate::syntax::owner_type(def.node, self.src(def.fi));
        let name = owner.as_ref().map_or_else(|| def.name.to_string(), |o| format!("{o}.{}", def.name));
        (crate::lang::fn_id(&self.files[def.fi].rel, owner.as_deref(), def.name), name)
    }

    fn function(&self, flow: &mut Flow, d: usize) -> String {
        let (id, name) = self.id(d);
        let def = &self.defs[d];
        flow.function(&id, &name, loc(&self.files[def.fi], def.node));
        id
    }

    /// The function a path names from file `fi`: `name` here or the one of that name,
    /// `module::name` by module, `Type::name` by impl, or a re-export alias.
    fn resolve_path(&self, fi: usize, at: Node, path: &str) -> Option<(usize, Confidence)> {
        self.resolve_in(fi, at, path, 0)
    }

    /// `resolve_path`, following at most a few re-export aliases (`use std::mem::drop as drop`
    /// names itself).
    fn resolve_in(&self, fi: usize, at: Node, path: &str, aliases: usize) -> Option<(usize, Confidence)> {
        let name = last_segment(path);
        let prefix = path.rsplit_once("::").map(|(p, _)| p);
        let found = self.by_name.get(name).map(Vec::as_slice).unwrap_or_default();
        match prefix {
            Some(p) => {
                let p = p.trim_start_matches("crate::").trim_start_matches("self::").trim_start_matches("super::");
                let first = p.split("::").next().unwrap_or(p);
                // `Type::f` (or `Self::f`): an associated function or method of that impl.
                let owner = if first == "Self" { impl_type(at, self.src(fi)) } else { Some(last_segment(p).to_string()) };
                if first.chars().next().is_some_and(char::is_uppercase)
                    && let Some(d) = self.owned(fi, found, owner.as_deref())
                {
                    return Some((d, Confidence::High));
                }
                let modules: Vec<usize> =
                    found.iter().copied().filter(|&d| self.defs[d].owner.is_none() && self.defs[d].module.ends_with(p)).collect();
                if let [one] = modules.as_slice() {
                    return Some((*one, Confidence::High));
                }
                if found.is_empty()
                    && aliases < 4
                    && let Some(original) = self.reexports.get(name)
                {
                    return self.resolve_in(fi, at, original, aliases + 1);
                }
                let free: Vec<usize> = found.iter().copied().filter(|&d| self.defs[d].owner.is_none()).collect();
                match free.as_slice() {
                    [one] => Some((*one, Confidence::Medium)),
                    _ => None,
                }
            }
            None => {
                let here: Vec<usize> = found.iter().copied().filter(|&d| self.defs[d].fi == fi && self.defs[d].owner.is_none()).collect();
                if let [one] = here.as_slice() {
                    return Some((*one, Confidence::High));
                }
                let free: Vec<usize> = found.iter().copied().filter(|&d| self.defs[d].owner.is_none()).collect();
                match free.as_slice() {
                    [one] => Some((*one, Confidence::Medium)),
                    _ => self.reexports.get(name).filter(|_| found.is_empty() && aliases < 4).and_then(|p| self.resolve_in(fi, at, p, aliases + 1)),
                }
            }
        }
    }

    /// The one definition among `found` in an `impl` of `owner`: the only one, or the only one
    /// in file `fi` when types of that name are declared in several modules.
    fn owned(&self, fi: usize, found: &[usize], owner: Option<&str>) -> Option<usize> {
        let all: Vec<usize> = found.iter().copied().filter(|&d| owner.is_some() && self.defs[d].owner.as_deref() == owner).collect();
        match all.as_slice() {
            [one] => Some(*one),
            _ => match all.iter().filter(|&&d| self.defs[d].fi == fi).collect::<Vec<_>>().as_slice() {
                [one] => Some(**one),
                _ => None,
            },
        }
    }

    /// The function a call calls.
    fn resolve_call(&self, fi: usize, call: Node<'t>) -> Option<(usize, Confidence, &'static str)> {
        let src = self.src(fi);
        let f = call.child_by_field_name("function")?;
        match f.kind() {
            "identifier" | "scoped_identifier" => self.resolve_path(fi, call, text(f, src)).map(|(d, c)| (d, c, "a function of this name")),
            "field_expression" => {
                let name = text(f.child_by_field_name("field")?, src);
                let found = self.by_name.get(name)?;
                let recv = f.child_by_field_name("value")?;
                if let Some(owner) = self.ix.receiver_type(fi, recv)
                    && let Some(d) = self.owned(fi, found, Some(owner.as_str()))
                {
                    return Some((d, Confidence::High, "a method of the receiver's type"));
                }
                let methods: Vec<usize> = found.iter().copied().filter(|&d| has_self(self.defs[d].node)).collect();
                match methods.as_slice() {
                    [one] => Some((*one, Confidence::Medium, "the only method of this name")),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Rocket and Actix: `#[post("/path")]` on a handler, under the prefix it is mounted at.
    fn attribute_routes(&self, flow: &mut Flow) {
        let prefixes = self.mounts();
        for (d, def) in self.defs.iter().enumerate() {
            let src = self.src(def.fi);
            let mut prev = def.node.prev_named_sibling();
            while let Some(a) = prev.filter(|a| matches!(a.kind(), "attribute_item" | "line_comment" | "block_comment")) {
                prev = a.prev_named_sibling();
                let Some(attr) = named_children(a).into_iter().find(|c| c.kind() == "attribute") else { continue };
                let name = named_children(attr).into_iter().next().map(|n| last_segment(text(n, src))).unwrap_or("");
                if !METHODS.contains(&name) {
                    continue;
                }
                let Some(path) = attr.child_by_field_name("arguments").and_then(|tt| named_children(tt).into_iter().find_map(|c| string(c, src)))
                else {
                    continue;
                };
                // Rocket's `/path?<query>`: the query is not part of the route.
                let path = path.split('?').next().unwrap_or_default();
                let framework = if self.files[def.fi].text.contains("rocket") { "rocket" } else { "actix" };
                let id = self.function(flow, d);
                let verb = name.to_uppercase();
                let mounted = prefixes.get(&d).cloned().unwrap_or_else(|| vec![String::new()]);
                for prefix in mounted {
                    flow.http_route(&verb, &join(&prefix, path), loc(&self.files[def.fi], a), &id, framework, None);
                }
            }
        }
    }

    /// Rocket: `.mount("/api", routes![a, b])` or `.mount(prefix, api::routes())`, where the
    /// helper gathers `routes![..]` and other helpers' routes. Actix: `web::scope("/api")`
    /// around `.service(handler)`. Handler → prefixes.
    fn mounts(&self) -> HashMap<usize, Vec<String>> {
        let mut out: HashMap<usize, Vec<String>> = HashMap::new();
        for (fi, f) in self.files.iter().enumerate() {
            let src = f.text.as_str();
            walk(f.tree_root(), &mut |n| {
                let Some((method, args)) = method_call(n, src) else { return };
                let mut add = |handlers: Vec<usize>, prefix: String| {
                    for h in handlers {
                        let list = out.entry(h).or_default();
                        if !list.contains(&prefix) {
                            list.push(prefix.clone());
                        }
                    }
                };
                match (method, args.as_slice()) {
                    ("mount", [prefix, routes]) => {
                        let prefix = string(*prefix, src).unwrap_or_default();
                        let mut seen = HashSet::new();
                        add(self.gathered(fi, *routes, 0, &mut seen), prefix);
                    }
                    ("service", [handler]) => {
                        if let Some(prefix) = scope_prefix(*handler, src)
                            && let Some((d, _)) = self.resolve_path(fi, n, text(*handler, src))
                        {
                            add(vec![d], prefix);
                        }
                    }
                    _ => {}
                }
            });
        }
        out
    }

    /// The handlers `routes![..]` in an expression names, through helper functions.
    fn gathered(&self, fi: usize, n: Node<'t>, depth: usize, seen: &mut HashSet<usize>) -> Vec<usize> {
        let src = self.src(fi);
        let mut out = Vec::new();
        if depth > 5 {
            return out;
        }
        walk(n, &mut |x| match x.kind() {
            "macro_invocation" if x.child_by_field_name("macro").is_some_and(|m| last_segment(text(m, src)) == "routes") => {
                if let Some(tt) = named_children(x).into_iter().find(|c| c.kind() == "token_tree") {
                    for name in text(tt, src).trim_matches(['[', ']', '(', ')', '{', '}']).split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if let Some((d, _)) = self.resolve_path(fi, x, name) {
                            out.push(d);
                        }
                    }
                }
            }
            "call_expression" => {
                if let Some((d, _, _)) = self.resolve_call(fi, x)
                    && seen.insert(d)
                {
                    let def = &self.defs[d];
                    out.extend(self.gathered(def.fi, def.node, depth + 1, seen));
                }
            }
            _ => {}
        });
        out
    }

    /// Axum: `.route("/path", get(a).post(b))` under the `.nest("/api", ..)` prefixes around it
    /// and around the function that builds it.
    fn axum_routes(&self, flow: &mut Flow) {
        // Functions nested under a prefix: `.nest("/api", api::router())`.
        let mut nested: HashMap<usize, Vec<String>> = HashMap::new();
        for _ in 0..3 {
            for (fi, f) in self.files.iter().enumerate() {
                let src = f.text.as_str();
                walk(f.tree_root(), &mut |n| {
                    if let Some(("nest", args)) = method_call(n, src)
                        && let [prefix, router] = args.as_slice()
                        && let Some(prefix) = string(*prefix, src)
                    {
                        let outer = self.def_at(fi, n).and_then(|d| nested.get(&d).cloned()).unwrap_or_else(|| vec![String::new()]);
                        let inner = nest_prefix(n, src);
                        walk(*router, &mut |c| {
                            if c.kind() == "call_expression"
                                && let Some((d, _, _)) = self.resolve_call(fi, c)
                            {
                                for o in &outer {
                                    let p = join(&join(o, &inner), &prefix);
                                    let list = nested.entry(d).or_default();
                                    if !list.contains(&p) {
                                        list.push(p);
                                    }
                                }
                            }
                        });
                    }
                });
            }
        }
        for (fi, f) in self.files.iter().enumerate() {
            let src = f.text.as_str();
            if !src.contains("axum") && !src.contains("Router") {
                continue;
            }
            walk(f.tree_root(), &mut |n| {
                let Some(("route", args)) = method_call(n, src) else { return };
                let [path, handlers] = args.as_slice() else { return };
                let Some(path) = string(*path, src) else { return };
                let outer = self.def_at(fi, n).and_then(|d| nested.get(&d).cloned()).unwrap_or_else(|| vec![String::new()]);
                let inner = nest_prefix(n, src);
                walk(*handlers, &mut |c| {
                    if c.kind() != "call_expression" {
                        return;
                    }
                    let Some(f) = c.child_by_field_name("function") else { return };
                    let verb = match f.kind() {
                        "identifier" | "scoped_identifier" => last_segment(text(f, src)),
                        "field_expression" => f.child_by_field_name("field").map_or("", |x| text(x, src)),
                        _ => "",
                    };
                    if !METHODS.contains(&verb) {
                        return;
                    }
                    let Some(h) = c.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().next()) else { return };
                    let Some((d, _)) = self.resolve_path(fi, c, text(h, src)) else { return };
                    let id = self.function(flow, d);
                    for o in &outer {
                        flow.http_route(&verb.to_uppercase(), &join(&join(o, &inner), &path), loc(&self.files[fi], c), &id, "axum", None);
                    }
                });
            });
        }
    }

    /// Actix: `web::resource("/path").route(web::post().to(handler))` and
    /// `.route("/path", web::get().to(handler))`, inside `web::scope(..)`.
    fn actix_routes(&self, flow: &mut Flow) {
        for (fi, f) in self.files.iter().enumerate() {
            let src = f.text.as_str();
            if !src.contains("actix") {
                continue;
            }
            walk(f.tree_root(), &mut |n| {
                let Some(("to", args)) = method_call(n, src) else { return };
                let [handler] = args.as_slice() else { return };
                // `web::post().to(h)`: the verb is the call the `.to` is on.
                let Some(verb) = n
                    .child_by_field_name("function")
                    .and_then(|f| f.child_by_field_name("value"))
                    .and_then(|v| v.child_by_field_name("function"))
                    .map(|f| last_segment(text(f, src)))
                    .filter(|v| METHODS.contains(v))
                else {
                    return;
                };
                // The path: `.route("/p", ..)` around it, or the `resource("/p")` it is routed on.
                let mut path = None;
                let mut cur = n.parent();
                while let Some(p) = cur {
                    if let Some((m, a)) = method_call(p, src) {
                        match (m, a.as_slice()) {
                            ("route", [p0, _]) => path = string(*p0, src),
                            ("route", [_]) => {
                                path = receiver_call(p, src, "resource")
                                    .and_then(|r| r.child_by_field_name("arguments"))
                                    .and_then(|a| named_children(a).into_iter().next())
                                    .and_then(|s| string(s, src))
                            }
                            _ => {}
                        }
                    }
                    if path.is_some() || matches!(p.kind(), "function_item" | "block") {
                        break;
                    }
                    cur = p.parent();
                }
                let Some(path) = path else { return };
                let Some((d, _)) = self.resolve_path(fi, n, text(*handler, src)) else { return };
                let id = self.function(flow, d);
                let prefix = scope_prefix(n, src).unwrap_or_default();
                flow.http_route(&verb.to_uppercase(), &join(&prefix, &path), loc(&self.files[fi], n), &id, "actix", None);
            });
        }
    }

    /// Tauri commands: `#[tauri::command]` (or `#[command]`) on a function the frontend calls
    /// with `invoke("name")`. The TypeScript side links those calls to these endpoints.
    fn commands(&self, flow: &mut Flow) {
        for (d, def) in self.defs.iter().enumerate() {
            let src = self.src(def.fi);
            let mut prev = def.node.prev_named_sibling();
            while let Some(a) = prev.filter(|a| matches!(a.kind(), "attribute_item" | "line_comment" | "block_comment")) {
                prev = a.prev_named_sibling();
                let Some(attr) = named_children(a).into_iter().find(|c| c.kind() == "attribute") else { continue };
                let path = named_children(attr).into_iter().next().map_or("", |n| text(n, src));
                if !matches!(path, "command" | "tauri::command") {
                    continue;
                }
                let id = self.function(flow, d);
                let attrs = BTreeMap::from([("command".into(), json!(def.name))]);
                flow.endpoint("tauri", def.name, def.name.to_string(), loc(&self.files[def.fi], a), attrs, &id);
                break;
            }
        }
    }

    /// Scheduled jobs: `Job::new(schedule, || ..)` (job_scheduler, tokio-cron-scheduler) runs
    /// the functions its closure calls.
    fn jobs(&self, flow: &mut Flow) {
        for (fi, f) in self.files.iter().enumerate() {
            let src = f.text.as_str();
            walk(f.tree_root(), &mut |n| {
                if n.kind() != "call_expression" || in_test(n, src) {
                    return;
                }
                let Some(f) = n.child_by_field_name("function").filter(|f| f.kind() == "scoped_identifier") else { return };
                let callee = text(f, src);
                if !matches!(
                    last_segment(callee),
                    "new" | "new_async" | "new_repeated" | "new_repeated_async" | "new_one_shot" | "new_one_shot_async"
                ) || !callee.trim_end_matches(last_segment(callee)).trim_end_matches("::").ends_with("Job")
                {
                    return;
                }
                let args: Vec<Node> = n.child_by_field_name("arguments").map(named_children).unwrap_or_default();
                let (Some(when), Some(body)) = (args.first(), args.iter().find(|a| a.kind() == "closure_expression")) else { return };
                let when = text(*when, src);
                let when = one_line(when.strip_suffix(".parse().unwrap()").or_else(|| when.strip_suffix(".parse()?")).unwrap_or(when), 60);
                walk(*body, &mut |c| {
                    if c.kind() == "call_expression"
                        && let Some((d, _, _)) = self.resolve_call(fi, c)
                    {
                        let id = self.function(flow, d);
                        let key = self.defs[d].name.to_string();
                        let attrs = BTreeMap::from([("schedule".into(), json!(when))]);
                        flow.endpoint("schedule", &key, format!("{key} ({when})"), loc(&self.files[fi], n), attrs, &id);
                    }
                });
            });
        }
    }

    /// Calls between the workspace's functions, through closures and async blocks.
    fn calls(&self, flow: &mut Flow) {
        for (d, def) in self.defs.iter().enumerate() {
            let body = def.node.child_by_field_name("body");
            let Some(body) = body else { continue };
            walk(body, &mut |n| {
                if n.kind() != "call_expression" || function(n) != Some(def.node) {
                    return;
                }
                if let Some((to, confidence, reason)) = self.resolve_call(def.fi, n)
                    && to != d
                {
                    let from = self.function(flow, d);
                    let to = self.function(flow, to);
                    flow.call(&from, &to, loc(&self.files[def.fi], n), confidence, reason);
                }
            });
        }
    }

    /// The function a node is in.
    fn def_at(&self, fi: usize, n: Node) -> Option<usize> {
        let f = function(n)?;
        self.at.get(&(fi, f.id())).copied()
    }
}

/// `x.method(args)`: the method's name and its arguments.
fn method_call<'t>(n: Node<'t>, src: &'t str) -> Option<(&'t str, Vec<Node<'t>>)> {
    if n.kind() != "call_expression" {
        return None;
    }
    let f = n.child_by_field_name("function").filter(|f| f.kind() == "field_expression")?;
    let name = text(f.child_by_field_name("field")?, src);
    let args = n.child_by_field_name("arguments").map(named_children).unwrap_or_default();
    Some((name, args.into_iter().filter(|a| !a.kind().ends_with("comment")).collect()))
}

/// The call named `name` (`resource(..)`, `web::scope(..)`) in a method chain's receivers.
fn receiver_call<'t>(n: Node<'t>, src: &str, name: &str) -> Option<Node<'t>> {
    let mut cur = n.child_by_field_name("function").and_then(|f| f.child_by_field_name("value"));
    while let Some(c) = cur {
        if c.kind() != "call_expression" {
            return None;
        }
        let f = c.child_by_field_name("function")?;
        match f.kind() {
            "field_expression" => cur = f.child_by_field_name("value"),
            _ => return (last_segment(text(f, src)) == name).then_some(c),
        }
    }
    None
}

/// The `web::scope("/a")` prefixes of the `.service(..)` calls whose argument holds a node,
/// outermost first. (`scope("/a").service(x).service(y)`: `x` is not inside `.service(y)`.)
fn scope_prefix(n: Node, src: &str) -> Option<String> {
    let mut parts = Vec::new();
    let mut cur = n.parent();
    while let Some(p) = cur {
        if let Some(("service", args)) = method_call(p, src)
            && args.iter().any(|a| a.start_byte() <= n.start_byte() && n.end_byte() <= a.end_byte())
            && let Some(scope) = receiver_call(p, src, "scope")
            && let Some(prefix) =
                scope.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().next()).and_then(|s| string(s, src))
        {
            parts.push(prefix);
        }
        cur = p.parent();
    }
    if parts.is_empty() {
        return None;
    }
    parts.reverse();
    Some(parts.iter().fold(String::new(), |acc, p| join(&acc, p)))
}

/// The `.nest("/a", ..)` prefixes a node is inside within its function, outermost first.
fn nest_prefix(n: Node, src: &str) -> String {
    let mut parts = Vec::new();
    let mut cur = n.parent();
    while let Some(p) = cur {
        if p.kind() == "function_item" {
            break;
        }
        if let Some(("nest", args)) = method_call(p, src)
            && args.get(1).is_some_and(|r| r.start_byte() <= n.start_byte() && n.end_byte() <= r.end_byte())
            && let Some(prefix) = args.first().and_then(|s| string(*s, src))
        {
            parts.push(prefix);
        }
        cur = p.parent();
    }
    parts.reverse();
    parts.iter().fold(String::new(), |acc, p| join(&acc, p))
}

//! Go flow: HTTP routes (net/http, gin, echo, chi), cron jobs, and calls resolved between
//! functions, so a route or a job reaches the functions that write state.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use marco_graph::{Confidence, Graph};
use serde_json::json;
use tree_sitter::Node;

use crate::lang::{Flow, LangFiles, join};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

use super::domains::{Packages, TypeRef, bindings, declaring_function, dir, function, package_name, receiver_type};

/// Route registrations: gin and echo (`GET`), chi (`Get`), and net/http (`HandleFunc`, `Handle`).
const VERBS: &[&str] = &[
    "GET",
    "POST",
    "PUT",
    "DELETE",
    "PATCH",
    "HEAD",
    "OPTIONS",
    "Any",
    "Get",
    "Post",
    "Put",
    "Delete",
    "Patch",
    "Head",
    "Options",
    "HandleFunc",
    "Handle",
    "Method",
    "MethodFunc",
];

pub(super) struct Def<'t> {
    pub fi: usize,
    pub node: Node<'t>,
    pub name: &'t str,
    /// The receiver type, for methods.
    pub owner: Option<String>,
}

pub(super) struct Cx<'t> {
    pub files: &'t [SourceFile],
    pub packages: Packages,
    pub defs: Vec<Def<'t>>,
    by_name: HashMap<&'t str, Vec<usize>>,
}

pub(super) fn flow(all: &LangFiles, graph: &Graph) -> Flow {
    let (files, mods) = (all.sources.as_slice(), all.resources.as_slice());
    let mut flow = Flow::default();
    let mut defs = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| {
            if matches!(n.kind(), "function_declaration" | "method_declaration")
                && let Some(name) = n.child_by_field_name("name")
            {
                let owner = crate::syntax::owner_type(n, src).filter(|_| n.kind() == "method_declaration");
                defs.push(Def { fi, node: n, name: text(name, src), owner });
            }
        });
    }
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, d) in defs.iter().enumerate() {
        by_name.entry(d.name).or_default().push(i);
    }
    let cx = Cx { files, packages: Packages::new(files, mods), defs, by_name };
    cx.routes(&mut flow);
    cx.jobs(&mut flow);
    let rpcs = cx.grpc(&all.protos, &mut flow);
    cx.calls(&rpcs, &mut flow);
    flow.prune(graph);
    flow
}

/// A string literal's text.
fn string(n: Node, src: &str) -> Option<String> {
    matches!(n.kind(), "interpreted_string_literal" | "raw_string_literal").then(|| text(n, src).trim_matches(['"', '`']).to_string())
}

/// The named function around a node, past closures.
pub(super) fn named_function(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if matches!(p.kind(), "function_declaration" | "method_declaration") {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

impl<'t> Cx<'t> {
    pub(super) fn src(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    pub(super) fn function(&self, flow: &mut Flow, d: usize) -> String {
        let def = &self.defs[d];
        let name = def.owner.as_ref().map_or_else(|| def.name.to_string(), |o| format!("{o}.{}", def.name));
        let id = crate::lang::fn_id(&self.files[def.fi].rel, def.owner.as_deref(), def.name);
        flow.function(&id, &name, loc(&self.files[def.fi], def.node));
        id
    }

    /// Does `q`, as file `fi` imports it, name the directory of file `target`?
    fn names_dir(&self, fi: usize, q: &str, target: usize) -> bool {
        self.packages.reaches(fi, q, target)
    }

    /// The function an expression names: `handler`, `pkg.Handler`, or a method value `h.Get`.
    pub(super) fn resolve(&self, fi: usize, n: Node<'t>) -> Option<(usize, Confidence, &'static str)> {
        let src = self.src(fi);
        let found = |name: &str| self.by_name.get(name).map(Vec::as_slice).unwrap_or_default();
        match n.kind() {
            "identifier" => {
                // A local or parameter of this name is a function value, not the declaration.
                let name = text(n, src);
                if bindings(n, name, src).is_none_or(|b| !b.is_empty()) || declaring_function(n, name, src).is_some() {
                    return None;
                }
                let here: Vec<usize> = found(name)
                    .iter()
                    .copied()
                    .filter(|&d| self.defs[d].owner.is_none() && dir(&self.files[self.defs[d].fi].rel) == dir(&self.files[fi].rel))
                    .collect();
                match here.as_slice() {
                    [one] => Some((*one, Confidence::High, "a function of this package")),
                    _ => None,
                }
            }
            "selector_expression" => {
                let operand = n.child_by_field_name("operand")?;
                let name = text(n.child_by_field_name("field")?, src);
                let found = found(name);
                // `pkg.Func`: a function of the imported package.
                if operand.kind() == "identifier" && self.packages.imports[fi].contains_key(text(operand, src)) {
                    let q = text(operand, src);
                    let all: Vec<usize> =
                        found.iter().copied().filter(|&d| self.defs[d].owner.is_none() && self.names_dir(fi, q, self.defs[d].fi)).collect();
                    return match all.as_slice() {
                        [one] => Some((*one, Confidence::High, "a function of the imported package")),
                        _ => None,
                    };
                }
                // `x.Method`: a method of x's type, else the only method of that name.
                if let Some(ty) = receiver_type(operand, n, src)
                    && let Some(d) = self.method(fi, found, &ty)
                {
                    return Some((d, Confidence::High, "a method of the receiver's type"));
                }
                let methods: Vec<usize> = found.iter().copied().filter(|&d| self.defs[d].owner.is_some()).collect();
                match methods.as_slice() {
                    [one] => Some((*one, Confidence::Medium, "the only method of this name")),
                    _ => None,
                }
            }
            "parenthesized_expression" => self.resolve(fi, named_children(n).into_iter().next()?),
            _ => None,
        }
    }

    /// The method among `found` whose receiver is `ty`, in the package `ty` names.
    fn method(&self, fi: usize, found: &[usize], ty: &TypeRef) -> Option<usize> {
        let all: Vec<usize> = found
            .iter()
            .copied()
            .filter(|&d| {
                self.defs[d].owner.as_deref() == Some(ty.name.as_str())
                    && match &ty.qualifier {
                        Some(q) => self.names_dir(fi, q, self.defs[d].fi),
                        None => dir(&self.files[self.defs[d].fi].rel) == dir(&self.files[fi].rel),
                    }
            })
            .collect();
        match all.as_slice() {
            [one] => Some(*one),
            _ => None,
        }
    }

    /// The prefix a router expression carries: `api := r.Group("/api")` (gin, echo), and
    /// `r.Route("/api", func(r chi.Router) { .. })` around the call (chi). `None` when it cannot
    /// be told.
    fn prefix(&self, fi: usize, recv: Node<'t>, depth: usize) -> Option<String> {
        let src = self.src(fi);
        // Each step goes to an earlier binding, so chains end; the bound only caps their cost.
        if depth > 32 {
            return None;
        }
        match recv.kind() {
            "call_expression" => {
                if let Some(f) = recv.child_by_field_name("function").filter(|f| f.kind() == "selector_expression")
                    && f.child_by_field_name("field").is_some_and(|x| matches!(text(x, src), "Group" | "Route" | "PathPrefix"))
                    && let Some(base) = f.child_by_field_name("operand")
                {
                    // A configured root (`e.Group(cfg.RootPath)`) is left out, as unknown and often empty.
                    let path = recv
                        .child_by_field_name("arguments")
                        .and_then(|a| named_children(a).into_iter().next())
                        .and_then(|a| string(a, src))
                        .unwrap_or_default();
                    return Some(join(&self.prefix(fi, base, depth + 1)?, &path));
                }
                // A router built some other way: `gin.New()`, `chi.NewRouter()`.
                Some(String::new())
            }
            "identifier" => {
                let name = text(recv, src);
                // A router bound from a group, `api := e.Group("/api")`, in scope here. One a
                // closure captures is the variable, not its value then: it must be bound once.
                let mut at = recv;
                let mut captured = false;
                loop {
                    match bindings(at, name, src) {
                        Some(b) if b.len() == 1 => {
                            if captured && function(at).is_some_and(|f| reassigned(f, name, src)) {
                                return None;
                            }
                            return self.prefix(fi, b[0], depth + 1);
                        }
                        Some(b) if b.is_empty() => {}
                        _ => return None,
                    }
                    let Some(f) = function(at) else { break };
                    if f.kind() != "func_literal" || declaring_function(at, name, src).is_some_and(|d| d.id() == f.id()) {
                        break;
                    }
                    at = f;
                    captured = true;
                }
                // chi: the router parameter of a `.Route("/api", func(r chi.Router) {..})` closure.
                if let Some(p) = declaring_function(recv, name, src).filter(|p| p.kind() == "func_literal")
                    && let Some(args) = p.parent().filter(|a| a.kind() == "argument_list")
                    && let Some(call) = args.parent()
                    && let Some(f) = call.child_by_field_name("function").filter(|f| f.kind() == "selector_expression")
                    && f.child_by_field_name("field").is_some_and(|x| text(x, src) == "Route")
                    && let Some(base) = f.child_by_field_name("operand")
                {
                    let path = named_children(args).into_iter().next().and_then(|a| string(a, src))?;
                    return Some(join(&self.prefix(fi, base, depth + 1)?, &path));
                }
                // A parameter or a package-level router: no prefix seen.
                Some(String::new())
            }
            _ => Some(String::new()),
        }
    }

    /// `r.GET("/path", mw, handler)`, `r.Get("/path", h)`, `mux.HandleFunc("POST /path", h)`:
    /// the last argument is the handler; earlier ones are middleware.
    fn routes(&self, flow: &mut Flow) {
        for (fi, f) in self.files.iter().enumerate() {
            let src = f.text.as_str();
            let framework = ["gin-gonic/gin", "labstack/echo", "go-chi/chi", "gorilla/mux", "net/http"]
                .into_iter()
                .find(|p| self.packages.imports[fi].values().any(|i| i.contains(p)))
                .map(|p| package_name(p).trim_start_matches("go-"))
                .unwrap_or("net/http");
            walk(f.tree_root(), &mut |n| {
                if n.kind() != "call_expression" {
                    return;
                }
                let Some(func) = n.child_by_field_name("function").filter(|f| f.kind() == "selector_expression") else { return };
                let Some(verb) = func.child_by_field_name("field").map(|x| text(x, src)).filter(|v| VERBS.contains(v)) else { return };
                let args: Vec<Node> = n.child_by_field_name("arguments").map(named_children).unwrap_or_default();
                // chi's `Method("GET", "/path", h)`.
                let (method, rest) = match verb {
                    "Method" | "MethodFunc" => match args.first().and_then(|a| string(*a, src)) {
                        Some(m) => (Some(m.to_uppercase()), &args[1..]),
                        None => return,
                    },
                    _ => (None, &args[..]),
                };
                // Echo takes `(path, handler, middleware...)`; gin `(path, middleware..., handler)`.
                let handler = match (framework, rest) {
                    ("echo", [_, h, ..]) => h,
                    (_, [_, .., h]) => h,
                    _ => return,
                };
                let path = &rest[0];
                let Some(path) = string(*path, src).filter(|p| p.starts_with('/') || p.contains(" /")) else { return };
                // Go 1.22 patterns: `"POST /items/{id}"`.
                let (method, path) = match path.split_once(' ') {
                    Some((m, p)) if method.is_none() && !m.is_empty() && m.chars().all(|c| c.is_ascii_uppercase()) => {
                        (Some(m.to_string()), p.trim().to_string())
                    }
                    _ => (method, path),
                };
                let method = method.unwrap_or_else(|| match verb {
                    "HandleFunc" | "Handle" | "Any" => "ANY".into(),
                    v => v.to_uppercase(),
                });
                let path = path.replace("...}", "}").replace("{$}", "");
                // `http.HandlerFunc(h)` wraps a handler.
                let handler = match handler.kind() {
                    "call_expression" | "type_conversion_expression" => {
                        let inner = handler
                            .child_by_field_name("arguments")
                            .and_then(|a| named_children(a).into_iter().next())
                            .or_else(|| handler.child_by_field_name("operand"));
                        inner.unwrap_or(*handler)
                    }
                    _ => *handler,
                };
                let Some((d, _, _)) = self.resolve(fi, handler) else { return };
                let Some(prefix) = func.child_by_field_name("operand").map_or(Some(String::new()), |o| self.prefix(fi, o, 0)) else { return };
                let id = self.function(flow, d);
                flow.http_route(&method, &join(&prefix, &path), loc(f, n), &id, framework, None);
            });
        }
    }

    /// robfig/cron: `c.AddFunc("@every 1m", fn)`, `c.AddFunc(spec, func() { run() })`.
    fn jobs(&self, flow: &mut Flow) {
        for (fi, f) in self.files.iter().enumerate() {
            let src = f.text.as_str();
            if !self.packages.imports[fi].values().any(|p| p.contains("robfig/cron")) {
                continue;
            }
            walk(f.tree_root(), &mut |n| {
                if n.kind() != "call_expression" {
                    return;
                }
                let Some(func) = n.child_by_field_name("function").filter(|f| f.kind() == "selector_expression") else { return };
                if !func.child_by_field_name("field").is_some_and(|x| text(x, src) == "AddFunc") {
                    return;
                }
                let args: Vec<Node> = n.child_by_field_name("arguments").map(named_children).unwrap_or_default();
                let [when, body] = args.as_slice() else { return };
                let when = one_line(&string(*when, src).unwrap_or_else(|| text(*when, src).to_string()), 60);
                let mut targets = Vec::new();
                if body.kind() == "func_literal" {
                    walk(*body, &mut |c| {
                        if c.kind() == "call_expression"
                            && let Some(f) = c.child_by_field_name("function")
                            && let Some((d, _, _)) = self.resolve(fi, f)
                        {
                            targets.push(d);
                        }
                    });
                } else if let Some((d, _, _)) = self.resolve(fi, *body) {
                    targets.push(d);
                }
                for d in targets {
                    let id = self.function(flow, d);
                    let key = self.defs[d].name.to_string();
                    let attrs = BTreeMap::from([("schedule".into(), json!(when))]);
                    flow.endpoint("schedule", &key, format!("{key} ({when})"), loc(f, n), attrs, &id);
                }
            });
        }
    }

    /// Calls between the repository's functions, through closures and `go` statements.
    /// `rpcs` are calls of gRPC clients, which run code elsewhere.
    fn calls(&self, rpcs: &BTreeSet<(usize, usize)>, flow: &mut Flow) {
        for (d, def) in self.defs.iter().enumerate() {
            let Some(body) = def.node.child_by_field_name("body") else { continue };
            walk(body, &mut |n| {
                if n.kind() != "call_expression" || named_function(n).map(|f| f.id()) != Some(def.node.id()) {
                    return;
                }
                if !rpcs.contains(&(def.fi, n.id()))
                    && let Some(f) = n.child_by_field_name("function")
                    && let Some((to, confidence, reason)) = self.resolve(def.fi, f)
                    && to != d
                {
                    let from = self.function(flow, d);
                    let to = self.function(flow, to);
                    flow.call(&from, &to, loc(&self.files[def.fi], n), confidence, reason);
                }
            });
        }
    }
}

/// Is `name` assigned with `=` anywhere in `f`, closures included? A declaration elsewhere is
/// another variable; an assignment may be this one.
fn reassigned(f: Node, name: &str, src: &str) -> bool {
    let mut hit = false;
    walk(f, &mut |x| {
        if !hit
            && x.kind() == "assignment_statement"
            && let Some(l) = x.child_by_field_name("left")
        {
            hit = named_children(l).iter().any(|y| text(*y, src) == name);
        }
    });
    hit
}

//! Zig flow: HTTP routes (http.zig, tokamak, zap) and calls between functions, across files
//! through `@import`, so a route reaches the functions that write state.

use std::collections::{BTreeSet, HashMap};

use marco_graph::{Confidence, Graph};
use tree_sitter::Node;

use crate::lang::{Flow, join};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, text, walk};

use super::domains::{file_struct, function, owner, scoped, struct_name, value_type};

/// Route registrations: `router.get("/path", handler, .{})` (http.zig), `.get("/", handler)`
/// (tokamak), and zap's `handle_func_unbound("/path", handler)`.
const VERBS: &[&str] = &["get", "post", "put", "delete", "patch", "head", "options", "all", "handle_func_unbound", "handle_func"];
const FRAMEWORKS: &[(&str, &str)] = &[("\"httpz\"", "http.zig"), ("\"tokamak\"", "tokamak"), ("\"zap\"", "zap")];

struct Def<'t> {
    fi: usize,
    node: Node<'t>,
    name: &'t str,
    owner: Option<String>,
}

/// A struct a name stands for: its file and its name there (`None` for a file with no fields).
type Struct = (usize, Option<String>);

struct Cx<'t> {
    files: &'t [SourceFile],
    defs: Vec<Def<'t>>,
    by_name: HashMap<&'t str, Vec<usize>>,
    by_rel: HashMap<&'t str, usize>,
}

pub(super) fn flow(files: &[SourceFile], graph: &Graph) -> Flow {
    let mut flow = Flow::default();
    let mut defs = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| {
            if n.kind() == "function_declaration"
                && let Some(name) = n.child_by_field_name("name")
            {
                defs.push(Def { fi, node: n, name: text(name, src), owner: owner(n, f) });
            }
        });
    }
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, d) in defs.iter().enumerate() {
        by_name.entry(d.name).or_default().push(i);
    }
    let by_rel = files.iter().enumerate().map(|(i, f)| (f.rel.as_str(), i)).collect();
    let cx = Cx { files, defs, by_name, by_rel };
    cx.routes(&mut flow);
    cx.calls(&mut flow);
    flow.prune(graph);
    flow
}

/// A string literal's text.
fn string(n: Node, src: &str) -> Option<String> {
    (n.kind() == "string").then(|| text(n, src).trim_matches('"').to_string())
}

impl<'t> Cx<'t> {
    fn src(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    fn function(&self, flow: &mut Flow, d: usize) -> String {
        let def = &self.defs[d];
        let name = def.owner.as_ref().map_or_else(|| def.name.to_string(), |o| format!("{o}.{}", def.name));
        let id = crate::lang::fn_id(&self.files[def.fi].rel, def.owner.as_deref(), def.name);
        flow.function(&id, &name, loc(&self.files[def.fi], def.node));
        id
    }

    /// The function named `name` in struct `s`.
    fn find(&self, s: &Struct, name: &str) -> Option<usize> {
        let found = self.by_name.get(name)?;
        let mut hits = found.iter().copied().filter(|&d| self.defs[d].fi == s.0 && self.defs[d].owner == s.1);
        let one = hits.next()?;
        hits.next().is_none().then_some(one)
    }

    /// The file `@import("model/job.zig")` names from file `fi`.
    fn import(&self, fi: usize, call: Node) -> Option<usize> {
        let src = self.src(fi);
        if !text(call, src).starts_with("@import") {
            return None;
        }
        let path = named_children(call).into_iter().find(|c| c.kind() == "arguments").and_then(|a| a.named_child(0)).and_then(|a| string(a, src))?;
        if !path.ends_with(".zig") {
            return None;
        }
        let rel = &self.files[fi].rel;
        let mut parts: Vec<&str> = rel.rsplit_once('/').map(|(dir, _)| dir.split('/').collect()).unwrap_or_default();
        for seg in path.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                s => parts.push(s),
            }
        }
        self.by_rel.get(parts.join("/").as_str()).copied()
    }

    /// The struct a type name stands for at `at`: a declaration in scope (`const Self = @This()`,
    /// `const Job = @import("job.zig").Job`, `const store = @import("Store.zig")`), else the only
    /// struct of that name, preferring this file.
    fn named(&self, fi: usize, name: &str, at: Node<'t>, depth: usize) -> Option<Struct> {
        if depth > 8 {
            return None;
        }
        if name.starts_with("@This") {
            return Some((fi, owner(at, &self.files[fi])));
        }
        let file = &self.files[fi];
        let src = self.src(fi);
        if let Some((decl, v)) = scoped(name, at, src)
            && let Some(s) = self.value_struct(fi, decl, v, depth)
        {
            return Some(s);
        }
        let owners: BTreeSet<Struct> = self.defs.iter().filter(|d| d.owner.as_deref() == Some(name)).map(|d| (d.fi, d.owner.clone())).collect();
        let here: Vec<&Struct> = owners.iter().filter(|s| s.0 == fi).collect();
        match (here.as_slice(), owners.len()) {
            ([one], _) => Some((*one).clone()),
            (_, 1) => owners.into_iter().next(),
            _ => file_struct(file).filter(|s| s == name).map(|s| (fi, Some(s))),
        }
    }

    /// The struct a declaration's value is: `@This()`, an imported file or one of its structs,
    /// a `struct { .. }`, or another name for one.
    fn value_struct(&self, fi: usize, decl: Node<'t>, v: Node<'t>, depth: usize) -> Option<Struct> {
        let file = &self.files[fi];
        let src = self.src(fi);
        match v.kind() {
            "builtin_function" if text(v, src).starts_with("@This") => Some((fi, owner(decl, file))),
            "builtin_function" => self.import(fi, v).map(|t| (t, file_struct(&self.files[t]))),
            "struct_declaration" => Some((fi, struct_name(v, src))),
            "field_expression" => {
                let (object, member) = (v.child_by_field_name("object")?, v.child_by_field_name("member")?);
                let base = match object.kind() {
                    "builtin_function" => self.import(fi, object)?,
                    "identifier" => self.named(fi, text(object, src), decl, depth + 1)?.0,
                    _ => return None,
                };
                Some((base, Some(text(member, src).to_string())))
            }
            "identifier" => self.named(fi, text(v, src), decl, depth + 1),
            _ => None,
        }
    }

    /// The function a callee names: `helper`, `Job.start`, `jobs.create`, `self.finish`, `&handler`.
    fn resolve(&self, fi: usize, n: Node<'t>) -> Option<(usize, Confidence, &'static str)> {
        let file = &self.files[fi];
        let src = self.src(fi);
        match n.kind() {
            "unary_expression" | "parenthesized_expression" => self.resolve(fi, n.named_child(0)?),
            "identifier" => {
                let name = text(n, src);
                let here = self.find(&(fi, owner(n, file)), name).or_else(|| self.find(&(fi, file_struct(file)), name))?;
                Some((here, Confidence::High, "a function in scope"))
            }
            "field_expression" => {
                let (object, member) = (n.child_by_field_name("object")?, n.child_by_field_name("member")?);
                let member = text(member, src);
                if object.kind() == "identifier" {
                    let name = text(object, src);
                    // A value of a known type: `self.finish`, `job.start`.
                    let typed = value_type(object, src);
                    let s = match &typed {
                        // `jobs.Job`: the struct `Job` of what `jobs` names.
                        Some(t) => match t.rsplit_once('.') {
                            Some((q, last)) => self.named(fi, q, object, 0).map(|(file, _)| (file, Some(last.to_string()))),
                            None => self.named(fi, t, object, 0),
                        },
                        None => self.named(fi, name, object, 0),
                    };
                    if let Some(d) = s.and_then(|s| self.find(&s, member)) {
                        return Some((
                            d,
                            Confidence::High,
                            if typed.is_some() { "a method of the receiver's type" } else { "a function of the struct it names" },
                        ));
                    }
                }
                let methods: Vec<usize> = self.by_name.get(member)?.iter().copied().filter(|&d| self.defs[d].owner.is_some()).collect();
                match methods.as_slice() {
                    [one] => Some((*one, Confidence::Medium, "the only method of this name")),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn routes(&self, flow: &mut Flow) {
        for (fi, f) in self.files.iter().enumerate() {
            let src = f.text.as_str();
            let Some(framework) = FRAMEWORKS.iter().find(|(p, _)| src.contains(&format!("@import({p})"))).map(|(_, name)| *name) else { continue };
            walk(f.tree_root(), &mut |n| {
                if n.kind() != "call_expression" {
                    return;
                }
                let Some(func) = n.child_by_field_name("function").filter(|f| f.kind() == "field_expression") else { return };
                let Some(verb) = func.child_by_field_name("member").map(|m| text(m, src)).filter(|v| VERBS.contains(v)) else { return };
                let args: Vec<Node> = named_children(n).into_iter().filter(|c| c.id() != func.id()).collect();
                let Some(path) = args.first().and_then(|a| string(*a, src)).filter(|p| p.starts_with('/')) else { return };
                // zap's bound `handle_func("/path", &ctx, &Ctx.method)` takes the handler third.
                let handler = if verb == "handle_func" { args.get(2) } else { args.get(1) };
                let Some((d, _, _)) = handler.and_then(|h| self.resolve(fi, *h)) else { return };
                let method = match verb {
                    "all" | "handle_func" | "handle_func_unbound" => "ANY".to_string(),
                    v => v.to_uppercase(),
                };
                let id = self.function(flow, d);
                flow.http_route(&method, &join("", &path), loc(f, n), &id, framework, None);
            });
        }
    }

    /// Calls between the repository's functions.
    fn calls(&self, flow: &mut Flow) {
        for (d, def) in self.defs.iter().enumerate() {
            let Some(body) = def.node.child_by_field_name("body") else { continue };
            walk(body, &mut |n| {
                if n.kind() != "call_expression" || function(n).map(|f| f.id()) != Some(def.node.id()) {
                    return;
                }
                if let Some(f) = n.child_by_field_name("function")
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

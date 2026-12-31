//! gRPC in Go: the types that implement a service of a `.proto` file, and the
//! calls through its generated client.
//!
//! A type implements `CartService` when it embeds the generated
//! `UnimplementedCartServiceServer`, or when it is what the code registers
//! (`pb.RegisterCartServiceServer(srv, &server{})`). A client is what
//! `pb.NewCartServiceClient(conn)` gives: called at once, or kept in a
//! variable, a parameter or a struct field of the type `pb.CartServiceClient`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use tree_sitter::Node;

use super::domains::{bindings, dir, function, type_ref};
use super::flow::{Cx, named_function};
use crate::grpc::{Protos, Service};
use crate::lang::Flow;
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

/// A type as code names it: its package's name there, and its own.
type Ty = (Option<String>, String);

struct Struct {
    file: usize,
    fields: HashMap<String, Ty>,
    embeds: Vec<Ty>,
}

struct Types<'t> {
    /// (folder, name) → the structs of the package, generated code left out.
    structs: BTreeMap<(&'t str, &'t str), Struct>,
    /// Every type the project's own code declares, by folder and name.
    own: BTreeSet<(&'t str, &'t str)>,
    /// (folder, name) → a package-level variable.
    vars: HashMap<(&'t str, &'t str), Var<'t>>,
}

/// A variable's file, its type and its value, as far as they are written.
type Var<'t> = (usize, Option<Node<'t>>, Option<Node<'t>>);

fn generated(file: &SourceFile) -> bool {
    file.rel.ends_with(".pb.go")
}

fn named(t: Node, src: &str) -> Ty {
    let t = type_ref(text(t, src));
    (t.qualifier, t.name)
}

impl<'t> Types<'t> {
    fn new(files: &'t [SourceFile]) -> Self {
        let mut out = Types { structs: BTreeMap::new(), own: BTreeSet::new(), vars: HashMap::new() };
        for (fi, f) in files.iter().enumerate().filter(|(_, f)| !generated(f)) {
            let src = f.text.as_str();
            let folder = dir(&f.rel);
            walk(f.tree_root(), &mut |n| match n.kind() {
                "type_spec" => {
                    let (Some(name), Some(ty)) = (n.child_by_field_name("name"), n.child_by_field_name("type")) else { return };
                    out.own.insert((folder, text(name, src)));
                    if ty.kind() != "struct_type" {
                        return;
                    }
                    let mut s = Struct { file: fi, fields: HashMap::new(), embeds: Vec::new() };
                    for field in named_children(ty).into_iter().flat_map(named_children).filter(|c| c.kind() == "field_declaration") {
                        let Some(ty) = field.child_by_field_name("type").map(|t| named(t, src)) else { continue };
                        let names: Vec<Node> = field.children_by_field_name("name", &mut field.walk()).collect();
                        if names.is_empty() {
                            s.embeds.push(ty);
                        } else {
                            s.fields.extend(names.into_iter().map(|x| (text(x, src).to_string(), ty.clone())));
                        }
                    }
                    out.structs.insert((folder, text(name, src)), s);
                }
                "var_spec" if function(n).is_none() => {
                    if let Some(name) = n.child_by_field_name("name") {
                        let value = n.child_by_field_name("value").and_then(|v| named_children(v).into_iter().next());
                        out.vars.insert((folder, text(name, src)), (fi, n.child_by_field_name("type"), value));
                    }
                }
                _ => {}
            });
        }
        out
    }
}

/// `CartService` for `RegisterCartServiceServer`, given what is around it.
fn between<'s>(name: &'s str, before: &str, after: &str) -> Option<&'s str> {
    name.strip_prefix(before)?.strip_suffix(after).filter(|s| !s.is_empty())
}

/// The package and name a call's function (`pb.NewX`, `NewX`) is written with.
fn callee<'t>(call: Node<'t>, src: &'t str) -> Option<(Option<&'t str>, &'t str)> {
    let f = call.child_by_field_name("function")?;
    match f.kind() {
        "identifier" => Some((None, text(f, src))),
        "selector_expression" => Some((Some(text(f.child_by_field_name("operand")?, src)), text(f.child_by_field_name("field")?, src))),
        _ => None,
    }
}

impl<'t> Cx<'t> {
    /// The service `name` of the generated package `q`, as file `fi` imports it.
    fn service<'p>(&self, protos: &'p Protos, fi: usize, q: Option<&str>, name: &str) -> Option<&'p Service> {
        let hint = match q {
            Some(q) => self.packages.imports[fi].get(q)?.as_str(),
            None => dir(&self.files[fi].rel),
        };
        protos.find(name, hint)
    }

    /// Does the project's own code declare `ty`, as file `fi` names it?
    fn declares(&self, types: &Types, fi: usize, ty: &Ty) -> bool {
        self.folders(types.own.iter().filter(|(_, n)| *n == ty.1).map(|(d, _)| *d), fi, ty.0.as_deref()).next().is_some()
    }

    /// Those of `folders` that `q` means in file `fi`: its own without one.
    fn folders<'x>(&'x self, folders: impl Iterator<Item = &'x str> + 'x, fi: usize, q: Option<&'x str>) -> impl Iterator<Item = &'x str> + 'x {
        folders.filter(move |d| match q {
            None => *d == dir(&self.files[fi].rel),
            Some(q) => self.files.iter().position(|f| dir(&f.rel) == *d).is_some_and(|t| self.packages.reaches(fi, q, t)),
        })
    }

    fn structure<'x>(&self, types: &'x Types<'t>, fi: usize, ty: &Ty) -> Option<(&'t str, &'t str, &'x Struct)> {
        let mut found = types.structs.iter().filter(|((d, n), _)| *n == ty.1 && self.folders([*d].into_iter(), fi, ty.0.as_deref()).next().is_some());
        let ((d, n), s) = found.next()?;
        found.next().is_none().then_some((*d, *n, s))
    }

    /// The type of an expression in file `fi`, and the file that names it so.
    fn type_of(&self, types: &Types<'t>, fi: usize, n: Node<'t>, depth: usize) -> Option<(usize, Ty)> {
        let src = self.src(fi);
        if depth > 6 {
            return None;
        }
        match n.kind() {
            "identifier" => {
                let name = text(n, src);
                // The function around it, then those around that when it is a closure.
                let mut at = n;
                while let Some(f) = function(at) {
                    let lists = [f.child_by_field_name("receiver"), f.child_by_field_name("parameters")];
                    for p in lists.into_iter().flatten().flat_map(named_children).filter(|c| c.kind() == "parameter_declaration") {
                        if p.children_by_field_name("name", &mut p.walk()).any(|x| text(x, src) == name) {
                            return Some((fi, named(p.child_by_field_name("type")?, src)));
                        }
                    }
                    let values = bindings(at, name, src)?;
                    if !values.is_empty() {
                        // Every value it may have must be of one type.
                        let mut found = values.into_iter().map(|v| self.type_of(types, fi, v, depth + 1));
                        let first = found.next()??;
                        return found.all(|t| t.as_ref() == Some(&first)).then_some(first);
                    }
                    let mut declared = None;
                    walk(f, &mut |v| {
                        if v.kind() == "var_spec" && v.child_by_field_name("name").is_some_and(|x| text(x, src) == name) {
                            declared = declared.or(v.child_by_field_name("type"));
                        }
                    });
                    if let Some(t) = declared {
                        return Some((fi, named(t, src)));
                    }
                    at = f;
                }
                let (file, ty, value) = types.vars.get(&(dir(&self.files[fi].rel), name))?;
                match (ty, value) {
                    (Some(t), _) => Some((*file, named(*t, self.src(*file)))),
                    (None, Some(v)) => self.type_of(types, *file, *v, depth + 1),
                    _ => None,
                }
            }
            // A field of a struct of the project: `s.client`.
            "selector_expression" => {
                let (from, base) = self.type_of(types, fi, n.child_by_field_name("operand")?, depth + 1)?;
                let (_, _, s) = self.structure(types, from, &base)?;
                Some((s.file, s.fields.get(text(n.child_by_field_name("field")?, src))?.clone()))
            }
            "unary_expression" => self.type_of(types, fi, n.child_by_field_name("operand")?, depth + 1),
            "parenthesized_expression" => self.type_of(types, fi, named_children(n).into_iter().next()?, depth + 1),
            "composite_literal" => Some((fi, named(n.child_by_field_name("type")?, src))),
            "call_expression" => {
                let (q, name) = callee(n, src)?;
                if q.is_none() && name == "new" {
                    return Some((fi, named(named_children(n.child_by_field_name("arguments")?).into_iter().next()?, src)));
                }
                // What a function of the project says it returns, the first of several.
                if let Some((d, marco_graph::Confidence::High, _)) = self.resolve(fi, n.child_by_field_name("function")?) {
                    let def = &self.defs[d];
                    if !generated(&self.files[def.fi]) {
                        let result = def.node.child_by_field_name("result")?;
                        let result = if result.kind() == "parameter_list" {
                            named_children(result).into_iter().next()?.child_by_field_name("type")?
                        } else {
                            result
                        };
                        return Some((def.fi, named(result, self.src(def.fi))));
                    }
                }
                let service = between(name, "New", "Client")?;
                Some((fi, (q.map(String::from), format!("{service}Client"))))
            }
            _ => None,
        }
    }

    /// The endpoints the project's types serve.
    fn grpc_servers(&self, types: &Types<'t>, protos: &Protos, flow: &mut Flow) {
        // (folder, type) that implements each service.
        let mut found: Vec<(&str, &str, &Service)> = Vec::new();
        for ((folder, name), s) in &types.structs {
            for (q, embed) in &s.embeds {
                let service = between(embed, "Unimplemented", "Server").or_else(|| between(embed, "Unsafe", "Server"));
                found.extend(service.and_then(|x| self.service(protos, s.file, q.as_deref(), x)).map(|s| (*folder, *name, s)));
            }
        }
        // Where a service is registered.
        let mut registered = Vec::new();
        for (fi, f) in self.files.iter().enumerate().filter(|(_, f)| !generated(f)) {
            let src = f.text.as_str();
            walk(f.tree_root(), &mut |n| {
                if n.kind() == "call_expression"
                    && let Some((q, name)) = callee(n, src)
                    && let Some(service) = between(name, "Register", "Server").and_then(|x| self.service(protos, fi, q, x))
                    && let Some(value) = n.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().nth(1))
                {
                    registered.push((fi, n, service));
                    if let Some((from, ty)) = self.type_of(types, fi, value, 0)
                        && let Some((folder, name, _)) = self.structure(types, from, &ty)
                    {
                        found.push((folder, name, service));
                    }
                }
            });
        }
        let mut served = BTreeSet::new();
        for (folder, name, service) in found {
            for (d, def) in self.defs.iter().enumerate() {
                if def.owner.as_deref() == Some(name)
                    && dir(&self.files[def.fi].rel) == folder
                    && let Some(rpc) = service.rpcs.iter().find(|r| r.name == def.name)
                {
                    let id = self.function(flow, d);
                    flow.rpc(service, rpc, loc(&self.files[def.fi], def.node), &id);
                    served.insert(service.full());
                }
            }
        }
        // A service whose implementation was not found still runs where it is registered.
        for (fi, n, service) in registered.into_iter().filter(|(_, _, s)| !served.contains(&s.full())) {
            for rpc in &service.rpcs {
                flow.rpc(service, rpc, loc(&self.files[fi], n), "");
            }
        }
    }

    /// Endpoints and calls. Returns the calls, which are none of the project's own functions.
    pub(super) fn grpc(&self, protos: &Protos, flow: &mut Flow) -> BTreeSet<(usize, usize)> {
        let mut calls = BTreeSet::new();
        if protos.is_empty() {
            return calls;
        }
        let types = Types::new(self.files);
        self.grpc_servers(&types, protos, flow);
        for (d, def) in self.defs.iter().enumerate().filter(|(_, d)| !generated(&self.files[d.fi])) {
            let Some(body) = def.node.child_by_field_name("body") else { continue };
            let (fi, src) = (def.fi, self.src(def.fi));
            walk(body, &mut |n| {
                if n.kind() == "call_expression"
                    && let Some(f) = n.child_by_field_name("function").filter(|f| f.kind() == "selector_expression")
                    && let (Some(object), Some(method)) = (f.child_by_field_name("operand"), f.child_by_field_name("field"))
                    && protos.has(text(method, src))
                    && named_function(n).map(|f| f.id()) == Some(def.node.id())
                    && let Some((from, ty)) = self.type_of(&types, fi, object, 0)
                    && let Some(name) = ty.1.strip_suffix("Client")
                    && !self.declares(&types, from, &ty)
                    && let Some(service) = self.service(protos, from, ty.0.as_deref(), name)
                    && let Some(rpc) = service.rpcs.iter().find(|r| r.name == text(method, src))
                {
                    let caller = self.function(flow, d);
                    flow.rpc_call(&caller, service, rpc, loc(&self.files[fi], method), one_line(text(n, src), 100));
                    calls.insert((fi, n.id()));
                }
            });
        }
        calls
    }
}

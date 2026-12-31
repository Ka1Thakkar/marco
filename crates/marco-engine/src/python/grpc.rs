//! gRPC in Python: classes that extend the servicer generated from a `.proto`
//! file (`class Cart(shop_pb2_grpc.CartServiceServicer)`), and calls through
//! its stub (`shop_pb2_grpc.CartServiceStub(channel)`), kept in a local, a
//! module variable or `self.attr`, or taken as an annotated parameter.

use std::collections::HashMap;

use tree_sitter::Node;

use super::domains::{enclosing, last};
use super::flow::{Cx, Def, fn_id};
use crate::grpc::{Protos, Service};
use crate::lang::Flow;
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

/// Where a name is bound: a function or class (by its node), or a file's module level.
type Place = (usize, Option<usize>);

/// What names hold: the stub's service, or `None` for something else, or for several things.
type Stubs<'p> = HashMap<(Place, String), Option<&'p Service>>;

fn generated(file: &SourceFile) -> bool {
    file.rel.ends_with("_pb2_grpc.py") || file.rel.ends_with("_pb2.py")
}

/// The import statements of a file that bring in `name`, which say what package it is of.
fn imported(file: &SourceFile, name: &str) -> String {
    let src = file.text.as_str();
    let root = name.split('.').next().unwrap_or(name);
    let mut out = String::new();
    walk(file.tree_root(), &mut |n| {
        if matches!(n.kind(), "import_statement" | "import_from_statement") {
            let code = text(n, src);
            if code.split(|c: char| !c.is_alphanumeric() && c != '_').any(|w| w == root) {
                out.push_str(code);
                out.push(' ');
            }
        }
    });
    out
}

/// The names a target gives a value to, not those in `seen[stub]` or `stub.attr`.
fn names<'t>(target: Node<'t>, out: &mut Vec<Node<'t>>) {
    match target.kind() {
        "identifier" => out.push(target),
        "attribute" | "subscript" | "call" => {}
        // `import a.b as c` binds `c`, `import a.b` binds `a`, and `from a import b` only `b`.
        "aliased_import" => target.child_by_field_name("alias").into_iter().for_each(|c| names(c, out)),
        "dotted_name" => out.extend(target.named_child(0)),
        "import_from_statement" => target.children_by_field_name("name", &mut target.walk()).for_each(|c| names(c, out)),
        _ => named_children(target).into_iter().for_each(|c| names(c, out)),
    }
}

/// The service `{name}{suffix}` in `path` (`shop_pb2_grpc.CartServiceStub`) is generated for.
fn service<'p>(protos: &'p Protos, file: &SourceFile, path: &str, suffix: &str) -> Option<&'p Service> {
    let name = last(path).strip_suffix(suffix).filter(|n| !n.is_empty())?;
    let from = format!("{path} {}", imported(file, path));
    // A class of the project's own may end in `Stub` too, and so may another product's.
    protos.find_python(name, &from)
}

fn function(n: Node) -> Option<usize> {
    enclosing(n, "function_definition").map(|f| f.id())
}

impl<'t> Cx<'_, 't> {
    pub(super) fn grpc(&self, protos: &Protos, flow: &mut Flow) {
        if protos.is_empty() {
            return;
        }
        for (c, class) in self.ix.classes.iter().enumerate().filter(|(_, c)| !generated(&self.ix.files[c.fi])) {
            // Its own bases, and those of the project's classes it extends.
            let bases = self.ix.lineage(c).iter().map(|&a| &self.ix.classes[a]).filter(|a| !generated(&self.ix.files[a.fi]));
            for service in bases.flat_map(|a| a.base_paths.iter().filter_map(|b| service(protos, &self.ix.files[a.fi], b, "Servicer"))) {
                for rpc in &service.rpcs {
                    let Some(def) = self.method(c, &rpc.name).filter(|d| !generated(&self.ix.files[d.fi])) else { continue };
                    let id = self.shown(def, flow);
                    flow.rpc(service, rpc, loc(&self.ix.files[class.fi], if def.fi == class.fi { def.node } else { class.body }), &id);
                }
            }
        }
        let stubs = self.stubs(protos);
        for def in self.defs.all.iter().filter(|d| !generated(&self.ix.files[d.fi])) {
            let file = &self.ix.files[def.fi];
            let src = file.text.as_str();
            walk(def.node, &mut |n| {
                if n.kind() == "call"
                    && let Some(f) = n.child_by_field_name("function").filter(|f| f.kind() == "attribute")
                    && let (Some(object), Some(method)) = (f.child_by_field_name("object"), f.child_by_field_name("attribute"))
                    && protos.has(text(method, src))
                    && function(n) == Some(def.node.id())
                    && let Some(service) = self.stub(protos, &stubs, def, object)
                    && let Some(rpc) = service.rpcs.iter().find(|r| r.name == text(method, src))
                {
                    let caller = self.shown(def, flow);
                    flow.rpc_call(&caller, service, rpc, loc(file, n), one_line(text(n, src), 100));
                }
            });
        }
    }

    fn shown(&self, def: &Def<'t>, flow: &mut Flow) -> String {
        let file = &self.ix.files[def.fi];
        let id = fn_id(file, def);
        flow.function(&id, &self.display(def), loc(file, def.node));
        id
    }

    /// The names that hold a stub, in functions, on classes and in modules.
    fn stubs<'p>(&self, protos: &'p Protos) -> Stubs<'p> {
        let mut out = Stubs::new();
        for (fi, file) in self.ix.files.iter().enumerate().filter(|(_, f)| !generated(f) && f.text.contains("_pb2_grpc")) {
            let src = file.text.as_str();
            walk(file.tree_root(), &mut |n| {
                // Names that loops, `with .. as`, `except .. as`, `:=`, unpacking, `case`,
                // imports and `def` bind hold something else.
                let bound = match n.kind() {
                    "for_statement" | "for_in_clause" => n.child_by_field_name("left"),
                    "as_pattern" => n.child_by_field_name("alias"),
                    "named_expression" => n.child_by_field_name("name"),
                    "assignment" => n.child_by_field_name("left").filter(|l| l.kind() != "identifier"),
                    "case_pattern" | "import_statement" | "import_from_statement" => Some(n),
                    "function_definition" => n.child_by_field_name("name"),
                    _ => None,
                };
                if let Some(bound) = bound {
                    let place = function(n).or_else(|| enclosing(n, "class_definition").map(|c| c.id()));
                    let mut found = Vec::new();
                    names(bound, &mut found);
                    out.extend(found.into_iter().map(|x| (((fi, place), text(x, src).to_string()), None)));
                }
                let (Some(left), Some(right)) = (n.child_by_field_name("left"), n.child_by_field_name("right")) else { return };
                if n.kind() != "assignment" {
                    return;
                }
                let made = (right.kind() == "call")
                    .then(|| right.child_by_field_name("function"))
                    .flatten()
                    .and_then(|f| service(protos, file, text(f, src), "Stub"));
                let place = match left.kind() {
                    "identifier" => function(n).or_else(|| enclosing(n, "class_definition").map(|c| c.id())),
                    "attribute" if text(left, src).starts_with("self.") => enclosing(n, "class_definition").map(|c| c.id()),
                    _ => return,
                };
                let full = |s: Option<&Service>| s.map(Service::full);
                out.entry(((fi, place), text(left, src).trim_start_matches("self.").to_string()))
                    .and_modify(|s| {
                        // `stub = None` first is only a declaration.
                        if right.kind() != "none" && full(*s) != full(made) {
                            *s = None;
                        }
                    })
                    .or_insert(made);
            });
        }
        out
    }

    /// The service an expression is a stub of.
    fn stub<'p>(&self, protos: &'p Protos, stubs: &Stubs<'p>, def: &Def<'t>, n: Node) -> Option<&'p Service> {
        let (fi, src) = (def.fi, self.src(def.fi));
        let file = &self.ix.files[fi];
        match n.kind() {
            "call" => service(protos, file, text(n.child_by_field_name("function")?, src), "Stub"),
            "identifier" => {
                let name = text(n, src).to_string();
                // The function around it, lambdas and the functions around that included.
                let mut at = n.parent();
                while let Some(f) = at {
                    if matches!(f.kind(), "function_definition" | "lambda") {
                        if let Some(s) = stubs.get(&((fi, Some(f.id())), name.clone())) {
                            return *s;
                        }
                        for p in f.child_by_field_name("parameters").map(named_children).unwrap_or_default() {
                            let own = p.child_by_field_name("name").or_else(|| named_children(p).into_iter().next()).unwrap_or(p);
                            if text(own, src) == name {
                                return service(protos, file, text(p.child_by_field_name("type")?, src), "Stub");
                            }
                        }
                    }
                    at = f.parent();
                }
                *stubs.get(&((fi, None), name))?
            }
            "attribute" => {
                let attr = text(n, src).strip_prefix("self.")?.to_string();
                self.ix.lineage(def.class?).iter().find_map(|&c| {
                    let class = &self.ix.classes[c];
                    *stubs.get(&((class.fi, class.body.parent().map(|p| p.id())), attr.clone()))?
                })
            }
            _ => None,
        }
    }
}

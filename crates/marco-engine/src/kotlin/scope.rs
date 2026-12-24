//! What Kotlin names mean where they are written: packages, imports and
//! nested classes, and the locals and parameters of a function. Shared by the
//! state reader (`domains.rs`) and the call reader (`calls.rs`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tree_sitter::Node;

use super::flow::{CLASSES, child, name_of, route_name};
use crate::source::SourceFile;
use crate::syntax::{named_children, text, walk};

/// What names mean in a file.
pub(super) struct Scope {
    pub package: String,
    /// The name an import gives (its alias if it has one) and what it stands for.
    pub imports: Vec<(String, String)>,
    pub stars: Vec<String>,
}

impl Scope {
    pub fn of(file: &SourceFile) -> Scope {
        let src = file.text.as_str();
        let mut scope = Scope { package: String::new(), imports: Vec::new(), stars: Vec::new() };
        for n in named_children(file.tree_root()) {
            match n.kind() {
                "package_header" => scope.package = child(n, "identifier").map(|i| path(i, src)).unwrap_or_default(),
                "import_list" => {
                    for i in named_children(n) {
                        let Some(full) = child(i, "identifier").map(|p| path(p, src)) else { continue };
                        if child(i, "wildcard_import").is_some() {
                            scope.stars.push(full);
                        } else {
                            let alias = child(i, "import_alias").and_then(|a| child(a, "type_identifier")).map(|a| text(a, src).to_string());
                            let name = alias.unwrap_or_else(|| last(&full).to_string());
                            scope.imports.push((name, full));
                        }
                    }
                }
                _ => {}
            }
        }
        scope
    }
}

/// Source text without the spaces and line breaks a long chain may hold.
pub(super) fn path(n: Node, src: &str) -> String {
    text(n, src).split_whitespace().collect()
}

pub(super) fn last(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

pub(super) fn dotted(prefix: &str, name: &str) -> String {
    if prefix.is_empty() { name.to_string() } else { format!("{prefix}.{name}") }
}

/// What a name is bound to inside a function.
#[derive(Clone, Copy)]
pub(super) enum Local<'t> {
    /// A `val` and its initializer; with an index, one part of `val (a, b) = ...`.
    Init(Node<'t>, Option<usize>),
    /// A parameter: its function and place in the list.
    Param(Node<'t>, usize),
    /// The only parameter of a lambda.
    Lambda(Node<'t>),
    /// Anything else, with the node that binds it: a `var`, a loop variable,
    /// one of several lambda parameters.
    Other(Node<'t>),
}

/// The locals of a block: each declaration, and which part of `val (a, b)` the name is.
pub(super) type Block<'t> = HashMap<&'t str, Vec<(Node<'t>, Option<usize>)>>;

/// The parsed files, and what a name in them is bound to.
pub(super) struct Code<'t> {
    pub files: &'t [SourceFile],
    pub scopes: Vec<Scope>,
    /// Blocks already read, by file and node.
    blocks: RefCell<HashMap<(usize, usize), Rc<Block<'t>>>>,
}

impl<'t> Code<'t> {
    pub fn new(files: &'t [SourceFile]) -> Self {
        Code { files, scopes: files.iter().map(Scope::of).collect(), blocks: RefCell::default() }
    }

    pub fn src(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    /// `shop.Order` for the class `n` is, or is in. A companion's members are its class's.
    pub fn qualified(&self, fi: usize, n: Node) -> String {
        let mut names = Vec::new();
        let mut cur = Some(n);
        while let Some(p) = cur {
            if CLASSES.contains(&p.kind()) {
                names.push(name_of(p, self.src(fi)));
            }
            cur = p.parent();
        }
        names.push(&self.scopes[fi].package);
        names.reverse();
        names.into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(".")
    }

    /// What `name` (`Status`, `Order.Status`, `Status.PAID`) stands for at `at`.
    pub fn lookup<T>(&self, fi: usize, at: Node, name: &str, get: impl Fn(&str) -> Option<T>) -> Option<T> {
        let mut cur = Some(at);
        while let Some(p) = cur {
            if CLASSES.contains(&p.kind())
                && let Some(v) = get(&dotted(&self.qualified(fi, p), name))
            {
                return Some(v);
            }
            cur = p.parent();
        }
        let scope = &self.scopes[fi];
        let (first, rest) = name.split_once('.').map_or((name, None), |(a, b)| (a, Some(b)));
        if let Some((_, full)) = scope.imports.iter().find(|(n, _)| n == first) {
            return get(&rest.map_or_else(|| full.clone(), |r| dotted(full, r)));
        }
        std::iter::once(&scope.package).chain(&scope.stars).find_map(|p| get(&dotted(p, name))).or_else(|| get(name))
    }

    /// The locals a block declares, by name and in order.
    pub fn block(&self, fi: usize, statements: Node<'t>) -> Rc<Block<'t>> {
        let key = (fi, statements.id());
        if let Some(b) = self.blocks.borrow().get(&key) {
            return b.clone();
        }
        let src = self.src(fi);
        let mut block = Block::new();
        for s in named_children(statements).into_iter().filter(|s| s.kind() == "property_declaration") {
            let mut add = |v: Node, part| {
                if let Some(name) = child(v, "simple_identifier") {
                    block.entry(text(name, src)).or_default().push((s, part));
                }
            };
            if let Some(v) = child(s, "variable_declaration") {
                add(v, None);
            }
            for (i, v) in child(s, "multi_variable_declaration").map(named_children).unwrap_or_default().into_iter().enumerate() {
                add(v, Some(i));
            }
        }
        let block = Rc::new(block);
        self.blocks.borrow_mut().insert(key, block.clone());
        block
    }

    /// The same, with the id of the node that binds it: two locals of one name differ.
    pub fn bound(&self, fi: usize, at: Node<'t>, name: &str) -> Option<(usize, Local<'t>)> {
        let src = self.src(fi);
        let named = |n: Node| child(n, "simple_identifier").is_some_and(|s| text(s, src) == name);
        let mut cur = at;
        while let Some(p) = cur.parent() {
            match p.kind() {
                "statements" => {
                    let block = self.block(fi, p);
                    let before = block.get(name).and_then(|all| all.iter().rfind(|(s, _)| s.end_byte() <= cur.start_byte()));
                    if let Some((s, part)) = before {
                        let fixed = child(*s, "binding_pattern_kind").is_some_and(|k| text(k, src) == "val");
                        let init = declared_value(*s).filter(|_| fixed);
                        return Some((s.id(), init.map_or(Local::Other(*s), |i| Local::Init(i, *part))));
                    }
                }
                "lambda_literal" => {
                    let params = child(p, "lambda_parameters").map(named_children).unwrap_or_default();
                    if params.iter().any(|v| named(*v) || named_children(*v).into_iter().any(named)) {
                        return Some((p.id(), if params.len() == 1 && named(params[0]) { Local::Lambda(p) } else { Local::Other(p) }));
                    }
                }
                "when_expression" => {
                    if let Some(s) = child(p, "when_subject")
                        && s.id() != cur.id()
                        && child(s, "variable_declaration").is_some_and(named)
                    {
                        return named_children(s).last().map(|v| (s.id(), Local::Init(*v, None)));
                    }
                }
                "for_statement" => {
                    let each = |v: Node| match v.kind() {
                        "variable_declaration" => named(v),
                        "multi_variable_declaration" => named_children(v).into_iter().any(named),
                        _ => false,
                    };
                    if named_children(p).into_iter().any(each) {
                        return Some((p.id(), Local::Other(p)));
                    }
                }
                "catch_block" if named(p) => return Some((p.id(), Local::Other(p))),
                "function_declaration" | "anonymous_function" | "secondary_constructor" => {
                    let params = child(p, "function_value_parameters").map(named_children).unwrap_or_default();
                    if let Some((i, v)) = params.into_iter().filter(|v| v.kind() == "parameter").enumerate().find(|(_, v)| named(*v)) {
                        return Some((v.id(), if p.kind() == "function_declaration" { Local::Param(p, i) } else { Local::Other(v) }));
                    }
                }
                k if CLASSES.contains(&k) => return None,
                _ => {}
            }
            cur = p;
        }
        None
    }
}

/// A function given by name, and what it is taken from: `::pay`, `Order::pay`, `this::pay`.
pub(super) fn reference<'t, 's>(n: Node<'t>, src: &'s str) -> Option<(&'s str, Option<Node<'t>>)> {
    match n.kind() {
        "callable_reference" => Some((text(child(n, "simple_identifier")?, src), child(n, "type_identifier"))),
        "navigation_expression" => {
            let suffix = child(n, "navigation_suffix").filter(|s| text(*s, src).starts_with("::"))?;
            Some((text(child(suffix, "simple_identifier")?, src), n.named_child(0)))
        }
        _ => None,
    }
}

/// The function a reference names, and whether it is this object's.
pub(super) fn referred<'s>(n: Node, src: &'s str) -> Option<(&'s str, bool)> {
    reference(n, src).map(|(f, on)| (f, on.is_some_and(|o| o.kind() == "this_expression")))
}

pub(super) fn is_type(n: &Node) -> bool {
    matches!(n.kind(), "user_type" | "nullable_type" | "function_type" | "parenthesized_type")
}

pub(super) fn function_of(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if p.kind() == "function_declaration" {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

/// The name after the last dot of `order.status`, `order?.status`.
pub(super) fn member<'s>(n: Node, src: &'s str) -> Option<&'s str> {
    child(n, "navigation_suffix").and_then(|s| child(s, "simple_identifier")).map(|s| text(s, src))
}

/// A type without nullability or type arguments: `Order.Status`.
pub(super) fn bare(ty: Node, src: &str) -> String {
    let t = path(ty, src);
    t.split('<').next().unwrap_or("").trim_matches(|c| matches!(c, '?' | '(' | ')')).to_string()
}

/// The call a lambda is given to.
pub(super) fn called(lambda: Node) -> Option<Node> {
    let mut cur = lambda.parent();
    while let Some(p) = cur.filter(|p| matches!(p.kind(), "annotated_lambda" | "call_suffix" | "value_arguments" | "value_argument")) {
        cur = p.parent();
    }
    cur.filter(|p| p.kind() == "call_expression")
}

/// A property's value: its initializer, or the call it is delegated to.
pub(super) fn declared_value(n: Node) -> Option<Node> {
    let parts = named_children(n);
    let at = parts.iter().position(|c| matches!(c.kind(), "variable_declaration" | "multi_variable_declaration"))?;
    let v = parts.get(at + 1).filter(|v| !matches!(v.kind(), "getter" | "setter"))?;
    if v.kind() == "property_delegate" { v.named_child(0) } else { Some(*v) }
}

/// The name, type and default of a property or constructor parameter.
pub(super) fn declared<'t, 's>(n: Node<'t>, src: &'s str) -> Option<(&'s str, Option<Node<'t>>, Option<Node<'t>>)> {
    if n.kind() == "class_parameter" {
        let parts = named_children(n);
        let at = parts.iter().position(is_type)?;
        return Some((text(child(n, "simple_identifier")?, src), Some(parts[at]), parts.get(at + 1).copied()));
    }
    let v = child(n, "variable_declaration")?;
    Some((text(child(v, "simple_identifier")?, src), named_children(v).into_iter().find(is_type), declared_value(n)))
}

/// Has a declaration this modifier?
pub(super) fn marked(n: Node, word: &str, src: &str) -> bool {
    child(n, "modifiers").is_some_and(|m| text(m, src).split_whitespace().any(|w| w == word))
}

pub(super) fn private(n: Node, src: &str) -> bool {
    marked(n, "private", src)
}

/// The parameters of a function, without their modifiers and defaults.
pub(super) fn parameters(f: Node) -> Vec<Node> {
    let all = child(f, "function_value_parameters").map(named_children).unwrap_or_default();
    all.into_iter().filter(|p| p.kind() == "parameter").collect()
}

pub(super) fn class_of(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if CLASSES.contains(&p.kind()) {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

/// What an `object : Handler { }` is called: the type it is one of.
fn literal_name(literal: Node, src: &str) -> String {
    let of = child(literal, "delegation_specifier").map(|d| child(d, "constructor_invocation").unwrap_or(d));
    of.and_then(|d| child(d, "user_type")).map_or_else(|| "object".into(), |t| last(&bare(t, src)).to_string())
}

/// How many objects of the same name come before one in the function or property it is in.
fn earlier(literal: Node, name: &str, src: &str) -> usize {
    fn around(n: Node) -> Option<Node> {
        let mut cur = n.parent();
        while let Some(p) = cur {
            let local = p.kind() == "property_declaration" && p.parent().is_some_and(|b| b.kind() == "statements");
            if !local && matches!(p.kind(), "function_declaration" | "property_declaration" | "object_literal") || CLASSES.contains(&p.kind()) {
                return Some(p);
            }
            cur = p.parent();
        }
        None
    }
    let Some(place) = around(literal) else { return 0 };
    let mut count = 0;
    walk(place, &mut |n| {
        let before = n.kind() == "object_literal" && n.start_byte() < literal.start_byte();
        count += usize::from(before && around(n).is_some_and(|p| p.id() == place.id()) && literal_name(n, src) == name);
    });
    count
}

/// Where a function or class is declared, as the names around it: the classes,
/// the functions and properties that hold a local one or an `object : Handler { }`,
/// and the type an extension function extends. Two functions of one name in a
/// file are told apart by it.
pub(super) fn owner_of(decl: Node, src: &str) -> Option<String> {
    let extended = |f: Node| child(f, "receiver_type").map(|r| path(r, src).trim_end_matches('?').to_string());
    let mut names: Vec<String> = extended(decl).into_iter().collect();
    let mut cur = decl.parent();
    while let Some(p) = cur {
        match p.kind() {
            "function_declaration" => {
                names.push(name_of(p, src).to_string());
                names.extend(extended(p));
            }
            "property_declaration" if p.parent().is_none_or(|b| b.kind() != "statements") => {
                names.extend(declared(p, src).map(|(n, _, _)| n.to_string()));
            }
            "object_literal" => {
                let name = literal_name(p, src);
                let at = earlier(p, &name, src);
                names.push(if at == 0 { name } else { format!("{name}#{}", at + 1) });
            }
            k if CLASSES.contains(&k) => names.push(name_of(p, src).to_string()),
            _ => {}
        }
        cur = p.parent();
    }
    names.reverse();
    (!names.is_empty()).then(|| names.join("."))
}

/// A class with the names around it: `Order.Line`.
pub(super) fn class_path(class: Node, src: &str) -> String {
    dotted(&owner_of(class, src).unwrap_or_default(), name_of(class, src))
}

/// The function a node is in, and where that is declared; for a Ktor route's
/// handler `POST /orders` and the function that declares the route.
pub(super) fn trigger_of(n: Node, src: &str) -> (String, Option<String>) {
    let mut cur = n.parent();
    let mut property = None;
    while let Some(p) = cur {
        match p.kind() {
            // Each Ktor route is a handler of its own, not the function that declares them all.
            "call_expression" if let Some(route) = route_name(p, src) => {
                return (route, function_of(p).map(|f| name_of(f, src).to_string()));
            }
            "function_declaration" => return (name_of(p, src).to_string(), owner_of(p, src)),
            "secondary_constructor" | "anonymous_initializer" => {
                return (format!("new {}", class_of(p).map(|c| name_of(c, src)).unwrap_or("")), owner_of(p, src));
            }
            "property_declaration" => property = declared(p, src).map(|(n, _, _)| n.to_string()).or(property),
            k if CLASSES.contains(&k) => {
                return (property.unwrap_or_else(|| format!("new {}", name_of(p, src))), Some(class_path(p, src)));
            }
            _ => {}
        }
        cur = p.parent();
    }
    (property.unwrap_or_else(|| "?".into()), None)
}

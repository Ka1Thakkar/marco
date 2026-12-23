//! Calls between Kotlin functions, so an endpoint leads to the writes and
//! requests behind it.
//!
//! A call resolves by the type of its receiver, where the code states it: a
//! declared type, a constructor call, what a function returns, an element of a
//! `List<Order>`, the `it` of a scope function. The receiver's class gives the
//! function, or a class it extends; an interface gives the classes that
//! implement it. Extension functions count when they are in scope and extend
//! that type. A call without a receiver is looked up as Kotlin does: local
//! functions, the objects that are `this` there, then the package and the
//! imports. Anything else stays unresolved; nothing is guessed by name.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use marco_graph::Confidence;
use tree_sitter::Node;

use super::domains::exits;
use super::flow::{CLASSES, Call, caller, child, name_of};
use super::scope::{Code, Local, called, class_of, declared, dotted, last, member, trigger_of};
use crate::java::service;
use crate::lang::{Flow, fn_id};
use crate::source::SourceFile;
use crate::syntax::{children, loc, named_children, text, walk};

/// A call that could run more functions than this says too little.
const MAX_TARGETS: usize = 3;
const MAX_DEPTH: usize = 40;

const AS_THIS: [&str; 3] = ["apply", "run", "with"];
const AS_IT: [&str; 4] = ["let", "also", "takeIf", "takeUnless"];
/// What gives back the object or the kind of container it is called on.
const SAME: [&str; 30] = [
    "asFlow",
    "asReversed",
    "asSequence",
    "catch",
    "distinct",
    "distinctBy",
    "distinctUntilChanged",
    "drop",
    "dropLast",
    "filter",
    "filterNot",
    "filterNotNull",
    "flowOn",
    "ifEmpty",
    "minus",
    "onEach",
    "onFailure",
    "onLeft",
    "onRight",
    "onSuccess",
    "plus",
    "reversed",
    "sorted",
    "sortedBy",
    "sortedByDescending",
    "sortedWith",
    "take",
    "toList",
    "toMutableList",
    "toSet",
];
/// What takes the one value, or one of the values, out of a container.
const ELEMENT: [&str; 32] = [
    "await",
    "awaitSingle",
    "awaitSingleOrNull",
    "bind",
    "block",
    "elementAt",
    "find",
    "findLast",
    "first",
    "firstOrNull",
    "get",
    "getOrDefault",
    "getOrElse",
    "getOrNull",
    "getOrThrow",
    "getValue",
    "last",
    "lastOrNull",
    "maxBy",
    "maxByOrNull",
    "minBy",
    "minByOrNull",
    "orElse",
    "orElseGet",
    "orElseThrow",
    "orNull",
    "random",
    "removeFirst",
    "removeLast",
    "single",
    "singleOrNull",
    "toNullable",
];
/// What gives the value of the block it runs.
const BLOCK: [&str; 13] = [
    "coroutineScope",
    "inTransaction",
    "lazy",
    "run",
    "runBlocking",
    "supervisorScope",
    "synchronized",
    "transaction",
    "use",
    "with",
    "withContext",
    "withLock",
    "withTransaction",
];
const LISTS: [&str; 10] =
    ["listOf", "listOfNotNull", "setOf", "mutableListOf", "mutableSetOf", "sequenceOf", "flowOf", "arrayOf", "MutableStateFlow", "mutableStateOf"];
/// One is another where an extension function is concerned.
const ITERABLES: [&str; 8] = ["Iterable", "Collection", "List", "Set", "MutableList", "MutableSet", "MutableCollection", "MutableIterable"];
/// Their last type argument is only half of what a lambda is given.
const PAIRED: [&str; 5] = ["Map", "MutableMap", "Pair", "Triple", "HashMap"];

/// A type as far as the code states it: one of the project's classes, or the name of another.
#[derive(Clone, Debug)]
struct Type {
    class: Option<usize>,
    name: String,
    args: Vec<Option<Type>>,
}

impl Type {
    fn of(class: usize, name: &str) -> Type {
        Type { class: Some(class), name: name.into(), args: Vec::new() }
    }

    fn holding(name: &str, args: Vec<Option<Type>>) -> Type {
        Type { class: None, name: name.into(), args }
    }

    /// What a container of another library holds: `Order` of `List<Order>`, `Either<Error, Order>`.
    fn element(&self) -> Option<Type> {
        self.args.last().filter(|_| self.class.is_none())?.clone()
    }
}

struct Class<'t> {
    fi: usize,
    node: Node<'t>,
    name: &'t str,
    interface: bool,
    /// Its functions by name, its companion's too.
    functions: HashMap<&'t str, Vec<Node<'t>>>,
    /// It has an `init` block or a constructor with a body.
    runs: bool,
    supers: Vec<Type>,
}

/// The functions a call can run, and whether that is certain.
#[derive(Default)]
struct Found<'t> {
    functions: Vec<(usize, Node<'t>)>,
    /// An object that is `this` where the call is may have the function instead.
    unsure: bool,
}

/// How a function is called: the arguments given, `None` for a reference (`::pay`).
type Given<'a, 't> = Option<&'a Call<'t>>;

struct Calls<'t> {
    code: Code<'t>,
    classes: Vec<Class<'t>>,
    /// Class node (file, id) → index.
    index: HashMap<(usize, usize), usize>,
    by_name: HashMap<String, Vec<usize>>,
    /// Class → the classes that extend or implement it.
    subs: Vec<Vec<usize>>,
    /// Top-level functions, extensions included, by qualified name.
    functions: HashMap<String, Vec<(usize, Node<'t>)>>,
    /// Top-level properties and type aliases by qualified name.
    properties: HashMap<String, Vec<(usize, Node<'t>)>>,
    aliases: HashMap<String, Vec<(usize, Node<'t>)>>,
    /// The names of functions declared inside another one.
    local: HashSet<&'t str>,
    types: RefCell<HashMap<(usize, usize), Option<Type>>>,
    /// What the early exits of a block say about types, by file and node.
    checked: RefCell<HashMap<(usize, usize), Checks<'t>>>,
}

/// From this byte on, the expression (as text) is of the type written at the node.
type Check<'t> = (usize, String, Node<'t>);
type Checks<'t> = Rc<Vec<Check<'t>>>;

fn is_type(n: &Node) -> bool {
    matches!(n.kind(), "user_type" | "nullable_type" | "function_type" | "parenthesized_type")
}

fn parameters(f: Node) -> Vec<Node> {
    child(f, "function_value_parameters").map(named_children).unwrap_or_default()
}

/// What a function says it returns: the type after its parameters.
fn returns(f: Node) -> Option<Node> {
    named_children(f).into_iter().skip_while(|c| c.kind() != "function_value_parameters").find(is_type)
}

/// Can the function be called with these arguments?
fn fits(f: Node, call: Given, src: &str) -> bool {
    let Some(call) = call else { return true };
    let parts = parameters(f);
    let mut names = Vec::new();
    let mut needed = 0;
    let mut many = false;
    for (i, p) in parts.iter().enumerate().filter(|(_, p)| p.kind() == "parameter") {
        names.push(child(*p, "simple_identifier").map(|s| text(s, src)).unwrap_or(""));
        let vararg = i > 0 && parts[i - 1].kind() == "parameter_modifiers" && text(parts[i - 1], src).contains("vararg");
        let default = parts.get(i + 1).is_some_and(|d| !matches!(d.kind(), "parameter" | "parameter_modifiers") && !d.kind().contains("comment"));
        many |= vararg;
        needed += usize::from(!vararg && !default);
    }
    let given = call.args.len() + usize::from(call.lambda.is_some());
    given >= needed && (many || given <= names.len()) && call.args.iter().filter_map(|(k, _)| k.as_deref()).all(|k| names.contains(&k))
}

fn type_parameters<'s>(n: Node, src: &'s str) -> Vec<&'s str> {
    let all = child(n, "type_parameters").map(named_children).unwrap_or_default();
    all.into_iter().filter_map(|p| child(p, "type_identifier")).map(|t| text(t, src)).collect()
}

/// `T` replaced by what it stands for.
fn filled(t: Type, names: &[&str], args: &[Option<Type>]) -> Option<Type> {
    if t.class.is_none()
        && let Some(i) = names.iter().position(|n| *n == t.name)
    {
        return args.get(i).cloned().flatten();
    }
    let inner = t.args.into_iter().map(|a| a.and_then(|a| filled(a, names, args))).collect();
    Some(Type { args: inner, ..t })
}

impl<'t> Calls<'t> {
    fn new(files: &'t [SourceFile]) -> Self {
        let mut c = Calls {
            code: Code::new(files),
            classes: Vec::new(),
            index: HashMap::new(),
            by_name: HashMap::new(),
            subs: Vec::new(),
            functions: HashMap::new(),
            properties: HashMap::new(),
            aliases: HashMap::new(),
            local: HashSet::new(),
            types: RefCell::default(),
            checked: RefCell::default(),
        };
        for (fi, file) in files.iter().enumerate() {
            let src = c.src(fi);
            let package = c.code.scopes[fi].package.clone();
            for n in named_children(file.tree_root()) {
                let (map, name) = match n.kind() {
                    "function_declaration" => (&mut c.functions, name_of(n, src)),
                    "property_declaration" => (&mut c.properties, declared(n, src).map(|d| d.0).unwrap_or("")),
                    "type_alias" => (&mut c.aliases, child(n, "type_identifier").map(|t| text(t, src)).unwrap_or("")),
                    _ => continue,
                };
                map.entry(dotted(&package, name)).or_default().push((fi, n));
            }
            walk(file.tree_root(), &mut |n| {
                if n.kind() == "function_declaration" && n.parent().is_some_and(|p| p.kind() == "statements") {
                    c.local.insert(name_of(n, src));
                }
                if !CLASSES.contains(&n.kind()) {
                    return;
                }
                let i = c.classes.len();
                c.index.insert((fi, n.id()), i);
                c.by_name.entry(c.code.qualified(fi, n)).or_default().push(i);
                let mut functions: HashMap<&str, Vec<Node>> = HashMap::new();
                let mut runs = false;
                for m in members(n) {
                    match m.kind() {
                        "function_declaration" => functions.entry(name_of(m, src)).or_default().push(m),
                        "anonymous_initializer" | "secondary_constructor" => runs = true,
                        _ => {}
                    }
                }
                let interface = children(n).iter().any(|c| c.kind() == "interface");
                c.classes.push(Class { fi, node: n, name: name_of(n, src), interface, functions, runs, supers: Vec::new() });
            });
        }
        c.subs = vec![Vec::new(); c.classes.len()];
        for i in 0..c.classes.len() {
            let (fi, node) = (c.classes[i].fi, c.classes[i].node);
            let supers: Vec<Type> = named_children(node)
                .into_iter()
                .filter(|s| s.kind() == "delegation_specifier")
                .filter_map(|s| s.named_child(0))
                .filter_map(|s| if s.kind() == "user_type" { Some(s) } else { child(s, "user_type") })
                .filter_map(|t| c.written(fi, t, 0))
                .collect();
            for s in supers.iter().filter_map(|s| s.class).filter(|s| *s != i) {
                c.subs[s].push(i);
            }
            c.classes[i].supers = supers;
        }
        c
    }

    fn src(&self, fi: usize) -> &'t str {
        self.code.src(fi)
    }

    /// Of several declarations of one name, the one in this file's service.
    fn mine<T: Copy>(&self, fi: usize, all: &[T], file: impl Fn(T) -> usize) -> Option<T> {
        if let [one] = all {
            return Some(*one);
        }
        let here = service(&self.code.files[fi].rel);
        let mut own = all.iter().filter(|x| service(&self.code.files[file(**x)].rel) == here);
        let one = own.next()?;
        own.next().is_none().then_some(*one)
    }

    fn class(&self, fi: usize, at: Node, name: &str) -> Option<usize> {
        let found = self.code.lookup(fi, at, name, |q| self.by_name.get(q))?;
        self.mine(fi, found, |i| self.classes[i].fi)
    }

    fn class_type(&self, fi: usize, at: Node, name: &str) -> Option<Type> {
        self.class(fi, at, name).map(|i| Type::of(i, self.classes[i].name))
    }

    /// The type a type expression names.
    fn written(&self, fi: usize, n: Node<'t>, depth: usize) -> Option<Type> {
        let src = self.src(fi);
        match n.kind() {
            "nullable_type" | "parenthesized_type" => named_children(n).into_iter().find(is_type).and_then(|t| self.written(fi, t, depth)),
            "function_type" => Some(Type::holding("->", vec![named_children(n).into_iter().rfind(is_type).and_then(|t| self.written(fi, t, depth))])),
            "user_type" => {
                let parts: Vec<&str> = named_children(n).into_iter().filter(|c| c.kind() == "type_identifier").map(|c| text(c, src)).collect();
                let name = parts.join(".");
                let args = child(n, "type_arguments").map(|a| self.arguments(fi, a, depth)).unwrap_or_default();
                if let Some(class) = self.class(fi, n, &name) {
                    return Some(Type { class: Some(class), name: self.classes[class].name.into(), args });
                }
                if depth < 4
                    && let Some(all) = self.code.lookup(fi, n, &name, |q| self.aliases.get(q))
                    && let Some((afi, alias)) = self.mine(fi, all, |a| a.0)
                {
                    let names = type_parameters(alias, self.src(afi));
                    let meant = named_children(alias).into_iter().find(is_type).and_then(|t| self.written(afi, t, depth + 1))?;
                    return filled(meant, &names, &args);
                }
                Some(Type::holding(last(&name), args))
            }
            _ => None,
        }
    }

    fn arguments(&self, fi: usize, n: Node<'t>, depth: usize) -> Vec<Option<Type>> {
        named_children(n).into_iter().map(|p| named_children(p).into_iter().find(is_type).and_then(|t| self.written(fi, t, depth))).collect()
    }

    /// The type and everything it extends, nearest first, each with its type arguments.
    fn up(&self, t: &Type) -> Vec<Type> {
        let mut out = vec![t.clone()];
        let mut seen: HashSet<usize> = t.class.into_iter().collect();
        let mut i = 0;
        while i < out.len() {
            if let Some(c) = out[i].class.map(|c| &self.classes[c]) {
                let names = type_parameters(c.node, self.src(c.fi));
                let args = out[i].args.clone();
                for s in &c.supers {
                    if s.class.is_none_or(|s| seen.insert(s)) {
                        out.extend(filled(s.clone(), &names, &args));
                    }
                }
            }
            i += 1;
        }
        out
    }

    /// A type written in a class, as an object of type `on` has it: `T` is what `on` gives for it.
    fn seen_from(&self, on: &Type, t: Type) -> Option<Type> {
        let Some(c) = on.class.map(|c| &self.classes[c]) else { return Some(t) };
        filled(t, &type_parameters(c.node, self.src(c.fi)), &on.args)
    }

    /// The container of another library that a type is: `List<Order>` for `class Orders : List<Order> by all`.
    fn container(&self, t: &Type) -> Option<Type> {
        if t.class.is_none() {
            return Some(t.clone());
        }
        self.up(t).into_iter().find(|u| u.class.is_none() && ITERABLES.contains(&u.name.as_str()))
    }

    fn element(&self, t: &Type) -> Option<Type> {
        self.container(t)?.element()
    }

    /// The types that checks around a node, or early exits before it, give an
    /// expression: `when (order) { is Paid -> order.ship() }`, `if (order !is Paid) return`.
    fn narrowed(&self, fi: usize, at: Node<'t>, what: &str) -> Option<Type> {
        let src = self.src(fi);
        let root = what.split(['.', '?', '!']).next().unwrap_or(what);
        let mut cur = at;
        while let Some(p) = cur.parent() {
            let mut found = Vec::new();
            match p.kind() {
                "when_entry" if cur.kind() == "control_structure_body" => {
                    let conditions: Vec<Node> =
                        named_children(p).into_iter().filter(|c| c.kind() == "when_condition").filter_map(|c| c.named_child(0)).collect();
                    let subject = p.parent().and_then(|w| child(w, "when_subject"));
                    if let ([one], subject) = (conditions.as_slice(), subject) {
                        match subject {
                            Some(s) if one.kind() == "type_test" && !negated(*one) => {
                                let parts = named_children(s);
                                let name = parts.first().map(|v| plain(*v, src)).unwrap_or_default();
                                let value = parts.last().map(|v| plain(*v, src)).unwrap_or_default();
                                found.extend(named_children(*one).into_iter().find(is_type).filter(|_| name == what || value == what));
                            }
                            None => tests(*one, true, src, &mut |on, t| found.extend((on == what).then_some(t))),
                            _ => {}
                        }
                    }
                }
                "if_expression" => {
                    let condition = p.child_by_field_name("condition");
                    let holds = p.child_by_field_name("consequence").is_some_and(|c| c.id() == cur.id());
                    if let Some(c) = condition.filter(|c| c.id() != cur.id()) {
                        tests(c, holds, src, &mut |on, t| found.extend((on == what).then_some(t)));
                    }
                }
                "conjunction_expression" => {
                    if let Some(left) = p.named_child(0).filter(|l| l.id() != cur.id()) {
                        tests(left, true, src, &mut |on, t| found.extend((on == what).then_some(t)));
                    }
                }
                "statements" => {
                    let checks = self.checks(fi, p);
                    found.extend(checks.iter().filter(|(from, on, _)| *from <= cur.start_byte() && on == what).map(|c| c.2));
                }
                "function_declaration" => return None,
                k if CLASSES.contains(&k) => return None,
                _ => {}
            }
            // An inner `it` is not the outer one that was checked.
            let same = |t: &Node<'t>| self.binding(fi, *t, root) == self.binding(fi, at, root);
            if let Some(t) = found.into_iter().rfind(same).and_then(|t| self.written(fi, t, 0)) {
                return Some(t);
            }
            cur = p;
        }
        None
    }

    /// What binds a name at a node, by id.
    fn binding(&self, fi: usize, at: Node<'t>, name: &str) -> Option<usize> {
        self.code.bound(fi, at, name).map(|(id, _)| id).or_else(|| self.unnamed(fi, at).filter(|_| name == "it").map(|l| l.id()))
    }

    fn checks(&self, fi: usize, block: Node<'t>) -> Checks<'t> {
        let key = (fi, block.id());
        if let Some(c) = self.checked.borrow().get(&key) {
            return c.clone();
        }
        let src = self.src(fi);
        let mut out = Vec::new();
        for s in named_children(block) {
            let mut add = |on: String, t| out.push((s.end_byte(), on, t));
            if s.kind() == "if_expression" {
                let leaves = s.child_by_field_name("consequence").is_some_and(|c| exits(c, src));
                if let Some(c) = s.child_by_field_name("condition").filter(|_| leaves && s.child_by_field_name("alternative").is_none()) {
                    tests(c, false, src, &mut add);
                }
            } else if let Some(call) = Call::of(s, src).filter(|c| matches!(c.name.as_str(), "require" | "check") && c.receiver.is_none())
                && let Some((_, c)) = call.args.first()
            {
                tests(*c, true, src, &mut add);
            }
        }
        let out = Rc::new(out);
        self.checked.borrow_mut().insert(key, out.clone());
        out
    }

    /// The type of an expression.
    fn ty(&self, fi: usize, n: Node<'t>, depth: usize) -> Option<Type> {
        if depth > MAX_DEPTH {
            return None;
        }
        let key = (fi, n.id());
        if let Some(t) = self.types.borrow().get(&key) {
            return t.clone();
        }
        // An expression that needs its own type to find it has none.
        self.types.borrow_mut().insert(key, None);
        let t = self.find_type(fi, n, depth + 1);
        self.types.borrow_mut().insert(key, t.clone());
        t
    }

    fn find_type(&self, fi: usize, n: Node<'t>, depth: usize) -> Option<Type> {
        let src = self.src(fi);
        match n.kind() {
            "parenthesized_expression" | "postfix_expression" => self.ty(fi, n.named_child(0)?, depth),
            "control_structure_body" | "statements" | "lambda_literal" => {
                let end = named_children(n).into_iter().rfind(|c| !c.kind().contains("comment"))?;
                self.ty(fi, end, depth)
            }
            "elvis_expression" => named_children(n).into_iter().find_map(|c| self.ty(fi, c, depth)),
            "if_expression" => ["consequence", "alternative"].iter().find_map(|b| self.ty(fi, n.child_by_field_name(b)?, depth)),
            "when_expression" => named_children(n)
                .into_iter()
                .filter(|e| e.kind() == "when_entry")
                .find_map(|e| self.ty(fi, child(e, "control_structure_body")?, depth)),
            "try_expression" => self.ty(fi, child(n, "statements")?, depth),
            "as_expression" => named_children(n).into_iter().rfind(is_type).and_then(|t| self.written(fi, t, 0)),
            "string_literal" | "multiline_string_literal" => Some(Type::holding("String", vec![])),
            "indexing_expression" => self.ty(fi, n.named_child(0)?, depth).and_then(|t| self.element(&t)),
            "this_expression" => match n.named_child(0) {
                None => self.receivers(fi, n, depth).into_iter().next()?,
                Some(label) => self.labelled(fi, n, text(label, src)),
            },
            "call_expression" => self.call_type(fi, n, depth),
            "simple_identifier" => self.narrowed(fi, n, text(n, src)).or_else(|| self.name_type(fi, n, text(n, src), depth)),
            "navigation_expression" => {
                if let Some(t) = self.named(fi, n).or_else(|| self.narrowed(fi, n, &plain(n, src))) {
                    return Some(t);
                }
                let on = self.ty(fi, n.named_child(0)?, depth)?;
                self.property(&on, member(n, src)?, depth)
            }
            _ => None,
        }
    }

    /// `this@Order`: a class around the node, or the receiver of an extension function.
    fn labelled(&self, fi: usize, n: Node<'t>, label: &str) -> Option<Type> {
        let src = self.src(fi);
        let mut cur = n.parent();
        while let Some(p) = cur {
            if CLASSES.contains(&p.kind()) && name_of(p, src) == label {
                return self.this(fi, p);
            }
            if p.kind() == "function_declaration" && name_of(p, src) == label {
                return self.extended(fi, p);
            }
            cur = p.parent();
        }
        None
    }

    fn this(&self, fi: usize, class: Node<'t>) -> Option<Type> {
        self.index.get(&(fi, class.id())).map(|i| Type::of(*i, self.classes[*i].name))
    }

    /// The type an extension function extends.
    fn extended(&self, fi: usize, f: Node<'t>) -> Option<Type> {
        child(f, "receiver_type").and_then(|r| named_children(r).into_iter().find(is_type)).and_then(|t| self.written(fi, t, 0))
    }

    /// A class or object named by a path: `Orders`, `Order.Factory`.
    fn named(&self, fi: usize, n: Node<'t>) -> Option<Type> {
        let src = self.src(fi);
        let path: String = text(n, src).split_whitespace().collect();
        if !last(&path).starts_with(char::is_uppercase) || !path.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '_')) {
            return None;
        }
        if self.code.bound(fi, n, path.split('.').next()?).is_some() {
            return None;
        }
        self.class_type(fi, n, &path)
    }

    /// What `this` can be at a node, nearest first; `None` for one whose type is not stated.
    fn receivers(&self, fi: usize, at: Node<'t>, depth: usize) -> Vec<Option<Type>> {
        let src = self.src(fi);
        let mut out = Vec::new();
        // `when (this) { is Paid -> ship() }`: about the object of the function or class.
        let mut checked = self.narrowed(fi, at, "this").map(Some);
        let mut cur = at.parent();
        while let Some(p) = cur {
            match p.kind() {
                "lambda_literal" => {
                    if let Some(call) = called(p).and_then(|c| Call::of(c, src)).filter(|c| AS_THIS.contains(&c.name.as_str())) {
                        let on = if call.name == "with" { call.args.first().map(|a| a.1) } else { call.receiver };
                        // `run { }` without a receiver changes nothing.
                        out.extend(on.map(|r| self.ty(fi, r, depth)));
                    }
                }
                "function_declaration" if child(p, "receiver_type").is_some() => out.extend(checked.take().into_iter().chain([self.extended(fi, p)])),
                k if CLASSES.contains(&k) => out.extend(checked.take().into_iter().chain([self.this(fi, p)])),
                _ => {}
            }
            cur = p.parent();
        }
        out
    }

    fn name_type(&self, fi: usize, n: Node<'t>, name: &str, depth: usize) -> Option<Type> {
        let src = self.src(fi);
        let named = |v: &Node| child(*v, "simple_identifier").is_some_and(|s| text(s, src) == name);
        let stated = |v: Node<'t>| named_children(v).into_iter().find(is_type).and_then(|t| self.written(fi, t, 0));
        match self.code.bound(fi, n, name) {
            Some((_, Local::Init(v, None))) => {
                let ty = v.parent().and_then(|p| child(p, "variable_declaration")).and_then(stated);
                ty.or_else(|| self.ty(fi, v, depth))
            }
            Some((_, Local::Init(v, Some(i)))) => {
                let whole = self.ty(fi, v, depth)?;
                let Some(class) = whole.class.map(|c| &self.classes[c]) else {
                    return whole.args.get(i).filter(|_| PAIRED.contains(&whole.name.as_str()))?.clone();
                };
                let params = child(class.node, "primary_constructor").map(named_children)?;
                let ty = params.into_iter().filter(|p| p.kind() == "class_parameter").nth(i)?;
                let ty = named_children(ty).into_iter().find(is_type).and_then(|t| self.written(class.fi, t, 0))?;
                self.seen_from(&whole, ty)
            }
            Some((_, Local::Param(f, i))) => stated(parameters(f).into_iter().filter(|p| p.kind() == "parameter").nth(i)?),
            Some((_, Local::Lambda(l))) => {
                let v = child(l, "lambda_parameters").and_then(|p| p.named_child(0));
                v.and_then(stated).or_else(|| self.lambda_parameter(fi, l, 0, depth))
            }
            Some((_, Local::Other(b))) => match b.kind() {
                "property_declaration" => {
                    let v = child(b, "variable_declaration")?;
                    stated(v).or_else(|| self.ty(fi, super::scope::declared_value(b)?, depth))
                }
                "for_statement" => {
                    let parts = named_children(b);
                    let at = parts.iter().position(|v| v.kind() == "variable_declaration" && named(v))?;
                    stated(parts[at]).or_else(|| self.element(&self.ty(fi, *parts.get(at + 1)?, depth)?))
                }
                "lambda_literal" => {
                    let params = child(b, "lambda_parameters").map(named_children)?;
                    let i = params.iter().position(named)?;
                    stated(params[i]).or_else(|| self.lambda_parameter(fi, b, i, depth))
                }
                "parameter" => stated(b),
                _ => None,
            },
            None => {
                if name == "it"
                    && let Some(l) = self.unnamed(fi, n)
                {
                    return self.lambda_parameter(fi, l, 0, depth);
                }
                for r in self.receivers(fi, n, depth) {
                    if let Some(t) = r.and_then(|r| self.property(&r, name, depth)) {
                        return Some(t);
                    }
                }
                let top = self.code.lookup(fi, n, name, |q| self.properties.get(q)).and_then(|all| self.mine(fi, all, |p| p.0));
                if let Some((pfi, p)) = top {
                    return self.declared_type(pfi, p, depth);
                }
                self.named(fi, n)
            }
        }
    }

    /// The lambda whose parameter is `it` at a node.
    fn unnamed(&self, fi: usize, at: Node<'t>) -> Option<Node<'t>> {
        let mut cur = at.parent();
        while let Some(p) = cur.filter(|p| p.kind() != "function_declaration") {
            if p.kind() == "lambda_literal" && child(p, "lambda_parameters").is_none() {
                let call = called(p).and_then(|c| Call::of(c, self.src(fi)));
                if !call.is_some_and(|c| AS_THIS.contains(&c.name.as_str())) {
                    return Some(p);
                }
            }
            cur = p.parent();
        }
        None
    }

    fn declared_type(&self, fi: usize, p: Node<'t>, depth: usize) -> Option<Type> {
        let (_, ty, init) = declared(p, self.src(fi))?;
        match (ty, init) {
            (Some(t), _) => self.written(fi, t, 0),
            (None, Some(v)) => self.ty(fi, v, depth),
            // `val total get() = ...`
            (None, None) => {
                let getter = child(p, "getter").or_else(|| p.next_named_sibling().filter(|s| s.kind() == "getter"))?;
                self.ty(fi, child(getter, "function_body")?.named_child(0)?, depth)
            }
        }
    }

    /// The type of a property of an object.
    fn property(&self, on: &Type, name: &str, depth: usize) -> Option<Type> {
        for t in self.up(on) {
            let Some(c) = t.class.map(|c| &self.classes[c]) else {
                match (name, t.args.as_slice()) {
                    ("value", _) => return t.element(),
                    ("first" | "key", [first, _]) => return first.clone(),
                    ("second", [_, second]) => return second.clone(),
                    ("values", [_, v]) => return Some(Type::holding("Collection", vec![v.clone()])),
                    _ => continue,
                }
            };
            let src = self.src(c.fi);
            let params = child(c.node, "primary_constructor").map(named_children).unwrap_or_default();
            let mut all = params.into_iter().filter(|p| p.kind() == "class_parameter").chain(members(c.node));
            let found =
                all.find(|p| matches!(p.kind(), "class_parameter" | "property_declaration") && declared(*p, src).is_some_and(|d| d.0 == name));
            if let Some(p) = found {
                return self.declared_type(c.fi, p, depth).and_then(|p| self.seen_from(&t, p));
            }
        }
        None
    }

    /// The type of a lambda's parameter, from the call the lambda is given to.
    fn lambda_parameter(&self, fi: usize, lambda: Node<'t>, i: usize, depth: usize) -> Option<Type> {
        let src = self.src(fi);
        let n = called(lambda)?;
        let call = Call::of(n, src)?;
        let name = call.name.as_str();
        if AS_IT.contains(&name) {
            return self.ty(fi, call.receiver?, depth);
        }
        // A function of the project says what it gives its lambda.
        if let Some((ffi, f)) = self.resolve(fi, n, name, call.receiver, Some(&call), depth).functions.first() {
            let params: Vec<Node> = parameters(*f).into_iter().filter(|p| p.kind() == "parameter").collect();
            let at = call.args.iter().position(|(_, a)| a.id() == lambda.id());
            let p = match at.map(|at| (at, call.args[at].0.as_deref())) {
                Some((_, Some(key))) => params.iter().find(|p| child(**p, "simple_identifier").is_some_and(|s| text(s, self.src(*ffi)) == key))?,
                Some((at, None)) => params.get(at)?,
                None => params.last()?,
            };
            let mut ty = named_children(*p).into_iter().find(is_type)?;
            while matches!(ty.kind(), "nullable_type" | "parenthesized_type") {
                ty = named_children(ty).into_iter().find(is_type)?;
            }
            let given = named_children(child(ty, "function_type_parameters")?).into_iter().filter(is_type).nth(i)?;
            return self.returned(fi, n, *ffi, *f, self.written(*ffi, given, 0)?);
        }
        let on = self.ty(fi, call.receiver?, depth).and_then(|t| self.container(&t))?;
        if PAIRED.contains(&on.name.as_str()) {
            return None;
        }
        let either = on.name == "Either" && on.args.len() == 2;
        match name {
            "fold" if either => on.args.get(call.args.iter().position(|(_, a)| a.id() == lambda.id()).unwrap_or(1))?.clone(),
            "onLeft" | "mapLeft" | "getOrElse" | "recover" if either => on.args[0].clone(),
            "getOrElse" | "onFailure" | "recover" | "catch" => None,
            "fold" | "foldIndexed" | "reduce" | "runningFold" => on.element().filter(|_| i == 1),
            n if n.ends_with("Indexed") => on.element().filter(|_| i == 1),
            _ => on.element().filter(|_| i == 0),
        }
    }

    /// A type a function states, with the type arguments the call gives it: `load<Order>()`.
    fn returned(&self, fi: usize, call: Node<'t>, ffi: usize, f: Node<'t>, t: Type) -> Option<Type> {
        let given = child(call, "call_suffix").and_then(|s| child(s, "type_arguments")).map(|a| self.arguments(fi, a, 0)).unwrap_or_default();
        filled(t, &type_parameters(f, self.src(ffi)), &given)
    }

    fn call_type(&self, fi: usize, n: Node<'t>, depth: usize) -> Option<Type> {
        let src = self.src(fi);
        let call = Call::of(n, src)?;
        let name = call.name.as_str();
        if let Some((ffi, f)) = self.resolve(fi, n, name, call.receiver, Some(&call), depth).functions.first().copied() {
            let t = match returns(f) {
                Some(t) => self.written(ffi, t, 0)?,
                None => self.ty(ffi, child(f, "function_body")?.named_child(0).filter(|b| b.kind() != "statements")?, depth)?,
            };
            let t = self.returned(fi, n, ffi, f, t)?;
            // `T` of the class is what the receiver gives for it.
            let class = class_of(f).and_then(|c| self.index.get(&(ffi, c.id())));
            let on = call.receiver.and_then(|r| self.ty(fi, r, depth)).and_then(|r| self.up(&r).into_iter().find(|u| u.class == class.copied()));
            return match on {
                Some(on) => self.seen_from(&on, t),
                None => Some(t),
            };
        }
        if name.starts_with(char::is_uppercase) {
            let class = match call.receiver {
                None => self.class_type(fi, n, name),
                Some(_) => self.named(fi, n.named_child(0)?),
            };
            if let Some(t) = class {
                let args = child(n, "call_suffix").and_then(|s| child(s, "type_arguments")).map(|a| self.arguments(fi, a, 0));
                return Some(Type { args: args.unwrap_or_default(), ..t });
            }
        }
        if name == "apply" || name == "copy" || AS_IT[1..].contains(&name) {
            return self.ty(fi, call.receiver?, depth);
        }
        let block = || call.lambda.or(call.args.last().map(|a| a.1).filter(|a| a.kind() == "lambda_literal")).and_then(|l| self.ty(fi, l, depth));
        let first = || call.args.first().and_then(|a| self.ty(fi, a.1, depth));
        if name == "let" || BLOCK.contains(&name) {
            return block();
        }
        match name {
            "requireNotNull" | "checkNotNull" => return first(),
            "runCatching" => return Some(Type::holding("Result", vec![block()])),
            "either" => return Some(Type::holding("Either", vec![None, block()])),
            "async" => return Some(Type::holding("Deferred", vec![block()])),
            "Pair" => return Some(Type::holding("Pair", call.args.iter().map(|a| self.ty(fi, a.1, depth)).collect())),
            _ if LISTS.contains(&name) => {
                let args = child(n, "call_suffix").and_then(|s| child(s, "type_arguments")).map(|a| self.arguments(fi, a, 0));
                return Some(Type::holding(
                    if name.starts_with("mutableState") { "MutableState" } else { "List" },
                    args.unwrap_or_else(|| vec![first()]),
                ));
            }
            _ => {}
        }
        let on = self.ty(fi, call.receiver?, depth)?;
        match name {
            "right" => return Some(Type::holding("Either", vec![None, Some(on)])),
            "left" => return Some(Type::holding("Either", vec![Some(on), None])),
            _ => {}
        }
        if on.class.is_some()
            && let Some(t) = self.stored(&on, name)
        {
            return Some(t);
        }
        let on = self.container(&on)?;
        if SAME.contains(&name) {
            return Some(on);
        }
        match name {
            _ if ELEMENT.contains(&name) => on.element(),
            "map" | "mapNotNull" | "mapIndexed" | "mapLatest" if !PAIRED.contains(&on.name.as_str()) => {
                let mut args = on.args.clone();
                *args.last_mut()? = block();
                Some(Type { args, ..on })
            }
            "flatMap" | "flatMapLatest" => block(),
            _ => None,
        }
    }

    /// What Spring Data's own functions give for a repository of the project.
    fn stored(&self, on: &Type, name: &str) -> Option<Type> {
        let base = self.up(on).into_iter().find(|t| t.class.is_none() && t.name.ends_with("Repository") && t.args.len() == 2)?;
        let entity = base.args[0].clone();
        match name {
            "findByIdOrNull" | "getReferenceById" | "getById" | "getOne" | "save" | "saveAndFlush" | "insert" | "update" => entity,
            "findById" => Some(Type::holding("Optional", vec![entity])),
            "findAll" | "findAllById" | "saveAll" => Some(Type::holding("List", vec![entity])),
            _ => None,
        }
    }

    /// The functions with a body that a call of `name` on an object runs: the
    /// class's own or the nearest it inherits, or, where that has no body, each
    /// implementation. `None` when the type has no such function.
    fn method(&self, on: &Type, name: &str, call: Given<'_, 't>) -> Option<Vec<(usize, Node<'t>)>> {
        for t in self.up(on) {
            let Some(i) = t.class else { continue };
            let own = self.own(i, name, call);
            if own.is_empty() {
                continue;
            }
            let mut found: Vec<(usize, Node)> = own.into_iter().filter(|(_, f)| child(*f, "function_body").is_some()).collect();
            // An interface's own body runs only where a class does not replace it.
            if found.is_empty() || self.classes[i].interface {
                let from = on.class.unwrap_or(i);
                let mut next = self.subs[from].clone();
                let mut seen: HashSet<usize> = next.iter().copied().chain([from]).collect();
                while let Some(s) = next.pop() {
                    let own: Vec<_> = self.own(s, name, call).into_iter().filter(|(_, f)| child(*f, "function_body").is_some()).collect();
                    if own.is_empty() {
                        next.extend(self.subs[s].iter().copied().filter(|x| seen.insert(*x)));
                    }
                    found.extend(own);
                }
            }
            return Some(found);
        }
        None
    }

    fn own(&self, class: usize, name: &str, call: Given<'_, 't>) -> Vec<(usize, Node<'t>)> {
        let c = &self.classes[class];
        let all = c.functions.get(name).into_iter().flatten();
        all.filter(|f| child(**f, "receiver_type").is_none() && fits(**f, call, self.src(c.fi))).map(|f| (c.fi, *f)).collect()
    }

    /// Top-level functions of a name in scope: imported, or of the package.
    /// Also functions imported from an object. The flag says an import names it.
    fn top(&self, fi: usize, name: &str) -> (Vec<(usize, Node<'t>)>, bool) {
        let scope = &self.code.scopes[fi];
        let mut out: Vec<(usize, Node)> = Vec::new();
        for (_, full) in scope.imports.iter().filter(|(n, _)| n == name) {
            out.extend(self.functions.get(full).into_iter().flatten());
            if let Some((object, f)) = full.rsplit_once('.')
                && let Some(i) = self.by_name.get(object).and_then(|all| self.mine(fi, all, |i| self.classes[i].fi))
            {
                out.extend(self.classes[i].functions.get(f).into_iter().flatten().map(|n| (self.classes[i].fi, *n)));
            }
        }
        let imported = !out.is_empty();
        if !imported {
            for p in std::iter::once(&scope.package).chain(&scope.stars) {
                out.extend(self.functions.get(&dotted(p, name)).into_iter().flatten());
                if !out.is_empty() {
                    break;
                }
            }
        }
        // A private function is seen only in its own file.
        out.retain(|(f, n)| *f == fi || !private(*n, self.src(*f)));
        let here = service(&self.code.files[fi].rel);
        if out.iter().any(|(f, _)| service(&self.code.files[*f].rel) == here) {
            out.retain(|(f, _)| service(&self.code.files[*f].rel) == here);
        }
        (out, imported)
    }

    /// Extension functions of a name in scope at a node that extend a type;
    /// for an unknown type, the one an import names.
    fn extension(&self, fi: usize, at: Node<'t>, on: Option<&Type>, name: &str, call: Given<'_, 't>) -> Vec<(usize, Node<'t>)> {
        let mut all = Vec::new();
        // Declared in a class around the call.
        for t in self.around(fi, at) {
            for u in self.up(&t) {
                let Some(c) = u.class.map(|c| &self.classes[c]) else { continue };
                all.extend(c.functions.get(name).into_iter().flatten().map(|f| (c.fi, *f)));
            }
        }
        let (top, imported) = self.top(fi, name);
        if on.is_none() && !imported {
            return Vec::new();
        }
        all.extend(top);
        all.retain(|(f, n)| child(*n, "receiver_type").is_some() && child(*n, "function_body").is_some() && fits(*n, call, self.src(*f)));
        let Some(on) = on else {
            return if all.len() == 1 { all } else { Vec::new() };
        };
        let up = self.up(on);
        let extends = |(f, n): &(usize, Node<'t>), exact: bool| {
            let Some(t) = self.extended(*f, *n) else { return false };
            if t.class.is_none() && (t.name == "Any" || type_parameters(*n, self.src(*f)).contains(&t.name.as_str())) {
                return !exact;
            }
            let same = |u: &Type| match (u.class, t.class) {
                (Some(a), Some(b)) => a == b,
                (None, None) => u.name == t.name || ITERABLES.contains(&u.name.as_str()) && ITERABLES.contains(&t.name.as_str()),
                _ => false,
            };
            // `List<Order>.pay()` is not for a `List<User>`.
            up.iter().any(|u| same(u) && u.args.iter().zip(&t.args).all(|(a, b)| self.agree(a.as_ref(), b.as_ref())))
        };
        let near: Vec<_> = all.iter().filter(|f| extends(f, true)).copied().collect();
        if near.is_empty() { all.into_iter().filter(|f| extends(f, false)).collect() } else { near }
    }

    /// Can two type arguments be the same? Unknown ones can.
    fn agree(&self, a: Option<&Type>, b: Option<&Type>) -> bool {
        let (Some(a), Some(b)) = (a, b) else { return true };
        match (a.class, b.class) {
            (Some(_), Some(_)) => self.up(a).iter().any(|u| u.class == b.class) || self.up(b).iter().any(|u| u.class == a.class),
            // `T`, or a type of another library.
            _ => a.class.is_none() && b.class.is_none() && a.name == b.name || b.class.is_none() && b.name.len() == 1,
        }
    }

    /// The classes around a node, nearest first.
    fn around(&self, fi: usize, at: Node<'t>) -> Vec<Type> {
        let mut out = Vec::new();
        let mut cur = class_of(at);
        while let Some(c) = cur {
            out.extend(self.this(fi, c));
            cur = class_of(c);
        }
        out
    }

    /// A function declared in a block around the call.
    fn local(&self, fi: usize, at: Node<'t>, name: &str) -> Option<Node<'t>> {
        if !self.local.contains(name) {
            return None;
        }
        let src = self.src(fi);
        let mut cur = at.parent();
        while let Some(p) = cur {
            if p.kind() == "statements" {
                let found = named_children(p).into_iter().find(|f| f.kind() == "function_declaration" && name_of(*f, src) == name);
                if found.is_some() {
                    return found;
                }
            }
            cur = p.parent();
        }
        None
    }

    /// The functions a call or a reference runs.
    fn resolve(&self, fi: usize, n: Node<'t>, name: &str, receiver: Option<Node<'t>>, call: Given<'_, 't>, depth: usize) -> Found<'t> {
        let sure = |functions| Found { functions, unsure: false };
        let Some(r) = receiver else { return self.unqualified(fi, n, name, call, depth) };
        if r.kind() == "super_expression" {
            let supers =
                class_of(n).and_then(|c| self.this(fi, c)).and_then(|t| t.class).map(|c| self.classes[c].supers.as_slice()).unwrap_or_default();
            return sure(supers.iter().find_map(|s| self.method(s, name, call)).unwrap_or_default());
        }
        let on = match r.kind() {
            // `svc::pay`, `Order::pay`
            "type_identifier" => self.name_type(fi, r, text(r, self.src(fi)), depth),
            _ => self.ty(fi, r, depth),
        };
        let Some(on) = on else { return Found { functions: self.extension(fi, n, None, name, call), unsure: true } };
        if let Some(found) = self.method(&on, name, call) {
            return sure(found);
        }
        let extensions = self.extension(fi, n, Some(&on), name, call);
        if !extensions.is_empty() {
            return sure(extensions);
        }
        // `service.validate(order)` where `validate` is a property that can be called.
        let invoked = self.property(&on, name, depth).and_then(|t| self.method(&t, "invoke", call));
        sure(invoked.unwrap_or_default())
    }

    fn unqualified(&self, fi: usize, n: Node<'t>, name: &str, call: Given<'_, 't>, depth: usize) -> Found<'t> {
        if let Some(f) = self.local(fi, n, name) {
            return Found { functions: vec![(fi, f)], unsure: false };
        }
        if self.code.bound(fi, n, name).is_some() {
            let found = self.name_type(fi, n, name, depth).and_then(|t| self.method(&t, "invoke", call));
            return Found { functions: found.unwrap_or_default(), unsure: false };
        }
        let receivers = self.receivers(fi, n, depth);
        // A `this` of an unknown or another library's type may have the function itself.
        let mut unsure = false;
        for r in &receivers {
            match r {
                Some(t) => match self.method(t, name, call) {
                    Some(functions) => return Found { functions, unsure },
                    None => unsure |= self.up(t).iter().any(|u| u.class.is_none()) && t.class.is_none(),
                },
                None => unsure = true,
            }
        }
        for r in receivers.iter().flatten() {
            let functions = self.extension(fi, n, Some(r), name, call);
            if !functions.is_empty() {
                return Found { functions, unsure };
            }
        }
        let (mut functions, imported) = self.top(fi, name);
        functions.retain(|(f, n)| child(*n, "receiver_type").is_none() && child(*n, "function_body").is_some() && fits(*n, call, self.src(*f)));
        if functions.is_empty() && !name.starts_with(char::is_uppercase) {
            // `loadOrders()` where `loadOrders` is a property with an `invoke`.
            let invoked = self.name_type(fi, n, name, depth).and_then(|t| self.method(&t, "invoke", call));
            functions = invoked.unwrap_or_default();
        }
        // An import that names the function is there for a call like this one.
        Found { functions, unsure: unsure && !imported }
    }
}

/// Source text without the spaces and brackets around it.
fn plain(n: Node, src: &str) -> String {
    text(n, src).split_whitespace().collect::<String>().trim_matches(['(', ')']).to_string()
}

/// `!is Paid`: the grammar gives the `!` and the `is` apart.
fn negated(check: Node) -> bool {
    children(check).iter().any(|c| matches!(c.kind(), "!" | "!is"))
}

/// The type checks (`order is Paid`) that hold when a condition is `truth`.
fn tests<'t>(cond: Node<'t>, truth: bool, src: &str, found: &mut dyn FnMut(String, Node<'t>)) {
    match cond.kind() {
        "check_expression" => {
            let parts = named_children(cond);
            if let (Some(on), Some(t), true) = (parts.first(), parts.iter().copied().rfind(is_type), negated(cond) != truth) {
                found(plain(*on, src), t);
            }
        }
        "parenthesized_expression" | "prefix_expression" => {
            let not = children(cond).first().is_some_and(|c| c.kind() == "!");
            if let Some(inner) = cond.named_child(0).filter(|_| not || cond.kind() == "parenthesized_expression") {
                tests(inner, truth != not, src, found);
            }
        }
        "conjunction_expression" if truth => named_children(cond).into_iter().for_each(|c| tests(c, truth, src, found)),
        "disjunction_expression" if !truth => named_children(cond).into_iter().for_each(|c| tests(c, truth, src, found)),
        _ => {}
    }
}

/// What a class body declares, and its companion's.
fn members(class: Node) -> Vec<Node> {
    fn body(n: Node) -> Option<Node> {
        named_children(n).into_iter().find(|c| matches!(c.kind(), "class_body" | "enum_class_body"))
    }
    let mut out = Vec::new();
    for m in body(class).map(|b| named_children(b)).unwrap_or_default() {
        if m.kind() == "companion_object" {
            out.extend(body(m).map(|b| named_children(b)).unwrap_or_default());
        } else {
            out.push(m);
        }
    }
    out
}

fn private(f: Node, src: &str) -> bool {
    child(f, "modifiers").is_some_and(|m| text(m, src).split_whitespace().any(|w| w == "private"))
}

/// A function given by name: `::pay`, `Order::pay`, `this::pay`.
fn reference<'t, 's>(n: Node<'t>, src: &'s str) -> Option<(&'s str, Option<Node<'t>>)> {
    match n.kind() {
        "callable_reference" => Some((text(child(n, "simple_identifier")?, src), child(n, "type_identifier"))),
        "navigation_expression" => {
            let suffix = child(n, "navigation_suffix").filter(|s| text(*s, src).starts_with("::"))?;
            Some((text(child(suffix, "simple_identifier")?, src), n.named_child(0)))
        }
        _ => None,
    }
}

pub(super) fn calls(files: &[SourceFile], flow: &mut Flow) {
    let c = Calls::new(files);
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        // One call can resolve to several functions; they stay in the order of the source.
        let mut found: BTreeMap<(usize, usize), (Node, Found, bool)> = BTreeMap::new();
        walk(file.tree_root(), &mut |n| {
            let key = (n.start_byte(), n.end_byte());
            if let Some(call) = Call::of(n, src) {
                found.insert(key, (n, c.resolve(fi, n, &call.name, call.receiver, Some(&call), 0), false));
                if call.name.starts_with(char::is_uppercase)
                    && let Some(class) = c.ty(fi, n, 0).and_then(|t| t.class).map(|i| &c.classes[i]).filter(|k| k.runs && k.name == call.name)
                    && let Some(from) = caller(file, n, flow)
                {
                    let made = format!("new {}", class.name);
                    let target = &files[class.fi];
                    let to = fn_id(&target.rel, Some(class.name), &made);
                    if from != to {
                        flow.function(&to, &format!("{}.{made}", class.name), loc(target, class.node));
                        flow.call(&from, &to, loc(file, n), Confidence::High, "creates an instance of this class");
                    }
                }
            } else if let Some((name, on)) = reference(n, src) {
                found.insert(key, (n, c.resolve(fi, n, name, on, None, 0), true));
            }
        });
        for (n, f, given) in found.into_values() {
            // Overloads of a class are one function in the graph.
            let mut targets: BTreeMap<String, (String, usize, Node)> = BTreeMap::new();
            for (tfi, t) in f.functions {
                let target = &files[tfi];
                let (name, owner) = trigger_of(child(t, "simple_identifier").unwrap_or(t), &target.text);
                let shown = owner.as_ref().map_or_else(|| name.clone(), |o| format!("{o}.{name}"));
                targets.entry(fn_id(&target.rel, owner.as_deref(), &name)).or_insert((shown, tfi, t));
            }
            if targets.is_empty() || targets.len() > MAX_TARGETS {
                continue;
            }
            let Some(from) = caller(file, n, flow) else { continue };
            let (confidence, reason) = if f.unsure {
                (Confidence::Medium, "the only function in scope that fits; the type it is called on is not stated")
            } else if targets.len() > 1 {
                (Confidence::Medium, "one of the functions the receiver's type gives")
            } else if given {
                (Confidence::High, "given as a function reference")
            } else {
                (Confidence::High, "the receiver's type, or the scope of the call, gives this function")
            };
            for (to, (name, tfi, t)) in targets {
                if to != from {
                    flow.function(&to, &name, loc(&files[tfi], t));
                    flow.call(&from, &to, loc(file, n), confidence, reason);
                }
            }
        }
    }
}

//! Calls between Kotlin functions, so an endpoint leads to the writes and
//! requests behind it.
//!
//! A call resolves by the type of its receiver, where the code states it: a
//! declared type, a constructor call, what a function returns, an element of a
//! `List<Order>`, the `it` of a scope function. The receiver's class gives the
//! function, or a class it extends; an interface gives the classes that
//! implement it, and an `open` function its overrides too. Extension functions
//! count when they are in scope and extend that type. A call without a receiver
//! is looked up as Kotlin does: local functions, the objects that are `this`
//! there, then the imports and the package. Overloads are told apart by the
//! number of arguments and the types that are known. Anything else stays
//! unresolved; nothing is guessed by name.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;

use marco_graph::Confidence;
use tree_sitter::Node;

use super::domains::exits;
use super::flow::{CLASSES, Call, caller, child, name_of};
use super::scope::{Code, Local, called, class_path, declared, dotted, is_type, last, marked, member, path, private, reference, trigger_of};
use crate::java::service;
use crate::lang::{Flow, fn_id};
use crate::source::SourceFile;
use crate::syntax::{children, loc, named_children, text, walk};

/// A call that could run more functions than this says too little.
const MAX_TARGETS: usize = 3;
const MAX_DEPTH: usize = 40;
/// How many types that depend on themselves may be worked out again for another question.
const MAX_AGAIN: usize = 20_000;

const AS_THIS: [&str; 3] = ["apply", "run", "with"];
const AS_IT: [&str; 5] = ["let", "also", "takeIf", "takeUnless", "use"];
/// Their lambda is given nothing, so an `it` inside is the one of a lambda further out.
const NOTHING_GIVEN: [&str; 17] = [
    "async",
    "coroutineScope",
    "either",
    "ifBlank",
    "ifEmpty",
    "inTransaction",
    "launch",
    "lazy",
    "measureTime",
    "runBlocking",
    "runCatching",
    "supervisorScope",
    "synchronized",
    "thread",
    "transaction",
    "withContext",
    "withLock",
];
/// Their lambda adds to a collection or text that is `this` in it.
const BUILDERS: [&str; 7] = ["buildList", "buildMap", "buildSet", "buildString", "flow", "iterator", "sequence"];
const BUILDING: [&str; 14] =
    ["add", "addAll", "append", "appendLine", "clear", "emit", "emitAll", "insert", "put", "putAll", "remove", "set", "yield", "yieldAll"];
/// What gives its lambda each value of a container, by the start of the name (`mapNotNull`, `sortedBy`).
const EACH_PREFIX: [&str; 14] =
    ["associate", "filter", "find", "first", "flatMap", "last", "map", "max", "min", "single", "sort", "sum", "then", "dropWhile"];
const EACH: [&str; 26] = [
    "all",
    "any",
    "collect",
    "collectLatest",
    "count",
    "distinctBy",
    "doOnNext",
    "doOnSuccess",
    "forEach",
    "forEachIndexed",
    "groupBy",
    "ifPresent",
    "ifPresentOrElse",
    "indexOfFirst",
    "indexOfLast",
    "joinToString",
    "none",
    "onEach",
    "onEachIndexed",
    "onRight",
    "onSuccess",
    "partition",
    "removeAll",
    "removeIf",
    "retainAll",
    "takeWhile",
];
/// `mapError`, `mapLeft`: their lambda gets what went wrong, not a value.
const FAILED: [&str; 3] = ["Error", "Failure", "Left"];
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
const LISTS: [&str; 12] = [
    "emptyList",
    "emptySet",
    "listOf",
    "listOfNotNull",
    "setOf",
    "mutableListOf",
    "mutableSetOf",
    "sequenceOf",
    "flowOf",
    "arrayOf",
    "MutableStateFlow",
    "mutableStateOf",
];
/// One is another where an extension function is concerned.
const ITERABLES: [&str; 8] = ["Iterable", "Collection", "List", "Set", "MutableList", "MutableSet", "MutableCollection", "MutableIterable"];
const MAPS: [&str; 4] = ["Map", "MutableMap", "HashMap", "LinkedHashMap"];
/// They have parts of their own types: `val (who, order) = pair`.
const PARTS: [&str; 3] = ["Entry", "Pair", "Triple"];
/// Types nothing but themselves can be given for.
const BASIC: [&str; 9] = ["String", "Int", "Long", "Short", "Byte", "Boolean", "Double", "Float", "Char"];

/// A type as far as the code states it: one of the project's classes, or the name of another.
#[derive(Clone, Debug)]
struct Type {
    class: Option<usize>,
    name: String,
    args: Vec<Option<Type>>,
    /// Just made here, so it is not one of a class that extends this one.
    exact: bool,
    /// The classes it is one of, where branches give several: `if (fast) Express() else Post()`.
    /// The flag says that one is exact.
    among: Vec<(usize, bool)>,
}

impl Type {
    fn of(class: usize, name: &str) -> Type {
        Type { class: Some(class), name: name.into(), args: Vec::new(), exact: false, among: Vec::new() }
    }

    fn holding(name: &str, args: Vec<Option<Type>>) -> Type {
        Type { class: None, name: name.into(), args, exact: false, among: Vec::new() }
    }

    /// What a container of another library holds: `Order` of `List<Order>`, `Either<Error, Order>`.
    fn element(&self) -> Option<Type> {
        self.args.last().filter(|_| self.class.is_none())?.clone()
    }

    /// The type of a variable that starts with this value and can get another one.
    fn loose(self) -> Type {
        let args = self.args.into_iter().map(|a| a.map(Type::loose)).collect();
        Type { args, exact: false, among: Vec::new(), ..self }
    }

    /// The classes a value of this type is one of.
    fn alternatives(&self) -> Vec<(usize, bool)> {
        if self.among.is_empty() { self.class.map(|c| (c, self.exact)).into_iter().collect() } else { self.among.clone() }
    }

    fn is(&self, names: &[&str]) -> bool {
        self.class.is_none() && names.contains(&self.name.as_str())
    }
}

struct Class<'t> {
    fi: usize,
    node: Node<'t>,
    name: &'t str,
    interface: bool,
    /// What it declares, and its companion; the flag says it needs no instance.
    members: Vec<(Node<'t>, bool)>,
    /// Its functions by name, its companion's too.
    functions: HashMap<&'t str, Vec<Node<'t>>>,
    /// The members of its companion, or of the object it is: they need no instance.
    fixed: HashSet<usize>,
    /// It has an `init` block.
    starts: bool,
    /// Its constructors besides the primary one.
    makers: Vec<Node<'t>>,
    /// The class it extends comes first.
    supers: Vec<Type>,
    /// It extends a class of another library, which can have functions we do not see.
    library: bool,
}

/// The functions a call can run, and whether that is certain.
#[derive(Default, Clone)]
struct Found<'t> {
    functions: Vec<(usize, Node<'t>)>,
    /// The functions the call names, also where they have no body: what it returns.
    declared: Vec<(usize, Node<'t>)>,
    /// An object that is `this` where the call is may have the function instead.
    unsure: bool,
    /// More overrides exist than are listed.
    more: bool,
    /// It takes a narrower type than an argument is known to have.
    narrow: bool,
    /// A variable or property is called that holds, or may hold, a lambda.
    value: bool,
    /// It does hold one.
    lambda: bool,
    whose: Whose,
}

/// What `this` is in the function a call runs.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Whose {
    /// None, or an object that the call does not name.
    #[default]
    Unknown,
    /// What the call is made on.
    Receiver,
    /// The nearest `this` where the call is.
    Nearest,
    /// That of the function the called one is declared in.
    Around,
}

/// The functions of the project a call can run.
pub(super) struct Runs<'t> {
    pub functions: Vec<(usize, Node<'t>)>,
    /// Certainly one of these, and no other.
    pub sure: bool,
    pub whose: Whose,
}

impl<'t> Found<'t> {
    fn sure(functions: Vec<(usize, Node<'t>)>) -> Self {
        Found { declared: functions.clone(), functions, ..Found::default() }
    }
}

/// An object that is `this` at a node.
struct This {
    /// `None` when its type is not stated.
    ty: Option<Type>,
    /// There is no instance here (a companion, a nested class): only what needs none.
    fixed: bool,
    /// The nearest object there is, not counting the ones of builders (`buildList { }`).
    nearest: bool,
}

/// Where a call is and what it gives; `given` is `None` for a reference (`::pay`).
#[derive(Clone, Copy)]
struct Site<'a, 't> {
    fi: usize,
    at: Node<'t>,
    given: Option<&'a Call<'t>>,
    depth: usize,
    /// A value may be of a narrower type than the code we read says.
    wide: bool,
}

/// Can a function take the arguments of a call? `Maybe` when a type is not
/// known, or both are of a library, where one can extend the other.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fit {
    No,
    Maybe,
    Yes,
}

/// How a top-level function is in scope.
#[derive(Clone, Copy, PartialEq)]
enum Scoped {
    /// An import names it.
    Named,
    Near,
    /// An import of a library's function has its name.
    Hidden,
}

/// A parameter of a function or constructor.
struct Param<'t> {
    name: &'t str,
    ty: Option<Node<'t>>,
    many: bool,
    default: bool,
}

/// A type being worked out, at this place in the chain of questions, or the answer.
enum Slot {
    Open(usize),
    Done(Option<Type>),
}

pub(super) struct Calls<'t> {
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
    /// The names of classes declared inside another one.
    nested: HashSet<&'t str>,
    /// The names of functions declared inside another one.
    local: HashSet<&'t str>,
    types: RefCell<HashMap<(usize, usize), Slot>>,
    /// How many types are being worked out, and the outermost of them that was asked for again.
    open: Cell<usize>,
    lowest: Cell<usize>,
    again: Cell<usize>,
    /// What the early exits of a block say about types, by file and node.
    checked: RefCell<HashMap<(usize, usize), Checks<'t>>>,
    /// The type a lambda has as `this`; the outer `None` when it has none of its own.
    this: RefCell<HashMap<(usize, usize), Option<Stated>>>,
    /// Where a function gives its variables new values: the ends of each assignment, by name.
    assigned: RefCell<HashMap<(usize, usize), Assigned<'t>>>,
}

/// A type, or `None` where the code does not state it.
type Stated = Option<Type>;
type Assigned<'t> = Rc<HashMap<&'t str, Vec<usize>>>;

/// By expression (as text): from this byte on, it is of the type written at the node.
type Checks<'t> = Rc<HashMap<String, Vec<(usize, Node<'t>)>>>;

fn parameters(f: Node) -> Vec<Node> {
    child(f, "function_value_parameters").map(named_children).unwrap_or_default()
}

/// What a function, or the primary constructor of a class, takes.
fn signature<'t>(f: Node<'t>, src: &'t str) -> Vec<Param<'t>> {
    let name = |p: Node<'t>| child(p, "simple_identifier").map(|s| text(s, src)).unwrap_or("");
    let vararg = |m: Node| text(m, src).split_whitespace().any(|w| w == "vararg");
    if CLASSES.contains(&f.kind()) {
        let all = child(f, "primary_constructor").map(named_children).unwrap_or_default();
        return all
            .into_iter()
            .filter(|p| p.kind() == "class_parameter")
            .map(|p| {
                let parts = named_children(p);
                let ty = parts.iter().position(is_type);
                let many = parts.iter().any(|m| m.kind().ends_with("modifiers") && vararg(*m));
                Param { name: name(p), ty: ty.map(|i| parts[i]), many, default: ty.is_some_and(|i| i + 1 < parts.len()) }
            })
            .collect();
    }
    let parts = parameters(f);
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate().filter(|(_, p)| p.kind() == "parameter") {
        let many = i > 0 && parts[i - 1].kind() == "parameter_modifiers" && vararg(parts[i - 1]);
        let default = parts.get(i + 1).is_some_and(|d| !matches!(d.kind(), "parameter" | "parameter_modifiers") && !d.kind().contains("comment"));
        out.push(Param { name: name(*p), ty: named_children(*p).into_iter().find(is_type), many, default });
    }
    out
}

/// What a function says it returns: the type after its parameters.
fn returns(f: Node) -> Option<Node> {
    named_children(f).into_iter().skip_while(|c| c.kind() != "function_value_parameters").find(is_type)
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
    pub(super) fn new(files: &'t [SourceFile]) -> Self {
        let mut c = Calls {
            code: Code::new(files),
            classes: Vec::new(),
            index: HashMap::new(),
            by_name: HashMap::new(),
            subs: Vec::new(),
            functions: HashMap::new(),
            properties: HashMap::new(),
            aliases: HashMap::new(),
            nested: HashSet::new(),
            local: HashSet::new(),
            types: RefCell::default(),
            open: Cell::new(0),
            lowest: Cell::new(usize::MAX),
            again: Cell::new(0),
            checked: RefCell::default(),
            this: RefCell::default(),
            assigned: RefCell::default(),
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
                let named = CLASSES.contains(&n.kind());
                if !named && n.kind() != "object_literal" {
                    return;
                }
                let i = c.classes.len();
                c.index.insert((fi, n.id()), i);
                if named {
                    if holder(n).is_some() {
                        c.nested.insert(name_of(n, src));
                    }
                    c.by_name.entry(c.code.qualified(fi, n)).or_default().push(i);
                }
                let mut class = Class {
                    fi,
                    node: n,
                    name: if named { name_of(n, src) } else { "object" },
                    interface: children(n).iter().any(|c| c.kind() == "interface"),
                    members: members(n),
                    functions: HashMap::new(),
                    fixed: HashSet::new(),
                    starts: false,
                    makers: Vec::new(),
                    supers: Vec::new(),
                    library: false,
                };
                for &(m, fixed) in &class.members {
                    if fixed {
                        class.fixed.insert(m.id());
                    }
                    match m.kind() {
                        "function_declaration" => class.functions.entry(name_of(m, src)).or_default().push(m),
                        "anonymous_initializer" => class.starts |= !fixed || n.kind() == "object_declaration",
                        "secondary_constructor" => class.makers.push(m),
                        _ => {}
                    }
                }
                c.classes.push(class);
            });
        }
        c.subs = vec![Vec::new(); c.classes.len()];
        for i in 0..c.classes.len() {
            let (fi, node) = (c.classes[i].fi, c.classes[i].node);
            let mut supers: Vec<(Type, bool)> = named_children(node)
                .into_iter()
                .filter(|s| s.kind() == "delegation_specifier")
                .filter_map(|s| s.named_child(0))
                .filter_map(|s| {
                    if s.kind() == "user_type" { Some((s, false)) } else { Some((child(s, "user_type")?, s.kind() == "constructor_invocation")) }
                })
                .filter_map(|(t, made)| Some((c.written(fi, t, 0)?, made)))
                .map(|(t, made)| {
                    let class = made || t.class.is_some_and(|s| !c.classes[s].interface);
                    (t, class)
                })
                .collect();
            supers.sort_by_key(|(_, class)| !class);
            c.classes[i].library = supers.iter().any(|(t, class)| *class && t.class.is_none());
            let supers: Vec<Type> = supers.into_iter().map(|(t, _)| t).collect();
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

    /// Can a declaration be seen from a file? A private one at the top of another file cannot.
    fn seen(&self, fi: usize, (at, n): (usize, Node)) -> bool {
        at == fi || !private(n, self.src(at)) || n.parent().is_some_and(|p| p.kind() != "source_file")
    }

    /// Of several declarations of one name, the one in this file's service.
    fn mine<T: Copy>(&self, fi: usize, all: &[T], place: impl Fn(T) -> (usize, Node<'t>)) -> Option<T> {
        let all: Vec<T> = all.iter().copied().filter(|x| self.seen(fi, place(*x))).collect();
        if let [one] = all[..] {
            return Some(one);
        }
        let here = service(&self.code.files[fi].rel);
        let mut own = all.into_iter().filter(|x| service(&self.code.files[place(*x).0].rel) == here);
        let one = own.next()?;
        own.next().is_none().then_some(one)
    }

    fn class(&self, fi: usize, at: Node, name: &str) -> Option<usize> {
        let found = self.inherited(fi, at, name).or_else(|| self.code.lookup(fi, at, name, |q| self.by_name.get(q)))?;
        self.mine(fi, found, |i| (self.classes[i].fi, self.classes[i].node))
    }

    /// A class nested in one that a class around the node extends: `Command` of `Handler` in `class Pay : Handler`.
    fn inherited(&self, fi: usize, at: Node, name: &str) -> Option<&Vec<usize>> {
        if !self.nested.contains(name.split('.').next()?) {
            return None;
        }
        let mut cur = Some(at);
        while let Some(p) = cur {
            if let Some(i) = self.index.get(&(fi, p.id())) {
                let found = self.up(&Type::of(*i, self.classes[*i].name)).into_iter().filter_map(|t| t.class).find_map(|c| {
                    let c = &self.classes[c];
                    self.by_name.get(&dotted(&self.code.qualified(c.fi, c.node), name))
                });
                if found.is_some() {
                    return found;
                }
            }
            cur = p.parent();
        }
        None
    }

    /// The type parameter (`<T : Order>`) of a function or class around a node.
    fn generic(&self, fi: usize, at: Node<'t>, name: &str) -> Option<Node<'t>> {
        let src = self.src(fi);
        let mut cur = Some(at);
        while let Some(p) = cur {
            if let Some(all) = child(p, "type_parameters") {
                let found = named_children(all).into_iter().find(|t| child(*t, "type_identifier").is_some_and(|t| text(t, src) == name));
                if found.is_some() {
                    return found;
                }
            }
            cur = p.parent();
        }
        None
    }

    /// The type a declaration states.
    fn stated(&self, fi: usize, n: Node<'t>) -> Option<Type> {
        named_children(n).into_iter().find(is_type).and_then(|t| self.written(fi, t, 0))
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
                    if parts.len() == 1 && self.generic(fi, n, &name).is_some() {
                        return Some(Type::holding(&name, args));
                    }
                    return Some(Type { args, ..Type::of(class, self.classes[class].name) });
                }
                if depth < 4
                    && let Some(all) = self.code.lookup(fi, n, &name, |q| self.aliases.get(q))
                    && let Some((afi, alias)) = self.mine(fi, all, |a| a)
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

    /// The type and everything it extends, each with its type arguments: the
    /// classes first, nearest first, then the interfaces.
    fn up(&self, t: &Type) -> Vec<Type> {
        let mut out = Vec::new();
        let mut seen: HashSet<usize> = t.class.into_iter().collect();
        let mut next = VecDeque::from([t.clone()]);
        while let Some(t) = next.pop_front() {
            if let Some(c) = t.class.map(|c| &self.classes[c]) {
                let names = type_parameters(c.node, self.src(c.fi));
                for s in &c.supers {
                    if s.class.is_none_or(|s| seen.insert(s))
                        && let Some(s) = filled(s.clone(), &names, &t.args)
                    {
                        if s.class.is_some_and(|s| !self.classes[s].interface) { next.push_front(s) } else { next.push_back(s) }
                    }
                }
            }
            out.push(t);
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

    /// What going through a container gives: the entries of a map.
    fn each(&self, t: &Type) -> Option<Type> {
        let t = self.container(t)?;
        if t.is(&MAPS) {
            return Some(Type::holding("Entry", t.args));
        }
        t.element().filter(|_| !t.is(&PARTS))
    }

    /// One part of a value taken apart: `val (_, order) = line`.
    fn part(&self, whole: &Type, i: usize) -> Option<Type> {
        let Some(class) = whole.class.map(|c| &self.classes[c]) else {
            return whole.args.get(i).filter(|_| whole.is(&PARTS))?.clone();
        };
        let ty = signature(class.node, self.src(class.fi)).get(i)?.ty?;
        self.seen_from(whole, self.written(class.fi, ty, 0)?)
    }

    /// The type both have: one of them, or the nearest one both extend.
    fn common(&self, a: Type, b: Type) -> Option<Type> {
        if a.is(&["Nothing"]) {
            return Some(b);
        }
        if b.is(&["Nothing"]) {
            return Some(a);
        }
        let mut among = a.alternatives();
        for (class, exact) in b.alternatives() {
            match among.iter_mut().find(|x| x.0 == class) {
                Some(x) => x.1 &= exact,
                None => among.push((class, exact)),
            }
        }
        let same = match (a.class, b.class) {
            (None, None) => a.name == b.name || a.is(&ITERABLES) && b.is(&ITERABLES),
            (x, y) => x == y,
        };
        if same {
            let args = a.args.into_iter().zip(b.args).map(|(x, y)| self.common(x?, y?)).collect();
            let among = if a.among.is_empty() && b.among.is_empty() { Vec::new() } else { among };
            return Some(Type { args, exact: a.exact && b.exact, among, ..b });
        }
        let up = self.up(&b);
        self.up(&a).into_iter().find(|t| t.class.is_some() && up.iter().any(|u| u.class == t.class)).map(|t| Type { exact: false, among, ..t })
    }

    /// The type of a value that is one of these; `None` when one of them is not known.
    fn joined(&self, fi: usize, all: impl IntoIterator<Item = Node<'t>>, depth: usize) -> Option<Type> {
        let mut out: Option<Type> = None;
        for n in all {
            let n = settled(n);
            if n.kind() == "null_literal" || exits(n, self.src(fi)) {
                continue;
            }
            let t = self.ty(fi, n, depth)?;
            out = Some(match out {
                Some(o) => self.common(o, t)?,
                None => t,
            });
        }
        out.filter(|t| !t.is(&["Nothing"]))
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
                    found.extend(checks.get(what).into_iter().flatten().filter(|(from, _)| *from <= cur.start_byte()).map(|c| c.1));
                }
                "function_declaration" => return None,
                k if CLASSES.contains(&k) => return None,
                _ => {}
            }
            // An inner `it` is not the outer one that was checked.
            let same = |t: &Node<'t>| self.binding(fi, *t, root) == self.binding(fi, at, root) && self.holds(fi, *t, at, root, what);
            if let Some(t) = found.into_iter().rfind(same).and_then(|t| self.written(fi, t, 0)) {
                return Some(t);
            }
            cur = p;
        }
        None
    }

    /// Is what a check at `test` said about an expression still so at `at`? Not
    /// when the variable can have a new value since, or is a `var` of an object.
    fn holds(&self, fi: usize, test: Node<'t>, at: Node<'t>, root: &str, what: &str) -> bool {
        if what == "this" {
            return true;
        }
        let src = self.src(fi);
        if self.binding(fi, at, root).is_some() {
            let mut outer = at;
            // A loop or lambda around the use but not the test can run after any assignment in it.
            let mut again = None;
            while let Some(p) = outer.parent().filter(|p| !CLASSES.contains(&p.kind())) {
                let repeats = matches!(p.kind(), "for_statement" | "while_statement" | "do_while_statement" | "lambda_literal");
                if repeats && !(p.start_byte() <= test.start_byte() && test.end_byte() <= p.end_byte()) {
                    again = Some(p);
                }
                outer = p;
            }
            let assigned = self.assignments(fi, outer);
            let changes = |end: &usize| {
                *end > test.end_byte() && *end <= at.start_byte() || again.is_some_and(|l| *end > l.start_byte() && *end <= l.end_byte())
            };
            if assigned.get(root).is_some_and(|all| all.iter().any(changes)) {
                return false;
            }
        }
        let property = match at.kind() {
            "navigation_expression" => {
                let on = at.named_child(0).and_then(|o| self.ty(fi, o, 0));
                on.zip(member(at, src)).and_then(|(on, name)| self.find_property(&on, name, false))
            }
            _ if self.binding(fi, at, root).is_some() => None,
            _ => self.receivers(fi, at, 0).iter().find_map(|r| self.find_property(r.ty.as_ref()?, what, r.fixed)),
        };
        property.is_none_or(|(_, pfi, p)| child(p, "binding_pattern_kind").is_none_or(|k| text(k, self.src(pfi)) != "var"))
    }

    fn assignments(&self, fi: usize, inside: Node<'t>) -> Assigned<'t> {
        let key = (fi, inside.id());
        if let Some(a) = self.assigned.borrow().get(&key) {
            return a.clone();
        }
        let src = self.src(fi);
        let mut out: HashMap<&str, Vec<usize>> = HashMap::new();
        walk(inside, &mut |n| {
            if n.kind() == "assignment"
                && let Some(to) = n.named_child(0)
            {
                out.entry(text(to, src).trim()).or_default().push(n.end_byte());
            }
        });
        let out = Rc::new(out);
        self.assigned.borrow_mut().insert(key, out.clone());
        out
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
        let mut out: HashMap<String, Vec<(usize, Node)>> = HashMap::new();
        for s in named_children(block) {
            let mut add = |on: String, t| out.entry(on).or_default().push((s.end_byte(), t));
            if s.kind() == "if_expression" {
                let leaves = s.child_by_field_name("consequence").is_some_and(|c| exits(c, src));
                if let Some(c) = s.child_by_field_name("condition").filter(|_| leaves && s.child_by_field_name("alternative").is_none()) {
                    tests(c, false, src, &mut add);
                }
            } else if let Some(call) = Call::of(s, src).filter(|c| matches!(c.name.as_str(), "require" | "check") && c.receiver.is_none())
                && let Some((_, c)) = call.args.first()
            {
                tests(*c, true, src, &mut add);
            } else {
                // `(order as Paid).close()`: from here on it is known to be one.
                let mut first = if s.kind() == "property_declaration" { super::scope::declared_value(s) } else { Some(s) };
                while let Some(n) = first.filter(|n| matches!(n.kind(), "call_expression" | "navigation_expression" | "parenthesized_expression")) {
                    first = n.named_child(0);
                }
                if let Some(cast) = first.filter(|n| n.kind() == "as_expression" && !children(*n).iter().any(|c| c.kind() == "as?"))
                    && let (Some(on), Some(t)) = (cast.named_child(0), named_children(cast).into_iter().rfind(is_type))
                {
                    add(plain(on, src), t);
                }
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
        match self.types.borrow().get(&key) {
            Some(Slot::Done(t)) => return t.clone(),
            // An expression that needs its own type to find it has none.
            Some(Slot::Open(at)) => {
                self.lowest.set(self.lowest.get().min(*at));
                return None;
            }
            None => {}
        }
        let at = self.open.replace(self.open.get() + 1);
        let before = self.lowest.replace(usize::MAX);
        self.types.borrow_mut().insert(key, Slot::Open(at));
        let t = self.find_type(fi, n, depth + 1);
        self.open.set(at);
        let lowest = self.lowest.get();
        // The answer lacks what a type further out will add, so it is only good for that one.
        if lowest < at && self.again.get() < MAX_AGAIN {
            self.again.set(self.again.get() + 1);
            self.types.borrow_mut().remove(&key);
            self.lowest.set(before.min(lowest));
        } else {
            self.types.borrow_mut().insert(key, Slot::Done(t.clone()));
            self.lowest.set(before);
        }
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
            "elvis_expression" => self.joined(fi, named_children(n), depth),
            "if_expression" => {
                let (yes, no) = (n.child_by_field_name("consequence")?, n.child_by_field_name("alternative")?);
                self.joined(fi, [yes, no], depth)
            }
            "when_expression" => {
                let entries = named_children(n).into_iter().filter(|e| e.kind() == "when_entry");
                self.joined(fi, entries.filter_map(|e| child(e, "control_structure_body")), depth)
            }
            "try_expression" => {
                let parts = named_children(n);
                let tried = parts.iter().copied().filter(|p| p.kind() == "statements");
                let caught = parts.iter().filter(|p| p.kind() == "catch_block").filter_map(|c| child(*c, "statements"));
                self.joined(fi, tried.chain(caught), depth)
            }
            "as_expression" => named_children(n).into_iter().rfind(is_type).and_then(|t| self.written(fi, t, 0)),
            "string_literal" | "multiline_string_literal" => Some(Type::holding("String", vec![])),
            "integer_literal" => Some(Type::holding("Int", vec![])),
            "long_literal" => Some(Type::holding("Long", vec![])),
            "real_literal" => Some(Type::holding(if text(n, src).ends_with(['f', 'F']) { "Float" } else { "Double" }, vec![])),
            "boolean_literal"
            | "equality_expression"
            | "comparison_expression"
            | "check_expression"
            | "conjunction_expression"
            | "disjunction_expression" => Some(Type::holding("Boolean", vec![])),
            // A class can have its own `not`.
            "prefix_expression" if text(n, src).starts_with('!') => self.ty(fi, n.named_child(0)?, depth).filter(|t| t.is(&["Boolean"])),
            "character_literal" => Some(Type::holding("Char", vec![])),
            "object_literal" => self.this(fi, n).map(|t| Type { exact: true, ..t }),
            "indexing_expression" => self.ty(fi, n.named_child(0)?, depth).and_then(|t| self.element(&t)),
            "this_expression" => match n.named_child(0) {
                None => self.receivers(fi, n, depth).into_iter().next()?.ty,
                Some(label) => self.labelled(fi, n, text(label, src)),
            },
            "call_expression" | "infix_expression" => self.call_type(fi, n, depth),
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
        child(f, "receiver_type").and_then(|r| self.stated(fi, r))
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

    /// What `this` can be at a node, nearest first.
    fn receivers(&self, fi: usize, at: Node<'t>, depth: usize) -> Vec<This> {
        let src = self.src(fi);
        let mut out: Vec<This> = Vec::new();
        // `when (this) { is Paid -> ship() }`: about the object of the function or class.
        let mut checked = self.narrowed(fi, at, "this");
        let mut nearest = true;
        let mut fixed = false;
        let mut cur = at.parent();
        while let Some(p) = cur {
            match p.kind() {
                "lambda_literal" => {
                    if let Some(ty) = self.given_this(fi, p, depth) {
                        let builder = ty.as_ref().is_some_and(|t| t.is(&["Builder"]));
                        out.push(This { ty, fixed: false, nearest });
                        nearest &= builder;
                    }
                }
                "function_declaration" if child(p, "receiver_type").is_some() => {
                    out.extend(checked.take().map(|t| This { ty: Some(t), fixed: false, nearest }));
                    out.push(This { ty: self.extended(fi, p), fixed: false, nearest });
                    nearest = false;
                }
                "companion_object" => fixed = true,
                "object_literal" => {
                    out.push(This { ty: self.this(fi, p), fixed, nearest });
                    nearest = false;
                }
                k if CLASSES.contains(&k) => {
                    out.extend(checked.take().filter(|_| !fixed).map(|t| This { ty: Some(t), fixed, nearest }));
                    out.push(This { ty: self.this(fi, p), fixed, nearest });
                    nearest = false;
                    // A nested class has no object of the class around it.
                    let inner = child(p, "modifiers").is_some_and(|m| text(m, src).split_whitespace().any(|w| w == "inner"));
                    fixed |= !inner && p.parent().is_none_or(|b| b.kind() != "statements");
                }
                _ => {}
            }
            cur = p.parent();
        }
        out
    }

    /// Does a lambda have an object of its own as `this`, and is `name`, if one
    /// is given, a member of that object?
    pub(super) fn has_this(&self, fi: usize, lambda: Node<'t>, name: Option<&str>) -> bool {
        let Some(ty) = self.given_this(fi, lambda, 0) else { return false };
        match (ty, name) {
            (Some(t), _) if t.is(&["Builder"]) => false,
            (_, None) => true,
            (Some(t), Some(name)) => {
                let function = |t: &Type| t.class.is_some_and(|c| self.classes[c].functions.contains_key(name));
                self.find_property(&t, name, false).is_some() || self.up(&t).iter().any(function)
            }
            (None, Some(_)) => false,
        }
    }

    /// The type that is `this` in a lambda; the outer `None` when the lambda has none of its own.
    fn given_this(&self, fi: usize, lambda: Node<'t>, depth: usize) -> Option<Stated> {
        let key = (fi, lambda.id());
        if let Some(t) = self.this.borrow().get(&key) {
            return t.clone();
        }
        let find = || {
            let n = called(lambda)?;
            let call = Call::of(n, self.src(fi))?;
            if AS_THIS.contains(&call.name.as_str()) {
                let on = if call.name == "with" { call.args.first().map(|a| a.1) } else { call.receiver };
                // `run { }` without a receiver changes nothing.
                return on.map(|r| self.ty(fi, r, depth));
            }
            if let Some((ffi, f, ty)) = self.lambda_type(fi, lambda, n, &call, depth) {
                let on = child(ty, "receiver_type")?;
                return Some(self.stated(ffi, on).and_then(|t| self.returned(fi, n, ffi, f, t)));
            }
            BUILDERS.contains(&call.name.as_str()).then(|| Some(Type::holding("Builder", vec![])))
        };
        let t = find();
        if self.lowest.get() == usize::MAX {
            self.this.borrow_mut().insert(key, t.clone());
        }
        t
    }

    /// What a function of the project says about the lambda it is given: the function, and the lambda's type.
    fn lambda_type(&self, fi: usize, lambda: Node<'t>, n: Node<'t>, call: &Call<'t>, depth: usize) -> Option<(usize, Node<'t>, Node<'t>)> {
        let (ffi, f) =
            self.resolve(call.receiver, &call.name, Site { fi, at: n, given: Some(call), depth, wide: false }).declared.first().copied()?;
        let params = signature(f, self.src(ffi));
        let at = call.args.iter().position(|(_, a)| a.id() == lambda.id());
        let p = match at.map(|at| (at, call.args[at].0.as_deref())) {
            Some((_, Some(key))) => params.iter().find(|p| p.name == key)?,
            Some((at, None)) => params.get(at)?,
            None => params.last()?,
        };
        let mut ty = p.ty?;
        while matches!(ty.kind(), "nullable_type" | "parenthesized_type") {
            ty = named_children(ty).into_iter().find(is_type)?;
        }
        (ty.kind() == "function_type").then_some((ffi, f, ty))
    }

    /// The type of a constructor parameter where it can be read: in an
    /// initializer or `init` block, not in a function.
    fn constructor_parameter(&self, fi: usize, at: Node<'t>, name: &str) -> Option<Stated> {
        let mut cur = at.parent();
        while let Some(p) = cur {
            if matches!(p.kind(), "function_declaration" | "secondary_constructor" | "getter" | "setter" | "companion_object" | "object_literal") {
                return None;
            }
            if CLASSES.contains(&p.kind()) {
                let param = signature(p, self.src(fi)).into_iter().find(|x| x.name == name)?;
                return Some(param.ty.and_then(|t| self.written(fi, t, 0)));
            }
            cur = p.parent();
        }
        None
    }

    fn name_type(&self, fi: usize, n: Node<'t>, name: &str, depth: usize) -> Option<Type> {
        let src = self.src(fi);
        let named = |v: &Node| child(*v, "simple_identifier").is_some_and(|s| text(s, src) == name);
        let stated = |v: Node<'t>| self.stated(fi, v);
        // The place of a name among variables, and among the parts of the one that is taken apart.
        let place = |all: &[Node<'t>]| {
            all.iter()
                .enumerate()
                .find_map(|(i, v)| if named(v) { Some((i, None)) } else { Some((i, Some(named_children(*v).iter().position(named)?))) })
        };
        match self.code.bound(fi, n, name) {
            Some((_, Local::Init(v, None))) => {
                let ty = v.parent().and_then(|p| child(p, "variable_declaration")).and_then(stated);
                ty.or_else(|| self.ty(fi, v, depth))
            }
            Some((_, Local::Init(v, Some(i)))) => {
                let whole = self.ty(fi, v, depth)?;
                self.part(&whole, i)
            }
            Some((_, Local::Param(f, i))) => stated(parameters(f).into_iter().filter(|p| p.kind() == "parameter").nth(i)?),
            Some((_, Local::Lambda(l))) => {
                let v = child(l, "lambda_parameters").and_then(|p| p.named_child(0));
                v.and_then(stated).or_else(|| self.lambda_parameter(fi, l, 0, depth))
            }
            Some((_, Local::Other(b))) => match b.kind() {
                "property_declaration" => {
                    let v = child(b, "variable_declaration")?;
                    stated(v).or_else(|| self.ty(fi, super::scope::declared_value(b)?, depth).map(Type::loose))
                }
                "for_statement" => {
                    let parts = named_children(b);
                    let (at, part) = place(&parts)?;
                    let each = || self.each(&self.ty(fi, *parts.get(at + 1)?, depth)?);
                    match part {
                        Some(i) => stated(named_children(parts[at])[i]).or_else(|| self.part(&each()?, i)),
                        None => stated(parts[at]).or_else(each),
                    }
                }
                "lambda_literal" => {
                    let params = child(b, "lambda_parameters").map(named_children)?;
                    let (at, part) = place(&params)?;
                    let given = || self.lambda_parameter(fi, b, at, depth);
                    match part {
                        Some(i) => stated(named_children(params[at])[i]).or_else(|| self.part(&given()?, i)),
                        None => stated(params[at]).or_else(given),
                    }
                }
                "catch_block" => stated(b),
                "parameter" => stated(b),
                _ => None,
            },
            None => {
                if name == "it"
                    && let Some(l) = self.unnamed(fi, n)
                {
                    return self.lambda_parameter(fi, l, 0, depth);
                }
                if let Some(t) = self.constructor_parameter(fi, n, name) {
                    return t;
                }
                for r in self.receivers(fi, n, depth) {
                    if let Some((on, pfi, p)) = r.ty.and_then(|t| self.find_property(&t, name, r.fixed)) {
                        return self.declared_type(pfi, p, depth).and_then(|t| self.seen_from(&on, t));
                    }
                }
                let top = self.code.lookup(fi, n, name, |q| self.properties.get(q)).and_then(|all| self.mine(fi, all, |p| p));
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
                let none = call.is_some_and(|c| {
                    let own = AS_THIS.contains(&c.name.as_str()) || NOTHING_GIVEN.contains(&c.name.as_str()) || BUILDERS.contains(&c.name.as_str());
                    own || called(p)
                        .and_then(|n| self.lambda_type(fi, p, n, &c, 0))
                        .is_some_and(|(_, _, ty)| child(ty, "function_type_parameters").is_none_or(|p| !named_children(p).iter().any(is_type)))
                });
                if !none {
                    return Some(p);
                }
            }
            cur = p.parent();
        }
        None
    }

    fn declared_type(&self, fi: usize, p: Node<'t>, depth: usize) -> Option<Type> {
        let src = self.src(fi);
        let (_, ty, init) = declared(p, src)?;
        if let Some(t) = ty {
            return self.written(fi, t, 0);
        }
        let value = init.or_else(|| {
            // `val total get() = ...`
            let getter = child(p, "getter").or_else(|| p.next_named_sibling().filter(|s| s.kind() == "getter"))?;
            child(getter, "function_body")?.named_child(0)
        });
        let t = self.ty(fi, value?, depth)?;
        let fixed = child(p, "binding_pattern_kind").is_some_and(|k| text(k, src) == "val") && !self.replaceable(fi, p);
        Some(if fixed { t } else { t.loose() })
    }

    /// Can a class that extends the one of this member have its own?
    fn replaceable(&self, fi: usize, member: Node<'t>) -> bool {
        ["open", "abstract", "override"].iter().any(|w| marked(member, w, self.src(fi)))
            || holder(member).and_then(|c| self.index.get(&(fi, c.id()))).is_some_and(|c| self.classes[*c].interface)
    }

    /// Where a property of an object is declared, and the type of the object that declares it.
    fn find_property(&self, on: &Type, name: &str, fixed: bool) -> Option<(Type, usize, Node<'t>)> {
        for t in self.up(on) {
            let Some(c) = t.class.map(|c| &self.classes[c]) else { continue };
            let src = self.src(c.fi);
            // A constructor parameter is a property only as `val` or `var`.
            let params = child(c.node, "primary_constructor").map(named_children).unwrap_or_default();
            let params = params.into_iter().filter(|p| !fixed && p.kind() == "class_parameter" && child(*p, "binding_pattern_kind").is_some());
            let own = c.members.iter().filter(|(p, f)| p.kind() == "property_declaration" && (!fixed || *f)).map(|(p, _)| *p);
            if let Some(p) = params.chain(own).find(|p| declared(*p, src).is_some_and(|d| d.0 == name)) {
                return Some((t.clone(), c.fi, p));
            }
        }
        None
    }

    /// The type of a property of an object.
    fn property(&self, on: &Type, name: &str, depth: usize) -> Option<Type> {
        if let Some((t, pfi, p)) = self.find_property(on, name, false) {
            return self.declared_type(pfi, p, depth).and_then(|p| self.seen_from(&t, p));
        }
        for t in self.up(on) {
            let Some(c) = t.class.map(|c| &self.classes[c]) else {
                match (name, t.args.as_slice()) {
                    ("value", _) => return t.element(),
                    ("first" | "key", [first, ..]) if t.is(&PARTS) => return first.clone(),
                    ("second", [_, second, ..]) if t.is(&PARTS) => return second.clone(),
                    ("values", [_, v]) => return Some(Type::holding("Collection", vec![v.clone()])),
                    ("keys", [k, _]) => return Some(Type::holding("Set", vec![k.clone()])),
                    ("entries", [_, _]) => return Some(Type::holding("Set", vec![self.each(&t)])),
                    _ => continue,
                }
            };
            // `Kind.SHIPPED`
            let entry = c.members.iter().any(|(e, _)| e.kind() == "enum_entry" && name_of(*e, self.src(c.fi)) == name);
            if entry {
                return Some(t);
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
        if let Some((ffi, f, ty)) = self.lambda_type(fi, lambda, n, &call, depth) {
            let given = named_children(child(ty, "function_type_parameters")?).into_iter().filter(is_type).nth(i)?;
            return self.returned(fi, n, ffi, f, self.written(ffi, given, 0)?);
        }
        let on = self.ty(fi, call.receiver?, depth).and_then(|t| self.container(&t))?;
        let either = on.name == "Either" && on.args.len() == 2;
        match name {
            "fold" if either => on.args.get(call.args.iter().position(|(_, a)| a.id() == lambda.id()).unwrap_or(1))?.clone(),
            "onLeft" | "mapLeft" | "getOrElse" | "recover" if either => on.args[0].clone(),
            "fold" | "foldIndexed" | "reduce" | "runningFold" => self.each(&on).filter(|_| i == 1),
            n if n.ends_with("Indexed") => self.each(&on).filter(|_| i == 1),
            n if FAILED.iter().any(|f| n.ends_with(f)) => None,
            n if EACH.contains(&n) || EACH_PREFIX.iter().any(|p| n.starts_with(p)) => self.each(&on).filter(|_| i == 0),
            _ => None,
        }
    }

    /// A type a function states, with the type arguments the call gives it: `load<Order>()`.
    fn returned(&self, fi: usize, call: Node<'t>, ffi: usize, f: Node<'t>, t: Type) -> Option<Type> {
        let given = child(call, "call_suffix").and_then(|s| child(s, "type_arguments")).map(|a| self.arguments(fi, a, 0)).unwrap_or_default();
        filled(t, &type_parameters(f, self.src(ffi)), &given)
    }

    /// The type a function gives, as far as it or its expression body says.
    fn result(&self, ffi: usize, f: Node<'t>, depth: usize) -> Option<Type> {
        match returns(f) {
            Some(t) => self.written(ffi, t, 0),
            None => {
                let t = self.ty(ffi, child(f, "function_body")?.named_child(0).filter(|b| b.kind() != "statements")?, depth)?;
                Some(if self.replaceable(ffi, f) { t.loose() } else { t })
            }
        }
    }

    fn call_type(&self, fi: usize, n: Node<'t>, depth: usize) -> Option<Type> {
        let call = call_of(n, self.src(fi))?;
        let name = call.name.as_str();
        let declared = self.resolve(call.receiver, name, Site { fi, at: n, given: Some(&call), depth, wide: false }).declared;
        if !declared.is_empty() {
            let mut out: Option<Type> = None;
            for (ffi, f) in declared {
                let t = self.result(ffi, f, depth).and_then(|t| self.returned(fi, n, ffi, f, t))?;
                // `T` of the class is what the receiver gives for it.
                let class = holder(f).and_then(|c| self.index.get(&(ffi, c.id())));
                let on = call.receiver.and_then(|r| self.ty(fi, r, depth)).and_then(|r| self.up(&r).into_iter().find(|u| u.class == class.copied()));
                let t = match on {
                    Some(on) => self.seen_from(&on, t)?,
                    None => t,
                };
                out = Some(match out {
                    Some(o) => self.common(o, t)?,
                    None => t,
                });
            }
            return out;
        }
        let given = || child(n, "call_suffix").and_then(|s| child(s, "type_arguments")).map(|a| self.arguments(fi, a, 0));
        if name.starts_with(char::is_uppercase) {
            let class = match call.receiver {
                None => self.class_type(fi, n, name),
                Some(_) => self.named(fi, n.named_child(0)?),
            };
            if let Some(t) = class {
                return Some(Type { args: given().unwrap_or_default(), exact: true, ..t });
            }
        }
        if name == "apply" || name == "copy" || matches!(name, "also" | "takeIf" | "takeUnless") {
            return self.ty(fi, call.receiver?, depth);
        }
        let block = || call.lambda.or(call.args.last().map(|a| a.1).filter(|a| a.kind() == "lambda_literal")).and_then(|l| self.ty(fi, l, depth));
        if name == "let" || BLOCK.contains(&name) {
            return block();
        }
        let nothing = || Some(Type::holding("Nothing", vec![]));
        match name {
            "requireNotNull" | "checkNotNull" => return self.ty(fi, call.args.first()?.1, depth),
            "runCatching" => return Some(Type::holding("Result", vec![block()])),
            "either" => return Some(Type::holding("Either", vec![None, block()])),
            "async" => return Some(Type::holding("Deferred", vec![block()])),
            "Pair" => return Some(Type::holding("Pair", call.args.iter().map(|a| self.ty(fi, a.1, depth)).collect())),
            "to" if n.kind() == "infix_expression" => {
                return Some(Type::holding("Pair", vec![self.ty(fi, call.receiver?, depth), self.ty(fi, call.args[0].1, depth)]));
            }
            _ if LISTS.contains(&name) => {
                let of = match given() {
                    Some(args) => args,
                    None if call.args.is_empty() => vec![nothing()],
                    None => vec![self.joined(fi, call.args.iter().map(|a| a.1), depth)],
                };
                let t = Type::holding(if name.starts_with("mutableState") { "MutableState" } else { "List" }, of);
                return Some(if name == "arrayOf" || name.to_lowercase().starts_with("mutable") { t.loose() } else { t });
            }
            _ => {}
        }
        let on = self.ty(fi, call.receiver?, depth)?;
        match name {
            "right" => return Some(Type::holding("Either", vec![nothing(), Some(on)])),
            "left" => return Some(Type::holding("Either", vec![Some(on), nothing()])),
            _ => {}
        }
        if on.class.is_some()
            && let Some(t) = self.stored(&on, name)
        {
            return Some(t);
        }
        let on = self.container(&on)?;
        let map = on.is(&MAPS);
        match name {
            "getOrDefault" | "getOrElse" | "getOrPut" if map => self.or_added(fi, &call, on.element()?, depth),
            "get" | "getValue" | "getOrNull" | "remove" if map => on.element(),
            "mapValues" if map => Some(Type::holding("Map", vec![on.args.first().cloned().flatten(), block()])),
            "map" | "mapNotNull" if map => Some(Type::holding("List", vec![block()])),
            "toList" if map => Some(Type::holding("List", vec![Some(Type::holding("Pair", on.args))])),
            "toMutableList" => Some(on.loose()),
            "plus" | "ifEmpty" | "catch" => {
                let Some(held) = on.element() else { return Some(on) };
                let mut args = on.args.clone();
                *args.last_mut()? = self.or_added(fi, &call, held, depth);
                Some(Type { args, ..on })
            }
            _ if SAME.contains(&name) => Some(on),
            "getOrDefault" | "getOrElse" | "orElse" | "orElseGet" => self.or_added(fi, &call, self.each(&on)?, depth),
            _ if ELEMENT.contains(&name) => self.each(&on),
            "map" | "mapNotNull" | "mapIndexed" | "mapLatest" => {
                let mut args = on.args.clone();
                *args.last_mut()? = block();
                Some(Type { args, ..on })
            }
            "flatMap" | "flatMapLatest" => block(),
            _ => None,
        }
    }

    /// The type of what a container holds, or of the value a call gives besides:
    /// `orders.plus(paid)`, `orders.getOrElse(i) { Paid() }`.
    fn or_added(&self, fi: usize, call: &Call<'t>, held: Type, depth: usize) -> Option<Type> {
        let Some(mut value) = call.lambda.or(call.args.last().map(|a| a.1)) else { return Some(held.loose()) };
        if value.kind() == "lambda_literal" {
            let Some(end) = named_children(value).into_iter().rfind(|c| !c.kind().contains("comment")) else { return Some(held) };
            value = end;
        }
        let value = settled(value);
        if value.kind() == "null_literal" || exits(value, self.src(fi)) {
            return Some(held);
        }
        let Some(mut added) = self.ty(fi, value, depth) else { return Some(held.loose()) };
        if matches!(call.name.as_str(), "plus" | "ifEmpty")
            && let Some(all) = self.container(&added).filter(|t| t.is(&ITERABLES))
        {
            let Some(one) = all.element() else { return Some(held.loose()) };
            added = one;
        }
        self.common(held, added)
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

    /// Can a function be called like this? By the number and names of the
    /// arguments, and by their types where both are known.
    fn fit(&self, ffi: usize, f: Node<'t>, site: Site<'_, 't>) -> Fit {
        let Some(call) = site.given else { return Fit::Yes };
        let params = signature(f, self.src(ffi));
        let needed = params.iter().filter(|p| !p.many && !p.default).count();
        let given = call.args.len() + usize::from(call.lambda.is_some());
        if given < needed || given > params.len() && !params.iter().any(|p| p.many) {
            return Fit::No;
        }
        let mut fit = Fit::Yes;
        let mut at = 0;
        for (key, value) in &call.args {
            // `load(id = 1, true)`: what follows a named argument is for the next parameter.
            at = key.as_deref().map_or(Some(at), |key| params.iter().position(|p| p.name == key)).unwrap_or(params.len());
            let Some(p) = params.get(at) else { return Fit::No };
            at += usize::from(key.is_some() || !p.many);
            // `status = *all` gives a vararg as a whole.
            if key.is_none() || !p.many {
                fit = fit.min(p.ty.and_then(|t| self.written(ffi, t, 0)).map_or(Fit::Maybe, |t| self.takes(&t, *value, site)));
            }
        }
        fit
    }

    /// Can a parameter of a type be given this value?
    fn takes(&self, param: &Type, value: Node<'t>, site: Site<'_, 't>) -> Fit {
        let numbers = &BASIC[1..5];
        match value.kind() {
            "null_literal" => return Fit::Maybe,
            "lambda_literal" if param.is(&["->"]) => return Fit::Yes,
            "lambda_literal" => {
                return if !param.is(&BASIC) && param.class.is_none_or(|c| self.classes[c].interface) { Fit::Maybe } else { Fit::No };
            }
            "integer_literal" if param.is(numbers) => return if param.name == "Int" { Fit::Yes } else { Fit::Maybe },
            _ => {}
        }
        let fit = |t: Option<Type>| t.map_or(Fit::Maybe, |given| self.suits(&given, param));
        let known = fit(self.ty(site.fi, value, site.depth));
        if known != Fit::No {
            return known;
        }
        // `if (order is Audited) save(order)`: it is still an order.
        if value.kind() == "simple_identifier" {
            let first = fit(self.name_type(site.fi, value, text(value, self.src(site.fi)), site.depth));
            if first != Fit::No {
                return first;
            }
        }
        let narrower = |given: Type| given.class.is_some() && self.up(param).iter().any(|u| u.class == given.class);
        if site.wide && self.ty(site.fi, value, site.depth).is_some_and(narrower) { Fit::Maybe } else { Fit::No }
    }

    /// Can a value of one type be given for another?
    fn suits(&self, given: &Type, param: &Type) -> Fit {
        let when = |yes: bool| if yes { Fit::Yes } else { Fit::No };
        match (given.class, param.class) {
            (Some(_), Some(_)) => {
                let is = |t: &Type| self.up(t).iter().any(|u| u.class == param.class);
                when(is(given) || !given.among.is_empty() && given.among.iter().all(|(c, _)| is(&Type::of(*c, ""))))
            }
            (Some(_), None) if param.is(&BASIC) => Fit::No,
            (Some(_), None) if self.up(given).iter().any(|u| u.is(&[&param.name])) => Fit::Yes,
            (None, Some(_)) if given.is(&BASIC) => Fit::No,
            (None, None) if param.is(&ITERABLES) && given.is(&ITERABLES) => {
                let each = given.args.iter().zip(&param.args).map(|(a, b)| a.as_ref().zip(b.as_ref()).map_or(Fit::Maybe, |(a, b)| self.suits(a, b)));
                each.min().unwrap_or(Fit::Maybe)
            }
            (None, None) if param.name == given.name => Fit::Yes,
            (None, None) if param.is(&BASIC) && (given.is(&BASIC) || given.is(&ITERABLES)) => Fit::No,
            (None, None) if param.is(&ITERABLES) && given.is(&BASIC) => Fit::No,
            _ => Fit::Maybe,
        }
    }

    /// The functions a call of `name` on an object runs: the class's own or the
    /// nearest it inherits, and those that override it. `None` when the type
    /// has no such function.
    fn method(&self, on: &Type, name: &str, fixed: bool, site: Site<'_, 't>) -> Option<Found<'t>> {
        if !on.among.is_empty() {
            let all = self.method(&Type { among: Vec::new(), ..on.clone() }, name, fixed, site)?;
            let of = |(c, exact): &(usize, bool)| self.method(&Type { exact: *exact, ..Type::of(*c, self.classes[*c].name) }, name, fixed, site);
            let Some(each) = on.among.iter().map(of).collect::<Option<Vec<_>>>() else { return Some(all) };
            let mut out = Found { declared: all.declared.clone(), ..Found::default() };
            for found in each {
                out.more |= found.more;
                for f in found.functions {
                    if !out.functions.iter().any(|(fi, n)| (*fi, n.id()) == (f.0, f.1.id())) {
                        out.functions.push(f);
                    }
                }
            }
            // Too many to list: those the type they share gives.
            return Some(if out.functions.len() > MAX_TARGETS { Found { more: true, ..all } } else { out });
        }
        let runs = |f: &(usize, Node<'t>)| child(f.1, "function_body").is_some();
        let up: Vec<usize> = self.up(on).into_iter().filter_map(|t| t.class).collect();
        let all: Vec<Vec<(Fit, (usize, Node<'t>))>> = up.iter().map(|c| self.own(*c, name, fixed, site)).collect();
        let best = all.iter().flatten().map(|f| f.0).max()?;
        let fitting = |i: usize| all[i].iter().filter(|f| f.0 == best).map(|f| f.1).collect::<Vec<_>>();
        let mut at = all.iter().position(|own| own.iter().any(|f| f.0 == best))?;
        let mut named = fitting(at);
        // Overloads further up that can be meant as well, as far as the types are known.
        let mut others: Vec<(usize, Node<'t>)> = Vec::new();
        for i in at + 1..up.len() {
            for f in fitting(i) {
                if named.iter().any(|n| self.replaces((up[at], n.1), (up[i], f.1))) {
                    continue;
                }
                // The one that takes the narrower type is meant, wherever it is declared.
                if best == Fit::Yes && named.iter().all(|n| self.narrower(f, *n)) {
                    (at, named) = (i, vec![f]);
                    others.clear();
                } else if best != Fit::Yes || !named.iter().any(|n| self.narrower(*n, f)) {
                    others.push(f);
                }
            }
        }
        // An override cannot repeat the default of a parameter, so the call may not seem to fit it.
        let nearer = up[..at].iter().filter(|_| !fixed).map(|c| self.overrides(*c, name, (up[at], &named))).find(|o| !o.is_empty());
        let mut declared = nearer.unwrap_or_else(|| named.clone());
        let base: Vec<_> = declared.iter().copied().filter(runs).collect();
        let mut functions = base.clone();
        let mut classes = usize::from(!base.is_empty());
        if !on.exact && named.iter().any(|(f, n)| self.replaceable(*f, *n)) {
            let from = on.class.unwrap_or(up[at]);
            let mut next = self.subs[from].clone();
            let mut seen: HashSet<usize> = next.iter().copied().chain([from]).collect();
            while let Some(s) = next.pop() {
                let own = self.overrides(s, name, (up[at], &named));
                classes += usize::from(!own.is_empty());
                functions.extend(own);
                next.extend(self.subs[s].iter().copied().filter(|x| seen.insert(*x)));
            }
        }
        let more = !base.is_empty() && classes > MAX_TARGETS;
        let mut functions = if more { base } else { functions };
        functions.extend(others.iter().copied().filter(runs));
        declared.extend(&others);
        Some(Found { functions, declared, more: more || !others.is_empty(), ..Found::default() })
    }

    /// Does one overload take narrower types than another?
    fn narrower(&self, (fi, f): (usize, Node<'t>), (ofi, other): (usize, Node<'t>)) -> bool {
        let (mine, its) = (signature(f, self.src(fi)), signature(other, self.src(ofi)));
        let mut less = false;
        mine.len() == its.len()
            && mine.iter().zip(&its).all(|(a, b)| {
                let (Some(a), Some(b)) = (a.ty.and_then(|t| self.written(fi, t, 0)), b.ty.and_then(|t| self.written(ofi, t, 0))) else {
                    return false;
                };
                let same = a.class == b.class && a.name == b.name;
                less |= !same;
                same || b.is(&["Any"]) || b.class.is_some() && self.up(&a).iter().any(|u| u.class == b.class)
            })
            && less
    }

    /// The functions of a class that replace one of these of a class it extends.
    fn overrides(&self, class: usize, name: &str, (of, these): (usize, &[(usize, Node<'t>)])) -> Vec<(usize, Node<'t>)> {
        let c = &self.classes[class];
        let all = c.functions.get(name).into_iter().flatten().filter(|f| {
            let own = marked(**f, "override", self.src(c.fi)) && child(**f, "function_body").is_some();
            own && these.iter().any(|t| self.replaces((class, **f), (of, t.1)))
        });
        all.map(|f| (c.fi, *f)).collect()
    }

    /// Do two functions of a name, of a class and of one it extends, take the same?
    fn replaces(&self, (class, f): (usize, Node<'t>), (of, other): (usize, Node<'t>)) -> bool {
        let (fi, ofi) = (self.classes[class].fi, self.classes[of].fi);
        let (mine, its) = (signature(f, self.src(fi)), signature(other, self.src(ofi)));
        if mine.len() != its.len() || child(f, "receiver_type").is_some() != child(other, "receiver_type").is_some() {
            return false;
        }
        // `T` of the class it extends is what this one gives for it.
        let on = self.up(&Type::of(class, self.classes[class].name)).into_iter().find(|u| u.class == Some(of));
        mine.iter().zip(&its).all(|(a, b)| {
            let a = a.ty.and_then(|t| self.written(fi, t, 0));
            let b = b.ty.and_then(|t| self.written(ofi, t, 0)).and_then(|t| if let Some(on) = &on { self.seen_from(on, t) } else { Some(t) });
            let (Some(a), Some(b)) = (a, b) else { return true };
            let any = |t: &Type, fi, at| t.class.is_none() && self.generic(fi, at, &t.name).is_some();
            a.class == b.class && (a.class.is_some() || a.name == b.name) || any(&a, fi, f) || any(&b, ofi, other)
        })
    }

    /// A class's own functions of a name that a call can mean.
    fn own(&self, class: usize, name: &str, fixed: bool, site: Site<'_, 't>) -> Vec<(Fit, (usize, Node<'t>))> {
        let c = &self.classes[class];
        let inside = c.fi == site.fi && c.node.start_byte() <= site.at.start_byte() && site.at.end_byte() <= c.node.end_byte();
        let all = c.functions.get(name).into_iter().flatten().filter(|f| {
            let seen = inside || !private(**f, self.src(c.fi));
            seen && (!fixed || c.fixed.contains(&f.id())) && child(**f, "receiver_type").is_none()
        });
        all.map(|f| (self.fit(c.fi, *f, site), (c.fi, *f))).filter(|f| f.0 != Fit::No).collect()
    }

    /// Does a call make an object with the primary constructor? A class that has others may have none.
    fn primary(&self, class: &Class<'t>, site: Site<'_, 't>) -> bool {
        (class.makers.is_empty() || child(class.node, "primary_constructor").is_some()) && self.fit(class.fi, class.node, site) != Fit::No
    }

    /// Of these functions, those a call fits best.
    fn fitting(&self, all: Vec<(usize, Node<'t>)>, site: Site<'_, 't>) -> Vec<(usize, Node<'t>)> {
        let all: Vec<_> = all.into_iter().map(|f| (self.fit(f.0, f.1, site), f)).collect();
        let best = all.iter().map(|f| f.0).max().filter(|b| *b != Fit::No);
        all.into_iter().filter(|f| Some(f.0) == best).map(|f| f.1).collect()
    }

    /// Top-level functions of a name in scope, nearest first: those an import
    /// names (also from an object), the package's, those of a star import.
    fn top(&self, fi: usize, name: &str) -> Vec<(Vec<(usize, Node<'t>)>, Scoped)> {
        let scope = &self.code.scopes[fi];
        let mut tiers = Vec::new();
        let mut named = scope.imports.iter().filter(|(n, _)| n == name).peekable();
        let imported = named.peek().is_some();
        let mut out: Vec<(usize, Node)> = Vec::new();
        for (_, full) in named {
            out.extend(self.functions.get(full).into_iter().flatten());
            if let Some((object, f)) = full.rsplit_once('.')
                && let Some(all) = self.by_name.get(object.strip_suffix(".Companion").unwrap_or(object))
                && let Some(i) = self.mine(fi, all, |i| (self.classes[i].fi, self.classes[i].node))
            {
                out.extend(self.classes[i].functions.get(f).into_iter().flatten().map(|n| (self.classes[i].fi, *n)));
            }
        }
        let near = if imported && out.is_empty() { Scoped::Hidden } else { Scoped::Near };
        tiers.push((out, Scoped::Named));
        tiers.push((self.functions.get(&dotted(&scope.package, name)).cloned().unwrap_or_default(), near));
        tiers.push((scope.stars.iter().flat_map(|p| self.functions.get(&dotted(p, name)).into_iter().flatten()).copied().collect(), near));
        let here = service(&self.code.files[fi].rel);
        for (all, _) in &mut tiers {
            // A private function is seen only in its own file.
            all.retain(|(f, n)| *f == fi || !private(*n, self.src(*f)));
            if all.iter().any(|(f, _)| service(&self.code.files[*f].rel) == here) {
                all.retain(|(f, _)| service(&self.code.files[*f].rel) == here);
            }
        }
        tiers
    }

    /// Extension functions of a name in scope that extend a type; for an
    /// unknown type, the one an import names.
    fn extension(&self, on: Option<&Type>, name: &str, site: Site<'_, 't>) -> Vec<(usize, Node<'t>)> {
        let runs = |f: &(usize, Node<'t>)| child(f.1, "receiver_type").is_some() && child(f.1, "function_body").is_some();
        let top = self.top(site.fi, name);
        let Some(on) = on else {
            let all: Vec<_> = top.into_iter().filter(|(_, how)| *how == Scoped::Named).flat_map(|(all, _)| all).filter(runs).collect();
            let all = self.fitting(all, site);
            return if all.len() == 1 { all } else { Vec::new() };
        };
        let mut tiers = vec![(self.local(site, name).into_iter().map(|f| (site.fi, f)).collect::<Vec<_>>(), Scoped::Near)];
        // Declared in a class around the call.
        for t in self.around(site.fi, site.at) {
            let mut all = Vec::new();
            for c in self.up(&t).into_iter().filter_map(|u| u.class).map(|c| &self.classes[c]) {
                all.extend(c.functions.get(name).into_iter().flatten().map(|f| (c.fi, *f)));
            }
            tiers.push((all, Scoped::Near));
        }
        tiers.extend(top);
        let up = self.up(on);
        // The type a function extends, if this object is one; the inner `None` when it extends any.
        let extends = |(f, n): &(usize, Node<'t>)| -> Option<Option<Type>> {
            let t = self.extended(*f, *n)?;
            if t.class.is_none() && (t.name == "Any" || type_parameters(*n, self.src(*f)).contains(&t.name.as_str())) {
                return Some(None);
            }
            let same = |u: &Type| match (u.class, t.class) {
                (Some(a), Some(b)) => a == b,
                (None, None) => u.name == t.name || u.is(&ITERABLES) && t.is(&ITERABLES),
                _ => false,
            };
            // `List<Order>.pay()` is not for a `List<User>`.
            let is = up.iter().any(|u| same(u) && u.args.iter().zip(&t.args).all(|(a, b)| self.agree(a.as_ref(), b.as_ref())));
            is.then_some(Some(t))
        };
        for (all, how) in tiers {
            let mut all: Vec<_> = all.into_iter().filter(runs).filter_map(|f| extends(&f).map(|t| (f, t))).collect();
            // An import of a library's `map` is not for a class of the project.
            all.retain(|(_, t)| how != Scoped::Hidden || t.as_ref().is_some_and(|t| t.class.is_some()));
            let fitting = self.fitting(all.iter().map(|f| f.0).collect(), site);
            all.retain(|(f, _)| fitting.iter().any(|x| (x.0, x.1.id()) == (f.0, f.1.id())));
            // The one for the nearest type wins: `Paid.ship()` over `Order.ship()`, and that over `T.ship()`.
            let nearer = |a: &Option<Type>, b: &Option<Type>| match (a, b) {
                (Some(_), None) => true,
                (Some(a), Some(b)) => b.class.is_some() && a.class != b.class && self.up(a).iter().any(|u| u.class == b.class),
                _ => false,
            };
            let found: Vec<_> = all.iter().filter(|(_, t)| !all.iter().any(|(_, x)| nearer(x, t))).map(|f| f.0).collect();
            if !found.is_empty() {
                return found;
            }
        }
        Vec::new()
    }

    /// Can two type arguments be the same? Unknown ones can.
    fn agree(&self, a: Option<&Type>, b: Option<&Type>) -> bool {
        let (Some(a), Some(b)) = (a, b) else { return true };
        if a.is(&["Nothing"]) {
            return true;
        }
        match (a.class, b.class) {
            (Some(_), Some(_)) => self.up(a).iter().any(|u| u.class == b.class) || self.up(b).iter().any(|u| u.class == a.class),
            // `T`, or a type of another library.
            _ => a.class.is_none() && b.class.is_none() && a.name == b.name || b.class.is_none() && b.name.len() == 1,
        }
    }

    /// The classes around a node, nearest first.
    fn around(&self, fi: usize, at: Node<'t>) -> Vec<Type> {
        let mut out = Vec::new();
        let mut cur = holder(at);
        while let Some(c) = cur {
            out.extend(self.this(fi, c));
            cur = holder(c);
        }
        out
    }

    /// The functions of a name declared before the call in the nearest block that has one.
    fn local(&self, site: Site<'_, 't>, name: &str) -> Vec<Node<'t>> {
        if !self.local.contains(name) {
            return Vec::new();
        }
        let src = self.src(site.fi);
        let mut cur = site.at.parent();
        while let Some(p) = cur {
            if p.kind() == "statements" {
                let mine = |f: &Node| f.kind() == "function_declaration" && f.start_byte() < site.at.start_byte() && name_of(*f, src) == name;
                let found: Vec<Node> = named_children(p).into_iter().filter(mine).collect();
                if !found.is_empty() {
                    return found;
                }
            }
            cur = p.parent();
        }
        Vec::new()
    }

    /// The project's functions a call can run; `None` when it is not a call of the project's.
    pub(super) fn runs(&self, fi: usize, n: Node<'t>) -> Option<Runs<'t>> {
        let call = Call::of(n, self.src(fi))?;
        let f = self.resolve(call.receiver, &call.name, Site { fi, at: n, given: Some(&call), depth: 0, wide: false });
        // What is written takes another type: more likely a library's function of the name.
        if f.declared.is_empty() && !f.value || f.narrow {
            return None;
        }
        let unseen = f.declared.iter().any(|d| self.replaced_unseen(*d, &call.name));
        // `fun Any.validate()` on a type of a library, which may have its own. `T : Order` is not one.
        let bound = |t: &Type| self.generic(fi, n, &t.name).is_some_and(|g| self.stated(fi, g).is_some_and(|t| t.class.is_some()));
        let theirs = call.receiver.and_then(|r| self.ty(fi, r, 0)).filter(|t| t.class.is_none() && !bound(t));
        let theirs = theirs.is_some_and(|t| {
            let extended = |(fi, f): &(usize, Node<'t>)| child(*f, "receiver_type").map(|r| path(r, self.src(*fi)));
            let name = |e: &str| last(e.split('<').next().unwrap_or("").trim_end_matches('?')).to_string();
            let same = |e: String| e == t.name || t.is(&ITERABLES) && ITERABLES.contains(&e.as_str());
            f.functions.iter().filter_map(extended).any(|e| !same(name(&e)))
        });
        let sure = !(f.unsure || f.more || f.functions.is_empty() || unseen || theirs);
        // A companion's function has the companion as `this`, not the object that calls it.
        let id = |n| companion(n).map(|c| c.id());
        let apart = |(_, f): &(usize, Node<'t>)| companion(*f).is_some() && id(*f) != id(n);
        let whose = if f.whose == Whose::Nearest && f.functions.iter().any(apart) { Whose::Unknown } else { f.whose };
        Some(Runs { functions: f.functions, sure, whose })
    }

    /// Can something run for a function of a class that is not listed as an
    /// override: a lambda for a `fun interface`, an entry of an enum with its own,
    /// what a class delegates to, or a class of another library?
    fn replaced_unseen(&self, (fi, f): (usize, Node<'t>), name: &str) -> bool {
        let Some(&class) = holder(f).and_then(|h| self.index.get(&(fi, h.id()))) else { return false };
        let open = |m: Node| text(m, self.src(fi)).split_whitespace().any(|w| matches!(w, "open" | "override" | "abstract"));
        if !self.classes[class].interface && !child(f, "modifiers").is_some_and(open) {
            return false;
        }
        let abstracted = child(f, "function_body").is_none();
        let (mut next, mut seen) = (vec![class], HashSet::from([class]));
        while let Some(i) = next.pop() {
            let c = &self.classes[i];
            let lambda = || children(c.node).iter().take_while(|p| p.kind() != "interface").any(|p| text(*p, self.src(c.fi)) == "fun");
            let given = || {
                let delegates = |s: &Node| s.kind() == "delegation_specifier" && child(*s, "explicit_delegation").is_some();
                i != class && !c.functions.contains_key(name) && (c.library || named_children(c.node).iter().any(delegates))
            };
            let in_entry = || {
                let entries = child(c.node, "enum_class_body").map(named_children).unwrap_or_default();
                let bodies = entries.into_iter().filter(|e| e.kind() == "enum_entry").filter_map(|e| child(e, "class_body"));
                bodies.flat_map(named_children).any(|m| m.kind() == "function_declaration" && name_of(m, self.src(c.fi)) == name)
            };
            if abstracted && c.interface && lambda() || given() || in_entry() {
                return true;
            }
            next.extend(self.subs[i].iter().copied().filter(|s| seen.insert(*s)));
        }
        false
    }

    /// Is this a call of a function or value of the project that comes back? A
    /// function that gives `Nothing` does not, and a variable of an unknown type
    /// is not taken to be callable: `onFailure { error -> error("bad $error") }`.
    pub(super) fn comes_back(&self, fi: usize, n: Node<'t>) -> bool {
        let Some(call) = Call::of(n, self.src(fi)) else { return false };
        let found = self.resolve(call.receiver, &call.name, Site { fi, at: n, given: Some(&call), depth: 0, wide: false });
        found.lambda
            || call.receiver.is_none() && self.holds_lambda(fi, n, &call.name)
            || !found.narrow && found.declared.iter().any(|(fi, f)| !self.gives_nothing(*fi, *f))
    }

    /// Is the variable or property a name stands for set to a lambda or a function reference?
    fn holds_lambda(&self, fi: usize, at: Node<'t>, name: &str) -> bool {
        let lambda = |v: Node| matches!(settled(v).kind(), "lambda_literal" | "anonymous_function" | "callable_reference");
        let set = |p: Node<'t>| super::scope::declared_value(p).is_some_and(lambda);
        match self.code.bound(fi, at, name) {
            Some((_, Local::Init(v, None))) => lambda(v),
            Some((_, Local::Other(p))) => p.kind() == "property_declaration" && set(p),
            Some(_) => false,
            None => {
                let on = self.receivers(fi, at, 0).into_iter().filter_map(|r| self.find_property(&r.ty?, name, r.fixed)).next();
                let top = || self.properties.iter().filter(|(k, _)| last(k) == name).flat_map(|(_, all)| all).any(|(_, p)| set(*p));
                on.map_or_else(top, |(_, _, p)| set(p))
            }
        }
    }

    /// `fun fail(why: String): Nothing`, `fun fail(why: String) = throw Failed(why)`
    fn gives_nothing(&self, fi: usize, f: Node<'t>) -> bool {
        let src = self.src(fi);
        if let Some(t) = returns(f) {
            return last(&path(t, src)) == "Nothing";
        }
        let Some(body) = child(f, "function_body").filter(|b| text(*b, src).starts_with('=')) else { return false };
        let Some(end) = named_children(body).into_iter().rfind(|c| !c.kind().contains("comment")) else { return false };
        match end.kind() {
            "jump_expression" => true,
            "call_expression" => text(end, src).starts_with("kotlin.error(") || exits(end, src) && self.runs(fi, end).is_none(),
            _ => false,
        }
    }

    /// The functions a call or a reference runs.
    fn resolve(&self, receiver: Option<Node<'t>>, name: &str, site: Site<'_, 't>) -> Found<'t> {
        let found = self.meant(receiver, name, site);
        if site.given.is_none_or(|c| c.args.is_empty()) || !found.declared.is_empty() {
            return found;
        }
        // The code compiles, so a function that takes a narrower type than the one we know can still be meant.
        Found { narrow: true, ..self.meant(receiver, name, Site { wide: true, ..site }) }
    }

    fn meant(&self, receiver: Option<Node<'t>>, name: &str, site: Site<'_, 't>) -> Found<'t> {
        let Site { fi, at, depth, .. } = site;
        let Some(r) = receiver else { return self.unqualified(name, site) };
        if r.kind() == "super_expression" {
            let src = self.src(fi);
            // `super@Order.pay()`, `super<Audited>.pay()`
            let class = match child(r, "type_identifier") {
                Some(label) => self.around(fi, at).into_iter().find(|t| t.name == text(label, src)),
                None => self.around(fi, at).into_iter().next(),
            };
            let of = child(r, "user_type").and_then(|t| self.written(fi, t, 0));
            let mut supers = class.and_then(|t| t.class).map(|c| self.classes[c].supers.clone()).unwrap_or_default();
            // A companion extends its own.
            if let Some(companion) = companion(at).filter(|_| child(r, "type_identifier").is_none()) {
                let all = named_children(companion).into_iter().filter(|s| s.kind() == "delegation_specifier");
                supers = all
                    .filter_map(|s| child(child(s, "constructor_invocation").unwrap_or(s), "user_type"))
                    .filter_map(|t| self.written(fi, t, 0))
                    .collect();
            }
            let mut supers = supers.iter().filter(|s| of.as_ref().is_none_or(|t| t.class == s.class && t.name == s.name));
            // The function itself, not one that replaces it.
            return supers.find_map(|s| self.method(&Type { exact: true, ..s.clone() }, name, false, site)).unwrap_or_default();
        }
        let on = match r.kind() {
            // `svc::pay`, `Order::pay`
            "type_identifier" => self.name_type(fi, r, text(r, self.src(fi)), depth),
            _ => self.ty(fi, r, depth),
        };
        let Some(on) = on else { return Found { unsure: true, ..Found::sure(self.extension(None, name, site)) } };
        // `T : Order` has what an order has.
        let bound = self.generic(fi, at, &on.name).filter(|_| on.class.is_none()).and_then(|t| self.stated(fi, t));
        let on = bound.unwrap_or(on);
        if let Some(found) = self.called_on(&on, name, site) {
            return found;
        }
        // `if (order is Audited) order.ship()`: it is still an order.
        let first = Some(r).filter(|r| r.kind() == "simple_identifier").and_then(|r| self.name_type(fi, r, text(r, self.src(fi)), depth));
        first.filter(|t| t.class != on.class).and_then(|t| self.called_on(&t, name, site)).unwrap_or_default()
    }

    /// The functions of a name an object of a type has: its own, an extension,
    /// or the `invoke` of a property.
    fn called_on(&self, on: &Type, name: &str, site: Site<'_, 't>) -> Option<Found<'t>> {
        if let Some(found) = self.method(on, name, false, site) {
            return Some(Found { whose: Whose::Receiver, ..found });
        }
        let extensions = self.extension(Some(on), name, site);
        if !extensions.is_empty() {
            return Some(Found { whose: Whose::Receiver, ..Found::sure(extensions) });
        }
        // `service.validate(order)` where `validate` is a property that can be called.
        self.property(on, name, site.depth).and_then(|t| self.method(&t, "invoke", false, site))
    }

    /// What calling a variable or property runs; `None` when it cannot be
    /// called, so that a function of its name is meant.
    fn invoked(&self, value: Option<Type>, site: Site<'_, 't>) -> Option<Found<'t>> {
        // A lambda, or a value that may be one.
        let lambda = value.as_ref().is_some_and(|t| t.is(&["->"]));
        let Some(t) = value.filter(|_| !lambda) else { return Some(Found { value: true, lambda, ..Found::default() }) };
        self.method(&t, "invoke", false, site)
    }

    fn unqualified(&self, name: &str, site: Site<'_, 't>) -> Found<'t> {
        let Site { fi, at, depth, .. } = site;
        let plain = |f: &(usize, Node<'t>)| child(f.1, "receiver_type").is_none() && child(f.1, "function_body").is_some();
        let local = self.fitting(self.local(site, name).into_iter().map(|f| (fi, f)).filter(plain).collect(), site);
        if !local.is_empty() {
            return Found { whose: Whose::Around, ..Found::sure(local) };
        }
        if self.code.bound(fi, at, name).is_some()
            && let Some(found) = self.invoked(self.name_type(fi, at, name, depth), site)
        {
            return found;
        }
        let receivers = self.receivers(fi, at, depth);
        // A `this` of an unknown or another library's type may have the function itself.
        let mut unsure = false;
        let whose = |nearest: bool| if nearest { Whose::Nearest } else { Whose::Unknown };
        for This { ty, fixed, nearest } in &receivers {
            let Some(t) = ty else {
                unsure = true;
                continue;
            };
            if t.is(&["Builder"]) {
                if BUILDING.contains(&name) {
                    return Found::default();
                }
                continue;
            }
            if let Some(found) = self.method(t, name, *fixed, site) {
                return Found { unsure, whose: whose(*nearest), ..found };
            }
            if let Some((on, pfi, p)) = self.find_property(t, name, *fixed)
                && let Some(found) = self.invoked(self.declared_type(pfi, p, depth).and_then(|t| self.seen_from(&on, t)), site)
            {
                return Found { unsure, ..found };
            }
            unsure |= t.class.is_none() || !fixed && self.up(t).iter().any(|u| u.class.is_some_and(|c| self.classes[c].library));
        }
        for (nearest, t) in receivers.iter().filter(|r| !r.fixed).filter_map(|r| Some((r.nearest, r.ty.as_ref()?))) {
            let functions = self.extension(Some(t), name, site);
            if !functions.is_empty() {
                return Found { unsure, whose: whose(nearest), ..Found::sure(functions) };
            }
        }
        // A local extension function, on a `this` whose type is not stated.
        let local = self.fitting(self.local(site, name).into_iter().map(|f| (fi, f)).collect(), site);
        if !local.is_empty() {
            return Found { unsure: true, ..Found::sure(local) };
        }
        for (functions, how) in self.top(fi, name).into_iter().filter(|(_, how)| *how != Scoped::Hidden) {
            let functions = self.fitting(functions.into_iter().filter(plain).collect(), site);
            if !functions.is_empty() {
                // An import that names the function is there for a call like this one.
                return Found { unsure: unsure && how != Scoped::Named, ..Found::sure(functions) };
            }
        }
        if name.starts_with(char::is_uppercase) {
            return Found::default();
        }
        // `loadOrders()` where `loadOrders` is a property with an `invoke`.
        let found = self.name_type(fi, at, name, depth).and_then(|t| self.method(&t, "invoke", false, site));
        Found { unsure, ..found.unwrap_or_default() }
    }
}

/// The class or `object : Handler { }` a node is in.
fn holder(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur.filter(|p| !CLASSES.contains(&p.kind()) && p.kind() != "object_literal") {
        cur = p.parent();
    }
    cur
}

/// The companion object a node is in, if no other class or object is nearer.
fn companion(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur.filter(|p| !CLASSES.contains(&p.kind()) && p.kind() != "object_literal") {
        if p.kind() == "companion_object" {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

/// A call, also one written `order shipTo address`.
fn call_of<'t>(n: Node<'t>, src: &str) -> Option<Call<'t>> {
    if n.kind() != "infix_expression" {
        return Call::of(n, src);
    }
    let [on, name, value] = named_children(n)[..] else { return None };
    (name.kind() == "simple_identifier").then(|| Call {
        name: text(name, src).to_string(),
        receiver: Some(on),
        args: vec![(None, value)],
        lambda: None,
    })
}

/// The value a branch ends with.
fn settled(n: Node) -> Node {
    let mut n = n;
    while matches!(n.kind(), "control_structure_body" | "statements" | "parenthesized_expression")
        && let Some(end) = named_children(n).into_iter().rfind(|c| !c.kind().contains("comment"))
    {
        n = end;
    }
    n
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

/// What a class body declares, and its companion's; the flag says it needs no instance.
fn members(class: Node) -> Vec<(Node, bool)> {
    fn body(n: Node) -> Vec<Node> {
        named_children(n).into_iter().find(|c| matches!(c.kind(), "class_body" | "enum_class_body")).map(named_children).unwrap_or_default()
    }
    let object = class.kind() == "object_declaration";
    let mut out = Vec::new();
    for m in body(class) {
        if m.kind() == "companion_object" {
            out.extend(body(m).into_iter().map(|m| (m, true)));
        } else {
            out.push((m, object));
        }
    }
    out
}

/// A call found in the source, before it goes into the graph.
struct Link<'t> {
    from: String,
    to: String,
    name: String,
    target: (usize, Node<'t>),
    at: Node<'t>,
    why: (Confidence, &'static str),
}

pub(super) fn calls(files: &[SourceFile], flow: &mut Flow) {
    let c = Calls::new(files);
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        // One call can resolve to several functions; they stay in the order of the source.
        let mut found: BTreeMap<(usize, usize), (Node, Found, bool)> = BTreeMap::new();
        let mut links: Vec<Link> = Vec::new();
        walk(file.tree_root(), &mut |n| {
            let key = (n.start_byte(), n.end_byte());
            if let Some(call) = call_of(n, src) {
                let site = Site { fi, at: n, given: Some(&call), depth: 0, wide: false };
                found.insert(key, (n, c.resolve(call.receiver, &call.name, site), false));
                if call.name.starts_with(char::is_uppercase)
                    && let Some(class) = c.ty(fi, n, 0).and_then(|t| t.class).map(|i| &c.classes[i]).filter(|k| k.name == call.name)
                    && (class.starts || !c.primary(class, site) && class.makers.iter().any(|m| c.fit(class.fi, *m, site) != Fit::No))
                    && let Some(from) = caller(file, n, flow)
                {
                    let made = format!("new {}", class.name);
                    let owner = class_path(class.node, c.src(class.fi));
                    links.push(Link {
                        from,
                        to: fn_id(&files[class.fi].rel, Some(&owner), &made),
                        name: format!("{owner}.{made}"),
                        target: (class.fi, class.node),
                        at: n,
                        why: (Confidence::High, "creates an instance of this class"),
                    });
                }
            } else if let Some((name, on)) = reference(n, src) {
                found.insert(key, (n, c.resolve(on, name, Site { fi, at: n, given: None, depth: 0, wide: false }), true));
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
            let why = if f.unsure {
                (Confidence::Medium, "the only function in scope that fits; the type it is called on is not stated")
            } else if f.narrow {
                (Confidence::Medium, "the only function that fits; it takes a narrower type than the argument is known to have")
            } else if targets.len() > 1 || f.more {
                (Confidence::Medium, "one of the functions the receiver's type gives")
            } else if given {
                (Confidence::High, "given as a function reference")
            } else {
                (Confidence::High, "the receiver's type, or the scope of the call, gives this function")
            };
            for (to, (name, tfi, t)) in targets {
                links.push(Link { from: from.clone(), to, name, target: (tfi, t), at: n, why });
            }
        }
        // One link stands for every call between two functions; the surest says how sure it is.
        let mut best: HashMap<(&str, &str), (Confidence, &str)> = HashMap::new();
        for l in &links {
            let why = best.entry((&l.from, &l.to)).or_insert(l.why);
            if l.why.0 == Confidence::High && why.0 != Confidence::High {
                *why = l.why;
            }
        }
        for l in links.iter().filter(|l| l.from != l.to) {
            let (tfi, t) = l.target;
            let (confidence, reason) = best[&(l.from.as_str(), l.to.as_str())];
            flow.function(&l.to, &l.name, loc(&files[tfi], t));
            flow.call(&l.from, &l.to, loc(file, l.at), confidence, reason);
        }
    }
}

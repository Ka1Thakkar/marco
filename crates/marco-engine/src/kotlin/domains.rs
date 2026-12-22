//! Kotlin: enum classes and sealed types as state domains, properties typed
//! with them as holders, and the writes to those properties as transitions.
//!
//! A write is an assignment (`order.status = Status.PAID`), a `copy` of a
//! data class (`order.copy(status = Status.PAID)`), or a new value for an
//! observable (`_state.value = ...`, `_state.update { ... }`); a constructor
//! call that gives the property a state creates the object in it. The value's
//! own type says which domain a write belongs to, so names are resolved as
//! Kotlin does: enclosing classes, imports (with aliases), the package, star
//! imports.
//!
//! The prior state comes from what must hold where the write is: the `when`
//! branch or `if` around it, and the `require`, `check` and early exits before
//! it. A test counts only when it reads the same object the write changes. An
//! enum's states are all known, so a negative test leaves the others. A test
//! may sit behind a property or function of the class (`if (!order.isOpen) return`),
//! and a state passed to a function is read from the calls that pass it.
use std::collections::{BTreeSet, HashMap, HashSet};

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use super::flow::{CLASSES, Call, annotations, child, name_of};
use crate::domains::new_domain;
use crate::model::{Domain, Guard, Holder, Realm, Transition};
use crate::source::SourceFile;
use crate::syntax::{children, loc, named_children, one_line, text, walk};

/// Observables that hold a value: written through `.value` and the calls below.
const CELLS: [&str; 5] = ["MutableStateFlow", "MutableLiveData", "MutableState", "MutableSharedFlow", "BehaviorSubject"];
const CELL_SETTERS: [&str; 5] = ["setValue", "postValue", "emit", "tryEmit", "onNext"];
const CELL_UPDATES: [&str; 3] = ["update", "updateAndGet", "getAndUpdate"];
/// Scope functions whose lambda reads its receiver as `this`, and as `it`.
const AS_THIS: [&str; 2] = ["apply", "run"];
const AS_IT: [&str; 4] = ["let", "also", "takeIf", "takeUnless"];
const COLLECTIONS: [&str; 6] = ["listOf", "setOf", "arrayOf", "hashSetOf", "mutableSetOf", "of"];
const MAX_DEPTH: usize = 6;
/// How far a state is followed from a parameter to the calls that give it.
const MAX_HOPS: usize = 2;
const MAX_CALLERS: usize = 24;

/// States of one domain, as indexes into its values.
type States = BTreeSet<usize>;

/// What names mean in a file.
struct Scope {
    package: String,
    /// The name an import gives (its alias if it has one) and what it stands for.
    imports: Vec<(String, String)>,
    stars: Vec<String>,
}

impl Scope {
    fn of(file: &SourceFile) -> Scope {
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
fn path(n: Node, src: &str) -> String {
    text(n, src).split_whitespace().collect()
}

fn last(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

fn dotted(prefix: &str, name: &str) -> String {
    if prefix.is_empty() { name.to_string() } else { format!("{prefix}.{name}") }
}

/// `OrderStatus`, `UiState`: a sealed type is read as a state only when it is
/// named as one. Most are results, commands and errors.
fn state_name(name: &str) -> bool {
    ["Status", "State", "Stage", "Phase"].iter().any(|s| name.ends_with(s))
}

/// What a name is bound to inside a function.
#[derive(Clone, Copy)]
enum Local<'t> {
    /// A `val` and its initializer; with an index, one part of `val (a, b) = ...`.
    Init(Node<'t>, Option<usize>),
    /// A parameter: its function and place in the list.
    Param(Node<'t>, usize),
    /// A `var`, or a loop or lambda variable: not followed.
    Other,
}

/// The property a value is for, as the function that gives the value sees it.
#[derive(Clone)]
struct Held {
    field: String,
    /// An observable: the state is its `.value`.
    cell: bool,
    /// The object as text (`this`, `order`, `ui.value`), to match with guards;
    /// `None` when a caller's function does not show which it is.
    object: Option<String>,
    /// Calls followed so far.
    hops: usize,
}

/// One value a write may give, the node that names it and the object as seen there.
struct Leaf<'t> {
    domain: usize,
    value: usize,
    fi: usize,
    node: Node<'t>,
    held: Held,
}

/// What a node of the syntax tree writes: the property and the object it is on.
struct Target<'t> {
    held: Held,
    fresh: bool,
    value: Node<'t>,
    /// Where the write happens, for the guards around it.
    site: Node<'t>,
}

/// The properties that hold a domain's states.
#[derive(Default, Clone)]
struct Names {
    plain: HashSet<String>,
    cells: HashSet<String>,
}

impl Names {
    fn has(&self, field: &str, cell: bool) -> bool {
        if cell { self.cells.contains(field) } else { self.plain.contains(field) }
    }
}

/// A function or property of a class that is one expression: its file, class and expression.
type Member<'t> = (usize, usize, Node<'t>);

struct Reader<'t> {
    files: &'t [SourceFile],
    scopes: Vec<Scope>,
    /// Classes, interfaces and objects by qualified name.
    classes: HashMap<String, (usize, Node<'t>)>,
    /// Enum classes and sealed types by qualified name.
    types: HashMap<String, usize>,
    /// Enum entries and sealed subtypes by qualified name: domain and value.
    constants: HashMap<String, (usize, usize)>,
    /// Properties of files, objects and companions that are given a value.
    properties: HashMap<String, (usize, Node<'t>)>,
    /// What a class's functions without parameters and its properties give, by name.
    members: HashMap<String, Vec<Member<'t>>>,
    /// The files with a function of a name that has a body, and every call by name.
    bodies: HashMap<&'t str, Vec<usize>>,
    calls: HashMap<String, Vec<(usize, Node<'t>)>>,
    names: Vec<Names>,
    /// The classes and interfaces (file, node) with a property that holds the domain.
    owners: Vec<HashSet<(usize, usize)>>,
    /// The enum class or sealed type of each domain.
    declared: Vec<(usize, usize)>,
    domains: Vec<Domain>,
}

pub(super) fn domains(files: &[SourceFile]) -> Vec<Domain> {
    let mut r = Reader {
        files,
        scopes: files.iter().map(Scope::of).collect(),
        classes: HashMap::new(),
        types: HashMap::new(),
        constants: HashMap::new(),
        properties: HashMap::new(),
        members: HashMap::new(),
        bodies: HashMap::new(),
        calls: HashMap::new(),
        names: Vec::new(),
        owners: Vec::new(),
        declared: Vec::new(),
        domains: Vec::new(),
    };
    let ids = r.declare();
    if r.domains.is_empty() {
        return Vec::new();
    }
    r.holders();
    for (fi, file) in files.iter().enumerate() {
        let mut found = Vec::new();
        walk(file.tree_root(), &mut |n| found.extend(r.targets(fi, n)));
        for t in found {
            r.write(fi, &t);
        }
    }
    // Two held types with one name keep apart by their qualified names.
    let mut held: Vec<(Domain, String)> = r.domains.into_iter().zip(ids).filter(|(d, _)| !d.holders.is_empty()).collect();
    let mut count: HashMap<String, usize> = HashMap::new();
    for (d, _) in &held {
        *count.entry(d.name.clone()).or_default() += 1;
    }
    for (d, id) in &mut held {
        if count[&d.name] > 1 {
            d.id = format!("kotlin:{id}");
        }
    }
    held.into_iter().map(|(d, _)| d).collect()
}

impl<'t> Reader<'t> {
    fn src(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    /// `shop.Order` for the class `n` is, or is in. A companion's members are its class's.
    fn qualified(&self, fi: usize, n: Node) -> String {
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
    fn lookup<T: Copy>(&self, map: &HashMap<String, T>, fi: usize, at: Node, name: &str) -> Option<T> {
        let mut cur = Some(at);
        while let Some(p) = cur {
            if CLASSES.contains(&p.kind())
                && let Some(v) = map.get(&dotted(&self.qualified(fi, p), name))
            {
                return Some(*v);
            }
            cur = p.parent();
        }
        let scope = &self.scopes[fi];
        let (first, rest) = name.split_once('.').map_or((name, None), |(a, b)| (a, Some(b)));
        if let Some((_, full)) = scope.imports.iter().find(|(n, _)| n == first) {
            return map.get(&rest.map_or_else(|| full.clone(), |r| dotted(full, r))).copied();
        }
        std::iter::once(&scope.package).chain(&scope.stars).find_map(|p| map.get(&dotted(p, name))).or_else(|| map.get(name)).copied()
    }

    /// Finds every type, and makes a domain of each enum class and sealed state.
    /// Returns the qualified name of each domain.
    fn declare(&mut self) -> Vec<String> {
        let mut ids = Vec::new();
        let mut sealed = Vec::new();
        for fi in 0..self.files.len() {
            let src = self.src(fi);
            let file = &self.files[fi];
            let mut classes = Vec::new();
            let mut properties = Vec::new();
            walk(file.tree_root(), &mut |n| {
                if let Some(call) = Call::of(n, src) {
                    self.calls.entry(call.name).or_default().push((fi, n));
                }
                if n.kind() == "function_declaration" && child(n, "function_body").is_some() {
                    self.bodies.entry(name_of(n, src)).or_default().push(fi);
                }
                if let Some((name, expression)) = answer(n, src)
                    && let Some(class) = class_of(n)
                {
                    self.members.entry(name.to_string()).or_default().push((fi, class.id(), expression));
                }
                if CLASSES.contains(&n.kind()) {
                    classes.push(n);
                } else if n.kind() == "property_declaration" && n.parent().is_some_and(|p| matches!(p.kind(), "class_body" | "source_file")) {
                    properties.push(n);
                }
            });
            for p in properties {
                if let Some((name, _, Some(init))) = declared(p, src) {
                    self.properties.insert(dotted(&self.qualified(fi, p), name), (fi, init));
                }
            }
            for n in classes {
                let id = self.qualified(fi, n);
                self.classes.insert(id.clone(), (fi, n));
                let name = name_of(n, src);
                let d = self.domains.len();
                if let Some(body) = child(n, "enum_class_body") {
                    let values: Vec<String> =
                        named_children(body).into_iter().filter(|e| e.kind() == "enum_entry").map(|e| name_of(e, src).to_string()).collect();
                    if values.len() < 2 {
                        continue;
                    }
                    for (i, v) in values.iter().enumerate() {
                        self.constants.insert(dotted(&id, v), (d, i));
                    }
                    self.domains.push(new_domain(name, Realm::Lang("kotlin"), values, loc(file, n)));
                } else if state_name(name) && child(n, "modifiers").is_some_and(|m| text(m, src).split_whitespace().any(|w| w == "sealed")) {
                    self.domains.push(new_domain(name, Realm::Lang("kotlin"), vec![], loc(file, n)));
                    sealed.push(d);
                } else {
                    continue;
                }
                self.types.insert(id.clone(), d);
                self.declared.push((fi, n.id()));
                ids.push(id);
            }
        }
        // A sealed type's states are its direct subtypes.
        let mut subtypes = Vec::new();
        for (id, (fi, n)) in &self.classes {
            for s in named_children(*n).into_iter().filter(|c| c.kind() == "delegation_specifier") {
                let ty = child(s, "user_type").or_else(|| child(s, "constructor_invocation").and_then(|c| child(c, "user_type")));
                let Some(ty) = ty else { continue };
                // The supertype is named from outside the class itself.
                let at = n.parent().unwrap_or(*n);
                let Some(d) = self.lookup(&self.types, *fi, at, &bare(ty, self.src(*fi))) else { continue };
                if sealed.contains(&d) {
                    subtypes.push((d, *fi, n.start_byte(), id.clone(), name_of(*n, self.src(*fi))));
                }
            }
        }
        subtypes.sort();
        for (d, _, _, id, name) in subtypes {
            self.constants.insert(id, (d, self.domains[d].values.len()));
            self.domains[d].values.push(name.to_string());
        }
        self.names = vec![Names::default(); self.domains.len()];
        self.owners = vec![HashSet::new(); self.domains.len()];
        ids
    }

    /// The domain a type names, and whether an observable holds it.
    fn typed(&self, fi: usize, ty: Node) -> Option<(usize, bool)> {
        let src = self.src(fi);
        let name = bare(ty, src);
        if CELLS.contains(&last(&name)) {
            let mut inner = None;
            walk(ty, &mut |n| {
                if n.kind() == "type_projection" && inner.is_none() {
                    inner = n.named_child(0);
                }
            });
            return self.lookup(&self.types, fi, ty, &bare(inner?, src)).map(|d| (d, true));
        }
        self.lookup(&self.types, fi, ty, &name).map(|d| (d, false))
    }

    /// The domain an initializer shows a property without a type to hold:
    /// `Status.NEW`, `MutableStateFlow<State>(...)`, `mutableStateOf(State.NEW)`.
    fn inferred(&self, fi: usize, init: Node<'t>) -> Option<(usize, bool, Option<usize>)> {
        if let Some((d, v)) = self.constant(fi, init) {
            return Some((d, false, Some(v)));
        }
        let src = self.src(fi);
        let call = Call::of(init, src)?;
        if !CELLS.contains(&call.name.as_str()) && call.name != "mutableStateOf" {
            return None;
        }
        let given = call.args.first().and_then(|(_, v)| self.constant(fi, *v));
        let mut stated = None;
        if let Some(types) = child(init, "call_suffix").and_then(|s| child(s, "type_arguments")) {
            stated = child(types, "type_projection").and_then(|t| t.named_child(0)).and_then(|t| self.lookup(&self.types, fi, t, &bare(t, src)));
        }
        let d = stated.or(given.map(|(d, _)| d))?;
        Some((d, true, given.filter(|(g, _)| *g == d).map(|(_, v)| v)))
    }

    /// Properties, in class bodies and primary constructors, that hold a state.
    fn holders(&mut self) {
        for fi in 0..self.files.len() {
            let src = self.src(fi);
            let file = &self.files[fi];
            let mut found = Vec::new();
            walk(file.tree_root(), &mut |n| {
                let is_property = n.kind() == "property_declaration" && n.parent().is_some_and(|p| matches!(p.kind(), "class_body" | "ERROR"));
                let is_parameter = n.kind() == "class_parameter" && child(n, "binding_pattern_kind").is_some();
                if is_property || is_parameter {
                    found.push(n);
                }
            });
            for n in found {
                let Some((name, ty, init)) = declared(n, src) else { continue };
                let shown = init.and_then(|i| self.inferred(fi, i));
                let (d, cell) = match (ty.and_then(|t| self.typed(fi, t)), shown) {
                    (Some((d, cell)), shown) => (d, cell || shown.is_some_and(|(s, cell, _)| s == d && cell)),
                    (None, Some((d, cell, _))) if ty.is_none() => (d, cell),
                    _ => continue,
                };
                // `var state by mutableStateOf(State.IDLE)` is read and written as a plain property.
                let delegated = child(n, "property_delegate").is_some();
                let names = &mut self.names[d];
                if cell && !delegated {
                    names.cells.insert(name.trim_start_matches('_').to_string());
                } else {
                    names.plain.insert(name.to_string());
                }
                // An interface's property, and one that is worked out when read, hold nothing.
                let Some(class) = class_of(n) else { continue };
                self.owners[d].insert((fi, class.id()));
                let computed = child(n, "getter").is_some() || n.next_named_sibling().is_some_and(|s| s.kind() == "getter");
                let interface = children(class).iter().any(|c| c.kind() == "interface");
                if computed || interface || child(class, "enum_class_body").is_some() {
                    continue;
                }
                let default = shown.filter(|(s, _, _)| *s == d).and_then(|(_, _, v)| v).map(|v| self.domains[d].values[v].clone());
                let domain = &mut self.domains[d];
                if let Some(v) = &default
                    && !domain.initial.contains(v)
                {
                    domain.initial.push(v.clone());
                }
                let owner = name_of(class, src).to_string();
                domain.holders.push(Holder { owner, field: name.to_string(), location: loc(file, n), default, local: false });
            }
        }
    }

    /// The state a node names: `Status.PAID`, an imported `PAID`, `Load.Failed(e)`.
    fn constant(&self, fi: usize, n: Node) -> Option<(usize, usize)> {
        let src = self.src(fi);
        let name = match n.kind() {
            "parenthesized_expression" => return self.constant(fi, n.named_child(0)?),
            "simple_identifier" | "navigation_expression" => path(n, src),
            // A sealed state with data is made by a call.
            "call_expression" if n.named_child(0).is_some_and(|c| matches!(c.kind(), "simple_identifier" | "navigation_expression")) => {
                path(n.named_child(0)?, src)
            }
            "user_type" => bare(n, src),
            _ => return None,
        };
        if !name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.')) {
            return None;
        }
        self.lookup(&self.constants, fi, n, &name)
    }

    /// The local or parameter `name` is where `at` is, if it is not a property.
    fn local(&self, fi: usize, at: Node<'t>, name: &str) -> Option<Local<'t>> {
        let src = self.src(fi);
        let named = |n: Node| child(n, "simple_identifier").is_some_and(|s| text(s, src) == name);
        let mut cur = at;
        while let Some(p) = cur.parent() {
            match p.kind() {
                "statements" => {
                    for s in named_children(p).into_iter().take_while(|s| s.end_byte() <= cur.start_byte()).collect::<Vec<_>>().into_iter().rev() {
                        if s.kind() != "property_declaration" {
                            continue;
                        }
                        let fixed = child(s, "binding_pattern_kind").is_some_and(|k| text(k, src) == "val");
                        let init = declared_value(s);
                        if child(s, "variable_declaration").is_some_and(named) {
                            return Some(init.filter(|_| fixed).map_or(Local::Other, |i| Local::Init(i, None)));
                        }
                        let part = child(s, "multi_variable_declaration").and_then(|m| named_children(m).into_iter().position(named));
                        if let Some(i) = part {
                            return Some(init.filter(|_| fixed).map_or(Local::Other, |v| Local::Init(v, Some(i))));
                        }
                    }
                }
                "lambda_literal" => {
                    let params = child(p, "lambda_parameters").map(named_children).unwrap_or_default();
                    if params.into_iter().any(|v| named(v) || named_children(v).into_iter().any(named)) {
                        return Some(Local::Other);
                    }
                }
                "when_expression" => {
                    if let Some(s) = child(p, "when_subject")
                        && s.id() != cur.id()
                        && child(s, "variable_declaration").is_some_and(named)
                    {
                        return named_children(s).last().map(|v| Local::Init(*v, None));
                    }
                }
                "for_statement" if named_children(p).into_iter().any(|v| v.kind() == "variable_declaration" && named(v)) => {
                    return Some(Local::Other);
                }
                "function_declaration" | "anonymous_function" | "secondary_constructor" => {
                    let params = child(p, "function_value_parameters").map(named_children).unwrap_or_default();
                    if let Some(i) = params.into_iter().filter(|v| v.kind() == "parameter").position(named) {
                        return Some(if p.kind() == "function_declaration" { Local::Param(p, i) } else { Local::Other });
                    }
                }
                k if CLASSES.contains(&k) => return None,
                _ => {}
            }
            cur = p;
        }
        None
    }

    /// The expression a scope function's lambda calls `this` (`order.apply { }`,
    /// `with(order) { }`) where `at` is.
    fn receiver(&self, fi: usize, at: Node<'t>) -> Option<Node<'t>> {
        let mut cur = at.parent();
        while let Some(p) = cur {
            if p.kind() == "lambda_literal"
                && let Some(call) = called(p).and_then(|c| Call::of(c, self.src(fi)))
            {
                if AS_THIS.contains(&call.name.as_str()) && call.receiver.is_some() {
                    return call.receiver;
                }
                if call.name == "with" && call.receiver.is_none() {
                    return call.args.first().map(|(_, v)| *v);
                }
            }
            if p.kind() == "function_declaration" || CLASSES.contains(&p.kind()) {
                return None;
            }
            cur = p.parent();
        }
        None
    }

    /// The expression a lambda parameter stands for: `it`, or `o` in
    /// `order.let { o -> }`. The flag says it is an observable's value.
    fn passed(&self, fi: usize, at: Node<'t>, name: &str) -> Option<(Node<'t>, bool)> {
        let src = self.src(fi);
        let mut cur = at.parent();
        while let Some(p) = cur {
            if p.kind() == "lambda_literal" {
                let params = child(p, "lambda_parameters").map(named_children).unwrap_or_default();
                let mine = match params.as_slice() {
                    [] => name == "it",
                    [one] => child(*one, "simple_identifier").is_some_and(|s| text(s, src) == name),
                    _ => false,
                };
                if mine {
                    let call = called(p).and_then(|c| Call::of(c, src))?;
                    let update = CELL_UPDATES.contains(&call.name.as_str());
                    return call.receiver.filter(|_| update || AS_IT.contains(&call.name.as_str())).map(|r| (r, update));
                }
            }
            if p.kind() == "function_declaration" {
                return None;
            }
            cur = p.parent();
        }
        None
    }

    /// An object as text that is the same wherever the same object is meant:
    /// `this`, `order`, `ui.value`.
    fn object(&self, fi: usize, n: Node<'t>, depth: usize) -> String {
        let src = self.src(fi);
        if depth > MAX_DEPTH {
            return path(n, src);
        }
        match n.kind() {
            "parenthesized_expression" | "postfix_expression" => n.named_child(0).map(|c| self.object(fi, c, depth + 1)).unwrap_or_default(),
            "this_expression" => match self.receiver(fi, n) {
                Some(r) if n.named_child_count() == 0 => self.object(fi, r, depth + 1),
                _ => "this".into(),
            },
            "simple_identifier" => match self.passed(fi, n, text(n, src)) {
                Some((r, update)) => format!("{}{}", self.object(fi, r, depth + 1), if update { ".value" } else { "" }),
                None => text(n, src).trim_start_matches('_').to_string(),
            },
            "navigation_expression" => match (n.named_child(0), member(n, src)) {
                (Some(o), Some(name)) => match self.object(fi, o, depth + 1).as_str() {
                    "this" => name.trim_start_matches('_').to_string(),
                    o => format!("{o}.{name}"),
                },
                _ => path(n, src),
            },
            _ => path(n, src),
        }
    }

    /// The object an unqualified property belongs to.
    fn implicit(&self, fi: usize, at: Node<'t>) -> String {
        self.receiver(fi, at).map_or_else(|| "this".into(), |r| self.object(fi, r, 0))
    }

    /// Is this object made here: a constructor call, or a `val` set to one?
    fn made(&self, fi: usize, n: Node<'t>, depth: usize) -> bool {
        let src = self.src(fi);
        if depth > MAX_DEPTH {
            return false;
        }
        match n.kind() {
            "call_expression" => Call::of(n, src).is_some_and(|c| {
                if AS_THIS[..1].contains(&c.name.as_str()) || c.name == "also" {
                    return c.receiver.is_some_and(|r| self.made(fi, r, depth + 1));
                }
                c.name.starts_with(char::is_uppercase)
            }),
            "simple_identifier" => match (self.passed(fi, n, text(n, src)), self.local(fi, n, text(n, src))) {
                (Some((r, false)), _) => self.made(fi, r, depth + 1),
                (None, Some(Local::Init(v, None))) => self.made(fi, v, depth + 1),
                _ => false,
            },
            _ => false,
        }
    }

    /// A property reached at `n` and the object it is on: `status`, `this.status`, `order?.status`,
    /// `_state.value` (the observable `state`).
    fn property(&self, fi: usize, n: Node<'t>) -> Option<(String, bool, String, Option<Node<'t>>)> {
        let src = self.src(fi);
        match n.kind() {
            "simple_identifier" => {
                let name = text(n, src);
                match self.local(fi, n, name) {
                    Some(_) => None,
                    None if name == "it" => None,
                    None => Some((name.to_string(), false, self.implicit(fi, n), self.receiver(fi, n))),
                }
            }
            "navigation_expression" | "directly_assignable_expression" => {
                let on = n.named_child(0)?;
                let Some(name) = member(n, src) else { return self.property(fi, on) };
                if name == "value" {
                    let (cell, object) = match on.kind() {
                        "navigation_expression" => (member(on, src)?, self.object(fi, on.named_child(0)?, 0)),
                        "simple_identifier" => (text(on, src), self.implicit(fi, on)),
                        _ => return None,
                    };
                    return Some((cell.trim_start_matches('_').to_string(), true, object, None));
                }
                Some((name.to_string(), false, self.object(fi, on, 0), Some(on)))
            }
            _ => None,
        }
    }

    /// The writes a node makes, each still to be matched with a domain.
    fn targets(&self, fi: usize, n: Node<'t>) -> Vec<Target<'t>> {
        let src = self.src(fi);
        if n.kind() == "assignment" {
            let (Some(to), Some(value)) = (n.named_child(0), named_children(n).last().copied()) else { return vec![] };
            if src[to.end_byte()..value.start_byte()].trim() != "=" {
                return vec![];
            }
            // `if (paid) a() else order.status = X` parses as one assignment whose
            // target is the whole `if`; the target is what its last branch ends with.
            let mut to = to;
            while let Some(inner) = to.named_child(0).filter(|c| c.kind() == "if_expression") {
                let Some(body) = named_children(inner).last().and_then(|b| named_children(*b).last().copied()) else { return vec![] };
                to = body;
            }
            let Some((field, cell, object, on)) = self.property(fi, to) else { return vec![] };
            let fresh = match on {
                Some(o) => self.made(fi, o, 0),
                None => object == "this" && in_constructor(n, src),
            };
            return vec![Target { held: Held { field, cell, object: Some(object), hops: 0 }, fresh, value, site: to }];
        }
        let Some(call) = Call::of(n, src) else { return vec![] };
        if call.name == "copy" {
            let object = match call.receiver {
                Some(r) => self.object(fi, r, 0),
                None => self.implicit(fi, n),
            };
            let of = |(k, v): &(Option<String>, Node<'t>)| {
                let field = k.clone()?;
                let held = Held { field, cell: false, object: Some(object.clone()), hops: 0 };
                Some(Target { held, fresh: false, value: *v, site: v.parent()? })
            };
            return call.args.iter().filter_map(of).collect();
        }
        if let Some(r) = call.receiver {
            let value = match (call.args.as_slice(), call.lambda) {
                ([(_, v)], None) if CELL_SETTERS.contains(&call.name.as_str()) => Some(*v),
                ([], Some(l)) if CELL_UPDATES.contains(&call.name.as_str()) => child(l, "statements").and_then(|s| named_children(s).last().copied()),
                _ => None,
            };
            if let Some(value) = value {
                let (field, object) = match r.kind() {
                    "simple_identifier" => (text(r, src), self.implicit(fi, r)),
                    "navigation_expression" => match (member(r, src), r.named_child(0)) {
                        (Some(f), Some(o)) => (f, self.object(fi, o, 0)),
                        _ => return vec![],
                    },
                    _ => return vec![],
                };
                let field = field.trim_start_matches('_').to_string();
                return vec![Target { held: Held { field, cell: true, object: Some(object), hops: 0 }, fresh: false, value, site: n }];
            }
        }
        // `Order(id, status = Status.NEW)`
        let Some(callee) = n.named_child(0) else { return vec![] };
        let Some((cfi, class)) = self.lookup(&self.classes, fi, n, &path(callee, src)) else { return vec![] };
        let params = child(class, "primary_constructor").map(named_children).unwrap_or_default();
        let mut out = Vec::new();
        for (i, p) in params.into_iter().filter(|p| p.kind() == "class_parameter").enumerate() {
            if child(p, "binding_pattern_kind").is_none() {
                continue;
            }
            let Some((field, _, _)) = declared(p, self.src(cfi)) else { continue };
            if let Some(v) = argument(&call, i, field) {
                let held = Held { field: field.into(), cell: false, object: None, hops: 0 };
                out.push(Target { held, fresh: true, value: v, site: v.parent().unwrap_or(n) });
            }
        }
        out
    }

    /// Every state a value can be, or `None` when one of them is not known. A
    /// branch that leaves the function, gives `null` or keeps the state adds nothing.
    fn leaves(&self, fi: usize, n: Node<'t>, part: Option<usize>, held: &Held, depth: usize) -> Option<Vec<Leaf<'t>>> {
        let src = self.src(fi);
        if depth > MAX_DEPTH {
            return None;
        }
        let all = |nodes: Vec<Node<'t>>| -> Option<Vec<Leaf<'t>>> {
            let mut out = Vec::new();
            for b in nodes {
                out.extend(self.leaves(fi, b, part, held, depth + 1)?);
            }
            Some(out)
        };
        if exits(n, src) || n.kind() == "null_literal" {
            return Some(vec![]);
        }
        match n.kind() {
            "parenthesized_expression" => return self.leaves(fi, n.named_child(0)?, part, held, depth + 1),
            // A block's value is its last statement's.
            "control_structure_body" | "statements" => return self.leaves(fi, named_children(n).last().copied()?, part, held, depth),
            "if_expression" => return all(vec![n.child_by_field_name("consequence")?, n.child_by_field_name("alternative")?]),
            "when_expression" => {
                let entries = named_children(n).into_iter().filter(|e| e.kind() == "when_entry");
                return all(entries.map(|e| child(e, "control_structure_body")).collect::<Option<Vec<_>>>()?);
            }
            "infix_expression" if part.is_some() => {
                let [a, to, b] = named_children(n)[..] else { return None };
                if text(to, src) != "to" {
                    return None;
                }
                return self.leaves(fi, if part == Some(0) { a } else { b }, None, held, depth + 1);
            }
            _ if part.is_some() => return None,
            _ => {}
        }
        if let Some((domain, value)) = self.constant(fi, n) {
            return Some(vec![Leaf { domain, value, fi, node: n, held: held.clone() }]);
        }
        if n.kind() == "simple_identifier" {
            match self.local(fi, n, text(n, src)) {
                Some(Local::Init(v, part)) => return self.leaves(fi, v, part, held, depth + 1),
                Some(Local::Param(function, i)) => return self.given(fi, function, i, held),
                _ => {}
            }
        }
        // `else -> status`: the state stays.
        let kept = match self.property(fi, n) {
            Some((field, cell, object, _)) => field == held.field && cell == held.cell && Some(object) == held.object,
            None => held.cell && n.kind() == "simple_identifier" && self.passed(fi, n, text(n, src)).is_some_and(|(_, update)| update),
        };
        kept.then(Vec::new)
    }

    /// The states the calls of a function pass for a parameter. Calls match by
    /// name, so a name two functions share is not followed; a private function
    /// is only called from its own file.
    fn given(&self, fi: usize, function: Node<'t>, i: usize, held: &Held) -> Option<Vec<Leaf<'t>>> {
        let src = self.src(fi);
        let name = name_of(function, src);
        let private = child(function, "modifiers").is_some_and(|m| text(m, src).split_whitespace().any(|w| w == "private"));
        let seen = |file: &usize| !private || *file == fi;
        if held.hops >= MAX_HOPS || self.bodies.get(name)?.iter().filter(|f| seen(f)).count() != 1 {
            return None;
        }
        let params: Vec<&str> = child(function, "function_value_parameters")
            .map(named_children)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.kind() == "parameter")
            .map(|p| child(p, "simple_identifier").map(|s| text(s, src)).unwrap_or(""))
            .collect();
        let calls: Vec<&(usize, Node)> = self.calls.get(name)?.iter().filter(|(f, _)| seen(f)).collect();
        if calls.len() > MAX_CALLERS {
            return None;
        }
        let mut out = Vec::new();
        for (cfi, n) in calls {
            let Some(call) = Call::of(*n, self.src(*cfi)) else { continue };
            let Some(value) = argument(&call, i, params.get(i)?) else { continue };
            // The object the write changes, as the caller names it.
            let object = match held.object.as_deref() {
                Some("this") => Some(call.receiver.map_or_else(|| self.implicit(*cfi, *n), |r| self.object(*cfi, r, 0))),
                Some(o) => params.iter().position(|p| *p == o).and_then(|j| argument(&call, j, params[j])).map(|a| self.object(*cfi, a, 0)),
                None => None,
            };
            let held = Held { object, hops: held.hops + 1, ..held.clone() };
            // A caller whose value is not known leaves the others' standing.
            out.extend(self.leaves(*cfi, value, None, &held, 0).unwrap_or_default());
        }
        (!out.is_empty()).then_some(out)
    }

    fn write(&mut self, fi: usize, t: &Target<'t>) {
        let Some(leaves) = self.leaves(fi, t.value, None, &t.held, 0) else { return };
        let Some(d) = leaves.first().map(|l| l.domain) else { return };
        let names = &self.names[d];
        if !names.has(&t.held.field, t.held.cell) || leaves.iter().any(|l| l.domain != d) {
            return;
        }
        let src = self.src(fi);
        let file = &self.files[fi];
        // Values given under different prior states are different transitions.
        let mut groups: Vec<Group> = Vec::new();
        for l in &leaves {
            let mut known = None;
            let mut guards = Vec::new();
            if !t.fresh {
                let of = |fi, held: &Held| Of { fi, domain: d, object: held.object.clone(), itself: false };
                self.known(&of(fi, &t.held), t.site, None, &mut known, &mut guards);
                let caller = (l.held.hops > 0).then(|| {
                    let (name, owner) = trigger_of(l.node, self.src(l.fi));
                    owner.map_or_else(|| name.clone(), |o| format!("{o}.{name}"))
                });
                self.known(&of(l.fi, &l.held), l.node, caller, &mut known, &mut guards);
            }
            match groups.iter_mut().find(|(k, ..)| *k == known) {
                Some((_, _, to, _)) if to.contains(&l.value) => {}
                Some((_, _, to, _)) => to.push(l.value),
                None => groups.push((known, guards, vec![l.value], if l.held.hops == 0 { l.node } else { t.site })),
            }
        }
        let (trigger, owner) = trigger_of(t.site, src);
        let several = groups.len() > 1;
        let statement = if t.site.kind() == "value_argument" { t.site } else { statement_of(t.site) };
        for (known, guards, to, at) in groups {
            let values = &self.domains[d].values;
            let word = |i: &usize| values[*i].clone();
            let to: Vec<String> = to.iter().map(word).collect();
            let field = &t.held.field;
            let (from, from_source, reason) = match (&known, t.fresh) {
                (_, true) => (vec![], FromSource::None, "set when the object is created".to_string()),
                (Some(k), _) => {
                    (k.iter().map(word).collect(), FromSource::Guard, format!("a check or an earlier write of `{field}` gives the state before"))
                }
                (None, _) => (vec!["*".to_string()], FromSource::Unknown, "no check of the state guards this write".to_string()),
            };
            // Each branch of a `when` is shown where its value is.
            let at = if several {
                at
            } else if t.site.kind() == "value_argument" {
                t.site
            } else {
                statement
            };
            let domain = &mut self.domains[d];
            if t.fresh {
                for v in &to {
                    if !domain.initial.contains(v) {
                        domain.initial.push(v.clone());
                    }
                }
            }
            let write = loc(file, at);
            // One value for the same write in two branches (`is A -> copy(status = s)`).
            let twin = |x: &Transition| x.write == write && x.from == from && x.to == to && x.trigger == trigger && x.owner == owner;
            if domain.transitions.iter().any(twin) {
                continue;
            }
            domain.transitions.push(Transition {
                from,
                to,
                initial: t.fresh,
                trigger: trigger.clone(),
                owner: owner.clone(),
                kind: if t.fresh { WriteKind::Create } else { WriteKind::Update },
                from_source,
                guards,
                excludes_self_loop: false,
                event: None,
                write,
                code: one_line(text(statement, src), 100),
                confidence: if from_source == FromSource::Unknown { Confidence::Medium } else { Confidence::High },
                reason: Some(reason),
                rule: None,
            });
        }
    }

    /// Does `n` read the state of the object: `status`, `order.status`, or a `val` set to it?
    fn reads(&self, of: &Of, n: Node<'t>, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        if n.kind() == "parenthesized_expression" {
            return n.named_child(0).is_some_and(|c| self.reads(of, c, depth + 1));
        }
        if of.itself {
            return n.kind() == "this_expression";
        }
        if n.kind() == "simple_identifier"
            && let Some(Local::Init(v, None)) = self.local(of.fi, n, text(n, self.src(of.fi)))
        {
            return self.reads(of, v, depth + 1);
        }
        // `_state.update { if (it is Idle) ... }`, `order.status.let { if (it == NEW) ... }`
        if n.kind() == "simple_identifier"
            && let Some((r, update)) = self.passed(of.fi, n, text(n, self.src(of.fi)))
        {
            if !update {
                return self.reads(of, r, depth + 1);
            }
            let (on, name) = match r.kind() {
                "navigation_expression" => (r.named_child(0).map(|o| self.object(of.fi, o, 0)), member(r, self.src(of.fi)).unwrap_or("")),
                _ => (Some(self.implicit(of.fi, r)), text(r, self.src(of.fi))),
            };
            return on == of.object && self.names[of.domain].has(name.trim_start_matches('_'), true);
        }
        self.property(of.fi, n).is_some_and(|(field, cell, object, _)| Some(object) == of.object && self.names[of.domain].has(&field, cell))
    }

    /// The state `n` names in the domain a write changes.
    fn state(&self, of: &Of, fi: usize, n: Node) -> Option<usize> {
        self.constant(fi, n).filter(|(d, _)| *d == of.domain).map(|(_, v)| v)
    }

    fn except(&self, of: &Of, states: &States) -> States {
        (0..self.domains[of.domain].values.len()).filter(|i| !states.contains(i)).collect()
    }

    /// The states of `setOf(A, B)`, or of a property set to one.
    fn collection(&self, of: &Of, fi: usize, n: Node<'t>, depth: usize) -> Option<States> {
        let src = self.src(fi);
        if depth > MAX_DEPTH {
            return None;
        }
        if let Some(call) = Call::of(n, src) {
            let known = COLLECTIONS.contains(&call.name.as_str()) && !call.args.is_empty();
            return known.then(|| call.args.iter().map(|(_, v)| self.state(of, fi, *v)).collect())?;
        }
        if n.kind() == "simple_identifier"
            && let Some(l) = self.local(fi, n, text(n, src))
        {
            return match l {
                Local::Init(v, None) => self.collection(of, fi, v, depth + 1),
                _ => None,
            };
        }
        if !matches!(n.kind(), "simple_identifier" | "navigation_expression") {
            return None;
        }
        let (fi, init) = self.lookup(&self.properties, fi, n, &path(n, src))?;
        self.collection(of, fi, init, depth + 1)
    }

    /// The states the object can be in when `cond` is `truth`; `None` when it says nothing.
    fn implied(&self, of: &Of, cond: Node<'t>, truth: bool, depth: usize) -> Option<States> {
        if depth > MAX_DEPTH {
            return None;
        }
        let src = self.src(of.fi);
        let parts = named_children(cond);
        let holds = |states: States, positive: bool| Some(if positive == truth { states } else { self.except(of, &states) });
        match cond.kind() {
            "parenthesized_expression" => self.implied(of, *parts.first()?, truth, depth + 1),
            "prefix_expression" if text(cond, src).starts_with('!') => self.implied(of, *parts.first()?, !truth, depth + 1),
            "simple_identifier" | "navigation_expression" => match self.local(of.fi, cond, text(cond, src)) {
                Some(Local::Init(v, None)) => self.implied(of, v, truth, depth + 1),
                Some(_) => None,
                None if cond.kind() == "simple_identifier" => self.answered(of, None, text(cond, src), cond, truth, depth),
                None => self.answered(of, cond.named_child(0), member(cond, src)?, cond, truth, depth),
            },
            "equality_expression" => {
                let [l, r] = parts[..] else { return None };
                let v = if self.reads(of, l, 0) { self.state(of, of.fi, r)? } else { self.state(of, of.fi, l).filter(|_| self.reads(of, r, 0))? };
                holds(States::from([v]), src[l.end_byte()..r.start_byte()].trim().starts_with('='))
            }
            "check_expression" => {
                let [l, r] = parts[..] else { return None };
                if !self.reads(of, l, 0) {
                    return None;
                }
                let op = src[l.end_byte()..r.start_byte()].trim();
                let states = match op.trim_start_matches('!') {
                    "in" => self.collection(of, of.fi, r, 0)?,
                    "is" => States::from([self.state(of, of.fi, r)?]),
                    _ => return None,
                };
                holds(states, !op.starts_with('!'))
            }
            "call_expression" => {
                let call = Call::of(cond, src)?;
                if call.args.is_empty() && call.lambda.is_none() {
                    return self.answered(of, call.receiver, &call.name, cond, truth, depth);
                }
                let ([(_, v)], "contains") = (call.args.as_slice(), call.name.as_str()) else { return None };
                self.reads(of, *v, 0).then(|| self.collection(of, of.fi, call.receiver?, 0)).flatten().and_then(|s| holds(s, true))
            }
            // Where both sides hold, either may say something; where one may hold, both must.
            "conjunction_expression" | "disjunction_expression" => {
                let [l, r] = parts[..] else { return None };
                let (a, b) = (self.implied(of, l, truth, depth + 1), self.implied(of, r, truth, depth + 1));
                if (cond.kind() == "conjunction_expression") == truth { both(a, b) } else { Some(&a? | &b?) }
            }
            _ => None,
        }
    }

    /// What a property or function of the class says about the state:
    /// `order.isOpen`, `order.status.isFinal()`. Where several classes that hold
    /// the state answer to the name, any of them may be meant.
    fn answered(&self, of: &Of, on: Option<Node<'t>>, name: &str, at: Node<'t>, truth: bool, depth: usize) -> Option<States> {
        let itself = match on {
            Some(o) if self.reads(of, o, 0) => true,
            Some(o) if Some(self.object(of.fi, o, 0)) == of.object => of.itself,
            None if of.itself || Some(self.implicit(of.fi, at)) == of.object => of.itself,
            _ => return None,
        };
        let mut all = States::new();
        let mut any = false;
        for (fi, class, expression) in self.members.get(name)? {
            let mine = if itself { self.declared[of.domain] == (*fi, *class) } else { self.owners[of.domain].contains(&(*fi, *class)) };
            if mine {
                let of = Of { fi: *fi, domain: of.domain, object: Some("this".into()), itself };
                all.extend(self.implied(&of, *expression, truth, depth + 1)?);
                any = true;
            }
        }
        any.then_some(all)
    }

    /// The states a `when` branch runs in.
    fn branch(&self, of: &Of, when: Node<'t>, entry: Node<'t>) -> Option<States> {
        let subject = child(when, "when_subject").and_then(|s| named_children(s).last().copied());
        if let Some(s) = subject
            && !self.reads(of, s, 0)
        {
            return None;
        }
        let conditions = |e: Node<'t>| -> Vec<Node<'t>> {
            named_children(e).into_iter().filter(|c| c.kind() == "when_condition").filter_map(|c| c.named_child(0)).collect()
        };
        let tests = |c: Node<'t>, truth: bool| -> Option<States> {
            if subject.is_none() {
                return self.implied(of, c, truth, 0);
            }
            let negative = text(c, self.src(of.fi)).starts_with('!');
            let states = match c.kind() {
                "range_test" => self.collection(of, of.fi, c.named_child(0)?, 0)?,
                "type_test" => States::from([self.state(of, of.fi, c.named_child(0)?)?]),
                _ => States::from([self.state(of, of.fi, c)?]),
            };
            Some(if truth != negative { states } else { self.except(of, &states) })
        };
        // The branches before this one did not match.
        let mut known = None;
        for e in named_children(when).into_iter().filter(|e| e.kind() == "when_entry").take_while(|e| e.id() != entry.id()) {
            for c in conditions(e) {
                known = both(known, tests(c, false));
            }
        }
        let mine: Option<States> = conditions(entry)
            .into_iter()
            .map(|c| tests(c, true))
            .collect::<Option<Vec<_>>>()
            .filter(|v| !v.is_empty())
            .map(|v| v.into_iter().flatten().collect());
        both(known, mine)
    }

    /// The states the object can be in at `at`, from the tests around it and before it.
    fn known(&self, of: &Of, at: Node<'t>, caller: Option<String>, known: &mut Option<States>, guards: &mut Vec<Guard>) {
        let src = self.src(of.fi);
        let file = &self.files[of.fi];
        let all = self.domains[of.domain].values.len();
        let mut learn = |states: Option<States>, by: Node| {
            let Some(states) = states else { return };
            let next = both(known.clone(), Some(states)).unwrap_or_default();
            // Tests that rule each other out mean the state changed between them; the nearest one counts.
            if next.is_empty() || next.len() == all || known.as_ref() == Some(&next) {
                return;
            }
            *known = Some(next);
            guards.push(Guard { caller: caller.clone(), text: one_line(text(by, src), 80), about_state: true, location: loc(file, by) });
        };
        let mut cur = at;
        while let Some(p) = cur.parent() {
            match p.kind() {
                "when_entry" => {
                    if let Some(when) = p.parent().filter(|w| w.kind() == "when_expression") {
                        let by = child(when, "when_subject").and_then(|s| named_children(s).last().copied()).unwrap_or(p);
                        let by = if by.id() == p.id() { p.named_child(0).unwrap_or(p) } else { by };
                        learn(self.branch(of, when, p), by);
                    }
                }
                "if_expression" => {
                    if let Some(cond) = p.child_by_field_name("condition") {
                        let then = p.child_by_field_name("consequence").is_some_and(|c| c.id() == cur.id());
                        let other = p.child_by_field_name("alternative").is_some_and(|c| c.id() == cur.id());
                        if then || other {
                            learn(self.implied(of, cond, then, 0), cond);
                        }
                    }
                }
                "statements" => {
                    for s in named_children(p).into_iter().take_while(|s| s.end_byte() <= cur.start_byte()).collect::<Vec<_>>().into_iter().rev() {
                        // What this function last wrote stands over any test before it.
                        if let Some(state) = self.written(of, s) {
                            learn(Some(States::from([state])), s);
                            return;
                        }
                        self.passed_by(of, s, &mut learn);
                    }
                }
                k if k == "function_declaration" || CLASSES.contains(&k) => break,
                _ => {}
            }
            cur = p;
        }
    }

    /// The state a statement leaves the object in, when it writes one.
    fn written(&self, of: &Of, s: Node<'t>) -> Option<usize> {
        // A `copy` leaves the object it copies as it was.
        let t = self.targets(of.fi, s).into_iter().find(|t| t.site.kind() != "value_argument")?;
        let same = t.held.object == of.object && self.names[of.domain].has(&t.held.field, t.held.cell);
        same.then(|| self.state(of, of.fi, t.value)).flatten()
    }

    /// What must hold after a statement: `require(...)`, `if (...) return`, a
    /// `when` some of whose branches leave.
    fn passed_by(&self, of: &Of, s: Node<'t>, learn: &mut dyn FnMut(Option<States>, Node)) {
        let src = self.src(of.fi);
        let s = if s.kind() == "property_declaration" { declared_value(s).unwrap_or(s) } else { s };
        match s.kind() {
            "if_expression" => {
                let Some(cond) = s.child_by_field_name("condition") else { return };
                if s.child_by_field_name("consequence").is_some_and(|c| exits(c, src)) {
                    learn(self.implied(of, cond, false, 0), cond);
                } else if s.child_by_field_name("alternative").is_some_and(|c| exits(c, src)) {
                    learn(self.implied(of, cond, true, 0), cond);
                }
            }
            "call_expression" => {
                if let Some(call) = Call::of(s, src)
                    && call.receiver.is_none()
                    && matches!(call.name.as_str(), "require" | "check")
                    && let Some((_, cond)) = call.args.first()
                {
                    learn(self.implied(of, *cond, true, 0), *cond);
                }
            }
            "when_expression" => {
                let entries: Vec<Node> = named_children(s).into_iter().filter(|e| e.kind() == "when_entry").collect();
                let leaves = |e: &Node<'t>| child(*e, "control_structure_body").is_some_and(|b| exits(b, src));
                if !entries.iter().any(leaves) {
                    return;
                }
                let mut left = self.except(of, &States::new());
                for e in entries.iter().filter(|e| leaves(e)) {
                    let Some(states) = self.branch(of, s, *e) else { return };
                    left = &left - &states;
                }
                let by = child(s, "when_subject").and_then(|x| named_children(x).last().copied()).unwrap_or(s);
                learn(Some(left), by);
            }
            _ => {}
        }
    }
}

/// Values written under one prior state: the state, its guards, the values, where they are given.
type Group<'t> = (Option<States>, Vec<Guard>, Vec<usize>, Node<'t>);

/// The state a guard is asked about: a domain's, on one object.
struct Of {
    fi: usize,
    domain: usize,
    object: Option<String>,
    /// Inside the enum class, where the state is `this`.
    itself: bool,
}

/// The value a call gives a parameter, by name or by place.
fn argument<'t>(call: &Call<'t>, i: usize, name: &str) -> Option<Node<'t>> {
    let named = call.args.iter().find(|(k, _)| k.as_deref() == Some(name));
    named.or_else(|| call.args.get(i).filter(|(k, _)| k.is_none())).map(|(_, v)| *v)
}

/// A member that is one expression: `val open get() = ...`, `fun isOpen() = ...`,
/// `fun isOpen(): Boolean { return ... }`.
fn answer<'t, 's>(n: Node<'t>, src: &'s str) -> Option<(&'s str, Node<'t>)> {
    let body = match n.kind() {
        "function_declaration" if child(n, "receiver_type").is_none() => {
            if child(n, "function_value_parameters").is_some_and(|p| p.named_child_count() > 0) {
                return None;
            }
            child(n, "function_body")?
        }
        "property_declaration" if n.parent()?.kind() == "class_body" => {
            let after = n.next_named_sibling().filter(|s| s.kind() == "getter");
            match child(n, "getter").or(after) {
                Some(g) => child(g, "function_body")?,
                None if child(n, "property_delegate").is_some() => return None,
                None => return declared(n, src).and_then(|(name, _, init)| Some((name, init?))),
            }
        }
        _ => return None,
    };
    let name = if n.kind() == "function_declaration" { name_of(n, src) } else { declared(n, src)?.0 };
    let inner = body.named_child(0)?;
    if inner.kind() != "statements" {
        return Some((name, inner));
    }
    match named_children(inner)[..] {
        [one] if one.kind() == "jump_expression" => Some((name, one.named_child(0)?)),
        _ => None,
    }
}

/// What two tests that both hold say together.
fn both(a: Option<States>, b: Option<States>) -> Option<States> {
    match (a, b) {
        (Some(a), Some(b)) => Some(&a & &b),
        (a, b) => a.or(b),
    }
}

/// The name after the last dot of `order.status`, `order?.status`.
fn member<'s>(n: Node, src: &'s str) -> Option<&'s str> {
    child(n, "navigation_suffix").and_then(|s| child(s, "simple_identifier")).map(|s| text(s, src))
}

/// A type without nullability or type arguments: `Order.Status`.
fn bare(ty: Node, src: &str) -> String {
    let t = path(ty, src);
    t.split('<').next().unwrap_or("").trim_matches(|c| matches!(c, '?' | '(' | ')')).to_string()
}

/// The call a lambda is given to.
fn called(lambda: Node) -> Option<Node> {
    let mut cur = lambda.parent();
    while let Some(p) = cur.filter(|p| matches!(p.kind(), "annotated_lambda" | "call_suffix" | "value_arguments" | "value_argument")) {
        cur = p.parent();
    }
    cur.filter(|p| p.kind() == "call_expression")
}

/// A property's value: its initializer, or the call it is delegated to.
fn declared_value(n: Node) -> Option<Node> {
    let parts = named_children(n);
    let at = parts.iter().position(|c| matches!(c.kind(), "variable_declaration" | "multi_variable_declaration"))?;
    let v = parts.get(at + 1).filter(|v| !matches!(v.kind(), "getter" | "setter"))?;
    if v.kind() == "property_delegate" { v.named_child(0) } else { Some(*v) }
}

/// The name, type and default of a property or constructor parameter.
fn declared<'t, 's>(n: Node<'t>, src: &'s str) -> Option<(&'s str, Option<Node<'t>>, Option<Node<'t>>)> {
    let is_type = |t: &Node| matches!(t.kind(), "user_type" | "nullable_type");
    if n.kind() == "class_parameter" {
        let parts = named_children(n);
        let at = parts.iter().position(is_type)?;
        return Some((text(child(n, "simple_identifier")?, src), Some(parts[at]), parts.get(at + 1).copied()));
    }
    let v = child(n, "variable_declaration")?;
    Some((text(child(v, "simple_identifier")?, src), named_children(v).into_iter().find(is_type), declared_value(n)))
}

fn class_of(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if CLASSES.contains(&p.kind()) {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

/// Does running this always leave the block: `throw`, `return`, `error(...)`?
fn exits(n: Node, src: &str) -> bool {
    match n.kind() {
        "jump_expression" => true,
        "call_expression" => n.named_child(0).is_some_and(|c| matches!(text(c, src), "error" | "TODO")),
        "control_structure_body" | "statements" => named_children(n).last().is_some_and(|s| exits(*s, src)),
        _ => false,
    }
}

/// In an `init` block, a secondary constructor, or JPA's `@PrePersist` hook.
fn in_constructor(n: Node, src: &str) -> bool {
    let mut cur = n.parent();
    while let Some(p) = cur {
        match p.kind() {
            "secondary_constructor" | "anonymous_initializer" => return true,
            "function_declaration" => return annotations(p, src).iter().any(|(a, _)| a == "PrePersist"),
            _ => cur = p.parent(),
        }
    }
    false
}

/// The function a write is in, and the class that has it.
fn trigger_of(n: Node, src: &str) -> (String, Option<String>) {
    let mut cur = n.parent();
    let mut property = None;
    while let Some(p) = cur {
        let owner = || class_of(p).map(|c| name_of(c, src).to_string());
        match p.kind() {
            "function_declaration" => return (name_of(p, src).to_string(), owner()),
            "secondary_constructor" | "anonymous_initializer" => return (format!("new {}", owner().unwrap_or_default()), owner()),
            "property_declaration" => property = declared(p, src).map(|(n, _, _)| n.to_string()).or(property),
            k if CLASSES.contains(&k) => {
                let name = name_of(p, src).to_string();
                return (property.unwrap_or_else(|| format!("new {name}")), Some(name));
            }
            _ => {}
        }
        cur = p.parent();
    }
    (property.unwrap_or_else(|| "?".into()), None)
}

fn statement_of(n: Node) -> Node {
    let mut cur = n;
    while let Some(p) = cur.parent() {
        if matches!(p.kind(), "statements" | "control_structure_body" | "function_body" | "class_body" | "source_file") {
            return cur;
        }
        cur = p;
    }
    n
}

//! Angular's `HttpClient`: which receivers are one, and what the names in the
//! URLs they are given stand for.
//!
//! A client is injected: `constructor(private http: HttpClient)`,
//! `http = inject(HttpClient)`, a parameter typed with it, or a member of a
//! class that is extended. A URL is usually put together from class members
//! (`this.entityUrl`), an object of another file (`environment.apiUrl`) and
//! short functions, so those are followed through imports. Nothing runs.
//!
//! The URLs of `fetch` and axios are read with the same names.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};

use tree_sitter::Node;

use crate::callers::CallIndex;
use crate::http::{binding, declared, is_scope, value_in};
use crate::source::{Package, SourceFile};
use crate::syntax::{args, callee, children, is_function, named_children, property_name, string_value, text, unwrap_expr, walk};

const PACKAGE: &str = "@angular/common/http";
const CLASSES: [&str; 3] = ["class_declaration", "abstract_class_declaration", "class"];
/// Classes extended, and files re-exporting a name, one after another.
const MAX_HOPS: usize = 6;
/// Names followed one after another to find what an object is.
const MAX_DEPTH: usize = 40;

/// A node and the file it is in.
type At<'a> = (usize, Node<'a>);
/// What was found, and whether an import path was guessed for it.
type Guess<'a> = (Option<At<'a>>, bool);
/// An axios client: the file and the `axios.create(..)` that makes it, or none for axios itself.
pub(crate) type Client<'a> = (usize, Option<Node<'a>>);
/// One, and whether an import path was guessed for it.
type FoundClient<'a> = (Option<Client<'a>>, bool);
/// A node and its file, to look something up by.
type Key = (usize, usize);
/// Calls of one method name on injected services: the class (file, node), the
/// call, and whether an import path was guessed to find the class.
type Callers<'a> = std::rc::Rc<Vec<((usize, usize), At<'a>, bool)>>;

/// The members of a class by name. A member set in more than one place has no value.
struct Class<'a> {
    members: HashMap<&'a str, Member<'a>>,
    extends: Option<Node<'a>>,
}

#[derive(Clone, Copy, Default)]
struct Member<'a> {
    ty: Option<Node<'a>>,
    value: Option<Node<'a>>,
    method: Option<Node<'a>>,
}

/// The names a scope declares, and those `binding` cannot give a value: from a
/// pattern (`const { url } = page`, with its declaration), or a `var` of a block in it.
struct Scope<'a> {
    declared: HashMap<&'a str, Node<'a>>,
    patterned: HashMap<&'a str, Option<Node<'a>>>,
}

/// What a file imports, declares at its top and exports, by name.
#[derive(Default)]
struct Listed<'a> {
    imports: HashMap<&'a str, (String, &'a str)>,
    top: HashMap<&'a str, Node<'a>>,
    exports: HashMap<&'a str, Exported<'a>>,
    /// `export * from "./constants"`
    all_of: Vec<usize>,
}

enum Exported<'a> {
    Here(Node<'a>),
    /// `export { url }`, or `export default url`.
    Named(Node<'a>),
    From(String, &'a str),
    /// `export * as paths from "./paths"`
    All(String),
}

/// Something that holds members, and the members taken from it: an object as it is
/// written in the code, a class, an object of a class (`made`) or a whole file.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Place<'a> {
    file: usize,
    node: Node<'a>,
    made: bool,
    path: Vec<&'a str>,
}

impl<'a> Place<'a> {
    fn new(file: usize, node: Node<'a>) -> Self {
        Place { file, node, made: false, path: Vec::new() }
    }

    fn with(&self, more: &[&'a str]) -> Self {
        let mut p = self.clone();
        p.path.extend(more);
        p
    }

    fn is_class(&self) -> bool {
        CLASSES.contains(&self.node.kind())
    }

    fn holder(&self) -> Holder {
        (self.file, self.node.id(), self.made)
    }
}

/// What a place is in: (file, node, an object of that class).
type Holder = (usize, usize, bool);
/// The members given a value, as paths, by what holds them.
type Changes<'a> = std::rc::Rc<HashMap<Holder, HashSet<Vec<&'a str>>>>;

pub(crate) struct Names<'a> {
    files: &'a [SourceFile],
    calls: &'a CallIndex<'a>,
    /// What is installed from npm: an import of it names no file here, unless it is
    /// one of the packages in the project, by folder and name.
    installed: &'a BTreeSet<String>,
    packages: &'a [Package],
    /// The folder of the package each file is in.
    folders: OnceCell<Vec<&'a str>>,
    /// What a scope declares: (file, scope).
    scopes: RefCell<HashMap<(usize, usize), std::rc::Rc<Scope<'a>>>>,
    /// Some file imports from Angular's HTTP package.
    used: bool,
    classes: RefCell<HashMap<(usize, usize), std::rc::Rc<Class<'a>>>>,
    /// The file an import path that is not relative was matched to: (importing file, path, name).
    aliased: RefCell<HashMap<(usize, String, String), Option<usize>>>,
    /// Members that a class extending this one declares again: (file, class, member).
    overridden: OnceCell<HashSet<(usize, usize, &'a str)>>,
    /// Where members are given a value: the object of `environment.url = x`, by the
    /// member's name. `*` is any member.
    writes: OnceCell<HashMap<&'a str, Vec<At<'a>>>>,
    /// What those objects are, for the names that are asked for.
    changes: RefCell<HashMap<&'a str, Changes<'a>>>,
    /// What variables are given after their declaration, by file and declaration.
    assigned: RefCell<HashMap<usize, HashMap<usize, Vec<Node<'a>>>>>,
    places: RefCell<HashMap<Key, std::rc::Rc<Vec<Place<'a>>>>>,
    listed: RefCell<HashMap<usize, std::rc::Rc<Listed<'a>>>>,
    /// With whether an import path was guessed to find it.
    exported: RefCell<HashMap<(usize, &'a str), Guess<'a>>>,
    /// The axios clients that names stand for, by what declares the name.
    clients: RefCell<HashMap<(usize, usize, &'a str), FoundClient<'a>>>,
    /// Axios itself: a file that names it, by package.
    axios: OnceCell<HashMap<&'a str, At<'a>>>,
    /// Whether some file may set the `defaults` of a client.
    defaulted: OnceCell<bool>,
    /// The files asked for an export now, so files that export each other end.
    exporting: RefCell<HashSet<(usize, &'a str)>>,
    /// Whether only a query is added to a variable: (file, declaration).
    queried: RefCell<HashMap<(usize, usize), bool>>,
    /// Calls of a method on something, by the method's name.
    called: OnceCell<HashMap<&'a str, Vec<At<'a>>>>,
    /// Those of injected services, found for the names that are asked for.
    injected: RefCell<HashMap<&'a str, Callers<'a>>>,
    /// What is being read now, so a name defined by itself ends.
    reading: RefCell<Vec<(usize, usize)>>,
    /// An import path was matched by its end, not by a relative path.
    guessed: Cell<bool>,
}

impl<'a> Names<'a> {
    pub(crate) fn new(files: &'a [SourceFile], calls: &'a CallIndex<'a>, installed: &'a BTreeSet<String>, packages: &'a [Package]) -> Self {
        Names {
            files,
            calls,
            installed,
            packages,
            folders: OnceCell::new(),
            scopes: RefCell::default(),
            used: files.iter().any(|f| f.text.contains(PACKAGE)),
            classes: RefCell::default(),
            aliased: RefCell::default(),
            overridden: OnceCell::new(),
            writes: OnceCell::new(),
            changes: RefCell::default(),
            assigned: RefCell::default(),
            places: RefCell::default(),
            listed: RefCell::default(),
            exported: RefCell::default(),
            clients: RefCell::default(),
            axios: OnceCell::new(),
            defaulted: OnceCell::new(),
            exporting: RefCell::default(),
            queried: RefCell::default(),
            called: OnceCell::new(),
            injected: RefCell::default(),
            reading: RefCell::default(),
            guessed: Cell::new(false),
        }
    }

    fn src(&self, fi: usize) -> &'a str {
        &self.files[fi].text
    }

    fn scope(&self, fi: usize, s: Node<'a>) -> std::rc::Rc<Scope<'a>> {
        if let Some(known) = self.scopes.borrow().get(&(fi, s.id())) {
            return known.clone();
        }
        let src = self.src(fi);
        let mut scope = Scope { declared: HashMap::new(), patterned: HashMap::new() };
        declared(s, src, &mut |name, d| {
            scope.declared.insert(name, d);
        });
        let mut patterns = Vec::new();
        if is_function(s) {
            let of = |p: Node<'a>| Some((p.child_by_field_name("pattern").or(Some(p).filter(|p| p.kind() == "rest_pattern"))?, Some(p)));
            patterns.extend(parameters(s).into_iter().filter_map(of));
        } else {
            let mut all = Vec::new();
            declarators(s, &mut all);
            patterns.extend(all.iter().filter_map(|d| Some((d.child_by_field_name("name")?, Some(*d)))));
        }
        for (p, d) in patterns.into_iter().filter(|(p, _)| matches!(p.kind(), "object_pattern" | "array_pattern" | "rest_pattern")) {
            scope.patterned.extend(targets(p).iter().map(|t| (text(*t, src), d)));
        }
        // A `var` in a block is one of the function.
        if s.kind() != "statement_block" && text(s, src).contains("var ") {
            let mut found = Vec::new();
            hoisted(s, false, &mut found);
            scope.patterned.extend(found.iter().map(|t| (text(*t, src), None)));
        }
        let scope = std::rc::Rc::new(scope);
        self.scopes.borrow_mut().insert((fi, s.id()), scope.clone());
        scope
    }

    /// `http::binding`, which reads a scope once.
    pub(crate) fn binding(&self, fi: usize, at: Node<'a>, name: &str) -> Option<Node<'a>> {
        let mut scope = at.parent();
        while let Some(s) = scope {
            if is_scope(s) {
                if is_function(s) && s.child_by_field_name("parameter").is_some_and(|p| text(p, self.src(fi)) == name) {
                    return Some(s);
                }
                if let Some(d) = self.scope(fi, s).declared.get(name) {
                    return Some(*d);
                }
            }
            scope = s.parent();
        }
        None
    }

    /// Is a name taken here by something `binding` does not look for: a pattern
    /// (`const { url } = page`, `({ url }) =>`), a `for ... of` or a `catch`?
    pub(crate) fn hidden(&self, fi: usize, n: Node<'a>) -> bool {
        self.taken(fi, n).is_some()
    }

    /// The same, with the declaration if it is a pattern of one.
    fn taken(&self, fi: usize, n: Node<'a>) -> Option<Option<Node<'a>>> {
        let src = self.src(fi);
        let name = text(n, src);
        let declared = self.binding(fi, n, name);
        let names = |pattern: Node| targets(pattern).iter().any(|t| text(*t, src) == name);
        let mut cur = n;
        while let Some(s) = cur.parent() {
            let scope = is_scope(s);
            let taken = match s.kind() {
                "for_in_statement" => s.child_by_field_name("left").is_some_and(names).then_some(None),
                "catch_clause" => s.child_by_field_name("parameter").is_some_and(names).then_some(None),
                _ if scope => self.scope(fi, s).patterned.get(name).copied(),
                _ => None,
            };
            if taken.is_some() {
                return taken;
            }
            if scope && declared.is_some_and(|d| s.start_byte() <= d.start_byte() && d.end_byte() <= s.end_byte()) {
                return None;
            }
            cur = s;
        }
        None
    }

    /// The folder of the package a file is in.
    fn package(&self, fi: usize) -> &'a str {
        let folder = |f: &SourceFile| {
            let all = self.packages.iter().map(|p| p.folder.as_str());
            all.filter(|dir| f.rel.starts_with(dir)).max_by_key(|dir| dir.len()).unwrap_or("")
        };
        self.folders.get_or_init(|| self.files.iter().map(folder).collect())[fi]
    }

    /// Is a file of the app that a config file is for?
    pub(crate) fn in_app(&self, config: usize, fi: usize) -> bool {
        let folder = self.files[config].rel.rfind('/').map_or("", |i| &self.files[config].rel[..=i]);
        self.files[fi].rel.starts_with(folder) && self.package(config) == self.package(fi)
    }

    /// Whether an import path was matched by its end since the last call.
    pub(crate) fn take_guessed(&self) -> bool {
        self.guessed.replace(false)
    }

    /// Note that an import path was guessed, if it was.
    pub(crate) fn guess(&self, guessed: bool) {
        self.guessed.set(self.guessed.get() || guessed);
    }

    /// What a function finds, and whether it guessed an import path for it.
    pub(crate) fn apart<T>(&self, find: impl FnOnce() -> T) -> (T, bool) {
        let before = self.guessed.replace(false);
        let found = find();
        (found, self.guessed.replace(before))
    }

    /// Is this expression an `HttpClient`?
    pub(crate) fn is_client(&self, fi: usize, n: Node<'a>) -> bool {
        self.used && self.injectable(fi, n, 0).is_some_and(|(at, name)| self.is_http(at, name, "HttpClient"))
    }

    /// Does a type or class name stand for one of Angular's HTTP package?
    pub(crate) fn is_http(&self, fi: usize, name: Node<'a>, what: &str) -> bool {
        self.imported(fi, name).is_some_and(|(path, original)| path == PACKAGE && original == what)
    }

    /// The name of the class an expression is an object of, and its file: from
    /// its declared type or `inject(Service)`.
    fn injectable(&self, fi: usize, n: Node<'a>, depth: usize) -> Option<At<'a>> {
        if depth > MAX_HOPS {
            return None;
        }
        let src = self.src(fi);
        let n = unwrap_expr(n);
        let of = |at: usize, ty: Option<Node<'a>>, value: Option<Node<'a>>| match ty {
            Some(t) => named_children(t).into_iter().find(|t| t.kind() == "type_identifier").map(|t| (at, t)),
            None => self.injectable(at, value?, depth + 1),
        };
        match n.kind() {
            "member_expression" if n.child_by_field_name("object")?.kind() == "this" => {
                let (at, m) = self.member(fi, self.class_around(n, src)?, text(n.child_by_field_name("property")?, src))?;
                of(at, m.ty, m.value)
            }
            "identifier" => {
                if self.hidden(fi, n) {
                    return None;
                }
                let b = self.binding(fi, n, text(n, src))?;
                of(fi, b.child_by_field_name("type"), b.child_by_field_name("value").filter(|_| b.kind() == "variable_declarator"))
            }
            "call_expression" if text(callee(n)?, src) == "inject" => args(n).first().filter(|a| a.kind() == "identifier").map(|a| (fi, *a)),
            _ => None,
        }
    }

    /// The class whose object `this` is at a node.
    fn class_around(&self, n: Node<'a>, src: &str) -> Option<Node<'a>> {
        let mut cur = n;
        while let Some(p) = cur.parent() {
            match p.kind() {
                "class_body" => return p.parent(),
                // These have a `this` of their own.
                "function_declaration" | "function_expression" | "generator_function" | "generator_function_declaration" => return None,
                "method_definition" if p.parent().is_some_and(|o| o.kind() == "object") => return None,
                "public_field_definition" | "method_definition" if children(p).iter().any(|c| text(*c, src) == "static") => return None,
                _ => {}
            }
            cur = p;
        }
        None
    }

    fn class(&self, fi: usize, class: Node<'a>) -> std::rc::Rc<Class<'a>> {
        let key = (fi, class.id());
        if let Some(c) = self.classes.borrow().get(&key) {
            return c.clone();
        }
        let src = self.src(fi);
        let mut members: HashMap<&str, Member> = HashMap::new();
        for m in class.child_by_field_name("body").map(named_children).unwrap_or_default() {
            let Some(name) = m.child_by_field_name("name").map(|n| text(n, src)) else { continue };
            match m.kind() {
                "public_field_definition" => {
                    members.insert(name, Member { ty: m.child_by_field_name("type"), value: m.child_by_field_name("value"), method: None });
                }
                "method_definition" if name == "constructor" => {
                    for p in m.child_by_field_name("parameters").map(named_children).unwrap_or_default() {
                        // `private http: HttpClient` declares a member; a plain parameter does not.
                        let declares = children(p).iter().any(|c| matches!(c.kind(), "accessibility_modifier" | "override_modifier" | "readonly"));
                        if let Some(name) = p.child_by_field_name("pattern").filter(|_| declares) {
                            members.insert(text(name, src), Member { ty: p.child_by_field_name("type"), ..Member::default() });
                        }
                    }
                }
                "method_definition" => {
                    members.entry(name).or_default().method = Some(m);
                }
                _ => {}
            }
        }
        // `this.url = ...` gives a member its value when nothing else does.
        let mut set: HashMap<&str, Vec<Option<Node>>> = HashMap::new();
        walk(class, &mut |n| {
            if !matches!(n.kind(), "assignment_expression" | "augmented_assignment_expression" | "update_expression") {
                return;
            }
            let Some(left) = n.child_by_field_name("left").or_else(|| n.child_by_field_name("argument")) else { return };
            let value = n.child_by_field_name("right").filter(|_| n.kind() == "assignment_expression" && in_constructor(n, src));
            // Also `this["url"] = ...` and `[this.url] = ...`.
            for t in targets(left) {
                if t.child_by_field_name("object").is_some_and(|o| o.kind() == "this")
                    && let Some(name) = t.child_by_field_name("property").or_else(|| t.child_by_field_name("index"))
                {
                    set.entry(text(name, src).trim_matches(['"', '\''])).or_default().push(value.filter(|_| t.id() == left.id()));
                }
            }
        });
        for (name, values) in set {
            let m = members.entry(name).or_default();
            m.value = match (m.value, values.as_slice()) {
                (None, [one]) => *one,
                _ => None,
            };
        }
        let extends = named_children(class)
            .into_iter()
            .find(|c| c.kind() == "class_heritage")
            .and_then(|h| named_children(h).into_iter().find(|c| c.kind() == "extends_clause"))
            .and_then(|e| e.child_by_field_name("value"));
        let c = std::rc::Rc::new(Class { members, extends });
        self.classes.borrow_mut().insert(key, c.clone());
        c
    }

    /// The class a name stands for, also `P` for `const P = base.Parent`.
    fn class_of(&self, fi: usize, name: Node<'a>) -> Option<At<'a>> {
        if let Some(found) = self.declaration(fi, name, 0).filter(|(_, d)| CLASSES.contains(&d.kind())) {
            return Some(found);
        }
        let places = self.places(fi, name, 0);
        let [one] = &places[..] else { return None };
        if !one.is_class() || one.made || !one.path.is_empty() {
            return None;
        }
        self.guessed.set(true);
        Some((one.file, one.node))
    }

    /// A member of a class or of one it extends, and the class it is in.
    fn member_of(&self, fi: usize, class: Node<'a>, name: &str) -> Option<(At<'a>, Member<'a>)> {
        let mut at = (fi, class);
        for _ in 0..MAX_HOPS {
            let c = self.class(at.0, at.1);
            if let Some(m) = c.members.get(name) {
                return Some((at, *m));
            }
            at = self.class_of(at.0, c.extends?)?;
        }
        None
    }

    fn member(&self, fi: usize, class: Node<'a>, name: &str) -> Option<(usize, Member<'a>)> {
        self.member_of(fi, class, name).map(|((at, _), m)| (at, m))
    }

    /// A member as `this` has it in a class. None when a class that extends this one
    /// declares it again: the object may be of that class.
    fn own(&self, fi: usize, class: Node<'a>, name: &'a str) -> Option<(usize, Member<'a>)> {
        let overridden = self.overridden.get_or_init(|| {
            let before = self.guessed.get();
            let mut out = HashSet::new();
            for (fi, file) in self.files.iter().enumerate().filter(|(_, f)| f.text.contains("extends")) {
                walk(file.tree_root(), &mut |n| {
                    if !CLASSES.contains(&n.kind()) {
                        return;
                    }
                    let child = self.class(fi, n);
                    let mut at = (fi, child.extends);
                    for _ in 0..MAX_HOPS {
                        let Some(name) = at.1 else { break };
                        let Some((pf, parent)) = self.class_of(at.0, name) else { break };
                        out.extend(child.members.keys().map(|m| (pf, parent.id(), *m)));
                        at = (pf, self.class(pf, parent).extends);
                    }
                });
            }
            self.guessed.set(before);
            out
        });
        let ((at, of), m) = self.member_of(fi, class, name)?;
        let place = Place { made: true, ..Place::new(at, of).with(&[name]) };
        (!overridden.contains(&(fi, class.id(), name)) && !self.changed(&place)).then_some((at, m))
    }

    /// Every write to a member of something, by the member's name.
    fn writes(&self) -> &HashMap<&'a str, Vec<At<'a>>> {
        self.writes.get_or_init(|| {
            let mut out: HashMap<&str, Vec<At>> = HashMap::new();
            for (fi, file) in self.files.iter().enumerate() {
                let mut add = |t: Node<'a>| {
                    let t = unwrap_expr(t);
                    if let (Some(name), Some(object)) = (part(t, &file.text), t.child_by_field_name("object")) {
                        out.entry(name).or_default().push((fi, object));
                    }
                };
                let mut whole = Vec::new();
                let mut defined = Vec::new();
                walk(file.tree_root(), &mut |n| match n.kind() {
                    "assignment_expression" | "augmented_assignment_expression" | "for_in_statement" => {
                        n.child_by_field_name("left").map(targets).unwrap_or_default().into_iter().for_each(&mut add);
                    }
                    "update_expression" => n.child_by_field_name("argument").into_iter().for_each(&mut add),
                    "unary_expression" if text(n, &file.text).starts_with("delete ") => {
                        n.child_by_field_name("argument").into_iter().for_each(&mut add);
                    }
                    "call_expression" => match callee(n).map(|f| text(f, &file.text)) {
                        Some("Object.assign" | "Object.defineProperties") => {
                            let all = args(n);
                            let Some((object, given)) = all.split_first() else { return };
                            // `Object.assign(config, { url })` sets just that.
                            match given.iter().map(|g| keys(*g, &file.text)).collect::<Option<Vec<_>>>() {
                                Some(names) => defined.extend(names.into_iter().flatten().map(|name| (name, (fi, *object)))),
                                None => whole.push((fi, *object)),
                            }
                        }
                        Some("Object.defineProperty") => {
                            if let [object, name, ..] = args(n)[..] {
                                defined.push((key(name, &file.text).unwrap_or("*"), (fi, object)));
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                });
                out.entry("*").or_default().extend(whole);
                defined.into_iter().for_each(|(name, at)| out.entry(name).or_default().push(at));
            }
            out
        })
    }

    /// What is changed by the writes to members of a name.
    fn changes(&self, name: &'a str) -> Changes<'a> {
        if let Some(known) = self.changes.borrow().get(name) {
            return known.clone();
        }
        let before = self.guessed.get();
        let mut out: HashMap<Holder, HashSet<Vec<&str>>> = HashMap::new();
        let mut seen = HashSet::new();
        for &(fi, object) in self.writes().get(name).into_iter().flatten() {
            // More writes through one name change the same.
            if object.kind() == "identifier"
                && !self.hidden(fi, object)
                && let Some(d) = self.binding(fi, object, text(object, self.src(fi)))
                && !seen.insert((fi, d.id(), text(object, self.src(fi))))
            {
                continue;
            }
            // `class` reads what a class sets itself.
            let own = name != "*" && unwrap_expr(object).kind() == "this";
            for p in self.places(fi, object, 0).iter().filter(|p| !(own && p.made)) {
                for p in self.settled(p.with(&[name]), 0) {
                    out.entry(p.holder()).or_default().insert(p.path);
                }
            }
        }
        self.guessed.set(before);
        let out = std::rc::Rc::new(out);
        self.changes.borrow_mut().insert(name, out.clone());
        out
    }

    /// Is a member, or what holds it, given another value somewhere?
    fn changed(&self, place: &Place<'a>) -> bool {
        let holder = place.holder();
        place.path.iter().chain(&["*"]).any(|name| {
            self.changes(name).get(&holder).into_iter().flatten().any(|w| {
                // `*` is any member.
                w.len() <= place.path.len() && w.iter().zip(&place.path).all(|(a, b)| *a == "*" || a == b)
            })
        })
    }

    /// What an expression may be, as far as it can be followed: through other names,
    /// imports, `require`, `this`, types and what the callers of a function pass.
    fn places(&self, fi: usize, n: Node<'a>, depth: usize) -> std::rc::Rc<Vec<Place<'a>>> {
        self.known_places((fi, n.id()), depth, || self.find_places(fi, n, depth + 1))
    }

    fn known_places(&self, key: Key, depth: usize, find: impl FnOnce() -> Vec<Place<'a>>) -> std::rc::Rc<Vec<Place<'a>>> {
        if let Some(known) = self.places.borrow().get(&key) {
            return known.clone();
        }
        if depth > MAX_DEPTH {
            return Default::default();
        }
        // Something that is defined by itself ends here.
        self.places.borrow_mut().insert(key, Default::default());
        let mut seen = HashSet::new();
        let mut found = find();
        found.retain(|p| seen.insert(p.clone()));
        let found = std::rc::Rc::new(found);
        self.places.borrow_mut().insert(key, found.clone());
        found
    }

    fn find_places(&self, fi: usize, n: Node<'a>, depth: usize) -> Vec<Place<'a>> {
        let src = self.src(fi);
        let n = frozen(n, src);
        let of = |n: Option<Node<'a>>| n.map(|n| self.places(fi, n, depth).to_vec()).unwrap_or_default();
        let objects = |places: Vec<Place<'a>>| -> Vec<Place<'a>> {
            places.into_iter().filter(|p| p.is_class() && p.path.is_empty()).map(|p| Place { made: true, ..p }).collect()
        };
        match n.kind() {
            "object" => vec![self.within(fi, n)],
            "enum_declaration" | "program" => vec![Place::new(fi, n)],
            k if CLASSES.contains(&k) => vec![Place::new(fi, n)],
            "new_expression" => objects(of(n.child_by_field_name("constructor"))),
            "this" => self.this(fi, n).into_iter().collect(),
            "await_expression" => of(n.named_child(0)),
            "ternary_expression" => ["consequence", "alternative"].into_iter().flat_map(|f| of(n.child_by_field_name(f))).collect(),
            "binary_expression" if n.child_by_field_name("operator").is_some_and(|o| matches!(text(o, src), "??" | "||" | "&&")) => {
                ["left", "right"].into_iter().flat_map(|f| of(n.child_by_field_name(f))).collect()
            }
            "call_expression" => match callee(n).map(|f| text(f, src)) {
                Some("require" | "import") => {
                    let path = args(n).first().and_then(|a| string_value(*a, src));
                    let file = path.and_then(|p| self.relative(fi, &p));
                    file.map(|f| Place::new(f, self.files[f].tree_root())).into_iter().collect()
                }
                Some("inject") => objects(of(args(n).first().copied())),
                _ if self.makes_axios(fi, n) => vec![Place::new(fi, n)],
                _ => callee(n).and_then(|f| self.function(fi, f)).map(|(at, f)| self.given_back(at, f, depth)).unwrap_or_default(),
            },
            // `paths.api` for `import * as paths from "@/paths"`
            "member_expression" if n.child_by_field_name("object").is_some_and(|o| self.is_namespace(fi, o)) => {
                self.declaration(fi, n, 0).map(|(at, d)| self.declared_as(at, d, depth)).unwrap_or_default()
            }
            "member_expression" | "subscript_expression" => {
                let Some(name) = part(n, src) else { return Vec::new() };
                of(n.child_by_field_name("object")).iter().flat_map(|p| self.settled(p.with(&[name]), depth)).collect()
            }
            "identifier" if self.names_axios(fi, n, 0) => self.axios_of(fi).into_iter().collect(),
            "identifier" | "type_identifier" | "shorthand_property_identifier" => {
                // `const { api } = config`
                if let Some(pattern) = self.taken(fi, n) {
                    let Some(d) = pattern else { return Vec::new() };
                    let pattern = d.child_by_field_name("name").or_else(|| d.child_by_field_name("pattern"));
                    let path = pattern.and_then(|p| unpacked(p, text(n, src), src));
                    let Some(path) = path else { return Vec::new() };
                    return self.declared_as(fi, d, depth).iter().flat_map(|p| self.settled(p.with(&path), depth)).collect();
                }
                self.declaration(fi, n, 0).map(|(at, d)| self.declared_as(at, d, depth)).unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    /// What a declared name may be.
    fn declared_as(&self, at: usize, d: Node<'a>, depth: usize) -> Vec<Place<'a>> {
        let typed = || -> Vec<Place<'a>> {
            let name = d.child_by_field_name("type").and_then(|t| named_children(t).into_iter().find(|t| t.kind() == "type_identifier"));
            let places = name.map(|t| self.places(at, t, depth)).unwrap_or_default();
            places.iter().filter(|p| p.is_class() && p.path.is_empty()).map(|p| Place { made: true, ..p.clone() }).collect()
        };
        match d.kind() {
            "variable_declarator" => {
                let mut given = d.child_by_field_name("value").map(|v| self.places(at, v, depth).to_vec()).unwrap_or_default();
                if !constant(d, self.src(at)) {
                    given.extend(self.assigned(at, d).into_iter().flat_map(|v| self.places(at, v, depth).to_vec()));
                }
                if given.is_empty() { typed() } else { given }
            }
            "required_parameter" | "optional_parameter" | "identifier" | "arrow_function" => {
                let known = typed();
                if !known.is_empty() {
                    return known;
                }
                // `o => ..` is its own declaration.
                let p = d.child_by_field_name("parameter").filter(|_| d.kind() == "arrow_function").unwrap_or(d);
                let find = || {
                    let default = d.child_by_field_name("value").map(|v| self.places(at, v, depth).to_vec()).unwrap_or_default();
                    let passed = self.arguments(at, p, depth).into_iter().flat_map(|(file, a)| self.places(file, a, depth).to_vec());
                    default.into_iter().chain(passed).collect()
                };
                self.known_places((at, p.id()), depth, find).to_vec()
            }
            _ => self.places(at, d, depth).to_vec(),
        }
    }

    /// What a variable is given after its declaration: `let api; api = config.api;`.
    fn assigned(&self, at: usize, d: Node<'a>) -> Vec<Node<'a>> {
        if let Some(known) = self.assigned.borrow().get(&at) {
            return known.get(&d.id()).cloned().unwrap_or_default();
        }
        let src = self.src(at);
        let mut all: HashMap<usize, Vec<Node>> = HashMap::new();
        walk(self.files[at].tree_root(), &mut |n| {
            if n.kind() == "assignment_expression"
                && let (Some(left), Some(right)) = (n.child_by_field_name("left"), n.child_by_field_name("right"))
                && left.kind() == "identifier"
                && let Some(d) = self.binding(at, left, text(left, src))
            {
                all.entry(d.id()).or_default().push(right);
            }
        });
        let found = all.get(&d.id()).cloned().unwrap_or_default();
        self.assigned.borrow_mut().insert(at, all);
        found
    }

    /// What the calls of a function pass for one of its parameters.
    fn arguments(&self, at: usize, parameter: Node<'a>, depth: usize) -> Vec<At<'a>> {
        let src = self.src(at);
        let mut function = parameter;
        while let Some(p) = function.parent().filter(|_| !is_function(function)) {
            function = p;
        }
        // TypeScript's `this: T` takes no argument.
        let real = |p: &Node| p.child_by_field_name("pattern").is_none_or(|p| p.kind() != "this");
        let index = parameters(function).into_iter().filter(real).position(|p| p.id() == parameter.id()).unwrap_or(0);
        let mut calls = self.calls.calls_of(at, function);
        let class = function.parent().and_then(|b| b.parent()).filter(|c| function.kind() == "method_definition" && CLASSES.contains(&c.kind()));
        if let (Some(class), Some(name)) = (class, function.child_by_field_name("name").map(|n| text(n, src))) {
            let made = !is_static(function, src);
            for &(fi, call) in self.method_calls().get(name).into_iter().flatten() {
                let Some(object) = callee(call).and_then(|f| f.child_by_field_name("object")) else { continue };
                let is = |p: &Place<'a>| {
                    let of = || if made { self.member_of(p.file, p.node, name).map(|(of, _)| of) } else { Some((p.file, p.node)) };
                    p.is_class() && p.made == made && p.path.is_empty() && of() == Some((at, class))
                };
                if self.places(fi, object, depth).iter().any(is) {
                    calls.push((fi, call));
                }
            }
        }
        calls.into_iter().filter_map(|(fi, c)| Some((fi, *args(c).get(index)?))).collect()
    }

    /// The function a call is of.
    fn function(&self, fi: usize, name: Node<'a>) -> Option<At<'a>> {
        if let Some(found) = self.calls.function_for(fi, name) {
            return Some(found);
        }
        let (at, d) = self.declaration(fi, name, 0)?;
        let f = if d.kind() == "variable_declarator" { d.child_by_field_name("value")? } else { d };
        is_function(f).then_some((at, f))
    }

    /// The objects a function returns.
    fn given_back(&self, at: usize, function: Node<'a>, depth: usize) -> Vec<Place<'a>> {
        fn returns<'a>(n: Node<'a>, out: &mut Vec<Node<'a>>) {
            for c in named_children(n) {
                if c.kind() == "return_statement" {
                    out.extend(c.named_child(0));
                } else if !is_function(c) && !CLASSES.contains(&c.kind()) {
                    returns(c, out);
                }
            }
        }
        let Some(body) = function.child_by_field_name("body") else { return Vec::new() };
        if body.kind() != "statement_block" {
            return self.places(at, body, depth).to_vec();
        }
        let find = || {
            let mut all = Vec::new();
            returns(body, &mut all);
            all.into_iter().flat_map(|v| self.places(at, v, depth).to_vec()).collect()
        };
        self.known_places((at, body.id()), depth, find).to_vec()
    }

    /// The object that holds an object: `config` with `api` for the inner one of `config = { api: { .. } }`.
    fn within(&self, fi: usize, object: Node<'a>) -> Place<'a> {
        let src = self.src(fi);
        let (mut outer, mut path, mut cur) = (object, Vec::new(), object);
        let mut holder = None;
        while let Some(p) = cur.parent() {
            match p.kind() {
                "as_expression" | "satisfies_expression" | "parenthesized_expression" | "arguments" => {}
                "call_expression" if frozen(p, src).id() == outer.id() => {}
                "pair" => {
                    path.push(p.child_by_field_name("key").and_then(|k| key(k, src)).unwrap_or("*"));
                    let Some(o) = p.parent() else { break };
                    outer = o;
                    cur = o;
                    continue;
                }
                "public_field_definition" => {
                    if let (Some(class), Some(name)) = (p.parent().and_then(|b| b.parent()), p.child_by_field_name("name")) {
                        path.push(text(name, src));
                        holder = Some(Place { made: !is_static(p, src), ..Place::new(fi, class) });
                    }
                    break;
                }
                "assignment_expression" => {
                    let left = p.child_by_field_name("left").filter(|l| l.child_by_field_name("object").is_some_and(|o| o.kind() == "this"));
                    if let Some((this, name)) = left.and_then(|l| Some((self.this(fi, l)?, part(l, src)?))) {
                        path.push(name);
                        path.extend(this.path.iter().rev());
                        holder = Some(Place { path: Vec::new(), ..this });
                    }
                    break;
                }
                _ => break,
            }
            cur = p;
        }
        path.reverse();
        Place { path, ..holder.unwrap_or_else(|| Place::new(fi, outer)) }
    }

    /// What `this` is at a node.
    fn this(&self, fi: usize, n: Node<'a>) -> Option<Place<'a>> {
        let src = self.src(fi);
        let mut cur = n;
        while let Some(p) = cur.parent() {
            let holder = p.parent();
            match p.kind() {
                "method_definition" | "public_field_definition" | "class_static_block" => {
                    let holder = holder?;
                    if holder.kind() == "object" {
                        return Some(self.within(fi, holder));
                    }
                    let made = p.kind() != "class_static_block" && !is_static(p, src);
                    return Some(Place { made, ..Place::new(fi, holder.parent()?) });
                }
                "function_expression" => return holder.filter(|h| h.kind() == "pair").and_then(|h| h.parent()).map(|o| self.within(fi, o)),
                "function_declaration" | "generator_function" | "generator_function_declaration" => return None,
                _ => {}
            }
            cur = p;
        }
        None
    }

    /// A place by what its first members are: the exports of a file, the class that
    /// declares a member, and what another name in an object stands for.
    fn settled(&self, place: Place<'a>, depth: usize) -> Vec<Place<'a>> {
        let Some(&first) = place.path.first() else { return vec![place] };
        if depth > MAX_DEPTH {
            return vec![place];
        }
        let rest = |held: Vec<Place<'a>>, from: usize| -> Vec<Place<'a>> {
            held.iter().flat_map(|p| self.settled(p.with(&place.path[from..]), depth + 1)).collect()
        };
        if place.node.kind() == "program" && place.made {
            return vec![place];
        }
        if place.node.kind() == "program" {
            let found = self.exported(place.file, first, 0);
            return found.map(|(at, d)| rest(self.declared_as(at, d, depth + 1), 1)).unwrap_or_default();
        }
        if place.made && first == "*" {
            // Any member, so also those of the classes it extends.
            let (mut out, mut at) = (vec![place.clone()], (place.file, place.node));
            for _ in 0..MAX_HOPS {
                let Some(parent) = self.class(at.0, at.1).extends.and_then(|e| self.class_of(at.0, e)) else { break };
                at = parent;
                out.push(Place { file: at.0, node: at.1, ..place.clone() });
            }
            return out;
        }
        if place.made {
            let Some(((at, class), m)) = self.member_of(place.file, place.node, first) else { return vec![place] };
            let declared = Place { file: at, node: class, ..place.clone() };
            if place.path.len() > 1 {
                let itself = Place { path: vec![first], ..declared.clone() };
                let mut held = m.value.map(|v| self.places(at, v, depth + 1).to_vec()).unwrap_or_default();
                let ty = m.ty.and_then(|t| named_children(t).into_iter().find(|t| t.kind() == "type_identifier"));
                if let Some(t) = ty.filter(|_| held.is_empty()) {
                    let classes = self.places(at, t, depth + 1);
                    held.extend(classes.iter().filter(|p| p.is_class() && p.path.is_empty()).map(|p| Place { made: true, ..p.clone() }));
                }
                if !held.is_empty() && !held.contains(&itself) {
                    return rest(held, 1);
                }
            }
            return vec![declared];
        }
        if place.node.kind() == "object" {
            let src = self.src(place.file);
            let mut object = place.node;
            for (i, name) in place.path.iter().enumerate().take(place.path.len() - 1) {
                let Some(v) = in_object(object, name, src) else { break };
                let v = frozen(v, src);
                if v.kind() != "object" {
                    let held = self.places(place.file, v, depth + 1).to_vec();
                    return if held.is_empty() { vec![place] } else { rest(held, i + 1) };
                }
                object = v;
            }
        }
        vec![place]
    }

    /// What a file imports, declares and exports, read once.
    fn listed(&self, fi: usize) -> std::rc::Rc<Listed<'a>> {
        if let Some(known) = self.listed.borrow().get(&fi) {
            return known.clone();
        }
        let src = self.src(fi);
        let mut out = Listed::default();
        for s in named_children(self.files[fi].tree_root()) {
            let from = || s.child_by_field_name("source").and_then(|p| string_value(p, src));
            if s.kind() == "import_statement" {
                let Some(path) = from() else { continue };
                walk(s, &mut |i| {
                    let (name, original) = match i.kind() {
                        "import_specifier" => {
                            let Some(original) = i.child_by_field_name("name") else { return };
                            (i.child_by_field_name("alias").unwrap_or(original), text(original, src))
                        }
                        "identifier" if i.parent().is_some_and(|p| p.kind() == "import_clause") => (i, "default"),
                        "namespace_import" => {
                            let Some(name) = named_children(i).last().copied() else { return };
                            (name, "*")
                        }
                        _ => return,
                    };
                    out.imports.entry(text(name, src)).or_insert_with(|| (path.clone(), original));
                });
                continue;
            }
            let exports = s.kind() == "export_statement";
            let declaration = if exports { s.child_by_field_name("declaration") } else { Some(s) };
            if let Some(d) = declaration {
                let all = if matches!(d.kind(), "lexical_declaration" | "variable_declaration") { named_children(d) } else { vec![d] };
                out.top.extend(all.into_iter().filter_map(|d| Some((text(d.child_by_field_name("name")?, src), d))));
            }
            if !exports {
                continue;
            }
            let parts = children(s);
            if parts.iter().any(|c| c.kind() == "default")
                && let Some(v) = s.child_by_field_name("value").or(declaration)
            {
                out.exports.entry("default").or_insert(if v.kind() == "identifier" { Exported::Named(v) } else { Exported::Here(v) });
            }
            if parts.iter().any(|c| c.kind() == "*") {
                out.all_of.extend(from().and_then(|p| self.relative(fi, &p)));
            }
            if let Some(name) = parts.iter().find(|c| c.kind() == "namespace_export").and_then(|c| named_children(*c).last().copied()) {
                out.exports.extend(from().map(|p| (text(name, src), Exported::All(p))));
            }
            for e in parts.into_iter().filter(|c| c.kind() == "export_clause").flat_map(named_children) {
                let Some(original) = e.child_by_field_name("name") else { continue };
                let name = text(e.child_by_field_name("alias").unwrap_or(original), src);
                out.exports.entry(name).or_insert_with(|| match from() {
                    Some(path) => Exported::From(path, text(original, src)),
                    None => Exported::Named(original),
                });
            }
        }
        let out = std::rc::Rc::new(out);
        self.listed.borrow_mut().insert(fi, out.clone());
        out
    }

    /// Is a name axios itself, imported here or global?
    fn is_axios(&self, fi: usize, n: Node<'a>) -> bool {
        let src = self.src(fi);
        let name = text(n, src);
        if n.kind() != "identifier" {
            return false;
        }
        // `const { default: axios } = await import("axios")`
        if let Some(pattern) = self.taken(fi, n) {
            let parts = pattern.and_then(|d| Some((d.child_by_field_name("name")?, d.child_by_field_name("value")?)));
            return parts.is_some_and(|(pattern, value)| {
                let value = if value.kind() == "await_expression" { value.named_child(0).unwrap_or(value) } else { value };
                callee(value).is_some_and(|f| text(f, src) == "import")
                    && args(value).first().and_then(|a| string_value(*a, src)).is_some_and(|p| p == "axios")
                    && unpacked(pattern, name, src).is_some_and(|path| path == ["default"])
            });
        }
        match self.binding(fi, n, name) {
            None => name == "axios",
            Some(b) => b.kind() == "import_statement" && self.imported(fi, n).is_some_and(|(path, name)| path == "axios" && name == "default"),
        }
    }

    /// The same, or a name for it that other files export: `export default axios`.
    fn names_axios(&self, fi: usize, n: Node<'a>, depth: usize) -> bool {
        self.is_axios(fi, n)
            || (n.kind() == "identifier"
                && self.binding(fi, n, text(n, self.src(fi))).is_some_and(|b| b.kind() == "import_statement")
                && !self.hidden(fi, n)
                && self.imported(fi, n).is_some_and(|(path, name)| self.exports_axios(fi, &path, name, depth)))
    }

    fn exports_axios(&self, fi: usize, path: &str, name: &'a str, depth: usize) -> bool {
        if path == "axios" {
            return name == "default";
        }
        let Some(at) = self.file(fi, path, name).filter(|_| depth < MAX_HOPS) else { return false };
        match self.listed(at).exports.get(name) {
            Some(Exported::Named(v)) => self.names_axios(at, *v, depth + 1),
            Some(Exported::From(path, original)) => self.exports_axios(at, path, original, depth + 1),
            _ => false,
        }
    }

    /// Axios itself, as the files of one package share it.
    fn axios_of(&self, fi: usize) -> Option<Place<'a>> {
        let all = self.axios.get_or_init(|| {
            let mut all = HashMap::new();
            for (at, f) in self.files.iter().enumerate().filter(|(_, f)| f.text.contains("axios")) {
                all.entry(self.package(at)).or_insert_with(|| (at, f.tree_root()));
            }
            all
        });
        // No file is an object of a class, so this is not the file itself.
        all.get(self.package(fi)).map(|&(at, root)| Place { made: true, ..Place::new(at, root) })
    }

    /// Is a call `axios.create(..)`?
    fn makes_axios(&self, fi: usize, call: Node<'a>) -> bool {
        callee(call).filter(|f| f.kind() == "member_expression").is_some_and(|f| {
            f.child_by_field_name("property").is_some_and(|p| text(p, self.src(fi)) == "create")
                && f.child_by_field_name("object").is_some_and(|o| self.is_axios(fi, o))
        })
    }

    /// The axios client a name stands for, also one of another file.
    pub(crate) fn axios(&self, fi: usize, n: Node<'a>) -> Option<Client<'a>> {
        let n = unwrap_expr(n);
        if n.kind() != "identifier" {
            // `clients.books` and `http.books`, but not `this.books`.
            let mut root = n;
            while root.kind() == "member_expression" {
                root = root.child_by_field_name("object")?;
            }
            return if root.kind() == "identifier" { self.find_axios(fi, n, 0) } else { None };
        }
        let name = text(n, self.src(fi));
        let d = self.binding(fi, n, name).map_or(0, |d| d.id());
        if d == 0 && name != "axios" {
            return None;
        }
        if self.hidden(fi, n) {
            return self.is_axios(fi, n).then_some((fi, None));
        }
        let key = (fi, d, name);
        let known = self.clients.borrow().get(&key).copied();
        let (found, guessed) = known.unwrap_or_else(|| {
            let found = self.apart(|| self.find_axios(fi, n, 0));
            self.clients.borrow_mut().insert(key, found);
            found
        });
        self.guess(guessed);
        found
    }

    fn find_axios(&self, fi: usize, n: Node<'a>, depth: usize) -> Option<Client<'a>> {
        if depth > MAX_HOPS {
            return None;
        }
        let n = unwrap_expr(n);
        if self.names_axios(fi, n, 0) {
            return Some((fi, None));
        }
        match n.kind() {
            "call_expression" => self.makes_axios(fi, n).then_some((fi, Some(n))),
            "identifier" | "shorthand_property_identifier" => {
                let (at, d) = self.declaration(fi, n, 0)?;
                match d.kind() {
                    "variable_declarator" if constant(d, self.src(at)) => self.find_axios(at, d.child_by_field_name("value")?, depth + 1),
                    // `export default axios.create(..) as AxiosInstance`
                    _ if unwrap_expr(d).kind() == "call_expression" => self.find_axios(at, d, depth + 1),
                    _ => None,
                }
            }
            "member_expression" => {
                let (at, v) = self.located(fi, n, 0)?;
                self.find_axios(at, v, depth + 1)
            }
            _ => None,
        }
    }

    /// Is a member of `client.defaults` given another value somewhere? A client starts with what
    /// is set for axios itself.
    pub(crate) fn reset(&self, (at, call): Client<'a>, name: &'a str) -> bool {
        // All writes are only read when some file may have one like this.
        let has = |f: &SourceFile, t: &str| f.text.contains(t);
        let sets = |f: &SourceFile| has(f, ".defaults") || (has(f, "defaults") && (has(f, "axios") || has(f, "baseURL")));
        if !self.defaulted.get_or_init(|| self.files.iter().any(sets)) {
            return false;
        }
        let place = call.map_or_else(|| self.axios_of(at), |c| Some(Place::new(at, c)));
        place.is_some_and(|p| self.changed(&p.with(&["defaults", name])))
    }

    /// Is a member of an object, as it is written in the code, given another value somewhere?
    pub(crate) fn overwritten(&self, (fi, object): At<'a>, name: &'a str) -> bool {
        self.changed(&self.within(fi, object).with(&[name]))
    }

    /// The object an expression stands for, and its file.
    pub(crate) fn object(&self, fi: usize, n: Node<'a>) -> Option<At<'a>> {
        let n = unwrap_expr(n);
        let (at, v) = if n.kind() == "object" { (fi, n) } else { self.located(fi, n, 0)? };
        let v = frozen(v, self.src(at));
        (v.kind() == "object").then_some((at, v))
    }

    /// The path a name is imported from, and what it is called there.
    fn imported(&self, fi: usize, name: Node<'a>) -> Option<(String, &'a str)> {
        self.listed(fi).imports.get(text(name, self.src(fi))).cloned()
    }

    /// What declares a name at a node: a `const`, function, class or enum, in this file or the one it is imported from.
    fn declaration(&self, fi: usize, name: Node<'a>, depth: usize) -> Option<At<'a>> {
        let src = self.src(fi);
        // `base.Service` for `import * as base from "./base"`
        if name.kind() == "member_expression" {
            let (object, name) = (name.child_by_field_name("object")?, text(name.child_by_field_name("property")?, src));
            let (path, _) = self.imported(fi, object).filter(|(_, original)| *original == "*")?;
            return self.exported(self.file(fi, &path, name)?, name, depth);
        }
        if !matches!(name.kind(), "identifier" | "type_identifier" | "shorthand_property_identifier") {
            return None;
        }
        if self.hidden(fi, name) {
            return None;
        }
        let bound = self.binding(fi, name, text(name, src));
        if let Some(b) = bound.filter(|b| b.kind() != "import_statement") {
            return Some((fi, b));
        }
        if let Some((path, original)) = self.imported(fi, name) {
            if original == "*" {
                return self.whole(fi, &path);
            }
            return self.exported(self.file(fi, &path, original)?, original, depth);
        }
        self.top(fi, text(name, src)).map(|d| (fi, d))
    }

    /// A file itself, for `import * as paths`.
    fn whole(&self, fi: usize, path: &str) -> Option<At<'a>> {
        self.file(fi, path, "*").map(|f| (f, self.files[f].tree_root()))
    }

    /// A declaration at the top of a file.
    fn top(&self, fi: usize, name: &str) -> Option<Node<'a>> {
        self.listed(fi).top.get(name).copied()
    }

    /// What a file exports under a name, through the files it re-exports.
    fn exported(&self, fi: usize, name: &'a str, depth: usize) -> Option<At<'a>> {
        let key = (fi, name);
        if let Some((known, guessed)) = self.exported.borrow().get(&key) {
            self.guessed.set(self.guessed.get() || *guessed);
            return *known;
        }
        let first = self.exporting.borrow().is_empty();
        if depth > MAX_DEPTH || !self.exporting.borrow_mut().insert(key) {
            return None;
        }
        let before = self.guessed.replace(false);
        let found = self.find_exported(fi, name, depth + 1);
        let guessed = self.guessed.get();
        self.guessed.set(before || guessed);
        // What was not found while others are asked may be in one of those.
        if first || found.is_some() {
            self.exported.borrow_mut().insert(key, (found, guessed));
        }
        if first {
            self.exporting.borrow_mut().clear();
        }
        found
    }

    fn find_exported(&self, fi: usize, name: &'a str, depth: usize) -> Option<At<'a>> {
        let listed = self.listed(fi);
        match listed.exports.get(name) {
            Some(Exported::Here(v)) => return Some((fi, *v)),
            Some(Exported::Named(v)) => return self.declaration(fi, *v, depth),
            Some(Exported::From(path, original)) => return self.exported(self.file(fi, path, original)?, original, depth),
            Some(Exported::All(path)) => return self.whole(fi, path),
            None => {}
        }
        if let Some(d) = listed.top.get(name) {
            return Some((fi, *d));
        }
        if name == "default" {
            return None;
        }
        listed.all_of.iter().find_map(|&at| {
            let there = self.listed(at);
            let may = !there.all_of.is_empty() || there.exports.contains_key(name) || there.top.contains_key(name);
            may.then(|| self.exported(at, name, depth)).flatten()
        })
    }

    /// The file of a relative path. TypeScript may write `./config.js` for `config.ts`.
    fn relative(&self, fi: usize, path: &str) -> Option<usize> {
        let stem = || [".js", ".jsx", ".mjs", ".cjs"].iter().find_map(|x| path.strip_suffix(x));
        self.calls.relative_file(fi, path).or_else(|| self.calls.relative_file(fi, stem()?))
    }

    /// The file an import path names. One that is not relative (`@env/environment`,
    /// `src/environments/environment`) is matched by its end: the nearest file that
    /// ends so and exports the name, if there is just one.
    fn file(&self, fi: usize, path: &str, name: &str) -> Option<usize> {
        if path.starts_with('.') {
            return self.relative(fi, path);
        }
        let key = (fi, path.to_string(), name.to_string());
        let known = self.aliased.borrow().get(&key).copied();
        let found = known.unwrap_or_else(|| {
            let found = self.ending(fi, path, name);
            self.aliased.borrow_mut().insert(key, found);
            found
        });
        if found.is_some() {
            self.guessed.set(true);
        }
        found
    }

    fn ending(&self, fi: usize, path: &str, name: &str) -> Option<usize> {
        let segments = if path.starts_with('@') { 2 } else { 1 };
        let package = path.split('/').take(segments).collect::<Vec<_>>().join("/");
        let alias = path.starts_with(['@', '~', '#', '$']);
        const ENDS: [&str; 8] = ["/index.ts", "/index.js", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".mts"];
        // A package of the project itself: the path is one in its folder.
        let mut named = self.packages.iter().filter(|p| p.name == package);
        let local = named.next();
        if named.next().is_some() {
            return None;
        }
        if let Some(p) = local {
            let inside = path[package.len()..].trim_start_matches('/');
            let one_of = |stems: &[String]| {
                let stem = |f: &SourceFile| stems.iter().position(|s| ENDS.iter().any(|x| f.rel.strip_suffix(x) == Some(s)));
                let found: Vec<(usize, usize)> = self.files.iter().enumerate().filter_map(|(i, f)| Some((stem(f)?, i))).collect();
                let one = found.first().filter(|(s, _)| found.iter().all(|(other, _)| other == s));
                (!found.is_empty()).then(|| one.map(|(_, i)| *i))
            };
            // What its `package.json` says, or else the usual places. Two of them are no answer.
            let entries = p.entries(inside);
            if let Some(found) = one_of(&entries) {
                return found;
            }
            // `dist/main.js` is built from `src/main.ts`.
            let built =
                |e: &String| e.rsplit('/').next().filter(|n| *n != "index").map(|n| [format!("{}{n}", p.folder), format!("{}src/{n}", p.folder)]);
            let sources: Vec<String> = entries.iter().filter_map(built).flatten().collect();
            if inside.is_empty() && !sources.is_empty() {
                return one_of(&sources).flatten();
            }
            let usual = [format!("{}{inside}", p.folder), format!("{}src/{inside}", p.folder)].map(|s| s.trim_end_matches('/').to_string());
            if let Some(found) = one_of(&usual) {
                return found;
            }
        } else if self.installed.contains(&package) || !(alias || path.contains('/')) {
            // `import url from "url"` is Node's.
            return None;
        }
        // An alias is one of the package the file is in.
        let within = local.map_or_else(|| self.package(fi), |p| p.folder.as_str());
        let here: Vec<&str> = self.files[fi].rel.split('/').collect();
        // An alias (`@env`, `~`) stands for a folder; the rest is a path under it.
        let rest = path.split_once('/').map(|(_, r)| r).filter(|_| alias);
        for end in [Some(path), rest].into_iter().flatten() {
            let mut best: Vec<(usize, usize)> = Vec::new();
            for (i, f) in self.files.iter().enumerate() {
                let stem = ENDS.iter().find_map(|x| f.rel.strip_suffix(x)).unwrap_or("");
                let ends = stem == end || stem.strip_suffix(end).is_some_and(|s| s.ends_with('/'));
                let exports = || matches!(name, "default" | "*") || f.text.contains(name) || f.text.contains("export *");
                if !ends || !exports() || !f.rel.starts_with(within) || (local.is_none() && self.package(i) != within) {
                    continue;
                }
                let shared = f.rel.split('/').zip(&here).take_while(|(a, b)| a == *b).count();
                match best.first() {
                    Some((s, _)) if *s > shared => {}
                    Some((s, _)) if *s == shared => best.push((shared, i)),
                    _ => best = vec![(shared, i)],
                }
            }
            if let [(_, one)] = best[..] {
                return Some(one);
            }
        }
        None
    }

    /// Is a name all that another file exports?
    fn is_namespace(&self, fi: usize, n: Node<'a>) -> bool {
        let src = self.src(fi);
        n.kind() == "identifier"
            && !self.hidden(fi, n)
            && self.binding(fi, n, text(n, src)).is_some_and(|b| b.kind() == "import_statement")
            && self.imported(fi, n).is_some_and(|(_, original)| original == "*")
    }

    /// What a declaration stands for, if it stays so.
    fn given(&self, at: usize, d: Node<'a>) -> Option<At<'a>> {
        match d.kind() {
            "variable_declarator" if constant(d, self.src(at)) || self.only_queried(at, d) => Some((at, d.child_by_field_name("value")?)),
            "enum_declaration" | "object" => Some((at, d)),
            // `export default "/api"`
            "string" | "template_string" | "binary_expression" => Some((at, d)),
            k if CLASSES.contains(&k) => Some((at, d)),
            _ => None,
        }
    }

    /// The expression a name or a member stands for: `this.url`, `environment.apiUrl`, `Api.BOOKS`.
    fn located(&self, fi: usize, n: Node<'a>, depth: usize) -> Option<At<'a>> {
        if depth > MAX_HOPS {
            return None;
        }
        let src = self.src(fi);
        let n = unwrap_expr(n);
        match n.kind() {
            "identifier" | "shorthand_property_identifier" => {
                let (at, d) = self.declaration(fi, n, 0)?;
                self.given(at, d)
            }
            // `paths.BOOKS` for `import * as paths from "./paths"`
            "member_expression" if n.child_by_field_name("object").is_some_and(|o| self.is_namespace(fi, o)) => {
                let (at, d) = self.declaration(fi, n, 0)?;
                self.given(at, d)
            }
            "member_expression" => {
                let (object, name) = (n.child_by_field_name("object")?, text(n.child_by_field_name("property")?, src));
                if object.kind() == "this" {
                    let (at, m) = self.own(fi, self.class_around(n, src)?, name)?;
                    return m.value.or_else(|| m.method.filter(|g| is_getter(*g)).and_then(|g| returned(g))).map(|v| (at, v));
                }
                let (mut at, mut d) = self.located(fi, object, depth + 1)?;
                d = frozen(d, self.src(at));
                if matches!(d.kind(), "identifier" | "member_expression") {
                    (at, d) = self.located(at, d, depth + 1)?;
                    d = frozen(d, self.src(at));
                }
                let src = self.src(at);
                let named =
                    |p: &Node| p.child_by_field_name("key").or_else(|| p.child_by_field_name("name")).is_some_and(|k| property_name(k, src) == name);
                let found = match d.kind() {
                    "object" => in_object(d, name, src).map(|v| (at, v)),
                    "enum_declaration" => {
                        let body = d.child_by_field_name("body")?;
                        named_children(body).into_iter().find(named)?.child_by_field_name("value").map(|v| (at, v))
                    }
                    k if CLASSES.contains(&k) => {
                        let field = |m: &Node| m.kind() == "public_field_definition" && is_static(*m, src);
                        let fields = d.child_by_field_name("body").map(named_children)?;
                        fields.into_iter().filter(field).find(named)?.child_by_field_name("value").map(|v| (at, v))
                    }
                    _ => None,
                }?;
                // Something gives it another value: it is not the one it starts with.
                let holder = if d.kind() == "object" { self.within(at, d) } else { Place::new(at, d) };
                (!self.changed(&holder.with(&[name]))).then_some(found)
            }
            _ => None,
        }
    }

    /// `let url = "/api/x"; if (all) { url += "?all=true"; }`: only a query is added, so the path is known.
    fn only_queried(&self, fi: usize, d: Node<'a>) -> bool {
        // `url += url.length` asks for the same again.
        let key = (fi, d.id());
        if self.reading.borrow().contains(&key) {
            return false;
        }
        if let Some(known) = self.queried.borrow().get(&key) {
            return *known;
        }
        self.reading.borrow_mut().push(key);
        let out = self.adds_query(fi, d);
        self.reading.borrow_mut().pop();
        self.queried.borrow_mut().insert(key, out);
        out
    }

    fn adds_query(&self, fi: usize, d: Node<'a>) -> bool {
        let src = self.src(fi);
        let Some(name) = d.child_by_field_name("name").map(|n| text(n, src)) else { return false };
        let mut scope = d;
        while let Some(p) = scope.parent() {
            scope = p;
            if p.kind() == "statement_block" {
                break;
            }
        }
        if scope.kind() != "statement_block" {
            return false;
        }
        let mut only = true;
        let mut added = Vec::new();
        walk(scope, &mut |n| {
            let left = |field: &str| n.child_by_field_name(field).is_some_and(|l| targets(l).iter().any(|t| text(*t, src) == name));
            match n.kind() {
                "assignment_expression" if left("left") => only = false,
                "augmented_assignment_expression" if left("left") => added.push(n),
                "for_in_statement" if left("left") => only = false,
                "variable_declarator" if n.id() != d.id() && left("name") => only = false,
                // `page++`
                "update_expression" if left("argument") => only = false,
                _ => {}
            }
        });
        // Once one part has started the query, the parts after it are in the query too.
        added.sort_by_key(|n| n.start_byte());
        let mut conditions: Vec<usize> = Vec::new();
        only && added.iter().all(|n| {
            let block = n.parent().and_then(|p| p.parent()).map_or(0, |b| b.id());
            let adds = || n.child_by_field_name("right").is_some_and(|r| self.value(fi, r).starts_with(['?', '&']));
            let query = conditions.contains(&block) || adds();
            conditions.push(block);
            query
        })
    }

    /// The text an expression builds, with placeholders for what is not known.
    pub(crate) fn value(&self, fi: usize, n: Node<'a>) -> String {
        value_in(n, self.src(fi), 0, &HashMap::new(), Some((self, fi)))
    }

    /// The text of a name, member or call that `http::value_in` does not know by itself.
    pub(crate) fn text_of(&self, fi: usize, n: Node<'a>, depth: usize, bound: &HashMap<&'a str, String>) -> Option<String> {
        let key = (fi, n.id());
        if self.reading.borrow().contains(&key) {
            return None;
        }
        self.reading.borrow_mut().push(key);
        let out = if n.kind() == "call_expression" {
            self.called(fi, n, depth, bound)
        } else {
            self.located(fi, n, 0).map(|(at, v)| value_in(v, self.src(at), depth + 1, &HashMap::new(), Some((self, at))))
        };
        self.reading.borrow_mut().pop();
        out
    }

    /// What a short function gives: `const bookUrl = (id) => `/api/books/${id}``, and `[base, id].join("/")`.
    fn called(&self, fi: usize, n: Node<'a>, depth: usize, bound: &HashMap<&'a str, String>) -> Option<String> {
        let src = self.src(fi);
        let f = callee(n)?;
        let read = |v: Node<'a>| value_in(v, src, depth + 1, bound, Some((self, fi)));
        let (at, function) = match f.kind() {
            "identifier" => {
                let (at, d) = self.declaration(fi, f, 0)?;
                match d.kind() {
                    "variable_declarator" if constant(d, self.src(at)) => (at, d.child_by_field_name("value")?),
                    "function_declaration" => (at, d),
                    _ => return None,
                }
            }
            "member_expression" => {
                let (object, name) = (f.child_by_field_name("object")?, text(f.child_by_field_name("property")?, src));
                let list = unwrap_expr(object);
                if name == "join" && list.kind() == "array" {
                    let between = args(n).first().map(|a| read(*a))?;
                    let parts: Vec<String> =
                        named_children(list).into_iter().map(|p| if p.kind() == "spread_element" { "{?}".into() } else { read(p) }).collect();
                    return Some(parts.join(&between));
                }
                // `this.url(id)`, `this.config.getEndpointFor("api/books")`
                let (at, class) = if object.kind() == "this" { (fi, self.class_around(n, src)?) } else { self.service(fi, object)? };
                let (at, m) = self.own(at, class, name)?;
                (at, m.method.or(m.value)?)
            }
            _ => return None,
        };
        let body = returned(function)?;
        let there = self.src(at);
        let mut given = HashMap::new();
        for (p, a) in parameters(function).into_iter().zip(args(n)) {
            if let Some(name) = p.child_by_field_name("pattern").filter(|p| p.kind() == "identifier") {
                given.insert(text(name, there), read(a));
            }
        }
        Some(value_in(body, there, depth + 1, &given, Some((self, at))))
    }

    /// The project's class that an injected object is of.
    fn service(&self, fi: usize, object: Node<'a>) -> Option<At<'a>> {
        let (at, name) = self.injectable(fi, object, 0)?;
        self.declaration(at, name, 0).filter(|(_, d)| CLASSES.contains(&d.kind()))
    }

    /// What the callers of a service's method pass for a parameter the URL uses:
    /// `this.api.get("/books")` for `get(path) { return this.http.get(base + path) }`.
    /// (file, call, argument), as `CallIndex::passed`.
    pub(crate) fn passed(&self, fi: usize, ident: Node<'a>) -> Vec<(usize, Node<'a>, Node<'a>)> {
        let src = self.src(fi);
        let mut method = ident;
        while let Some(p) = method.parent().filter(|_| method.kind() != "method_definition") {
            method = p;
        }
        let Some(class) = method.parent().and_then(|b| b.parent()).filter(|c| CLASSES.contains(&c.kind())) else { return Vec::new() };
        let Some(name) = method.child_by_field_name("name").map(|n| text(n, src)) else { return Vec::new() };
        let Some(b) = self.binding(fi, ident, text(ident, src)) else { return Vec::new() };
        let Some(i) = parameters(method).iter().position(|p| p.id() == b.id()) else { return Vec::new() };
        let known = self.injected.borrow().get(name).cloned();
        let all = known.unwrap_or_else(|| {
            let found: Callers = std::rc::Rc::new(self.find_injected(name));
            self.injected.borrow_mut().insert(name, found.clone());
            found
        });
        let calls = all.iter().filter(|(of, ..)| *of == (fi, class.id()));
        calls
            .filter_map(|(_, (cf, c), guessed)| {
                let a = *args(*c).get(i)?;
                self.guessed.set(self.guessed.get() || *guessed);
                Some((*cf, *c, a))
            })
            .collect()
    }

    /// The calls of a method on something, by the method's name.
    fn method_calls(&self) -> &HashMap<&'a str, Vec<At<'a>>> {
        self.called.get_or_init(|| {
            let mut out: HashMap<&str, Vec<At>> = HashMap::new();
            for (fi, file) in self.files.iter().enumerate() {
                walk(file.tree_root(), &mut |n| {
                    if n.kind() == "call_expression"
                        && let Some(f) = callee(n).filter(|f| f.kind() == "member_expression")
                        && let Some(name) = f.child_by_field_name("property")
                    {
                        out.entry(text(name, &file.text)).or_default().push((fi, n));
                    }
                });
            }
            out
        })
    }

    fn find_injected(&self, name: &str) -> Vec<((usize, usize), At<'a>, bool)> {
        let before = self.guessed.get();
        let mut out = Vec::new();
        for &(fi, call) in self.method_calls().get(name).into_iter().flatten().filter(|(fi, _)| self.files[*fi].rel.ends_with(".ts")) {
            self.guessed.set(false);
            let object = callee(call).and_then(|f| f.child_by_field_name("object"));
            let object = object.filter(|o| matches!(o.kind(), "member_expression" | "identifier"));
            if let Some((at, class)) = object.and_then(|o| self.service(fi, o)) {
                out.push(((at, class.id()), (fi, call), self.guessed.get()));
            }
        }
        self.guessed.set(before);
        out
    }

    /// The method, URL and options of `http.request("GET", url, options)` and `http.request(new HttpRequest("GET", url))`.
    pub(crate) fn request(&self, fi: usize, call: Node<'a>) -> Option<(String, Node<'a>)> {
        let given = args(call);
        let first = *given.first()?;
        let made = self.located(fi, first, 0).filter(|(at, _)| *at == fi).map_or(first, |(_, v)| v);
        let given = if made.kind() == "new_expression" {
            let class = made.child_by_field_name("constructor").filter(|c| self.is_http(fi, *c, "HttpRequest"));
            class.and_then(|_| made.child_by_field_name("arguments")).map(named_children)?
        } else {
            given
        };
        Some((self.value(fi, *given.first()?).to_uppercase(), *given.get(1)?))
    }
}

/// What a pattern or the left side of an assignment gives a value to:
/// `a` and `this.b` in `[a, { c: this.b }]`.
pub(crate) fn targets(left: Node) -> Vec<Node> {
    match left.kind() {
        "array_pattern" | "object_pattern" | "rest_pattern" => named_children(left).into_iter().flat_map(targets).collect(),
        "pair_pattern" => left.child_by_field_name("value").map(targets).unwrap_or_default(),
        "assignment_pattern" | "object_assignment_pattern" => left.child_by_field_name("left").map(targets).unwrap_or_default(),
        _ => vec![left],
    }
}

/// The variables a scope declares by itself.
fn declarators<'a>(n: Node<'a>, out: &mut Vec<Node<'a>>) {
    for c in named_children(n) {
        if c.kind() == "variable_declarator" {
            out.push(c);
        } else if !is_function(c) && !matches!(c.kind(), "statement_block" | "class_declaration") {
            declarators(c, out);
        }
    }
}

/// The names of `var`s in the blocks and loops of a function or file, which are its own.
fn hoisted<'a>(n: Node<'a>, inside: bool, out: &mut Vec<Node<'a>>) {
    for c in named_children(n) {
        if is_function(c) {
            continue;
        }
        let var = match c.kind() {
            "variable_declaration" if inside => named_children(c).into_iter().filter_map(|d| d.child_by_field_name("name")).collect(),
            "for_in_statement" if c.child_by_field_name("kind").is_some_and(|k| k.kind() == "var") => {
                c.child_by_field_name("left").into_iter().collect()
            }
            _ => Vec::new(),
        };
        out.extend(var.into_iter().flat_map(targets));
        hoisted(c, inside || c.kind() == "statement_block", out);
    }
}

/// The name of a property, if it is written as one.
fn key<'a>(n: Node<'a>, src: &'a str) -> Option<&'a str> {
    match n.kind() {
        "property_identifier" | "private_property_identifier" => Some(text(n, src)),
        "string" => Some(text(n, src).trim_matches(['"', '\''])),
        _ => None,
    }
}

/// The member that `config.url` or `config["url"]` takes; `*` when it is not known which.
fn part<'a>(n: Node<'a>, src: &'a str) -> Option<&'a str> {
    match n.kind() {
        "member_expression" => Some(text(n.child_by_field_name("property")?, src)),
        "subscript_expression" => Some(n.child_by_field_name("index").and_then(|i| key(i, src)).unwrap_or("*")),
        _ => None,
    }
}

/// The members a name is taken from in a pattern: `api`, `url` for `u` in `{ api: { url: u } }`.
fn unpacked<'a>(pattern: Node<'a>, name: &str, src: &'a str) -> Option<Vec<&'a str>> {
    match pattern.kind() {
        "object_pattern" => named_children(pattern).into_iter().find_map(|p| match p.kind() {
            "shorthand_property_identifier_pattern" => (text(p, src) == name).then(|| vec![text(p, src)]),
            "object_assignment_pattern" => {
                let left = p.child_by_field_name("left")?;
                (text(left, src) == name).then(|| vec![text(left, src)])
            }
            "pair_pattern" => {
                let mut path = vec![key(p.child_by_field_name("key")?, src)?];
                path.extend(unpacked(p.child_by_field_name("value")?, name, src)?);
                Some(path)
            }
            _ => None,
        }),
        "assignment_pattern" => unpacked(pattern.child_by_field_name("left")?, name, src),
        "identifier" => (text(pattern, src) == name).then(Vec::new),
        _ => None,
    }
}

/// The names of the members of an object literal, if all are written there.
fn keys<'a>(object: Node<'a>, src: &'a str) -> Option<Vec<&'a str>> {
    let object = unwrap_expr(object);
    let name = |p: Node<'a>| match p.kind() {
        "pair" => p.child_by_field_name("key").and_then(|k| key(k, src)),
        "method_definition" => p.child_by_field_name("name").and_then(|k| key(k, src)),
        "shorthand_property_identifier" => Some(text(p, src)),
        _ => None,
    };
    if object.kind() != "object" {
        return None;
    }
    named_children(object).into_iter().filter(|p| p.kind() != "comment").map(name).collect()
}

/// The value of a member written in an object. None when a later `...other` may replace it.
fn in_object<'a>(object: Node<'a>, name: &str, src: &str) -> Option<Node<'a>> {
    let parts = named_children(object);
    let i = parts.iter().rposition(|p| match p.kind() {
        "shorthand_property_identifier" => text(*p, src) == name,
        _ => p.child_by_field_name("key").or_else(|| p.child_by_field_name("name")).is_some_and(|k| property_name(k, src) == name),
    })?;
    if parts[i..].iter().any(|p| p.kind() == "spread_element") {
        return None;
    }
    Some(parts[i].child_by_field_name("value").unwrap_or(parts[i]))
}

fn is_static(member: Node, src: &str) -> bool {
    children(member).iter().any(|c| text(*c, src) == "static")
}

/// Is the parameter a name stands for given another value in its function?
pub(crate) fn reassigned(ident: Node, src: &str) -> bool {
    let name = text(ident, src);
    let Some(f) = binding(ident, name, src).and_then(|b| {
        let mut cur = b;
        while !is_function(cur) {
            cur = cur.parent()?;
        }
        Some(cur)
    }) else {
        return false;
    };
    let mut found = false;
    walk(f, &mut |n| {
        found |= matches!(n.kind(), "assignment_expression" | "augmented_assignment_expression")
            && n.child_by_field_name("left").is_some_and(|l| targets(l).iter().any(|t| text(*t, src) == name));
    });
    found
}

fn in_constructor(n: Node, src: &str) -> bool {
    let mut cur = n;
    while let Some(p) = cur.parent() {
        match p.kind() {
            "method_definition" => return p.child_by_field_name("name").is_some_and(|n| text(n, src) == "constructor"),
            // Set only sometimes, or later.
            "if_statement" | "arrow_function" | "function_expression" | "ternary_expression" | "try_statement" | "switch_statement" => return false,
            _ => cur = p,
        }
    }
    false
}

fn constant(declarator: Node, src: &str) -> bool {
    declarator.parent().is_some_and(|p| text(p, src).starts_with("const"))
}

/// The object in `Object.freeze({ .. })`.
fn frozen<'a>(n: Node<'a>, src: &str) -> Node<'a> {
    let n = unwrap_expr(n);
    let freezes = n.kind() == "call_expression" && callee(n).is_some_and(|f| text(f, src) == "Object.freeze");
    if freezes { args(n).first().map_or(n, |a| unwrap_expr(*a)) } else { n }
}

fn is_getter(method: Node) -> bool {
    children(method).iter().any(|c| c.kind() == "get")
}

fn parameters(f: Node) -> Vec<Node> {
    f.child_by_field_name("parameters").map(named_children).unwrap_or_default().into_iter().filter(|p| p.kind() != "comment").collect()
}

/// The one expression a function gives back.
fn returned(f: Node) -> Option<Node> {
    let body = f.child_by_field_name("body")?;
    if body.kind() != "statement_block" {
        return Some(body);
    }
    let statements: Vec<Node> = named_children(body).into_iter().filter(|s| s.kind() != "comment").collect();
    match statements[..] {
        [one] if one.kind() == "return_statement" => one.named_child(0),
        _ => None,
    }
}

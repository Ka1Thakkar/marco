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
use crate::source::SourceFile;
use crate::syntax::{args, callee, children, is_function, named_children, property_name, string_value, text, unwrap_expr, walk};

const PACKAGE: &str = "@angular/common/http";
const CLASSES: [&str; 3] = ["class_declaration", "abstract_class_declaration", "class"];
/// Classes extended, and files re-exporting a name, one after another.
const MAX_HOPS: usize = 6;

/// A node and the file it is in.
type At<'a> = (usize, Node<'a>);
/// The same, to look something up by.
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

/// The names a scope declares, and those it takes from a pattern (`const { url } = page`).
struct Scope<'a> {
    declared: HashMap<&'a str, Node<'a>>,
    patterned: HashSet<&'a str>,
}

/// `config.api.url = x`: the name, and the members after it. `*` is any member.
struct Write<'a> {
    file: usize,
    root: Node<'a>,
    path: Vec<&'a str>,
}

pub(crate) struct Names<'a> {
    files: &'a [SourceFile],
    calls: &'a CallIndex<'a>,
    /// What is installed from npm: an import of it names no file here, unless it is
    /// one of the packages in the project, by folder and name.
    installed: &'a BTreeSet<String>,
    packages: &'a [(String, String)],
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
    /// Where members are given a value, `environment.url = x`, by the member's name.
    writes: OnceCell<HashMap<&'a str, Vec<Write<'a>>>>,
    /// What the objects of them are: (file, name).
    roots: RefCell<HashMap<Key, Option<Key>>>,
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
    pub(crate) fn new(files: &'a [SourceFile], calls: &'a CallIndex<'a>, installed: &'a BTreeSet<String>, packages: &'a [(String, String)]) -> Self {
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
            roots: RefCell::default(),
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
        let mut scope = Scope { declared: HashMap::new(), patterned: HashSet::new() };
        declared(s, src, &mut |name, d| {
            scope.declared.insert(name, d);
        });
        let mut patterns = Vec::new();
        if is_function(s) {
            patterns.extend(
                parameters(s).iter().filter_map(|p| p.child_by_field_name("pattern").or_else(|| Some(*p).filter(|p| p.kind() == "rest_pattern"))),
            );
        } else {
            let mut all = Vec::new();
            declarators(s, &mut all);
            patterns.extend(all.iter().filter_map(|d| d.child_by_field_name("name")));
        }
        for p in patterns.into_iter().filter(|p| matches!(p.kind(), "object_pattern" | "array_pattern" | "rest_pattern")) {
            scope.patterned.extend(targets(p).iter().map(|t| text(*t, src)));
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
        let src = self.src(fi);
        let name = text(n, src);
        let declared = self.binding(fi, n, name);
        let names = |pattern: Node| targets(pattern).iter().any(|t| text(*t, src) == name);
        let mut cur = n;
        while let Some(s) = cur.parent() {
            let scope = is_scope(s);
            let taken = match s.kind() {
                "for_in_statement" => s.child_by_field_name("left").is_some_and(names),
                "catch_clause" => s.child_by_field_name("parameter").is_some_and(names),
                _ => scope && self.scope(fi, s).patterned.contains(name),
            };
            if taken {
                return true;
            }
            if scope && declared.is_some_and(|d| s.start_byte() <= d.start_byte() && d.end_byte() <= s.end_byte()) {
                return false;
            }
            cur = s;
        }
        false
    }

    /// The folder of the package a file is in.
    fn package(&self, fi: usize) -> &'a str {
        let folder = |f: &SourceFile| {
            let all = self.packages.iter().map(|(dir, _)| dir.as_str());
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
            if !matches!(n.kind(), "assignment_expression" | "augmented_assignment_expression") {
                return;
            }
            let Some(left) = n.child_by_field_name("left") else { return };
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

    /// A member of a class or of one it extends, and the file it is in.
    fn member(&self, fi: usize, class: Node<'a>, name: &str) -> Option<(usize, Member<'a>)> {
        let mut at = (fi, class);
        for _ in 0..MAX_HOPS {
            let c = self.class(at.0, at.1);
            if let Some(m) = c.members.get(name) {
                return Some((at.0, *m));
            }
            at = self.declaration(at.0, c.extends?, 0).filter(|(_, d)| CLASSES.contains(&d.kind()))?;
        }
        None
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
                        let Some((pf, parent)) = self.declaration(at.0, name, 0).filter(|(_, d)| CLASSES.contains(&d.kind())) else { break };
                        out.extend(child.members.keys().map(|m| (pf, parent.id(), *m)));
                        at = (pf, self.class(pf, parent).extends);
                    }
                });
            }
            self.guessed.set(before);
            out
        });
        self.member(fi, class, name).filter(|_| !overridden.contains(&(fi, class.id(), name)) && !self.set_outside(fi, class, name))
    }

    /// The name an expression like `config.api["url"]` starts with, and the members after it.
    fn path(&self, fi: usize, n: Node<'a>) -> Option<(Node<'a>, Vec<&'a str>)> {
        let src = self.src(fi);
        let (mut cur, mut path) = (unwrap_expr(n), Vec::new());
        loop {
            let name = match cur.kind() {
                "identifier" => break,
                "member_expression" => text(cur.child_by_field_name("property")?, src),
                "subscript_expression" => {
                    let index = cur.child_by_field_name("index")?;
                    if index.kind() == "string" { text(index, src).trim_matches(['"', '\'']) } else { "*" }
                }
                _ => return None,
            };
            let object = unwrap_expr(cur.child_by_field_name("object")?);
            // `all.config.url` for `import * as all`
            if object.kind() == "identifier" && cur.kind() == "member_expression" && self.is_namespace(fi, object) {
                break;
            }
            path.push(name);
            cur = object;
        }
        path.reverse();
        Some((cur, path))
    }

    /// What declares the name a path starts with.
    fn root(&self, fi: usize, root: Node<'a>) -> Option<(usize, usize)> {
        let key = (fi, root.id());
        if let Some(known) = self.roots.borrow().get(&key) {
            return *known;
        }
        let before = self.guessed.get();
        let found = self.declaration(fi, root, 0).map(|(at, d)| (at, d.id()));
        self.guessed.set(before);
        self.roots.borrow_mut().insert(key, found);
        found
    }

    /// Every write to a member of something with a name, by the first member.
    fn writes(&self) -> &HashMap<&'a str, Vec<Write<'a>>> {
        self.writes.get_or_init(|| {
            let mut out: HashMap<&str, Vec<Write>> = HashMap::new();
            for (fi, file) in self.files.iter().enumerate() {
                let mut add = |n: Node<'a>, any: bool| {
                    if let Some((root, mut path)) = self.path(fi, n) {
                        path.extend(any.then_some("*"));
                        if let Some(first) = path.first() {
                            out.entry(first).or_default().push(Write { file: fi, root, path });
                        }
                    }
                };
                walk(file.tree_root(), &mut |n| match n.kind() {
                    "assignment_expression" | "augmented_assignment_expression" => {
                        n.child_by_field_name("left").map(targets).unwrap_or_default().into_iter().for_each(|t| add(t, false));
                    }
                    "call_expression" if callee(n).is_some_and(|f| text(f, &file.text) == "Object.assign") => {
                        args(n).first().into_iter().for_each(|a| add(*a, true));
                    }
                    _ => {}
                });
            }
            out
        })
    }

    /// Is the member `name` of an object, or what holds it, given a value somewhere?
    fn written(&self, fi: usize, object: Node<'a>, name: &'a str) -> bool {
        let Some((root, mut path)) = self.path(fi, object) else { return false };
        path.push(name);
        let writes = self.writes();
        let mut near = [path[0], "*"].into_iter().filter_map(|first| writes.get(first)).flatten().peekable();
        if near.peek().is_none() {
            return false;
        }
        let Some(declared) = self.root(fi, root) else { return false };
        near.any(|w| {
            w.path.len() <= path.len() && w.path.iter().zip(&path).all(|(a, b)| *a == "*" || a == b) && self.root(w.file, w.root) == Some(declared)
        })
    }

    /// Is a member given a value through an object of the class: `api.url = x` for `const api = new Api()`?
    fn set_outside(&self, fi: usize, class: Node<'a>, name: &str) -> bool {
        let Some(class) = class.child_by_field_name("name").map(|n| text(n, self.src(fi))) else { return false };
        self.writes().get(name).into_iter().flatten().filter(|w| w.path.len() == 1).any(|w| {
            let before = self.guessed.get();
            let made = self.declaration(w.file, w.root, 0).and_then(|(at, d)| {
                let value = if d.kind() == "new_expression" { d } else { unwrap_expr(d.child_by_field_name("value")?) };
                Some(text(value.child_by_field_name("constructor")?, self.src(at)))
            });
            let of = made.or_else(|| self.injectable(w.file, w.root, 0).map(|(at, n)| text(n, self.src(at))));
            self.guessed.set(before);
            of == Some(class)
        })
    }

    /// The path a name is imported from, and what it is called there.
    fn imported(&self, fi: usize, name: Node<'a>) -> Option<(String, &'a str)> {
        let src = self.src(fi);
        let wanted = text(name, src);
        for i in named_children(self.files[fi].tree_root()).into_iter().filter(|n| n.kind() == "import_statement") {
            let mut found = None;
            walk(i, &mut |s| {
                if s.kind() == "import_specifier"
                    && let Some(original) = s.child_by_field_name("name")
                    && text(s.child_by_field_name("alias").unwrap_or(original), src) == wanted
                {
                    found = Some(text(original, src));
                } else if s.kind() == "identifier" && s.parent().is_some_and(|p| p.kind() == "import_clause") && text(s, src) == wanted {
                    found = Some("default");
                } else if s.kind() == "namespace_import" && named_children(s).last().is_some_and(|n| text(*n, src) == wanted) {
                    found = Some("*");
                }
            });
            if let Some(original) = found {
                return Some((string_value(i.child_by_field_name("source")?, src)?, original));
            }
        }
        None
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
            return self.exported(self.file(fi, &path, original)?, original, depth);
        }
        self.top(fi, text(name, src)).map(|d| (fi, d))
    }

    /// A declaration at the top of a file.
    fn top(&self, fi: usize, name: &str) -> Option<Node<'a>> {
        let src = self.src(fi);
        let mut found = None;
        for s in named_children(self.files[fi].tree_root()) {
            let d = if s.kind() == "export_statement" { s.child_by_field_name("declaration") } else { Some(s) };
            let Some(d) = d else { continue };
            let all = if matches!(d.kind(), "lexical_declaration" | "variable_declaration") { named_children(d) } else { vec![d] };
            found = all.into_iter().find(|d| d.child_by_field_name("name").is_some_and(|n| text(n, src) == name)).or(found);
        }
        found
    }

    /// What a file exports under a name, through the files it re-exports.
    fn exported(&self, fi: usize, name: &str, depth: usize) -> Option<At<'a>> {
        if depth > MAX_HOPS {
            return None;
        }
        let src = self.src(fi);
        let exports: Vec<Node> = named_children(self.files[fi].tree_root()).into_iter().filter(|s| s.kind() == "export_statement").collect();
        for e in &exports {
            let from = e.child_by_field_name("source").and_then(|s| string_value(s, src));
            if name == "default"
                && let Some(v) = e.child_by_field_name("value").or_else(|| e.child_by_field_name("declaration"))
                && children(*e).iter().any(|c| c.kind() == "default")
            {
                return if v.kind() == "identifier" { self.top(fi, text(v, src)).map(|d| (fi, d)) } else { Some((fi, v)) };
            }
            for s in named_children(*e).into_iter().filter(|c| c.kind() == "export_clause").flat_map(named_children) {
                let Some(original) = s.child_by_field_name("name") else { continue };
                if text(s.child_by_field_name("alias").unwrap_or(original), src) != name {
                    continue;
                }
                return match from {
                    Some(path) => self.exported(self.file(fi, &path, text(original, src))?, text(original, src), depth + 1),
                    None => self.declaration(fi, original, depth + 1),
                };
            }
        }
        if let Some(d) = self.top(fi, name) {
            return Some((fi, d));
        }
        // `export * from "./constants"`
        exports.iter().filter(|e| children(**e).iter().any(|c| c.kind() == "*")).find_map(|e| {
            let path = e.child_by_field_name("source").and_then(|s| string_value(s, src))?;
            self.exported(self.relative(fi, &path)?, name, depth + 1)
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
        let local = self.packages.iter().find(|(_, name)| *name == package).map(|(dir, _)| dir.as_str());
        if let Some(dir) = local {
            let inside = path[package.len()..].trim_start_matches('/');
            let stems = [format!("{dir}{inside}"), format!("{dir}src/{inside}")].map(|s| s.trim_end_matches('/').to_string());
            let exact = |f: &SourceFile| ENDS.iter().any(|x| f.rel.strip_suffix(x).is_some_and(|stem| stems.iter().any(|s| s == stem)));
            if let Some(i) = self.files.iter().position(exact) {
                return Some(i);
            }
        } else if self.installed.contains(&package) || !(alias || path.contains('/')) {
            // `import url from "url"` is Node's.
            return None;
        }
        // An alias is one of the package the file is in.
        let within = local.unwrap_or_else(|| self.package(fi));
        let here: Vec<&str> = self.files[fi].rel.split('/').collect();
        // An alias (`@env`, `~`) stands for a folder; the rest is a path under it.
        let rest = path.split_once('/').map(|(_, r)| r).filter(|_| alias);
        for end in [Some(path), rest].into_iter().flatten() {
            let mut best: Vec<(usize, usize)> = Vec::new();
            for (i, f) in self.files.iter().enumerate() {
                let stem = ENDS.iter().find_map(|x| f.rel.strip_suffix(x)).unwrap_or("");
                let ends = stem == end || stem.strip_suffix(end).is_some_and(|s| s.ends_with('/'));
                let exports = || name == "default" || f.text.contains(name) || f.text.contains("export *");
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
                // Something gives it another value: it is not the one it starts with.
                if self.written(fi, object, name) {
                    return None;
                }
                let (mut at, mut d) = self.located(fi, object, depth + 1)?;
                d = frozen(d, self.src(at));
                if matches!(d.kind(), "identifier" | "member_expression") {
                    if self.written(at, d, name) {
                        return None;
                    }
                    (at, d) = self.located(at, d, depth + 1)?;
                    d = frozen(d, self.src(at));
                }
                let src = self.src(at);
                if d.kind() == "object" && sets_itself(d, name, src) {
                    return None;
                }
                let named =
                    |p: &Node| p.child_by_field_name("key").or_else(|| p.child_by_field_name("name")).is_some_and(|k| property_name(k, src) == name);
                match d.kind() {
                    "object" => {
                        let parts = named_children(d);
                        let i = parts.iter().rposition(|p| named(p) || p.kind() == "shorthand_property_identifier" && text(*p, src) == name)?;
                        // A later `...other` may replace it.
                        if parts[i..].iter().any(|p| p.kind() == "spread_element") {
                            return None;
                        }
                        Some((at, parts[i].child_by_field_name("value").unwrap_or(parts[i])))
                    }
                    "enum_declaration" => {
                        let body = d.child_by_field_name("body")?;
                        named_children(body).into_iter().find(named)?.child_by_field_name("value").map(|v| (at, v))
                    }
                    k if CLASSES.contains(&k) => {
                        let field = |m: &Node| m.kind() == "public_field_definition" && children(*m).iter().any(|c| text(*c, src) == "static");
                        let fields = d.child_by_field_name("body").map(named_children)?;
                        fields.into_iter().filter(field).find(named)?.child_by_field_name("value").map(|v| (at, v))
                    }
                    _ => None,
                }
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

    fn find_injected(&self, name: &str) -> Vec<((usize, usize), At<'a>, bool)> {
        let called = self.called.get_or_init(|| {
            let mut out: HashMap<&str, Vec<At>> = HashMap::new();
            for (fi, file) in self.files.iter().enumerate().filter(|(_, f)| f.rel.ends_with(".ts")) {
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
        });
        let before = self.guessed.get();
        let mut out = Vec::new();
        for &(fi, call) in called.get(name).into_iter().flatten() {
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
fn targets(left: Node) -> Vec<Node> {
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

/// Does a method of an object give its member another value: `{ url: "/a", set(u) { this.url = u } }`?
fn sets_itself(object: Node, name: &str, src: &str) -> bool {
    let mut found = false;
    if text(object, src).contains("this") {
        walk(object, &mut |n| {
            if !matches!(n.kind(), "assignment_expression" | "augmented_assignment_expression") {
                return;
            }
            found |= n.child_by_field_name("left").map(targets).unwrap_or_default().iter().any(|t| {
                let member = t.child_by_field_name("property").or_else(|| t.child_by_field_name("index"));
                let other = |m: Node| m.kind() != "property_identifier" && m.kind() != "string";
                t.child_by_field_name("object").is_some_and(|o| o.kind() == "this")
                    && member.is_some_and(|m| other(m) || text(m, src).trim_matches(['"', '\'']) == name)
            });
        });
    }
    found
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

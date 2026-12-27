//! Angular's `HttpClient`: which receivers are one, and what the names in the
//! URLs they are given stand for.
//!
//! A client is injected: `constructor(private http: HttpClient)`,
//! `http = inject(HttpClient)`, a parameter typed with it, or a member of a
//! class that is extended. A URL is usually put together from class members
//! (`this.entityUrl`), an object of another file (`environment.apiUrl`) and
//! short functions, so those are followed through imports. Nothing runs.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;

use tree_sitter::Node;

use crate::callers::CallIndex;
use crate::http::{binding, value_in};
use crate::source::SourceFile;
use crate::syntax::{args, callee, children, named_children, property_name, string_value, text, unwrap_expr, walk};

const PACKAGE: &str = "@angular/common/http";
const CLASSES: [&str; 3] = ["class_declaration", "abstract_class_declaration", "class"];
/// Classes extended, and files re-exporting a name, one after another.
const MAX_HOPS: usize = 6;

/// A node and the file it is in.
type At<'a> = (usize, Node<'a>);
/// (class file, class, method) → the calls of it.
type Callers<'a> = HashMap<(usize, usize, &'a str), Vec<At<'a>>>;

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

pub(crate) struct Names<'a> {
    files: &'a [SourceFile],
    calls: &'a CallIndex<'a>,
    /// Some file imports from Angular's HTTP package.
    used: bool,
    classes: RefCell<HashMap<(usize, usize), std::rc::Rc<Class<'a>>>>,
    /// The file an import path that is not relative was matched to: (importing file, path, name).
    aliased: RefCell<HashMap<(usize, String, String), Option<usize>>>,
    /// Calls of injected services' methods.
    injected: OnceCell<Callers<'a>>,
    /// What is being read now, so a name defined by itself ends.
    reading: RefCell<Vec<(usize, usize)>>,
    /// An import path was matched by its end, not by a relative path.
    guessed: Cell<bool>,
}

impl<'a> Names<'a> {
    pub(crate) fn new(files: &'a [SourceFile], calls: &'a CallIndex<'a>) -> Self {
        Names {
            files,
            calls,
            used: files.iter().any(|f| f.text.contains(PACKAGE)),
            classes: RefCell::default(),
            aliased: RefCell::default(),
            injected: OnceCell::new(),
            reading: RefCell::default(),
            guessed: Cell::new(false),
        }
    }

    fn src(&self, fi: usize) -> &'a str {
        &self.files[fi].text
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
                let b = binding(n, text(n, src), src)?;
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
            if matches!(n.kind(), "assignment_expression" | "augmented_assignment_expression")
                && let Some(left) = n.child_by_field_name("left").filter(|l| l.kind() == "member_expression")
                && left.child_by_field_name("object").is_some_and(|o| o.kind() == "this")
                && let Some(name) = left.child_by_field_name("property")
            {
                let value = n.child_by_field_name("right").filter(|_| n.kind() == "assignment_expression" && in_constructor(n, src));
                set.entry(text(name, src)).or_default().push(value);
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
        if !matches!(name.kind(), "identifier" | "type_identifier" | "shorthand_property_identifier") {
            return None;
        }
        let bound = binding(name, text(name, src), src);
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
            self.exported(self.calls.relative_file(fi, &path)?, name, depth + 1)
        })
    }

    /// The file an import path names. One that is not relative (`@env/environment`,
    /// `src/environments/environment`) is matched by its end: the nearest file that
    /// ends so and exports the name, if there is just one.
    fn file(&self, fi: usize, path: &str, name: &str) -> Option<usize> {
        if path.starts_with('.') {
            return self.calls.relative_file(fi, path);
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
        let here: Vec<&str> = self.files[fi].rel.split('/').collect();
        // An alias (`@env`, `~`) stands for a folder; the rest is a path under it.
        let rest = path.split_once('/').map(|(_, r)| r).filter(|_| path.starts_with(['@', '~', '#']));
        for end in [Some(path), rest].into_iter().flatten() {
            let mut best: Vec<(usize, usize)> = Vec::new();
            for (i, f) in self.files.iter().enumerate() {
                let stem = ["index.ts", "ts", "tsx"].iter().find_map(|x| f.rel.strip_suffix(x)).unwrap_or("").trim_end_matches(['.', '/']);
                if !(stem == end || stem.strip_suffix(end).is_some_and(|s| s.ends_with('/'))) || !f.text.contains(name) && name != "default" {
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
                match d.kind() {
                    "variable_declarator" if constant(d, self.src(at)) || self.only_queried(at, d) => Some((at, d.child_by_field_name("value")?)),
                    "enum_declaration" | "object" => Some((at, d)),
                    k if CLASSES.contains(&k) => Some((at, d)),
                    _ => None,
                }
            }
            "member_expression" => {
                let (object, name) = (n.child_by_field_name("object")?, text(n.child_by_field_name("property")?, src));
                if object.kind() == "this" {
                    let (at, m) = self.member(fi, self.class_around(n, src)?, name)?;
                    return m.value.or_else(|| m.method.filter(|g| is_getter(*g)).and_then(|g| returned(g))).map(|v| (at, v));
                }
                let (mut at, mut d) = self.located(fi, object, depth + 1)?;
                d = unwrap_expr(d);
                if matches!(d.kind(), "identifier" | "member_expression") {
                    (at, d) = self.located(at, d, depth + 1)?;
                    d = unwrap_expr(d);
                }
                let src = self.src(at);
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
            let left = |field: &str| n.child_by_field_name(field).is_some_and(|l| text(l, src) == name);
            match n.kind() {
                "assignment_expression" if left("left") => only = false,
                "augmented_assignment_expression" if left("left") => added.push(n),
                _ => {}
            }
        });
        // Once one part has started the query, the parts after it are in the query too.
        added.sort_by_key(|n| n.start_byte());
        let mut conditions: Vec<usize> = Vec::new();
        only && added.iter().all(|n| {
            let v = n.child_by_field_name("right").map(|r| self.value(fi, r)).unwrap_or_default();
            let block = n.parent().and_then(|p| p.parent()).map_or(0, |b| b.id());
            let query = v.starts_with(['?', '&']) || conditions.contains(&block);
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
                let (at, m) = self.member(at, class, name)?;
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
        let Some(b) = binding(ident, text(ident, src), src) else { return Vec::new() };
        let Some(i) = parameters(method).iter().position(|p| p.id() == b.id()) else { return Vec::new() };
        let all = self.injected.get_or_init(|| self.find_injected());
        let calls = all.get(&(fi, class.id(), name)).into_iter().flatten();
        calls.filter_map(|(cf, c)| Some((*cf, *c, *args(*c).get(i)?))).collect()
    }

    fn find_injected(&self) -> Callers<'a> {
        let mut out = Callers::new();
        for (fi, file) in self.files.iter().enumerate().filter(|(_, f)| f.text.contains("@angular/")) {
            let src = self.src(fi);
            walk(file.tree_root(), &mut |n| {
                if n.kind() == "call_expression"
                    && let Some(f) = callee(n).filter(|f| f.kind() == "member_expression")
                    && let (Some(object), Some(name)) = (f.child_by_field_name("object"), f.child_by_field_name("property"))
                    && matches!(object.kind(), "member_expression" | "identifier")
                    && let Some((at, class)) = self.service(fi, object)
                {
                    out.entry((at, class.id(), text(name, src))).or_default().push((fi, n));
                }
            });
        }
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

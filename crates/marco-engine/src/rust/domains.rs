//! Rust enums as state domains, the struct fields that hold them, and the writes
//! that move them.
//!
//! A field holds an enum when its type names it (`state: State`, `Option<State>`) or
//! when it is written with one of its variants (`self.status = Status::Done as i32`,
//! for an integer column). A write is an assignment to such a field or a struct
//! literal that sets it (a creation). Its value is followed through `let` bindings,
//! `if`/`match` arms and casts, and a parameter through the calls that pass it. The
//! prior state comes from the `if` and `match` around the write, from early exits
//! before it (`if x.status != Status::A { return ... }`, `err!`, `bail!`), and from a
//! Diesel `.filter(table::status.eq(x))` in the same function.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use crate::domains::new_domain;
use crate::model::{Domain, Guard, Holder, Realm, Transition};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

use super::{alias, in_test};

const REALM: Realm = Realm::Lang("rust");

/// Calls of one function from more places than this are too common to follow by name.
const CALLERS: usize = 24;

/// Macros that do not return: a block ending in one exits.
const EXITS: &[&str] = &["panic", "unreachable", "todo", "unimplemented", "bail", "err", "abort"];

struct Enum<'t> {
    name: String,
    fi: usize,
    node: Node<'t>,
    variants: Vec<String>,
    /// Each variant's discriminant (`Revoked = -1`, else one more than the last); `None` when one
    /// is not an integer literal.
    discriminants: Option<Vec<i64>>,
}

/// The variants an expression may evaluate to: of which enum, and whether some
/// value could not be followed.
#[derive(Default, Clone)]
struct Vals {
    en: Option<usize>,
    variants: BTreeSet<String>,
    dynamic: bool,
}

impl Vals {
    fn dynamic() -> Vals {
        Vals { dynamic: true, ..Vals::default() }
    }

    fn union(mut self, other: Vals) -> Vals {
        match (self.en, other.en) {
            (Some(a), Some(b)) if a != b => return Vals::dynamic(),
            (None, Some(b)) => self.en = Some(b),
            _ => {}
        }
        self.variants.extend(other.variants);
        self.dynamic |= other.dynamic;
        self
    }
}

pub(super) struct Index<'t> {
    files: &'t [SourceFile],
    enums: Vec<Enum<'t>>,
    by_name: HashMap<String, Vec<usize>>,
    /// Calls by callee: `name` for `f(..)` and `x.name(..)`, `Type::name` for `Type::name(..)`.
    calls: HashMap<String, Vec<(usize, Node<'t>)>>,
    /// What each name evaluated to, by file and position: a name is followed once.
    names: RefCell<HashMap<(usize, usize), Vals>>,
}

impl<'t> Index<'t> {
    pub(super) fn new(files: &'t [SourceFile]) -> Self {
        let mut ix = Index { files, enums: Vec::new(), by_name: HashMap::new(), calls: HashMap::new(), names: RefCell::new(HashMap::new()) };
        for (fi, f) in files.iter().enumerate() {
            let src = f.text.as_str();
            walk(f.tree_root(), &mut |n| match n.kind() {
                "enum_item" if !in_test(n, src) => {
                    let (Some(name), Some(body)) = (n.child_by_field_name("name"), n.child_by_field_name("body")) else { return };
                    let nodes: Vec<Node> = named_children(body).into_iter().filter(|v| v.kind() == "enum_variant").collect();
                    let variants: Vec<String> =
                        nodes.iter().filter_map(|v| v.child_by_field_name("name").map(|x| text(x, src).to_string())).collect();
                    let mut next = 0i64;
                    let discriminants = nodes
                        .iter()
                        .map(|v| {
                            let d = match v.child_by_field_name("value") {
                                Some(x) => text(x, src).replace([' ', '_'], "").parse::<i64>().ok()?,
                                None => next,
                            };
                            next = d.checked_add(1)?;
                            Some(d)
                        })
                        .collect::<Option<Vec<i64>>>();
                    if variants.len() >= 2 {
                        ix.by_name.entry(text(name, src).to_string()).or_default().push(ix.enums.len());
                        ix.enums.push(Enum { name: text(name, src).to_string(), fi, node: n, variants, discriminants });
                    }
                }
                "call_expression" => {
                    let Some(f) = n.child_by_field_name("function") else { return };
                    let key = match f.kind() {
                        "identifier" => Some(text(f, src).to_string()),
                        "field_expression" => f.child_by_field_name("field").map(|x| text(x, src).to_string()),
                        "scoped_identifier" => {
                            let name = f.child_by_field_name("name").map(|x| text(x, src));
                            let path = f.child_by_field_name("path").map(|p| last_segment(text(p, src)).to_string());
                            let path = match path.as_deref() {
                                Some("Self") => impl_type(n, src),
                                _ => path,
                            };
                            name.zip(path).map(|(name, path)| format!("{path}::{name}"))
                        }
                        _ => None,
                    };
                    if let Some(key) = key {
                        ix.calls.entry(key).or_default().push((fi, n));
                    }
                }
                _ => {}
            });
        }
        ix
    }

    /// An integer an expression is: a literal, or a `const` of one by name.
    fn integer(&self, fi: usize, n: Node) -> Option<i64> {
        let src = self.src(fi);
        // `128`, `128i32`, `1_000`, `0x80`, `0b1`; anything else is unknown.
        let digits = |t: &str| {
            let t = t.replace('_', "");
            let (radix, body) = match t.get(..2) {
                Some("0x") => (16, &t[2..]),
                Some("0o") => (8, &t[2..]),
                Some("0b") => (2, &t[2..]),
                _ => (10, t.as_str()),
            };
            let end = body.find(['i', 'u']).unwrap_or(body.len());
            let (number, suffix) = body.split_at(end);
            if !(suffix.is_empty()
                || matches!(suffix, "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128" | "usize"))
            {
                return None;
            }
            i64::from_str_radix(number, radix).ok()
        };
        match n.kind() {
            "integer_literal" => return digits(text(n, src)),
            "parenthesized_expression" => return named_children(n).into_iter().next().and_then(|c| self.integer(fi, c)),
            "identifier" | "scoped_identifier" => {}
            _ => return None,
        }
        let name = last_segment(text(n, src));
        let mut found = None;
        for f in self.files {
            let s = f.text.as_str();
            walk(f.tree_root(), &mut |c| {
                if found.is_none()
                    && c.kind() == "const_item"
                    && c.child_by_field_name("name").is_some_and(|x| text(x, s) == name)
                    && let Some(v) = c.child_by_field_name("value")
                {
                    found = (v.kind() == "integer_literal").then(|| digits(text(v, s))).flatten();
                }
            });
            if found.is_some() {
                break;
            }
        }
        found
    }

    fn src(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    /// The enum a type path means at `at`: `Self` in its own impl, a `use ... as` alias, or the
    /// one enum of that name. When several share it: the one the path's modules name
    /// (`crate::b::State`), then the one in this file, then the one a `use` imports.
    fn resolve(&self, fi: usize, at: Node, path: &str) -> Option<usize> {
        let src = self.src(fi);
        let modules = path.rsplit_once("::").map(|(m, _)| m.trim_start_matches("crate::").trim_start_matches("crate"));
        let name = match last_segment(path) {
            "Self" => impl_type(at, src)?,
            n => alias(at, src, n).unwrap_or(n).to_string(),
        };
        let found = self.by_name.get(&name)?;
        match found.as_slice() {
            [one] => Some(*one),
            many => {
                let module = |e: usize| {
                    let en = &self.enums[e];
                    let file = self.files[en.fi].rel.trim_end_matches(".rs").trim_end_matches("/mod").replace('/', "::");
                    let inline = mod_path(en.node, self.src(en.fi));
                    if inline.is_empty() { file } else { format!("{file}::{inline}") }
                };
                if let Some(m) = modules.filter(|m| !m.is_empty() && !matches!(*m, "self" | "super")) {
                    let named: Vec<usize> = many.iter().copied().filter(|e| module(*e).ends_with(m)).collect();
                    if let [one] = named.as_slice() {
                        return Some(*one);
                    }
                }
                let here: Vec<usize> = many.iter().copied().filter(|e| self.enums[*e].fi == fi).collect();
                if let [one] = here.as_slice() {
                    return Some(*one);
                }
                // Several here: the one in the same inline module as `at`.
                let scope = mod_path(at, src);
                let same: Vec<usize> = here.iter().copied().filter(|e| mod_path(self.enums[*e].node, src) == scope).collect();
                if let [one] = same.as_slice() {
                    return Some(*one);
                }
                // The enum whose module a `use` in this file names, by the name it binds here.
                let used = uses(self.files[fi].tree_root(), src, last_segment(path))?;
                many.iter().copied().find(|e| module_matches(&self.files[self.enums[*e].fi].rel, &used))
            }
        }
    }

    /// What an expression evaluates to, as variants of one enum.
    fn eval(&self, fi: usize, n: Node<'t>, depth: usize) -> Vals {
        let src = self.src(fi);
        match n.kind() {
            "parenthesized_expression" | "reference_expression" | "try_expression" | "await_expression" | "unary_expression" => {
                match named_children(n).into_iter().find(|c| !c.kind().ends_with("comment") && c.kind() != "mutable_specifier") {
                    Some(c) if n.kind() != "unary_expression" || text(n, src).starts_with('*') => self.eval(fi, c, depth),
                    _ => Vals::dynamic(),
                }
            }
            "type_cast_expression" => n.child_by_field_name("value").map_or_else(Vals::dynamic, |v| self.eval(fi, v, depth)),
            "scoped_identifier" => {
                let (Some(path), Some(name)) = (n.child_by_field_name("path"), n.child_by_field_name("name")) else { return Vals::dynamic() };
                let variant = text(name, src);
                match self.resolve(fi, n, text(path, src)) {
                    Some(e) if self.enums[e].variants.iter().any(|v| v == variant) => {
                        Vals { en: Some(e), variants: BTreeSet::from([variant.to_string()]), dynamic: false }
                    }
                    _ => Vals::dynamic(),
                }
            }
            // `Some(Status::A)`, `Ok(...)`
            "call_expression" => {
                let f = n.child_by_field_name("function").map(|f| text(f, src));
                let args = n.child_by_field_name("arguments").map(named_children).unwrap_or_default();
                match (f, args.as_slice()) {
                    (Some("Some" | "Ok" | "Box::new" | "Arc::new"), [a]) => self.eval(fi, *a, depth),
                    _ => Vals::dynamic(),
                }
            }
            "block" => match last_expression(n) {
                Some(e) => self.eval(fi, e, depth),
                None => Vals::dynamic(),
            },
            "if_expression" => {
                let then = n.child_by_field_name("consequence").map(|c| self.eval(fi, c, depth));
                let otherwise =
                    n.child_by_field_name("alternative").and_then(|a| named_children(a).into_iter().next()).map(|a| self.eval(fi, a, depth));
                match (then, otherwise) {
                    (Some(a), Some(b)) => a.union(b),
                    _ => Vals::dynamic(),
                }
            }
            "match_expression" => {
                let arms: Vec<Node> = n.child_by_field_name("body").map(named_children).unwrap_or_default();
                let values: Vec<Vals> = arms
                    .into_iter()
                    .filter(|a| a.kind() == "match_arm")
                    .filter_map(|a| a.child_by_field_name("value"))
                    .map(|v| self.eval(fi, v, depth))
                    .collect();
                values.into_iter().reduce(Vals::union).unwrap_or_else(Vals::dynamic)
            }
            "identifier" => self.name(fi, n, depth),
            _ => Vals::dynamic(),
        }
    }

    /// A name: the `let` that binds it last before here, or a parameter, which takes what the
    /// function's callers pass.
    fn name(&self, fi: usize, n: Node<'t>, depth: usize) -> Vals {
        let key = (fi, n.start_byte());
        if let Some(v) = self.names.borrow().get(&key) {
            return v.clone();
        }
        // Not yet known while it is being followed: a name that depends on itself is dynamic.
        self.names.borrow_mut().insert(key, Vals::dynamic());
        let v = self.follow(fi, n, depth);
        self.names.borrow_mut().insert(key, v.clone());
        v
    }

    fn follow(&self, fi: usize, n: Node<'t>, depth: usize) -> Vals {
        // Each step through a binding or a caller counts: chains of reassignments stay bounded.
        if depth >= 6 {
            return Vals::dynamic();
        }
        let src = self.src(fi);
        let name = text(n, src);
        let Some(f) = function(n) else { return Vals::dynamic() };
        if let Some(value) = binding(f, name, n.start_byte(), src) {
            // A `let mut` may be assigned again before here, in some branch: any of them.
            return reassigned(f, name, value, n.start_byte(), src)
                .into_iter()
                .fold(self.eval(fi, value, depth + 1), |acc, v| acc.union(self.eval(fi, v, depth + 1)));
        }
        let ps = params(f, src);
        let Some(index) = ps.iter().position(|p| *p == name) else { return Vals::dynamic() };
        if depth >= 4 {
            return Vals::dynamic();
        }
        let Some(fname) = f.child_by_field_name("name").map(|x| text(x, src)) else { return Vals::dynamic() };
        // An associated function is called as `Type::name`; a method by its name alone.
        let key = match (impl_type(f, src), has_self(f)) {
            (Some(t), false) => format!("{t}::{fname}"),
            _ => fname.to_string(),
        };
        let callers = self.calls.get(&key).map(Vec::as_slice).unwrap_or_default();
        if callers.is_empty() || callers.len() > CALLERS {
            return Vals::dynamic();
        }
        let mut out: Option<Vals> = None;
        for &(cf, call) in callers {
            let args: Vec<Node> = call.child_by_field_name("arguments").map(named_children).unwrap_or_default();
            let args: Vec<Node> = args.into_iter().filter(|a| !a.kind().ends_with("comment")).collect();
            let v = match args.get(index) {
                Some(&a) => self.eval(cf, a, depth + 1),
                None => Vals::dynamic(),
            };
            out = Some(match out {
                Some(o) => o.union(v),
                None => v,
            });
        }
        out.unwrap_or_else(Vals::dynamic)
    }

    /// The type a receiver is: `self` in an impl, a parameter's annotation, or the type a `let`
    /// builds it from (`Type { .. }`, `Type::find(..)`).
    pub(super) fn receiver_type(&self, fi: usize, recv: Node<'t>) -> Option<String> {
        let src = self.src(fi);
        match recv.kind() {
            "self" => impl_type(recv, src),
            "identifier" => {
                let name = text(recv, src);
                let f = function(recv)?;
                if let Some(value) = binding(f, name, recv.start_byte(), src) {
                    return built_type(value, src).or_else(|| impl_type(value, src).filter(|_| text(value, src).starts_with("Self")));
                }
                let list = f.child_by_field_name("parameters")?;
                named_children(list).into_iter().filter(|p| p.kind() == "parameter").find_map(|p| {
                    let pat = p.child_by_field_name("pattern")?;
                    let pname = pattern_name(pat, src)?;
                    (pname == name).then(|| p.child_by_field_name("type").map(|t| type_name(text(t, src)))).flatten()
                })
            }
            _ => None,
        }
    }
}

/// A write found in code, before it is attached to its machine.
struct Found<'t> {
    /// The enum, when the value or the field's type names it; otherwise found from the holders.
    en: Option<usize>,
    owner: Option<String>,
    field: String,
    fi: usize,
    node: Node<'t>,
    /// The field's own expression (`self.status`), for matching guards; `None` for a creation.
    target: Option<String>,
    vals: Vals,
    /// An integer-encoded state moved by an offset (`self.status -= DIFF`): `-1` down, `1` up.
    step: i8,
    /// The offset's size, when it is a literal or a `const` of one.
    amount: Option<i64>,
}

pub(super) fn domains(files: &[SourceFile]) -> Vec<Domain> {
    let ix = Index::new(files);
    if ix.enums.is_empty() {
        return Vec::new();
    }
    // Fields whose type names an enum.
    let mut holders: Vec<(usize, String, String, usize, Node)> = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| {
            if n.kind() != "struct_item" || in_test(n, src) {
                return;
            }
            let (Some(name), Some(body)) = (n.child_by_field_name("name"), n.child_by_field_name("body")) else { return };
            for field in named_children(body).into_iter().filter(|c| c.kind() == "field_declaration") {
                let (Some(fname), Some(ty)) = (field.child_by_field_name("name"), field.child_by_field_name("type")) else { continue };
                if let Some(e) = ix.resolve(fi, field, &type_path(text(ty, src))) {
                    holders.push((e, text(name, src).to_string(), text(fname, src).to_string(), fi, field));
                }
            }
        });
    }
    let typed = |owner: &str, field: &str| holders.iter().find(|h| h.1 == owner && h.2 == field).map(|h| h.0);

    // Writes: assignments to a field and struct literals that set one.
    let mut found: Vec<Found> = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| match n.kind() {
            "assignment_expression" => {
                let (Some(left), Some(right)) = (n.child_by_field_name("left"), n.child_by_field_name("right")) else { return };
                if left.kind() != "field_expression" || in_test(n, src) {
                    return;
                }
                let (Some(recv), Some(field)) = (left.child_by_field_name("value"), left.child_by_field_name("field")) else { return };
                let field = text(field, src).to_string();
                let owner = ix.receiver_type(fi, recv);
                let vals = ix.eval(fi, right, 0);
                let en = vals.en.or_else(|| owner.as_deref().and_then(|o| typed(o, &field)));
                if en.is_some() || owner.is_some() {
                    found.push(Found { en, owner, field, fi, node: n, target: Some(text(left, src).to_string()), vals, step: 0, amount: None });
                }
            }
            // `self.status -= ACTIVATE_REVOKE_DIFF`: an integer state moved by a positive offset.
            "compound_assignment_expr" => {
                let (Some(left), Some(op), Some(right)) =
                    (n.child_by_field_name("left"), n.child_by_field_name("operator"), n.child_by_field_name("right"))
                else {
                    return;
                };
                let step = match text(op, src) {
                    "+=" => 1,
                    "-=" => -1,
                    _ => return,
                };
                if left.kind() != "field_expression" || in_test(n, src) {
                    return;
                }
                let amount = ix.integer(fi, right);
                let (Some(recv), Some(field)) = (left.child_by_field_name("value"), left.child_by_field_name("field")) else { return };
                let field = text(field, src).to_string();
                let owner = ix.receiver_type(fi, recv);
                let en = owner.as_deref().and_then(|o| typed(o, &field));
                if en.is_some() || owner.is_some() {
                    found.push(Found {
                        en,
                        owner,
                        field,
                        fi,
                        node: n,
                        target: Some(text(left, src).to_string()),
                        vals: Vals::dynamic(),
                        step,
                        amount,
                    });
                }
            }
            "struct_expression" => {
                let (Some(name), Some(body)) = (n.child_by_field_name("name"), n.child_by_field_name("body")) else { return };
                if in_test(n, src) {
                    return;
                }
                let owner = match last_segment(text(name, src)) {
                    "Self" => impl_type(n, src),
                    o => Some(o.to_string()),
                };
                for init in named_children(body) {
                    let (field, value) = match init.kind() {
                        "field_initializer" => (init.child_by_field_name("field"), init.child_by_field_name("value")),
                        "shorthand_field_initializer" => (named_children(init).into_iter().next(), named_children(init).into_iter().next()),
                        _ => continue,
                    };
                    let (Some(field), Some(value)) = (field, value) else { continue };
                    let field = text(field, src).to_string();
                    let vals = ix.eval(fi, value, 0);
                    let en = vals.en.or_else(|| owner.as_deref().and_then(|o| typed(o, &field)));
                    if en.is_some() || owner.is_some() {
                        found.push(Found { en, owner: owner.clone(), field, fi, node: init, target: None, vals, step: 0, amount: None });
                    }
                }
            }
            _ => {}
        });
    }

    // A field written with an enum's variants holds that enum, on its owner when known.
    let mut machines: Vec<Domain> = ix.enums.iter().map(|e| new_domain(&e.name, REALM, e.variants.clone(), loc(&files[e.fi], e.node))).collect();
    for (e, owner, field, fi, node) in &holders {
        add_holder(&mut machines[*e], owner, field, loc(&files[*fi], *node));
    }
    for w in &found {
        if let (Some(en), Some(owner)) = (w.en, &w.owner) {
            add_holder(&mut machines[en], owner, &w.field, loc(&files[w.fi], w.node));
        }
    }
    // A value that names no enum, on a field one enum's variants are written to (`self.status = raw`).
    for w in found.iter_mut().filter(|w| w.en.is_none()) {
        let Some(owner) = &w.owner else { continue };
        let held: Vec<usize> = (0..machines.len()).filter(|&e| machines[e].holders.iter().any(|h| &h.owner == owner && h.field == w.field)).collect();
        if let [one] = held.as_slice() {
            w.en = Some(*one);
        }
    }
    for w in &found {
        let Some(en) = w.en else { continue };
        // A field of a known owner only holds the enums it is declared or written with.
        if let Some(owner) = &w.owner
            && !machines[en].holders.iter().any(|h| &h.owner == owner && h.field == w.field)
        {
            continue;
        }
        let t = transition(&ix, &machines[en], en, w);
        let d = &mut machines[en];
        if t.initial {
            for v in &t.to {
                if v != "*" && !d.initial.contains(v) {
                    d.initial.push(v.clone());
                }
            }
        }
        d.transitions.push(t);
    }

    // Held only, and with a write; two enums with one name keep apart by file.
    let mut count: HashMap<String, usize> = HashMap::new();
    for d in machines.iter().filter(|d| !d.holders.is_empty() && !d.transitions.is_empty()) {
        *count.entry(d.name.clone()).or_default() += 1;
    }
    machines
        .into_iter()
        .zip(&ix.enums)
        .filter(|(d, _)| !d.holders.is_empty() && !d.transitions.is_empty())
        .map(|(mut d, e)| {
            if count[&d.name] > 1 {
                d.id = format!("rust:{}.{}", files[e.fi].rel.trim_end_matches(".rs").replace('/', "::"), d.name);
            }
            d
        })
        .collect()
}

fn add_holder(d: &mut Domain, owner: &str, field: &str, location: marco_graph::Location) {
    if !d.holders.iter().any(|h| h.owner == owner && h.field == field) {
        d.holders.push(Holder { owner: owner.to_string(), field: field.to_string(), location, default: None, local: false });
    }
}

fn transition(ix: &Index, d: &Domain, en: usize, w: &Found) -> Transition {
    let file = &ix.files[w.fi];
    let src = file.text.as_str();
    let creates = w.target.is_none();
    let mut guards = Vec::new();
    let (from, from_source) = if creates {
        (vec![], FromSource::None)
    } else {
        match prior(ix, d, en, w, &mut guards) {
            Some(allowed) if !allowed.is_empty() => (d.values.iter().filter(|v| allowed.contains(*v)).cloned().collect(), FromSource::Guard),
            _ => (vec!["*".to_string()], FromSource::Unknown),
        }
    };
    let mut to: Vec<String> = if w.step != 0 {
        offset(&ix.enums[en], &from, w.step, w.amount)
    } else {
        d.values.iter().filter(|v| w.vals.variants.contains(*v)).cloned().collect()
    };
    if (w.step == 0 && w.vals.dynamic) || to.is_empty() {
        to.push("*".into());
    }
    let reason = match from_source {
        FromSource::Guard => format!("the write is guarded by a check of `{}`", w.field),
        FromSource::None => "set when the value is built".to_string(),
        _ => format!("no check of `{}` guards the write", w.field),
    };
    Transition {
        from,
        to,
        initial: creates,
        trigger: trigger(w.node, src).unwrap_or_else(|| file.rel.clone()),
        owner: function(w.node).and_then(|f| crate::syntax::owner_type(f, src)),
        kind: if creates { WriteKind::Create } else { WriteKind::Update },
        from_source,
        guards,
        excludes_self_loop: false,
        event: None,
        write: loc(file, w.node),
        code: one_line(text(w.node, src), 160),
        confidence: if from_source == FromSource::Unknown { Confidence::Medium } else { Confidence::High },
        reason: Some(reason),
        rule: Some("rust".into()),
    }
}

/// Where an offset moves an integer-encoded state. One within the discriminants' span moves each
/// prior state to the variant it reaches (`+= 1` from `A` to `B`), or to `*` past the ends. One
/// larger than the span is an encoding that keeps the old value recoverable (`status -= 128`
/// revokes `Invited`/`Accepted`/`Confirmed`): it lands on the variants past every prior state in
/// its direction. An unknown size or prior gives nothing, which the caller reads as `*`.
fn offset(e: &Enum, from: &[String], step: i8, amount: Option<i64>) -> Vec<String> {
    let (Some(ds), Some(amount)) = (&e.discriminants, amount) else { return Vec::new() };
    let delta = amount.saturating_mul(step as i64);
    let of = |v: &str| e.variants.iter().position(|x| x == v).map(|i| ds[i]);
    let Some(prior) = from.iter().map(|v| of(v)).collect::<Option<Vec<i64>>>() else { return Vec::new() };
    let (Some(&lo), Some(&hi)) = (prior.iter().min(), prior.iter().max()) else { return Vec::new() };
    let (min, max) = (ds.iter().min().copied().unwrap_or(0), ds.iter().max().copied().unwrap_or(0));
    if delta == 0 {
        return from.to_vec();
    }
    if delta.unsigned_abs() > max.abs_diff(min) {
        return e.variants.iter().zip(ds).filter(|(_, d)| if delta < 0 { **d < lo } else { **d > hi }).map(|(v, _)| v.clone()).collect();
    }
    let mut out: Vec<String> = Vec::new();
    for p in prior {
        let v = match ds.iter().position(|d| *d == p.saturating_add(delta)) {
            Some(i) => e.variants[i].clone(),
            None => "*".to_string(),
        };
        if !out.contains(&v) {
            out.push(v);
        }
    }
    e.variants.iter().filter(|v| out.contains(v)).cloned().chain(out.iter().filter(|v| *v == "*").cloned()).collect()
}

/// The states the field may be in before the write, from the checks around it.
fn prior(ix: &Index, d: &Domain, en: usize, w: &Found, guards: &mut Vec<Guard>) -> Option<BTreeSet<String>> {
    let file = &ix.files[w.fi];
    let src = file.text.as_str();
    let target = w.target.as_deref()?;
    let all: BTreeSet<String> = d.values.iter().cloned().collect();
    let mut allowed: Option<BTreeSet<String>> = None;
    let mut narrow = |set: BTreeSet<String>, cond: Node, guards: &mut Vec<Guard>| {
        if set == all {
            return;
        }
        guards.push(Guard { caller: None, text: one_line(text(cond, src), 160), about_state: true, location: loc(file, cond) });
        allowed = Some(match allowed.take() {
            Some(a) => a.intersection(&set).cloned().collect(),
            None => set,
        });
    };
    let check = |cond: Node, want: Truth| -> BTreeSet<String> {
        d.values.iter().filter(|v| truth(ix, w.fi, cond, target, en, v) != want.not()).cloned().collect()
    };
    let f = function(w.node)?;
    // A check says nothing once the field is written again, or its receiver bound anew, after it.
    let holds = |from: usize| !changed(f, from, w.node.start_byte(), target, src);
    let mut child = w.node;
    let mut cur = w.node.parent();
    while let Some(p) = cur {
        match p.kind() {
            "if_expression" => {
                if let Some(cond) = p.child_by_field_name("condition").filter(|c| holds(c.end_byte())) {
                    if p.child_by_field_name("consequence").is_some_and(|c| c == child) {
                        narrow(check(cond, Truth::True), cond, guards);
                    } else if p.child_by_field_name("alternative").is_some_and(|c| c == child) {
                        narrow(check(cond, Truth::False), cond, guards);
                    }
                }
            }
            "match_arm" => {
                if let Some(m) = p.parent().and_then(|b| b.parent()).filter(|m| m.kind() == "match_expression")
                    && let Some(value) = m.child_by_field_name("value")
                    && same(text(value, src), target)
                    && let Some(pattern) = p.child_by_field_name("pattern").filter(|x| holds(x.end_byte()))
                    && let Some(set) = pattern_variants(ix, w.fi, pattern, en)
                {
                    narrow(set, pattern, guards);
                }
            }
            "block" => {
                // An earlier `if <cond> { return / err!(..) }` leaves only the states where it is false.
                for s in named_children(p).into_iter().take_while(|s| s.start_byte() < child.start_byte()) {
                    let e = if s.kind() == "expression_statement" { named_children(s).into_iter().next() } else { Some(s) };
                    if let Some(e) = e.filter(|e| e.kind() == "if_expression")
                        && e.child_by_field_name("alternative").is_none()
                        && e.child_by_field_name("consequence").is_some_and(|c| exits(c, src))
                        && holds(e.end_byte())
                        && let Some(cond) = e.child_by_field_name("condition")
                    {
                        narrow(check(cond, Truth::False), cond, guards);
                    }
                }
            }
            "function_item" => {
                // Diesel: an earlier `diesel::update(..filter(table::status.eq(x))).set(table::status.eq(..))`
                // of this field selects the rows the write then mirrors.
                walk(p, &mut |n| {
                    if n.kind() == "call_expression"
                        && n.end_byte() <= w.node.start_byte()
                        && holds(n.end_byte())
                        && n.child_by_field_name("function").is_some_and(|f| last_segment(text(f, src)) == "update")
                        && statement(n).is_some_and(|st| sets(st, &w.field, src))
                    {
                        walk(n, &mut |x| {
                            if let Some(arg) = filter_arg(x, src)
                                && let Some((column, value)) = diesel_eq(arg, src)
                                && last_segment(column) == w.field
                            {
                                let v = ix.eval(w.fi, value, 0);
                                if v.en == Some(en) && !v.dynamic {
                                    narrow(v.variants, arg, guards);
                                }
                            }
                        });
                    }
                });
                break;
            }
            _ => {}
        }
        child = p;
        cur = p.parent();
    }
    allowed
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Truth {
    True,
    False,
    Unknown,
}

impl Truth {
    fn not(self) -> Truth {
        match self {
            Truth::True => Truth::False,
            Truth::False => Truth::True,
            Truth::Unknown => Truth::Unknown,
        }
    }
}

/// Is `cond` true when the field `target` holds `state`?
fn truth(ix: &Index, fi: usize, cond: Node, target: &str, en: usize, state: &str) -> Truth {
    let src = ix.src(fi);
    match cond.kind() {
        "parenthesized_expression" => named_children(cond).into_iter().next().map_or(Truth::Unknown, |c| truth(ix, fi, c, target, en, state)),
        "unary_expression" if text(cond, src).starts_with('!') => {
            named_children(cond).into_iter().next().map_or(Truth::Unknown, |c| truth(ix, fi, c, target, en, state).not())
        }
        "binary_expression" => {
            let (Some(l), Some(r), Some(op)) =
                (cond.child_by_field_name("left"), cond.child_by_field_name("right"), cond.child_by_field_name("operator"))
            else {
                return Truth::Unknown;
            };
            match text(op, src) {
                "&&" => match (truth(ix, fi, l, target, en, state), truth(ix, fi, r, target, en, state)) {
                    (Truth::False, _) | (_, Truth::False) => Truth::False,
                    (Truth::True, Truth::True) => Truth::True,
                    _ => Truth::Unknown,
                },
                "||" => match (truth(ix, fi, l, target, en, state), truth(ix, fi, r, target, en, state)) {
                    (Truth::True, _) | (_, Truth::True) => Truth::True,
                    (Truth::False, Truth::False) => Truth::False,
                    _ => Truth::Unknown,
                },
                op @ ("==" | "!=") => {
                    let other = if same(text(l, src), target) {
                        r
                    } else if same(text(r, src), target) {
                        l
                    } else {
                        return Truth::Unknown;
                    };
                    let v = ix.eval(fi, other, 0);
                    if v.en != Some(en) || v.dynamic {
                        return Truth::Unknown;
                    }
                    // Equal to one of several possible values is not known to be equal.
                    let is = match (v.variants.contains(state), v.variants.len()) {
                        (false, _) => Truth::False,
                        (true, 1) => Truth::True,
                        (true, _) => Truth::Unknown,
                    };
                    if op == "==" { is } else { is.not() }
                }
                // `self.status > Status::Revoked as i32`, by discriminant.
                op @ ("<" | "<=" | ">" | ">=") => {
                    let (other, flip) = if same(text(l, src), target) {
                        (r, false)
                    } else if same(text(r, src), target) {
                        (l, true)
                    } else {
                        return Truth::Unknown;
                    };
                    let v = ix.eval(fi, other, 0);
                    let e = &ix.enums[en];
                    let (Some(ds), true, false, 1) = (&e.discriminants, v.en == Some(en), v.dynamic, v.variants.len()) else {
                        return Truth::Unknown;
                    };
                    // `as u8` turns `-1` into 255: discriminants order as written only in a signed cast.
                    let unsigned =
                        other.kind() == "type_cast_expression" && other.child_by_field_name("type").is_some_and(|t| text(t, src).starts_with('u'));
                    if unsigned && ds.iter().any(|d| *d < 0) {
                        return Truth::Unknown;
                    }
                    let of = |name: &str| e.variants.iter().position(|x| x == name).map(|i| ds[i]);
                    let (Some(a), Some(b)) = (of(state), v.variants.iter().next().and_then(|n| of(n))) else { return Truth::Unknown };
                    let (a, b) = if flip { (b, a) } else { (a, b) };
                    let holds = match op {
                        "<" => a < b,
                        "<=" => a <= b,
                        ">" => a > b,
                        _ => a >= b,
                    };
                    if holds { Truth::True } else { Truth::False }
                }
                _ => Truth::Unknown,
            }
        }
        // `matches!(x.status, Status::A | Status::B)`
        "macro_invocation" if cond.child_by_field_name("macro").is_some_and(|m| text(m, src) == "matches") => {
            let Some(tt) = named_children(cond).into_iter().find(|c| c.kind() == "token_tree") else { return Truth::Unknown };
            let inner = text(tt, src).trim_start_matches('(').trim_end_matches(')');
            let Some((subject, patterns)) = inner.split_once(',') else { return Truth::Unknown };
            if !same(subject.trim(), target) || patterns.contains(" if ") {
                return Truth::Unknown;
            }
            let names: Vec<&str> = patterns.split('|').map(|p| last_segment(p.trim().trim_end_matches(',').trim())).collect();
            if names.iter().any(|n| !ix.enums[en].variants.iter().any(|v| v == n)) {
                return Truth::Unknown;
            }
            if names.contains(&state) { Truth::True } else { Truth::False }
        }
        _ => Truth::Unknown,
    }
}

/// The variants a match arm's pattern names (`Status::A | Status::B`); `None` for `_` or a binding.
fn pattern_variants(ix: &Index, fi: usize, pattern: Node, en: usize) -> Option<BTreeSet<String>> {
    let src = ix.src(fi);
    if pattern.child_by_field_name("condition").is_some() {
        return None;
    }
    let mut out = BTreeSet::new();
    for part in text(pattern, src).split('|') {
        let part = part.trim();
        let name = last_segment(part.split(['(', '{']).next()?.trim());
        if !part.contains("::") || !ix.enums[en].variants.iter().any(|v| v == name) {
            return None;
        }
        out.insert(name.to_string());
    }
    Some(out)
}

/// Is the field written again, or the receiver it is on bound anew by a `let`, between `from` and `to`?
fn changed(f: Node, from: usize, to: usize, target: &str, src: &str) -> bool {
    let root = target.split('.').next().unwrap_or(target).trim();
    let mut found = false;
    walk(f, &mut |n| {
        if found || n.start_byte() < from || n.start_byte() >= to {
            return;
        }
        found = match n.kind() {
            "assignment_expression" | "compound_assignment_expr" => n.child_by_field_name("left").is_some_and(|l| same(text(l, src), target)),
            "let_declaration" => root != "self" && n.child_by_field_name("pattern").and_then(|p| pattern_name(p, src)) == Some(root),
            _ => false,
        };
    });
    found
}

/// The statement a node is in: the ancestor directly in a block.
fn statement(n: Node) -> Option<Node> {
    let mut cur = n;
    while let Some(p) = cur.parent() {
        if matches!(p.kind(), "block" | "source_file") {
            return Some(cur);
        }
        cur = p;
    }
    None
}

/// Does the statement `.set(..)` the column `field` (`table::field.eq(..)`)?
fn sets(statement: Node, field: &str, src: &str) -> bool {
    let mut found = false;
    walk(statement, &mut |n| {
        if !found
            && n.kind() == "call_expression"
            && n.child_by_field_name("function")
                .filter(|f| f.kind() == "field_expression")
                .and_then(|f| f.child_by_field_name("field"))
                .is_some_and(|x| text(x, src) == "set")
        {
            walk(n, &mut |x| found |= diesel_eq(x, src).is_some_and(|(c, _)| last_segment(c) == field));
        }
    });
    found
}

/// The argument of a `.filter(arg)` call.
fn filter_arg<'t>(n: Node<'t>, src: &str) -> Option<Node<'t>> {
    let f = n.child_by_field_name("function").filter(|f| n.kind() == "call_expression" && f.kind() == "field_expression")?;
    (f.child_by_field_name("field").map(|x| text(x, src)) == Some("filter"))
        .then(|| n.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().next()))?
}

/// `table::column.eq(value)`: the column path and the value.
fn diesel_eq<'t>(n: Node<'t>, src: &'t str) -> Option<(&'t str, Node<'t>)> {
    if n.kind() != "call_expression" {
        return None;
    }
    let f = n.child_by_field_name("function").filter(|f| f.kind() == "field_expression")?;
    if f.child_by_field_name("field").map(|x| text(x, src)) != Some("eq") {
        return None;
    }
    let column = f.child_by_field_name("value")?;
    let value = n.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().next())?;
    Some((text(column, src), value))
}

/// Does the block always leave: `return`, `continue`, `break`, or a macro that does not return?
fn exits(block: Node, src: &str) -> bool {
    let Some(last) = named_children(block).into_iter().rev().find(|c| !c.kind().ends_with("comment")) else { return false };
    let e = if last.kind() == "expression_statement" { named_children(last).into_iter().next() } else { Some(last) };
    let Some(e) = e else { return false };
    match e.kind() {
        "return_expression" | "continue_expression" | "break_expression" => true,
        "macro_invocation" => e.child_by_field_name("macro").is_some_and(|m| {
            let name = last_segment(text(m, src));
            EXITS.iter().any(|x| name == *x || name.starts_with(&format!("{x}_")))
        }),
        _ => false,
    }
}

/// The last expression a block evaluates to.
fn last_expression(block: Node) -> Option<Node> {
    let last = named_children(block).into_iter().rev().find(|c| !c.kind().ends_with("comment"))?;
    (!last.kind().ends_with("statement") && last.kind() != "let_declaration").then_some(last)
}

/// The function a node is in, through closures.
pub(super) fn function(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if p.kind() == "function_item" {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

/// The function a write is in, named for the trigger.
fn trigger(n: Node, src: &str) -> Option<String> {
    function(n)?.child_by_field_name("name").map(|x| text(x, src).to_string())
}

/// The last `let name = value` before `at` in the function.
fn binding<'t>(f: Node<'t>, name: &str, at: usize, src: &str) -> Option<Node<'t>> {
    let mut best: Option<Node> = None;
    walk(f, &mut |n| {
        if n.kind() == "let_declaration"
            && n.end_byte() <= at
            // Only a `let` whose block is still open at `at`.
            && n.parent().is_none_or(|b| b.end_byte() >= at)
            && let (Some(p), Some(v)) = (n.child_by_field_name("pattern"), n.child_by_field_name("value"))
            && pattern_name(p, src) == Some(name)
            && best.is_none_or(|b| b.start_byte() < v.start_byte())
        {
            best = Some(v);
        }
    });
    best
}

/// The values `name = value` assigns between its `let` (whose value is `from`) and `at`.
fn reassigned<'t>(f: Node<'t>, name: &str, from: Node, at: usize, src: &str) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    walk(f, &mut |n| {
        if n.kind() == "assignment_expression"
            && n.start_byte() > from.end_byte()
            && n.end_byte() <= at
            && n.child_by_field_name("left").is_some_and(|l| l.kind() == "identifier" && text(l, src) == name)
            && let Some(v) = n.child_by_field_name("right")
        {
            out.push(v);
        }
    });
    out
}

/// The one name a pattern binds: `x`, `mut x`, `Some(mut x)`.
fn pattern_name<'s>(p: Node, src: &'s str) -> Option<&'s str> {
    let inner: Vec<Node> = named_children(p).into_iter().filter(|c| c.kind() != "mutable_specifier").collect();
    match p.kind() {
        "identifier" => Some(text(p, src)),
        "mut_pattern" | "ref_pattern" => match inner.as_slice() {
            [only] => pattern_name(*only, src),
            _ => None,
        },
        // `Some(x)`: the type, then one binding.
        "tuple_struct_pattern" => {
            let ty = p.child_by_field_name("type");
            match inner.iter().filter(|c| Some(**c) != ty).collect::<Vec<_>>().as_slice() {
                [only] => pattern_name(**only, src),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The type a `let` value builds: `Type { .. }`, `Type::new(..)`, through `.await`, `?` and `.unwrap()`.
fn built_type(v: Node, src: &str) -> Option<String> {
    match v.kind() {
        "struct_expression" => v.child_by_field_name("name").map(|n| last_segment(text(n, src)).to_string()),
        "await_expression" | "try_expression" | "reference_expression" | "parenthesized_expression" => {
            named_children(v).into_iter().next().and_then(|c| built_type(c, src))
        }
        "call_expression" => {
            let f = v.child_by_field_name("function")?;
            match f.kind() {
                "scoped_identifier" => {
                    let path = last_segment(text(f.child_by_field_name("path")?, src));
                    path.chars().next().is_some_and(char::is_uppercase).then(|| path.to_string())
                }
                // `Type::find(..).await.unwrap()`
                "field_expression" => f.child_by_field_name("value").and_then(|x| built_type(x, src)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Parameter names in order, without `self`.
fn params<'s>(f: Node, src: &'s str) -> Vec<&'s str> {
    let Some(list) = f.child_by_field_name("parameters") else { return Vec::new() };
    named_children(list)
        .into_iter()
        .filter(|p| p.kind() == "parameter")
        .map(|p| p.child_by_field_name("pattern").and_then(|x| pattern_name(x, src)).unwrap_or(""))
        .collect()
}

pub(super) fn has_self(f: Node) -> bool {
    f.child_by_field_name("parameters").is_some_and(|l| named_children(l).iter().any(|p| p.kind() == "self_parameter"))
}

/// The type of the `impl` a node is in.
pub(super) fn impl_type(n: Node, src: &str) -> Option<String> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if p.kind() == "impl_item" {
            return p.child_by_field_name("type").map(|t| type_name(text(t, src)));
        }
        cur = p.parent();
    }
    None
}

/// A type's name without wrappers, references and generics: `&mut Option<foo::State>` → `State`.
fn type_name(t: &str) -> String {
    last_segment(&type_path(t)).to_string()
}

/// A type's path without wrappers, references and generics: `&mut Option<foo::State>` → `foo::State`.
fn type_path(t: &str) -> String {
    let mut t = t.trim().trim_start_matches('&').trim_start_matches("mut ").trim();
    for wrapper in ["Option<", "Box<", "Arc<", "Rc<"] {
        if let Some(inner) = t.strip_prefix(wrapper).and_then(|x| x.strip_suffix('>')) {
            t = inner.trim();
        }
    }
    t.split('<').next().unwrap_or(t).trim().to_string()
}

pub(super) fn last_segment(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path).trim()
}

/// Two expressions for one place, ignoring references and spacing: `&self.status`, `self.status`.
fn same(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim().trim_start_matches(['&', '*']).chars().filter(|c| !c.is_whitespace()).collect::<String>();
    norm(a) == norm(b)
}

/// The path segments before `name` in a `use` of it: `use crate::db::models::Status;` → `db::models`.
fn uses(root: Node, src: &str, name: &str) -> Option<String> {
    let mut found = None;
    walk(root, &mut |n| {
        if found.is_some() || n.kind() != "use_declaration" {
            return;
        }
        let t = text(n, src);
        let t = t.trim_end_matches(';').trim();
        let t = t.strip_prefix("pub").map_or(t, |r| if r.starts_with('(') { r.split_once(')').map_or(r, |(_, x)| x) } else { r }).trim();
        let Some(tree) = t.strip_prefix("use") else { return };
        for (path, alias) in use_paths(tree.trim()) {
            if alias == name
                && let Some((module, _)) = path.rsplit_once("::")
            {
                found = Some(module.trim_start_matches("crate::").trim_start_matches("super::").trim_start_matches("self::").to_string());
                return;
            }
        }
    });
    found
}

/// The paths a use tree names, with the name each is bound to:
/// `a::{b::C, D as E}` gives (`a::b::C`, `C`) and (`a::D`, `E`).
fn use_paths(tree: &str) -> Vec<(String, String)> {
    let tree = tree.trim();
    let mut out = Vec::new();
    if let Some(open) = tree.find('{') {
        let prefix = tree[..open].trim_end_matches("::").trim();
        let inner = tree[open + 1..].trim_end().trim_end_matches('}');
        // Split the group at top-level commas.
        let (mut depth, mut start) = (0, 0);
        let mut parts = Vec::new();
        for (i, c) in inner.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(&inner[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        parts.push(&inner[start..]);
        for part in parts.into_iter().map(str::trim).filter(|p| !p.is_empty()) {
            for (path, alias) in use_paths(part) {
                let full = if path == "self" {
                    prefix.to_string()
                } else if prefix.is_empty() {
                    path
                } else {
                    format!("{prefix}::{path}")
                };
                let alias = if alias == "self" { last_segment(prefix).to_string() } else { alias };
                out.push((full, alias));
            }
        }
        return out;
    }
    let (path, alias) = match tree.split_once(" as ") {
        Some((p, a)) => (p.trim(), a.trim()),
        None => (tree, last_segment(tree)),
    };
    out.push((path.to_string(), alias.to_string()));
    out
}

/// The inline modules (`mod a { mod b { .. } }`) a node is in: `a::b`.
fn mod_path(n: Node, src: &str) -> String {
    let mut parts = Vec::new();
    let mut cur = n.parent();
    while let Some(p) = cur {
        if p.kind() == "mod_item"
            && let Some(name) = p.child_by_field_name("name")
        {
            parts.push(text(name, src));
        }
        cur = p.parent();
    }
    parts.reverse();
    parts.join("::")
}

/// Is the file the module a `use` path names? `src/db/models/status.rs` for `db::models::status`.
fn module_matches(rel: &str, path: &str) -> bool {
    // `crates/meilisearch-types/src/tasks/mod.rs` is `meilisearch_types::tasks`.
    let module =
        rel.trim_end_matches(".rs").trim_end_matches("/mod").trim_end_matches("/lib").replace("/src/", "/").replace('-', "_").replace('/', "::");
    let last = path.rsplit("::").next().unwrap_or(path);
    module.ends_with(path) || module.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::use_paths;

    #[test]
    fn use_trees_expand_to_paths_and_bound_names() {
        let got = use_paths("a::{b::{C, D as E}, self, F}");
        let want: Vec<(String, String)> =
            [("a::b::C", "C"), ("a::b::D", "E"), ("a", "a"), ("a::F", "F")].iter().map(|(p, n)| (p.to_string(), n.to_string())).collect();
        assert_eq!(got, want);
    }
}

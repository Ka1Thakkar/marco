//! Go state domains: a named type over a basic type (`type Status string`, `type State int`)
//! with two or more typed constants. String constants give their stored values (`"done"`);
//! others give their constant names, `iota` runs included.
//!
//! A struct field holds the type when it is declared with it (`Status Status`, `*Status`). A
//! write is an assignment to such a field (`j.Status = StatusDone`) or a composite literal that
//! sets it (`Job{Status: StatusPending}`, a creation). A value is a constant (bare or
//! package-qualified), a conversion (`Status("done")`), a literal of a string type, or a local
//! bound to one of those. The prior state comes from the `if` and `switch` around the write and
//! from early exits before it (`if j.Status != StatusPending { return err }`).

use std::collections::{BTreeSet, HashMap};

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use crate::domains::new_domain;
use crate::model::{Domain, Guard, Holder, Realm, Transition};
use crate::source::{SourceFile, TextFile};
use crate::syntax::{loc, named_children, one_line, text, walk};

const REALM: Realm = Realm::Lang("go");

/// Basic types a state type can be declared over.
const BASIC: &[&str] = &["string", "int", "int8", "int16", "int32", "int64", "uint", "uint8", "uint16", "uint32", "uint64", "byte", "rune"];

struct Type {
    name: String,
    fi: usize,
    node_start: usize,
    /// Constant name → state, in declaration order.
    consts: Vec<(String, String)>,
}

/// How many call sites a parameter is followed through.
const CALLERS: usize = 8;

struct Index<'t> {
    files: &'t [SourceFile],
    packages: Packages,
    /// Function name → calls of it: `Name(..)` or `x.Name(..)`.
    calls: HashMap<String, Vec<(usize, Node<'t>)>>,
    types: Vec<Type>,
    by_name: HashMap<String, Vec<usize>>,
    /// Constant name → (type, state).
    consts: HashMap<String, Vec<(usize, String)>>,
}

impl<'t> Index<'t> {
    fn src(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    /// The calls of a plain function declared in file `fi`: `Name(..)` from its own directory,
    /// `pkg.Name(..)` where `pkg` imports that directory. `None` past [`CALLERS`] or with none.
    fn callers(&self, fi: usize, f: Node) -> Option<Vec<(usize, Node<'t>)>> {
        if f.kind() != "function_declaration" {
            return None;
        }
        let name = text(f.child_by_field_name("name")?, self.src(fi));
        let calls = self.calls.get(name)?;
        // A call through an import that may be this package: the callers are not all known.
        let unsure = calls.iter().any(|(cf, call)| {
            call.child_by_field_name("function")
                .filter(|f| f.kind() == "selector_expression")
                .and_then(|f| f.child_by_field_name("operand"))
                .is_some_and(|o| self.packages.maybe(*cf, text(o, self.src(*cf)), fi))
        });
        if unsure {
            return None;
        }
        let out: Vec<(usize, Node<'t>)> = self
            .calls
            .get(name)?
            .iter()
            .filter(|(cf, call)| {
                let Some(func) = call.child_by_field_name("function") else { return false };
                match func.kind() {
                    "identifier" => dir(&self.files[*cf].rel) == dir(&self.files[fi].rel),
                    "selector_expression" => func.child_by_field_name("operand").is_some_and(|o| self.reaches(*cf, text(o, self.src(*cf)), fi)),
                    _ => false,
                }
            })
            .copied()
            .collect();
        (!out.is_empty() && out.len() <= CALLERS).then_some(out)
    }

    /// Each call of the function around `n`, with the argument it passes for parameter `name`.
    fn arguments(&self, fi: usize, n: Node, name: &str) -> Option<Vec<(usize, Node<'t>)>> {
        let f = declaring_function(n, name, self.src(fi)).filter(|f| f.kind() == "function_declaration")?;
        let index = params(f, self.src(fi)).iter().position(|p| p == name)?;
        let mut out = Vec::new();
        for (cf, call) in self.callers(fi, f)? {
            let args = named_children(call.child_by_field_name("arguments")?);
            // A spread cannot be matched to the parameter.
            if args.iter().any(|a| a.kind() == "variadic_argument") {
                return None;
            }
            out.push((cf, *args.get(index)?));
        }
        Some(out)
    }

    fn reaches(&self, fi: usize, q: &str, target: usize) -> bool {
        self.packages.reaches(fi, q, target)
    }

    /// Is a name, qualified by `q` or not, seen from file `fi`, declared in file `target`?
    fn visible(&self, fi: usize, q: Option<&str>, target: usize) -> bool {
        match q {
            Some(q) => self.reaches(fi, q, target),
            None => dir(&self.files[target].rel) == dir(&self.files[fi].rel),
        }
    }

    /// The type a name refers to from file `fi`: `Status` in its own package, `model.Status` in
    /// the package `model` imports.
    fn ty(&self, fi: usize, name: &str) -> Option<usize> {
        let name = name.trim_start_matches('*');
        let (q, name) = match name.rsplit_once('.') {
            Some((q, n)) => (Some(q), n),
            None => (None, name),
        };
        let found: Vec<usize> = self.by_name.get(name)?.iter().copied().filter(|&t| self.visible(fi, q, self.types[t].fi)).collect();
        match found.as_slice() {
            [one] => Some(*one),
            _ => None,
        }
    }

    /// The constant an expression names, as (type, state): `StatusDone` or `models.StatusDone`.
    fn constant(&self, fi: usize, n: Node, want: Option<usize>) -> Option<(usize, String)> {
        let src = self.src(fi);
        let (q, name) = match n.kind() {
            "identifier" => (None, text(n, src)),
            "selector_expression" => (Some(text(n.child_by_field_name("operand")?, src)), text(n.child_by_field_name("field")?, src)),
            _ => return None,
        };
        let found: Vec<&(usize, String)> =
            self.consts.get(name)?.iter().filter(|(t, _)| want.is_none_or(|w| w == *t) && self.visible(fi, q, self.types[*t].fi)).collect();
        match found.as_slice() {
            [one] => Some((*one).clone()),
            _ => None,
        }
    }

    /// The states an expression may hold, for type `t` when known; `None` when it cannot be followed.
    fn values(&self, fi: usize, n: Node, t: Option<usize>, depth: usize) -> Option<(usize, BTreeSet<String>)> {
        let src = self.src(fi);
        match n.kind() {
            "parenthesized_expression" => self.values(fi, named_children(n).into_iter().next()?, t, depth),
            "selector_expression" => self.constant(fi, n, t).map(|(ty, state)| (ty, BTreeSet::from([state]))),
            "identifier" => {
                let name = text(n, src);
                // A local or a parameter shadows a constant of its name.
                let found = bindings(n, name, src)?;
                let param = found.is_empty().then(|| declaring_function(n, name, src)).flatten();
                if found.is_empty() && param.is_none() {
                    return self.constant(fi, n, t).map(|(ty, state)| (ty, BTreeSet::from([state])));
                }
                if depth >= 3 {
                    return None;
                }
                let mut out: Option<(usize, BTreeSet<String>)> = None;
                if found.is_empty() {
                    // A parameter: what every caller passes.
                    for (cf, arg) in self.arguments(fi, n, name)? {
                        let (ty, v) = self.values(cf, arg, t, depth + 1)?;
                        out.get_or_insert((ty, BTreeSet::new())).1.extend(v);
                    }
                    return out;
                }
                for init in found {
                    let (ty, v) = self.values(fi, init, t, depth + 1)?;
                    out.get_or_insert((ty, BTreeSet::new())).1.extend(v);
                }
                out
            }
            // `Status("done")`
            "call_expression" | "type_conversion_expression" => {
                let (ty, arg) = if n.kind() == "call_expression" {
                    (n.child_by_field_name("function")?, named_children(n.child_by_field_name("arguments")?).into_iter().next()?)
                } else {
                    (n.child_by_field_name("type")?, n.child_by_field_name("operand")?)
                };
                let ty = self.ty(fi, text(ty, src))?;
                if t.is_some_and(|w| w != ty) {
                    return None;
                }
                self.values(fi, arg, Some(ty), depth)
            }
            "interpreted_string_literal" | "raw_string_literal" => {
                let t = t?;
                let v = text(n, src).trim_matches(['"', '`']).to_string();
                self.types[t].consts.iter().any(|(_, s)| *s == v).then(|| (t, BTreeSet::from([v])))
            }
            _ => None,
        }
    }
}

/// The values `x := v`, `x = v` or `var x = v` may have given a local at `at`: the last binding
/// in a block around `at`, and every conditional one after it. Declarations in blocks that do not
/// enclose `at` are other variables, and so are assignments that follow them there. `None` when a
/// closure assigns the name, since it may run at any time.
pub(super) fn bindings<'t>(at: Node<'t>, name: &str, src: &str) -> Option<Vec<Node<'t>>> {
    let Some(f) = function(at) else { return Some(Vec::new()) };
    let encloses = |b: Node| b.start_byte() <= at.start_byte() && at.end_byte() <= b.end_byte();
    // (statement, value, declares)
    let mut found: Vec<(Node, Node, bool)> = Vec::new();
    let mut in_closure = false;
    walk(f, &mut |n| {
        let (left, right) = match n.kind() {
            "short_var_declaration" | "assignment_statement" => (n.child_by_field_name("left"), n.child_by_field_name("right")),
            "var_spec" => (n.child_by_field_name("name"), n.child_by_field_name("value")),
            _ => return,
        };
        let names: Vec<Node> = match left {
            Some(l) if l.kind() == "expression_list" => named_children(l),
            Some(l) => vec![l],
            None => return,
        };
        let Some(i) = names.iter().position(|x| text(*x, src) == name) else { return };
        if function(n).map(|x| x.id()) != Some(f.id()) {
            // Assigned inside a closure: unless the closure declares its own, it may run any time.
            if n.kind() == "assignment_statement" && bindings(names[i], name, src).is_some_and(|inner| inner.is_empty()) {
                in_closure = true;
            }
            return;
        }
        if n.start_byte() >= at.start_byte() {
            return;
        }
        if n.kind() == "assignment_statement" && n.child_by_field_name("operator").is_some_and(|o| text(o, src) != "=") {
            return;
        }
        let values: Vec<Node> = match right {
            Some(r) if r.kind() == "expression_list" => named_children(r),
            Some(r) => vec![r],
            None => Vec::new(),
        };
        if let Some(v) = values.get(i).filter(|_| names.len() == values.len()) {
            found.push((n, *v, n.kind() != "assignment_statement"));
        }
    });
    if in_closure {
        return None;
    }
    // A declaration whose scope does not reach `at` is another variable, as is anything
    // assigned within that scope after it.
    let decl_starts: Vec<(Node, usize)> =
        found.iter().filter(|(_, _, d)| *d).filter_map(|(st, _, _)| st.parent().filter(|b| !encloses(*b)).map(|b| (b, st.start_byte()))).collect();
    let found: Vec<(Node, Node)> = found
        .into_iter()
        .filter(|(s, _, _)| {
            !decl_starts.iter().any(|(b, start)| *start <= s.start_byte() && b.start_byte() <= s.start_byte() && s.end_byte() <= b.end_byte())
        })
        .map(|(s, v, _)| (s, v))
        .collect();
    let mut out = Vec::new();
    for (stmt, value) in found.into_iter().rev() {
        out.push(value);
        if stmt.parent().is_some_and(encloses) {
            break;
        }
    }
    Some(out)
}

/// The function whose parameter (or receiver) `name` is, for a use at `n`: the nearest one that
/// declares it, closures included.
pub(super) fn declaring_function<'t>(n: Node<'t>, name: &str, src: &str) -> Option<Node<'t>> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if matches!(p.kind(), "function_declaration" | "method_declaration" | "func_literal") {
            let receiver = p.child_by_field_name("receiver").map(|r| params_of(r, src)).unwrap_or_default();
            if params(p, src).iter().chain(&receiver).any(|x| x == name) {
                return Some(p);
            }
        }
        cur = p.parent();
    }
    None
}

pub(super) fn function(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if matches!(p.kind(), "function_declaration" | "method_declaration" | "func_literal") {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

/// The named function around a node: `Start`, or the enclosing declaration of a closure.
fn trigger(n: Node, src: &str) -> Option<String> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if matches!(p.kind(), "function_declaration" | "method_declaration") {
            return p.child_by_field_name("name").map(|x| text(x, src).to_string());
        }
        cur = p.parent();
    }
    None
}

/// A write found in code, before it is attributed to a type.
struct Found<'t> {
    ty: Option<usize>,
    field: String,
    fi: usize,
    node: Node<'t>,
    /// The field's own expression (`j.Status`), for matching guards; `None` for a creation.
    target: Option<String>,
    value: Node<'t>,
}

pub(super) fn domains(files: &[SourceFile], mods: &[TextFile]) -> Vec<Domain> {
    let mut ix = Index {
        files,
        packages: Packages::new(files, mods),
        calls: HashMap::new(),
        types: Vec::new(),
        by_name: HashMap::new(),
        consts: HashMap::new(),
    };
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| {
            if n.kind() != "call_expression" {
                return;
            }
            let Some(func) = n.child_by_field_name("function") else { return };
            let name = match func.kind() {
                "identifier" => func,
                "selector_expression" => match func.child_by_field_name("field") {
                    Some(x) => x,
                    None => return,
                },
                _ => return,
            };
            ix.calls.entry(text(name, src).to_string()).or_default().push((fi, n));
        });
    }
    // Named types over basic types.
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| {
            if n.kind() != "type_spec" {
                return;
            }
            let (Some(name), Some(ty)) = (n.child_by_field_name("name"), n.child_by_field_name("type")) else { return };
            if BASIC.contains(&text(ty, src)) {
                ix.by_name.entry(text(name, src).to_string()).or_default().push(ix.types.len());
                ix.types.push(Type { name: text(name, src).to_string(), fi, node_start: n.start_byte(), consts: Vec::new() });
            }
        });
    }
    if ix.types.is_empty() {
        return Vec::new();
    }
    // Typed constants, with `iota` runs: a spec with no type or value repeats the last one's.
    let mut consts: Vec<(usize, String, String)> = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| {
            if n.kind() != "const_declaration" {
                return;
            }
            let mut last: Option<(usize, bool)> = None;
            for spec in named_children(n).into_iter().filter(|s| s.kind() == "const_spec") {
                let names: Vec<Node> = spec.children_by_field_name("name", &mut spec.walk()).filter(|x| x.kind() == "identifier").collect();
                let value = spec.child_by_field_name("value");
                let ty = match spec.child_by_field_name("type") {
                    Some(t) => ix.ty(fi, text(t, src)),
                    None if value.is_none() => last.map(|(t, _)| t),
                    None => None,
                };
                let Some(t) = ty else {
                    last = None;
                    continue;
                };
                let is_string = files[ix.types[t].fi]
                    .text
                    .get(ix.types[t].node_start..)
                    .is_some_and(|s| s.split_whitespace().nth(1).is_some_and(|basic| basic.starts_with("string")));
                last = Some((t, is_string));
                let values: Vec<Node> = value.map(named_children).unwrap_or_default();
                for (i, name) in names.iter().enumerate() {
                    let name = text(*name, src);
                    if name == "_" {
                        continue;
                    }
                    let state = match values.get(i) {
                        Some(v) if is_string && matches!(v.kind(), "interpreted_string_literal" | "raw_string_literal") => {
                            text(*v, src).trim_matches(['"', '`']).to_string()
                        }
                        _ => name.to_string(),
                    };
                    consts.push((t, name.to_string(), state));
                }
            }
        });
    }
    for (t, name, state) in consts {
        if !ix.types[t].consts.iter().any(|(_, s)| *s == state) {
            ix.types[t].consts.push((name.clone(), state.clone()));
        }
        ix.consts.entry(name).or_default().push((t, state));
    }

    // Struct fields declared with a state type: (type, owner, field, file, node).
    let mut holders: Vec<(usize, String, String, usize, Node)> = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| {
            if n.kind() != "type_spec" {
                return;
            }
            let (Some(name), Some(st)) = (n.child_by_field_name("name"), n.child_by_field_name("type")) else { return };
            if st.kind() != "struct_type" {
                return;
            }
            walk(st, &mut |field| {
                if field.kind() != "field_declaration" {
                    return;
                }
                let Some(ty) = field.child_by_field_name("type") else { return };
                let Some(t) = ix.ty(fi, text(ty, src)).filter(|t| ix.types[*t].consts.len() >= 2) else { return };
                for fname in field.children_by_field_name("name", &mut field.walk()) {
                    holders.push((t, text(name, src).to_string(), text(fname, src).to_string(), fi, field));
                }
            });
        });
    }
    // The holder a struct type names from file `fi`: `model.Step` in the package `model`, a bare
    // `Step` in the file's own directory.
    let held = |fi: usize, owner: &TypeRef, field: &str| {
        holders
            .iter()
            .find(|h| {
                h.1 == owner.name
                    && h.2 == field
                    && match &owner.qualifier {
                        Some(q) => ix.reaches(fi, q, h.3),
                        None => dir(&files[h.3].rel) == dir(&files[fi].rel),
                    }
            })
            .map(|h| h.0)
    };
    let by_field = |field: &str| {
        let types: BTreeSet<usize> = holders.iter().filter(|h| h.2 == field).map(|h| h.0).collect();
        (types.len() == 1).then(|| *types.iter().next().unwrap_or(&0))
    };

    // Writes.
    let mut found: Vec<Found> = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| match n.kind() {
            "assignment_statement" => {
                if n.child_by_field_name("operator").is_some_and(|o| text(o, src) != "=") {
                    return;
                }
                let (Some(left), Some(right)) = (n.child_by_field_name("left"), n.child_by_field_name("right")) else { return };
                let (lefts, rights) = (named_children(left), named_children(right));
                if lefts.len() != rights.len() {
                    return;
                }
                for (l, r) in lefts.into_iter().zip(rights) {
                    if l.kind() != "selector_expression" {
                        continue;
                    }
                    let (Some(operand), Some(field)) = (l.child_by_field_name("operand"), l.child_by_field_name("field")) else { continue };
                    let field = text(field, src).to_string();
                    let owner = receiver_type(operand, n, src);
                    // A struct of unknown type holds the field only when the value is one of its states.
                    let ty = match &owner {
                        Some(o) => held(fi, o, &field),
                        None => by_field(&field).filter(|t| ix.values(fi, r, Some(*t), 0).is_some()),
                    };
                    if ty.is_some() {
                        let built = owner.is_some_and(|o| o.built_here);
                        found.push(Found { ty, field, fi, node: n, target: (!built).then(|| text(l, src).to_string()), value: r });
                    }
                }
            }
            "composite_literal" => {
                let (Some(ty), Some(body)) = (n.child_by_field_name("type"), n.child_by_field_name("body")) else { return };
                let owner = type_ref(text(ty, src));
                for el in named_children(body).into_iter().filter(|e| e.kind() == "keyed_element") {
                    let (Some(k), Some(v)) = (el.child_by_field_name("key"), el.child_by_field_name("value")) else { continue };
                    let field = text(k, src).to_string();
                    let Some(t) = held(fi, &owner, &field) else { continue };
                    let value = named_children(v).into_iter().next().unwrap_or(v);
                    found.push(Found { ty: Some(t), field, fi, node: el, target: None, value });
                }
            }
            _ => {}
        });
    }

    let mut machines: Vec<Domain> = ix
        .types
        .iter()
        .map(|t| {
            let values = t.consts.iter().map(|(_, s)| s.clone()).collect();
            let file = &files[t.fi];
            let node = file.tree_root().descendant_for_byte_range(t.node_start, t.node_start).unwrap_or(file.tree_root());
            new_domain(&t.name, REALM, values, loc(file, node))
        })
        .collect();
    for (t, owner, field, fi, node) in &holders {
        let d = &mut machines[*t];
        if !d.holders.iter().any(|h| &h.owner == owner && &h.field == field) {
            d.holders.push(Holder { owner: owner.clone(), field: field.clone(), location: loc(&files[*fi], *node), default: None, local: false });
        }
    }
    for w in &found {
        let Some(t) = w.ty else { continue };
        let tr = transition(&ix, &machines[t], t, w);
        let d = &mut machines[t];
        if tr.initial {
            for v in &tr.to {
                if v != "*" && !d.initial.contains(v) {
                    d.initial.push(v.clone());
                }
            }
        }
        d.transitions.push(tr);
    }
    let mut count: HashMap<String, usize> = HashMap::new();
    let keep = |d: &Domain, t: &Type| t.consts.len() >= 2 && !d.holders.is_empty() && !d.transitions.is_empty();
    for (d, t) in machines.iter().zip(&ix.types) {
        if keep(d, t) {
            *count.entry(d.name.clone()).or_default() += 1;
        }
    }
    machines
        .into_iter()
        .zip(&ix.types)
        .filter(|(d, t)| keep(d, t))
        .map(|(mut d, t)| {
            if count[&d.name] > 1 {
                d.id = format!("go:{}.{}", files[t.fi].rel.trim_end_matches(".go").replace('/', "."), d.name);
            }
            d
        })
        .collect()
}

/// A struct type as written: `*model.Step` is `Step` qualified by `model`.
pub(super) struct TypeRef {
    pub(super) qualifier: Option<String>,
    pub(super) name: String,
    /// The value is built in this function and nothing has taken it before the write: setting a
    /// field on it is part of creating it.
    built_here: bool,
}

pub(super) fn type_ref(t: &str) -> TypeRef {
    let t = t.trim_start_matches(['*', '&', '[', ']']);
    let t = t.split(['{', '(', '[']).next().unwrap_or(t).trim();
    match t.rsplit_once('.') {
        Some((q, name)) => TypeRef { qualifier: Some(q.to_string()), name: name.to_string(), built_here: false },
        None => TypeRef { qualifier: None, name: t.to_string(), built_here: false },
    }
}

pub(super) fn dir(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(d, _)| d)
}

/// The struct type of a receiver expression at `at`: a method receiver (`func (j *Job)`), a
/// parameter (`j *Job`), or a local built as `&Job{..}`, `Job{..}` or `new(Job)`.
pub(super) fn receiver_type(n: Node, at: Node, src: &str) -> Option<TypeRef> {
    if n.kind() != "identifier" {
        return None;
    }
    let name = text(n, src);
    let mut cur = n.parent();
    while let Some(p) = cur {
        if matches!(p.kind(), "function_declaration" | "method_declaration" | "func_literal") {
            for list in [p.child_by_field_name("receiver"), p.child_by_field_name("parameters")].into_iter().flatten() {
                for param in named_children(list).into_iter().filter(|c| c.kind() == "parameter_declaration") {
                    if param.children_by_field_name("name", &mut param.walk()).any(|x| text(x, src) == name)
                        && let Some(t) = param.child_by_field_name("type")
                    {
                        return Some(type_ref(text(t, src)));
                    }
                }
            }
            let found = bindings(n, name, src).unwrap_or_default();
            if let [v] = found.as_slice() {
                let v = if v.kind() == "unary_expression" { v.child_by_field_name("operand").unwrap_or(*v) } else { *v };
                let ty = match v.kind() {
                    "composite_literal" => v.child_by_field_name("type").map(|t| type_ref(text(t, src))),
                    "call_expression" if v.child_by_field_name("function").is_some_and(|f| text(f, src) == "new") => {
                        named_children(v.child_by_field_name("arguments")?).into_iter().next().map(|t| type_ref(text(t, src)))
                    }
                    _ => None,
                };
                if let Some(mut ty) = ty {
                    ty.built_here = !passed(p, v.end_byte(), at.start_byte(), name, src);
                    return Some(ty);
                }
            }
            return None;
        }
        cur = p.parent();
    }
    None
}

/// Is `name` handed to a call, or a method called on it, between `from` and `to` in `f`?
fn passed(f: Node, from: usize, to: usize, name: &str, src: &str) -> bool {
    let mut hit = false;
    walk(f, &mut |c| {
        if hit || c.start_byte() < from || c.start_byte() >= to || c.kind() != "call_expression" {
            return;
        }
        let on = c.child_by_field_name("function").and_then(|f| f.child_by_field_name("operand")).is_some_and(|o| text(o, src) == name);
        let arg = c
            .child_by_field_name("arguments")
            .is_some_and(|a| named_children(a).iter().any(|x| text(*x, src).trim_start_matches(['&', '*']) == name));
        hit = on || arg;
    });
    hit
}

fn transition(ix: &Index, d: &Domain, t: usize, w: &Found) -> Transition {
    let file = &ix.files[w.fi];
    let src = file.text.as_str();
    let creates = w.target.is_none();
    let vals = ix.values(w.fi, w.value, Some(t), 0);
    let mut to: Vec<String> = match &vals {
        Some((_, v)) => d.values.iter().filter(|x| v.contains(*x)).cloned().collect(),
        None => Vec::new(),
    };
    if to.is_empty() {
        to.push("*".into());
    }
    let mut guards = Vec::new();
    let (from, from_source) = if creates {
        (vec![], FromSource::None)
    } else {
        match prior(ix, d, t, w, &mut guards) {
            Some(allowed) if !allowed.is_empty() => (d.values.iter().filter(|v| allowed.contains(*v)).cloned().collect(), FromSource::Guard),
            _ => (vec!["*".to_string()], FromSource::Unknown),
        }
    };
    let reason = match from_source {
        FromSource::Guard => format!("the write is guarded by a check of `{}`", w.field),
        FromSource::None => "set when the value is built".to_string(),
        _ => format!("no check of `{}` guards the write", w.field),
    };
    let f = function(w.node);
    Transition {
        from,
        to,
        initial: creates,
        trigger: trigger(w.node, src).unwrap_or_else(|| file.rel.clone()),
        owner: f.and_then(|f| crate::syntax::owner_type(f, src)),
        kind: if creates { WriteKind::Create } else { WriteKind::Update },
        from_source,
        guards,
        excludes_self_loop: false,
        event: None,
        write: loc(file, w.node),
        code: one_line(text(w.node, src), 160),
        confidence: if from_source == FromSource::Unknown { Confidence::Medium } else { Confidence::High },
        reason: Some(reason),
        rule: Some("go".into()),
    }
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
fn truth(ix: &Index, fi: usize, cond: Node, target: &str, t: usize, state: &str) -> Truth {
    let src = ix.src(fi);
    match cond.kind() {
        "parenthesized_expression" => named_children(cond).into_iter().next().map_or(Truth::Unknown, |c| truth(ix, fi, c, target, t, state)),
        "unary_expression" if cond.child_by_field_name("operator").is_some_and(|o| text(o, src) == "!") => {
            cond.child_by_field_name("operand").map_or(Truth::Unknown, |c| truth(ix, fi, c, target, t, state).not())
        }
        "binary_expression" => {
            let (Some(l), Some(r), Some(op)) =
                (cond.child_by_field_name("left"), cond.child_by_field_name("right"), cond.child_by_field_name("operator"))
            else {
                return Truth::Unknown;
            };
            match text(op, src) {
                "&&" => match (truth(ix, fi, l, target, t, state), truth(ix, fi, r, target, t, state)) {
                    (Truth::False, _) | (_, Truth::False) => Truth::False,
                    (Truth::True, Truth::True) => Truth::True,
                    _ => Truth::Unknown,
                },
                "||" => match (truth(ix, fi, l, target, t, state), truth(ix, fi, r, target, t, state)) {
                    (Truth::True, _) | (_, Truth::True) => Truth::True,
                    (Truth::False, Truth::False) => Truth::False,
                    _ => Truth::Unknown,
                },
                op @ ("==" | "!=") => {
                    let other = if text(l, src) == target {
                        r
                    } else if text(r, src) == target {
                        l
                    } else {
                        return Truth::Unknown;
                    };
                    let Some((_, v)) = ix.values(fi, other, Some(t), 0) else { return Truth::Unknown };
                    let is = match (v.contains(state), v.len()) {
                        (false, _) => Truth::False,
                        (true, 1) => Truth::True,
                        (true, _) => Truth::Unknown,
                    };
                    if op == "==" { is } else { is.not() }
                }
                _ => Truth::Unknown,
            }
        }
        _ => Truth::Unknown,
    }
}

/// Does a block always leave: its last statement returns, panics, continues or breaks?
fn exits(block: Node, src: &str) -> bool {
    let Some(last) = last_statement(block) else { return false };
    match last.kind() {
        "return_statement" | "continue_statement" | "break_statement" | "goto_statement" => true,
        "expression_statement" => {
            let t = text(last, src);
            t.starts_with("panic(") || t.starts_with("log.Fatal") || t.starts_with("os.Exit(")
        }
        _ => false,
    }
}

/// Is the field written again between `from` and `to` in `f`?
fn changed(f: Node, from: usize, to: usize, target: &str, src: &str) -> bool {
    let mut hit = false;
    walk(f, &mut |n| {
        if hit || n.start_byte() < from || n.start_byte() >= to || n.kind() != "assignment_statement" {
            return;
        }
        hit = n.child_by_field_name("left").is_some_and(|l| named_children(l).iter().any(|x| text(*x, src) == target));
    });
    hit
}

/// The states the field may be in before the write, from the checks around it, or else from the
/// checks at every call site.
fn prior(ix: &Index, d: &Domain, t: usize, w: &Found, guards: &mut Vec<Guard>) -> Option<BTreeSet<String>> {
    let target = w.target.as_deref()?;
    if let Some(local) = prior_at(ix, d, t, w.fi, w.node, target, None, guards) {
        return Some(local);
    }
    // `p.Status = X` with `p` a parameter and no check here: the checks around each call, on the
    // field of the argument passed (`UpdateToStatusRunning(store, *pipeline)`, `pipeline.Status`).
    let (operand, field) = target.split_once('.')?;
    let f = function(w.node).filter(|f| f.kind() == "function_declaration")?;
    let name = text(f.child_by_field_name("name")?, ix.src(w.fi)).to_string();
    let mut out = BTreeSet::new();
    let mut found = Vec::new();
    for (cf, arg) in ix.arguments(w.fi, w.node, operand)? {
        let a = text(arg, ix.src(cf)).trim_start_matches(['&', '*']);
        if a.is_empty() || !a.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.') {
            return None;
        }
        out.extend(prior_at(ix, d, t, cf, arg, &format!("{a}.{field}"), Some(&name), &mut found)?);
    }
    guards.extend(found);
    Some(out)
}

/// The states `target` may be in at `node`, from the checks around it in its function.
#[allow(clippy::too_many_arguments)]
fn prior_at(
    ix: &Index,
    d: &Domain,
    t: usize,
    fi: usize,
    node: Node,
    target: &str,
    caller: Option<&str>,
    guards: &mut Vec<Guard>,
) -> Option<BTreeSet<String>> {
    let file = &ix.files[fi];
    let src = file.text.as_str();
    let all: BTreeSet<String> = d.values.iter().cloned().collect();
    let mut allowed: Option<BTreeSet<String>> = None;
    let mut narrow = |set: BTreeSet<String>, at: Node, guards: &mut Vec<Guard>| {
        if set == all {
            return;
        }
        guards.push(Guard { caller: caller.map(str::to_string), text: one_line(text(at, src), 160), about_state: true, location: loc(file, at) });
        allowed = Some(match allowed.take() {
            Some(a) => a.intersection(&set).cloned().collect(),
            None => set,
        });
    };
    let check = |cond: Node, want: Truth| -> BTreeSet<String> {
        d.values.iter().filter(|v| truth(ix, fi, cond, target, t, v) != want.not()).cloned().collect()
    };
    let f = function(node)?;
    // A check describes the state the value came in with when no write to the field precedes it.
    let holds = |guard: usize| !changed(f, f.start_byte(), guard, target, src);
    let mut child = node;
    let mut cur = node.parent();
    while let Some(p) = cur {
        match p.kind() {
            "if_statement" => {
                if let Some(cond) = p.child_by_field_name("condition").filter(|c| holds(c.start_byte())) {
                    if p.child_by_field_name("consequence").is_some_and(|c| c.id() == child.id()) {
                        narrow(check(cond, Truth::True), cond, guards);
                    } else if p.child_by_field_name("alternative").is_some_and(|c| c.id() == child.id()) {
                        narrow(check(cond, Truth::False), cond, guards);
                    }
                }
            }
            // `switch j.Status { case A, B: <write> }`
            "expression_case" => {
                if let Some(sw) = p.parent().filter(|s| s.kind() == "expression_switch_statement")
                    && sw.child_by_field_name("value").is_some_and(|v| text(v, src) == target)
                    && let Some(values) = p.child_by_field_name("value")
                    && sw.child_by_field_name("value").is_some_and(|v| holds(v.start_byte()))
                {
                    let mut set = BTreeSet::new();
                    let mut known = true;
                    // Cases that fall through into this one bring their states too.
                    let mut cases = vec![p];
                    let mut prev = p.prev_named_sibling();
                    while let Some(c) = prev.filter(|c| matches!(c.kind(), "expression_case" | "default_case") && falls_through(*c)) {
                        cases.push(c);
                        prev = c.prev_named_sibling();
                    }
                    for c in cases {
                        let Some(values) = c.child_by_field_name("value") else {
                            known = false;
                            continue;
                        };
                        for v in named_children(values) {
                            match ix.values(fi, v, Some(t), 0) {
                                Some((_, s)) => set.extend(s),
                                None => known = false,
                            }
                        }
                    }
                    if known {
                        narrow(set, values, guards);
                    }
                }
            }
            "block" | "statement_list" => {
                // An earlier `if <cond> { return ... }` leaves only the states where it is false.
                for s in named_children(p).into_iter().take_while(|s| s.start_byte() < child.start_byte()) {
                    if s.kind() == "if_statement"
                        && s.child_by_field_name("alternative").is_none()
                        && s.child_by_field_name("consequence").is_some_and(|c| exits(c, src))
                        && let Some(cond) = s.child_by_field_name("condition")
                        && holds(cond.start_byte())
                    {
                        narrow(check(cond, Truth::False), cond, guards);
                    }
                    // `switch x.F { case A: ...; default: return }` leaves the cases that fall out.
                    if s.kind() == "expression_switch_statement"
                        && s.child_by_field_name("value").is_some_and(|v| text(v, src) == target && holds(v.start_byte()))
                        && let Some(set) = switch_out(ix, fi, s, t, src)
                    {
                        narrow(set, s.child_by_field_name("value").unwrap_or(s), guards);
                    }
                }
            }
            "function_declaration" | "method_declaration" | "func_literal" => break,
            _ => {}
        }
        child = p;
        cur = p.parent();
    }
    allowed
}

/// The states that leave a switch with a default that exits: its cases that do not exit.
fn switch_out(ix: &Index, fi: usize, sw: Node, t: usize, src: &str) -> Option<BTreeSet<String>> {
    let cases: Vec<Node> = named_children(sw).into_iter().filter(|c| matches!(c.kind(), "expression_case" | "default_case")).collect();
    // `break` leaves only the switch; `fallthrough` goes where the next case goes.
    let mut leaves = vec![false; cases.len()];
    for i in (0..cases.len()).rev() {
        let c = cases[i];
        leaves[i] = if falls_through(c) {
            leaves.get(i + 1).copied().unwrap_or(false)
        } else {
            exits(c, src) && last_statement(c).is_none_or(|l| l.kind() != "break_statement")
        };
    }
    if !cases.iter().zip(&leaves).any(|(c, l)| c.kind() == "default_case" && *l) {
        return None;
    }
    let mut set = BTreeSet::new();
    for (c, _) in cases.iter().zip(&leaves).filter(|(c, l)| c.kind() == "expression_case" && !**l) {
        for v in named_children(c.child_by_field_name("value")?) {
            set.extend(ix.values(fi, v, Some(t), 0)?.1);
        }
    }
    Some(set)
}

/// The parameter names of a function, in order: `a, b int` gives both.
fn params(f: Node, src: &str) -> Vec<String> {
    f.child_by_field_name("parameters").map(|l| params_of(l, src)).unwrap_or_default()
}

fn params_of(list: Node, src: &str) -> Vec<String> {
    named_children(list)
        .into_iter()
        .filter(|c| matches!(c.kind(), "parameter_declaration" | "variadic_parameter_declaration"))
        .flat_map(|p| {
            let names: Vec<String> = p.children_by_field_name("name", &mut p.walk()).map(|x| text(x, src).to_string()).collect();
            if names.is_empty() { vec![String::new()] } else { names }
        })
        .collect()
}

/// Which repository directory each file's imports name.
pub(super) struct Packages {
    /// Per file: import name → import path.
    pub(super) imports: Vec<HashMap<String, String>>,
    dirs: Vec<String>,
    names: Vec<Option<String>>,
    /// Each `go.mod`'s module path and directory, longest path first.
    modules: Vec<(String, String)>,
}

impl Packages {
    pub(super) fn new(files: &[SourceFile], mods: &[TextFile]) -> Packages {
        let mut modules: Vec<(String, String)> = mods
            .iter()
            .filter_map(|m| {
                let line = m.text.lines().map(str::trim).find(|l| l.starts_with("module "))?;
                let path = line["module ".len()..].split("//").next()?.trim().trim_matches('"');
                Some((path.to_string(), dir(&m.rel).to_string()))
            })
            .collect();
        modules.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        Packages {
            imports: files.iter().map(imports).collect(),
            dirs: files.iter().map(|f| dir(&f.rel).to_string()).collect(),
            names: files.iter().map(package).collect(),
            modules,
        }
    }

    /// Is an import path one of the project's own packages, whether or not its code is there?
    /// Without `go.mod` files, a path ending in one of its directories is.
    pub(super) fn own(&self, path: &str) -> bool {
        if self.modules.is_empty() { self.dirs.iter().any(|d| import_reaches(path, d)) } else { self.resolve(path).is_some() }
    }

    /// The repository directory an import path names, through the `go.mod` whose module path
    /// it starts with. `None` for a path outside every module.
    fn resolve(&self, path: &str) -> Option<String> {
        self.modules.iter().find_map(|(m, d)| {
            let rest = if path == m { "" } else { path.strip_prefix(m.as_str())?.strip_prefix('/')? };
            Some(match (d.is_empty(), rest.is_empty()) {
                (true, _) => rest.to_string(),
                (false, true) => d.clone(),
                (false, false) => format!("{d}/{rest}"),
            })
        })
    }

    /// Does `q`, as file `fi` imports it, name the directory of file `target`? With `go.mod`
    /// files, through their module paths; without, a path ending in the directory does.
    pub(super) fn reaches(&self, fi: usize, q: &str, target: usize) -> bool {
        let Some(path) = self.imports[fi].get(q) else { return false };
        if self.modules.is_empty() {
            return import_reaches(path, &self.dirs[target]);
        }
        self.resolve(path).is_some_and(|d| d == self.dirs[target])
    }

    /// Could `q` name the package of file `target` without [`Packages::reaches`] showing it?
    /// Without `go.mod`, an import of that package name that no directory matches might. A
    /// caller through it is neither counted nor ruled out.
    pub(super) fn maybe(&self, fi: usize, q: &str, target: usize) -> bool {
        self.modules.is_empty()
            && self.imports[fi].get(q).is_some_and(|path| self.names[target].as_deref() == Some(package_name(path)) && !self.reaches(fi, q, target))
    }
}

/// The package a file declares.
fn package(f: &SourceFile) -> Option<String> {
    let clause = named_children(f.tree_root()).into_iter().find(|c| c.kind() == "package_clause")?;
    named_children(clause).into_iter().next().map(|n| text(n, f.text.as_str()).to_string())
}

/// A file's imports: the name each is used by (its alias, or its last path segment without a
/// major-version suffix) → its path.
fn imports(f: &SourceFile) -> HashMap<String, String> {
    let src = f.text.as_str();
    let mut out = HashMap::new();
    walk(f.tree_root(), &mut |n| {
        if n.kind() == "import_spec"
            && let Some(path) = n.child_by_field_name("path")
        {
            let path = text(path, src).trim_matches(['"', '`']).to_string();
            let name = n.child_by_field_name("name").map(|a| text(a, src).to_string()).unwrap_or_else(|| package_name(&path).to_string());
            out.insert(name, path);
        }
    });
    out
}

/// `github.com/a/b/v3` → `b`.
pub(super) fn package_name(path: &str) -> &str {
    let mut parts = path.rsplit('/');
    let last = parts.next().unwrap_or(path);
    if last.len() > 1 && last.starts_with('v') && last[1..].chars().all(|c| c.is_ascii_digit()) { parts.next().unwrap_or(last) } else { last }
}

/// Can an import path name a repository directory? It must end with the directory, or with its
/// trailing segments when the module sits below the repository root.
fn import_reaches(path: &str, dir: &str) -> bool {
    if dir.is_empty() {
        return false;
    }
    let mut rest = dir;
    loop {
        if path == rest || path.ends_with(&format!("/{rest}")) {
            return true;
        }
        match rest.split_once('/') {
            Some((_, r)) => rest = r,
            None => return false,
        }
    }
}

/// Does a case end in `fallthrough`?
fn falls_through(c: Node) -> bool {
    last_statement(c).is_some_and(|x| x.kind() == "fallthrough_statement")
}

/// The last statement of a block or case, inside its `statement_list`.
fn last_statement(c: Node) -> Option<Node> {
    let last = named_children(c).into_iter().rfind(|x| x.kind() != "comment")?;
    if last.kind() == "statement_list" { named_children(last).into_iter().rfind(|x| x.kind() != "comment") } else { Some(last) }
}

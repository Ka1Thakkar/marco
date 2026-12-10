//! Zig state domains: an enum with two or more tags (`const State = enum { idle, running }`,
//! `enum(u8)` included, also when declared inside a struct), the struct fields declared with it
//! (`state: State = .idle`, `?State`), and the writes that move them.
//!
//! A write is an assignment to such a field (`self.state = .running`) or a struct initializer
//! that sets it (`Job{ .state = .idle }`, `.{ .state = .idle }`), which is a creation. A field's
//! default (`= .idle`) is an initial state too. A value is a tag (`.done`, `State.done`), either
//! arm of an `if` expression, or a local bound to one of those. The prior state comes from the
//! `if` and `switch` around the write and from early exits before it
//! (`if (self.state != .idle) return error.Busy;`). Writes in `test` blocks are not the app.

use std::collections::{BTreeSet, HashMap};

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use crate::domains::new_domain;
use crate::model::{Domain, Guard, Holder, Realm, Transition};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

const REALM: Realm = Realm::Lang("zig");

type States = BTreeSet<String>;

/// `const State = enum { .. }`.
struct Enum {
    name: String,
    fi: usize,
    start: usize,
    /// The bytes of the struct, block or file it is declared in.
    scope: (usize, usize),
    /// The struct it is declared in, if any, to tell same-name enums apart.
    parent: Option<String>,
    tags: Vec<String>,
}

/// A write found in code, before it is attributed to an enum.
struct Found<'t> {
    ty: usize,
    field: String,
    fi: usize,
    node: Node<'t>,
    /// The field as written (`self.state`), for matching guards; `None` for a creation.
    target: Option<String>,
    value: Node<'t>,
}

pub(super) fn domains(files: &[SourceFile]) -> Vec<Domain> {
    // Enums, by name.
    let mut enums: Vec<Enum> = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| {
            if n.kind() != "variable_declaration" {
                return;
            }
            let kids = named_children(n);
            let (Some(name), Some(decl)) = (kids.iter().find(|k| k.kind() == "identifier"), kids.iter().find(|k| k.kind() == "enum_declaration"))
            else {
                return;
            };
            let tags: Vec<String> = named_children(*decl)
                .into_iter()
                .filter(|c| c.kind() == "container_field")
                .filter_map(|c| c.child_by_field_name("name").map(|x| text(x, src).to_string()))
                // `_` marks a non-exhaustive enum, not a tag.
                .filter(|t| t != "_")
                .collect();
            if tags.len() >= 2 {
                let scope = n.parent().map_or((0, src.len()), |p| (p.start_byte(), p.end_byte()));
                enums.push(Enum { name: text(*name, src).to_string(), fi, start: n.start_byte(), scope, parent: owner(n, f), tags });
            }
        });
    }
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, e) in enums.iter().enumerate() {
        by_name.entry(e.name.as_str()).or_default().push(i);
    }
    // The enum a type names at byte `at` of a file: the one declared in the innermost scope
    // around it, else the only one with that name.
    let resolve = |ty: &str, fi: usize, at: usize| -> Option<usize> {
        let found = by_name.get(type_name(ty))?;
        let around = found.iter().copied().filter(|i| enums[*i].fi == fi && enums[*i].scope.0 <= at && at < enums[*i].scope.1);
        around.min_by_key(|i| enums[*i].scope.1 - enums[*i].scope.0).or_else(|| (found.len() == 1).then(|| found[0]))
    };

    // Struct fields declared with an enum.
    let mut holders: Vec<(usize, String, String, usize, Node, Option<String>)> = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| {
            if n.kind() != "container_field" || n.parent().is_none_or(|p| !matches!(p.kind(), "struct_declaration" | "source_file")) {
                return;
            }
            let (Some(name), Some(ty)) = (n.child_by_field_name("name"), n.child_by_field_name("type")) else { return };
            let Some(e) = resolve(text(ty, src), fi, n.start_byte()) else { return };
            let Some(owner) = owner(n, f) else { return };
            let default = named_children(n).into_iter().find(|c| c.id() != name.id() && c.id() != ty.id()).and_then(|v| tag(v, &enums[e], src));
            holders.push((e, owner, text(name, src).to_string(), fi, n, default));
        });
    }
    // Two structs may share a name (`a/Job.zig` and `b/Job.zig`), so each holds its own enum.
    let mut held: HashMap<(&str, &str), Vec<(usize, usize)>> = HashMap::new();
    let mut by_field: HashMap<&str, BTreeSet<usize>> = HashMap::new();
    for (e, owner, field, hfi, ..) in &holders {
        held.entry((owner.as_str(), field.as_str())).or_default().push((*e, *hfi));
        by_field.entry(field.as_str()).or_default().insert(*e);
    }
    // The enum a write to `owner.field` belongs to: of the structs of that name, the one whose
    // enum the value fits, else the writer's own file's. With no known owner, the only enum a
    // field of that name holds, when the value is one of its tags.
    let attribute = |owner: Option<&str>, field: &str, value: Node, fi: usize| -> Option<usize> {
        if let Some(o) = owner {
            let found = held.get(&(o, field))?;
            if let [(e, _)] = found.as_slice() {
                return Some(*e);
            }
            let fits: Vec<&(usize, usize)> = found.iter().filter(|(e, _)| values(value, &enums[*e], &files[fi].text, 0).is_some()).collect();
            return match fits.as_slice() {
                [(e, _)] => Some(*e),
                _ => found.iter().find(|(_, hfi)| *hfi == fi).map(|(e, _)| *e),
            };
        }
        let only = by_field.get(field).filter(|s| s.len() == 1)?.first().copied()?;
        values(value, &enums[only], &files[fi].text, 0).is_some().then_some(only)
    };

    let mut found: Vec<Found> = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let src = f.text.as_str();
        walk(f.tree_root(), &mut |n| {
            if in_test(n) {
                return;
            }
            if let Some((left, right)) = assignment(n) {
                let (Some(object), Some(member)) = (left.child_by_field_name("object"), left.child_by_field_name("member")) else { return };
                let field = text(member, src).to_string();
                let owner = value_type(object, src).map(|t| this_struct(type_name(&t).to_string(), object, f));
                if let Some(ty) = attribute(owner.as_deref(), &field, right, fi) {
                    found.push(Found { ty, field, fi, node: n, target: Some(text(left, src).to_string()), value: right });
                }
                return;
            }
            let owner = match n.kind() {
                "struct_initializer" => named_children(n).into_iter().next().map(|t| type_name(text(t, src)).to_string()),
                "anonymous_struct_initializer" => anonymous_type(n, src),
                _ => return,
            }
            .map(|t| this_struct(t, n, f));
            let Some(list) = named_children(n).into_iter().find(|c| c.kind() == "initializer_list") else { return };
            for el in named_children(list).into_iter().filter(|e| e.kind() == "assignment_expression") {
                let (Some(left), Some(right)) = (el.child_by_field_name("left"), el.child_by_field_name("right")) else { continue };
                let Some(member) = left.child_by_field_name("member") else { continue };
                let field = text(member, src).to_string();
                if let Some(ty) = attribute(owner.as_deref(), &field, right, fi) {
                    found.push(Found { ty, field, fi, node: el, target: None, value: right });
                }
            }
        });
    }

    let mut machines: Vec<Domain> = enums
        .iter()
        .map(|e| {
            let file = &files[e.fi];
            let node = file.tree_root().descendant_for_byte_range(e.start, e.start).unwrap_or(file.tree_root());
            new_domain(&e.name, REALM, e.tags.clone(), loc(file, node))
        })
        .collect();
    for (e, owner, field, fi, node, default) in &holders {
        let d = &mut machines[*e];
        if !d.holders.iter().any(|h| &h.owner == owner && &h.field == field) {
            d.holders.push(Holder {
                owner: owner.clone(),
                field: field.clone(),
                location: loc(&files[*fi], *node),
                default: default.clone(),
                local: false,
            });
        }
        if let Some(v) = default
            && !d.initial.contains(v)
        {
            d.initial.push(v.clone());
        }
    }
    for w in &found {
        for tr in transitions(files, &enums[w.ty], w) {
            let d = &mut machines[w.ty];
            if tr.initial {
                for v in &tr.to {
                    if v != "*" && !d.initial.contains(v) {
                        d.initial.push(v.clone());
                    }
                }
            }
            d.transitions.push(tr);
        }
    }
    let keep = |d: &Domain| !d.holders.is_empty() && !d.transitions.is_empty();
    let mut count: HashMap<String, usize> = HashMap::new();
    for d in machines.iter().filter(|d| keep(d)) {
        *count.entry(d.name.clone()).or_default() += 1;
    }
    machines
        .into_iter()
        .zip(&enums)
        .filter(|(d, _)| keep(d))
        .map(|(mut d, e)| {
            if count[&d.name] > 1 {
                let parent = e.parent.as_ref().map(|p| format!("{p}.")).unwrap_or_default();
                d.id = format!("zig:{}.{parent}{}", files[e.fi].rel.trim_end_matches(".zig").replace('/', "."), d.name);
            }
            d
        })
        .collect()
}

/// `?*const model.State` → `model.State`.
pub(super) fn bare(t: &str) -> &str {
    t.trim().trim_start_matches(['?', '*']).trim_start_matches("const ").trim()
}

/// `?model.State` → `State`.
pub(super) fn type_name(t: &str) -> &str {
    let t = bare(t);
    t.rsplit('.').next().unwrap_or(t)
}

/// The name a struct is declared with: `const Job = struct { .. }`.
pub(super) fn struct_name(s: Node, src: &str) -> Option<String> {
    let ident = |d: Node| named_children(d).into_iter().find(|k| k.kind() == "identifier").map(|k| text(k, src).to_string());
    if let Some(decl) = s.parent().filter(|p| p.kind() == "variable_declaration") {
        return ident(decl);
    }
    // A struct a generic returns (`return struct { const Replica = (); .. }`): its own name
    // for itself, else the function.
    let this = named_children(s)
        .into_iter()
        .filter(|d| d.kind() == "variable_declaration")
        .find(|d| named_children(*d).last().is_some_and(|v| v.kind() == "builtin_function" && text(*v, src).starts_with("@This")));
    match this {
        Some(d) => ident(d),
        None => function(s)?.child_by_field_name("name").map(|n| text(n, src).to_string()),
    }
}

/// `a.b = v`: the field and the value. Zig's grammar reads a statement assignment as a
/// `variable_declaration` that starts with a field; in an expression it is an `assignment_expression`.
fn assignment<'t>(n: Node<'t>) -> Option<(Node<'t>, Node<'t>)> {
    let (left, right) = match n.kind() {
        "assignment_expression" if n.parent().is_none_or(|p| p.kind() != "initializer_list") => {
            (n.child_by_field_name("left")?, n.child_by_field_name("right")?)
        }
        "variable_declaration" => {
            let kids = named_children(n);
            let left = *kids.first()?;
            (left, *kids.get(1)?)
        }
        _ => return None,
    };
    (left.kind() == "field_expression" && left.child_by_field_name("object").is_some()).then_some((left, right))
}

/// The struct type of `j` at its use, as written (`jobs.Job`): a parameter (`j: *Job`) or a local declared with a type or
/// built from one (`var j = Job{ .. }`).
pub(super) fn value_type(object: Node, src: &str) -> Option<String> {
    if object.kind() != "identifier" {
        return None;
    }
    let name = text(object, src);
    let f = function(object)?;
    if let Some(params) = named_children(f).into_iter().find(|c| c.kind() == "parameters") {
        for p in named_children(params) {
            if p.child_by_field_name("name").is_some_and(|x| text(x, src) == name) {
                return p.child_by_field_name("type").map(|t| bare(text(t, src)).to_string());
            }
        }
    }
    let mut ty = None;
    walk(f, &mut |d| {
        if d.kind() != "variable_declaration" || d.start_byte() >= object.start_byte() {
            return;
        }
        let kids = named_children(d);
        if kids.first().is_none_or(|k| k.kind() != "identifier" || text(*k, src) != name) {
            return;
        }
        ty = d.child_by_field_name("type").map(|t| bare(text(t, src)).to_string()).or_else(|| {
            kids.iter()
                .find(|k| k.kind() == "struct_initializer")
                .and_then(|s| named_children(*s).into_iter().next())
                .map(|t| bare(text(t, src)).to_string())
        });
    });
    ty
}

/// The struct an anonymous initializer `.{ .. }` builds: the declared type of the variable it
/// initializes, or the return type of the function it is returned from.
fn anonymous_type(n: Node, src: &str) -> Option<String> {
    let p = n.parent()?;
    match p.kind() {
        "variable_declaration" => p.child_by_field_name("type").map(|t| type_name(text(t, src)).to_string()),
        "return_expression" => function(n)?.child_by_field_name("type").map(|t| type_name(text(t, src).trim_start_matches('!')).to_string()),
        _ => None,
    }
}

pub(super) fn function(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if p.kind() == "function_declaration" {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

fn in_test(n: Node) -> bool {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if p.kind() == "test_declaration" {
            return true;
        }
        cur = p.parent();
    }
    false
}

/// A tag of `e` written as `.done` or `State.done`.
fn tag(n: Node, e: &Enum, src: &str) -> Option<String> {
    if n.kind() != "field_expression" {
        return None;
    }
    if let Some(o) = n.child_by_field_name("object")
        && type_name(text(o, src)) != e.name
    {
        return None;
    }
    let t = text(n.child_by_field_name("member")?, src);
    e.tags.iter().any(|x| x == t).then(|| t.to_string())
}

/// The tags a value may be: a tag, either arm of an `if`, or a local bound to one.
fn values(n: Node, e: &Enum, src: &str, depth: usize) -> Option<States> {
    if depth > 4 {
        return None;
    }
    match n.kind() {
        "field_expression" => tag(n, e, src).map(|t| BTreeSet::from([t])),
        "parenthesized_expression" => values(n.named_child(0)?, e, src, depth + 1),
        "if_expression" => {
            let cond = n.child_by_field_name("condition").map(|c| c.id());
            let arms: Vec<Node> = named_children(n).into_iter().filter(|c| Some(c.id()) != cond).collect();
            if arms.len() != 2 {
                return None;
            }
            let mut out = values(arms[0], e, src, depth + 1)?;
            out.extend(values(arms[1], e, src, depth + 1)?);
            Some(out)
        }
        "switch_expression" => {
            let mut out = States::new();
            for arm in named_children(n).into_iter().filter(|c| c.kind() == "switch_case") {
                if let Some(body) = arm_body(arm, src) {
                    out.extend(values(body, e, src, depth + 1)?);
                }
            }
            (!out.is_empty()).then_some(out)
        }
        "identifier" => {
            let name = text(n, src);
            let f = function(n)?;
            // Every binding before the use: the declaration and any reassignment, since a
            // branch may have taken either.
            let mut bound = Vec::new();
            walk(f, &mut |d| {
                if d.end_byte() > n.start_byte() {
                    return;
                }
                let pair = match d.kind() {
                    "variable_declaration" => {
                        let kids = named_children(d);
                        kids.first().copied().zip(kids.last().copied().filter(|v| v.id() != kids[0].id()))
                    }
                    "assignment_expression" => d.child_by_field_name("left").zip(d.child_by_field_name("right")),
                    _ => None,
                };
                if let Some((k, v)) = pair
                    && k.kind() == "identifier"
                    && text(k, src) == name
                {
                    bound.push(v);
                }
            });
            let mut out = States::new();
            for v in bound {
                out.extend(values(v, e, src, depth + 1)?);
            }
            (!out.is_empty()).then_some(out)
        }
        _ => None,
    }
}

/// A write's transitions: one, or one per arm of `f = switch (f) { .a => .b, .c => .d, else => unreachable }`,
/// so each prior state keeps its own target.
fn transitions(files: &[SourceFile], e: &Enum, w: &Found) -> Vec<Transition> {
    let src = files[w.fi].text.as_str();
    let all: States = e.tags.iter().cloned().collect();
    if let Some(target) = &w.target
        && w.value.kind() == "switch_expression"
        && let Some(subject) = named_children(w.value).first().copied().filter(|s| text(*s, src) == target)
    {
        let arms: Vec<_> = named_children(w.value)
            .into_iter()
            .filter(|c| c.kind() == "switch_case")
            .filter_map(|c| Some((arm_body(c, src)?, arm_states(w.value, c, e, &all, src), subject)))
            .collect();
        if !arms.is_empty() {
            return arms.into_iter().map(|arm| transition(files, e, w, Some(arm))).collect();
        }
    }
    vec![transition(files, e, w, None)]
}

/// One transition; for a switch arm, its body is the value and its cases narrow the prior.
fn transition(files: &[SourceFile], e: &Enum, w: &Found, arm: Option<(Node, States, Node)>) -> Transition {
    let file = &files[w.fi];
    let src = file.text.as_str();
    let creates = w.target.is_none();
    let all: States = e.tags.iter().cloned().collect();
    let value = arm.as_ref().map_or(w.value, |a| a.0);
    let mut to: Vec<String> = match values(value, e, src, 0) {
        Some(v) => e.tags.iter().filter(|x| v.contains(*x)).cloned().collect(),
        None => Vec::new(),
    };
    if to.is_empty() {
        to.push("*".into());
    }
    let mut guards = Vec::new();
    let (from, from_source) = match &w.target {
        None => (vec![], FromSource::None),
        Some(target) => {
            let mut allowed = prior(w.node, target, e, &all, file, &mut guards);
            if let Some((_, cases, subject)) = &arm
                && *cases != all
            {
                allowed = &allowed & cases;
                guards.push(Guard { caller: None, text: one_line(text(*subject, src), 90), about_state: true, location: loc(file, *subject) });
            }
            if allowed != all && !allowed.is_empty() {
                (e.tags.iter().filter(|v| allowed.contains(*v)).cloned().collect(), FromSource::Guard)
            } else {
                (vec!["*".to_string()], FromSource::Unknown)
            }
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
        trigger: f.and_then(|f| f.child_by_field_name("name")).map(|x| text(x, src).to_string()).unwrap_or_else(|| file.rel.clone()),
        owner: owner(w.node, file),
        kind: if creates { WriteKind::Create } else { WriteKind::Update },
        from_source,
        guards,
        excludes_self_loop: false,
        event: None,
        write: loc(file, w.node),
        code: one_line(text(w.node, src), 160),
        confidence: if from_source == FromSource::Unknown { Confidence::Medium } else { Confidence::High },
        reason: Some(reason),
        rule: Some("zig".into()),
    }
}

/// The struct a node is declared in: the nearest `struct { .. }`, else the file itself when it
/// has fields (a `Job.zig` with `state: State,` at the top is the struct `Job`).
pub(super) fn owner(n: Node, file: &SourceFile) -> Option<String> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        match p.kind() {
            "struct_declaration" => return struct_name(p, &file.text),
            "source_file" => return file_struct(file),
            _ => {}
        }
        cur = p.parent();
    }
    None
}

/// The struct a file is, when it declares fields at the top: named after the file.
pub(super) fn file_struct(file: &SourceFile) -> Option<String> {
    named_children(file.tree_root())
        .iter()
        .any(|c| c.kind() == "container_field")
        .then(|| file.rel.rsplit('/').next().unwrap_or(&file.rel).trim_end_matches(".zig").to_string())
}

/// The declaration `name` refers to at `at`: the nearest one in an enclosing block, struct or
/// file. Gives the declaration and its value.
pub(super) fn scoped<'t>(name: &str, at: Node<'t>, src: &str) -> Option<(Node<'t>, Node<'t>)> {
    let mut cur = at.parent();
    while let Some(p) = cur {
        if matches!(p.kind(), "block" | "struct_declaration" | "source_file") {
            for d in named_children(p).into_iter().filter(|d| d.kind() == "variable_declaration") {
                let kids = named_children(d);
                if let [k, .., v] = kids.as_slice()
                    && k.kind() == "identifier"
                    && text(*k, src) == name
                    && d.child_by_field_name("type").is_none_or(|t| t.id() != v.id())
                {
                    return Some((d, *v));
                }
            }
        }
        cur = p.parent();
    }
    None
}

/// `@This()`, and `Self` when `const Self = @This();` is in scope: the struct around it.
fn this_struct(ty: String, at: Node, file: &SourceFile) -> String {
    if ty.starts_with("@This") {
        return owner(at, file).unwrap_or(ty);
    }
    match scoped(&ty, at, &file.text) {
        Some((d, v)) if text(v, &file.text).starts_with("@This") => owner(d, file).unwrap_or(ty),
        _ => ty,
    }
}

/// The states `target` may hold at `w`, from the `if`s and `switch`es around it and the early
/// exits before it in its function. All of them when nothing narrows it.
fn prior(w: Node, target: &str, e: &Enum, all: &States, file: &SourceFile, guards: &mut Vec<Guard>) -> States {
    let src = file.text.as_str();
    let mut allowed = all.clone();
    let mut narrow = |set: States, cond: Node, positive: bool, guards: &mut Vec<Guard>| {
        if set != *all {
            allowed = &allowed & &set;
            let shown = one_line(text(cond, src), 90);
            guards.push(Guard {
                caller: None,
                text: if positive { shown } else { format!("not ({shown})") },
                about_state: true,
                location: loc(file, cond),
            });
        }
    };
    let mut child = w;
    let mut cur = w.parent();
    while let Some(p) = cur {
        match p.kind() {
            "if_statement" | "if_expression" => {
                if let Some(cond) = p.child_by_field_name("condition")
                    && cond.id() != child.id()
                {
                    let (t, f) = sets(cond, target, e, all, src);
                    // The `then` branch is the first part after the condition; anything later is `else`.
                    let then = named_children(p).into_iter().find(|c| c.id() != cond.id());
                    if then.is_some_and(|x| x.id() == child.id()) {
                        narrow(t, cond, true, guards);
                    } else {
                        narrow(f, cond, false, guards);
                    }
                }
            }
            "switch_case" => {
                if let Some(sw) = p.parent().filter(|s| s.kind() == "switch_expression")
                    && let Some(subject) = named_children(sw).first().copied().filter(|s| text(*s, src) == target)
                {
                    narrow(arm_states(sw, p, e, all, src), subject, true, guards);
                }
            }
            "block" => {
                // Early exits and asserts before the write, since the field was last written.
                let mut exits: Vec<(States, Node, bool)> = Vec::new();
                let mut written = None;
                for s in named_children(p).into_iter().take_while(|s| s.end_byte() <= child.start_byte()) {
                    if let Some((_, v)) = assignment(s).filter(|(l, _)| text(*l, src) == target) {
                        exits.clear();
                        written = Some((s, v));
                    } else if s.kind() == "if_statement"
                        && !named_children(s).iter().any(|c| c.kind() == "else_clause")
                        && let Some(cond) = s.child_by_field_name("condition")
                        && leaves(s, src)
                    {
                        exits.push((sets(cond, target, e, all, src).1, cond, false));
                    } else if let Some(cond) = asserted(s, src) {
                        exits.push((sets(cond, target, e, all, src).0, cond, true));
                    }
                }
                for (set, cond, positive) in exits {
                    narrow(set, cond, positive, guards);
                }
                // A write earlier in this block sets the prior state; checks around the block came before it.
                if let Some((s, v)) = written {
                    if let Some(set) = values(v, e, src, 0) {
                        narrow(set, s, true, guards);
                    }
                    break;
                }
            }
            "function_declaration" | "test_declaration" => break,
            _ => {}
        }
        child = p;
        cur = p.parent();
    }
    allowed
}

/// The condition of `assert(cond);` (`std.debug.assert`), which holds after it.
fn asserted<'t>(s: Node<'t>, src: &str) -> Option<Node<'t>> {
    let call = if s.kind() == "expression_statement" { s.named_child(0)? } else { s };
    let f = call.child_by_field_name("function").filter(|_| call.kind() == "call_expression")?;
    let name = text(f, src);
    if name != "assert" && !name.ends_with(".assert") {
        return None;
    }
    named_children(call).into_iter().find(|a| a.id() != f.id())
}

/// The tags a switch arm lists.
fn case_tags(c: Node, e: &Enum, src: &str) -> States {
    let arrow = arrow(c, src);
    named_children(c).into_iter().filter(|x| x.start_byte() < arrow).filter_map(|x| tag(x, e, src)).collect()
}

/// Where a switch arm's `=>` is: its cases come before, its body after.
fn arrow(c: Node, src: &str) -> usize {
    c.start_byte() + text(c, src).find("=>").unwrap_or(0)
}

/// A switch arm's body, unless it is `unreachable`.
fn arm_body<'t>(c: Node<'t>, src: &str) -> Option<Node<'t>> {
    let arrow = arrow(c, src);
    named_children(c).into_iter().find(|x| x.start_byte() > arrow).filter(|b| text(*b, src) != "unreachable")
}

/// The states a switch arm on the field takes: its cases, or for `else` the ones no other arm lists.
fn arm_states(sw: Node, arm: Node, e: &Enum, all: &States, src: &str) -> States {
    if !text(arm, src).trim_start().starts_with("else") {
        return case_tags(arm, e, src);
    }
    let mut rest = all.clone();
    for c in named_children(sw).into_iter().filter(|c| c.kind() == "switch_case" && c.id() != arm.id()) {
        for t in case_tags(c, e, src) {
            rest.remove(&t);
        }
    }
    rest
}

/// Does an `if` with no `else` always leave when its condition holds?
fn leaves(s: Node, src: &str) -> bool {
    match s.child_by_field_name("body") {
        Some(b) => exits(b, src),
        // `if (..) unreachable;`: the keyword is not a named node.
        None => text(s, src).trim_end_matches(';').trim_end().ends_with("unreachable"),
    }
}

fn exits(n: Node, src: &str) -> bool {
    match n.kind() {
        "return_expression" | "break_expression" | "continue_expression" => true,
        "block" | "block_expression" | "labeled_statement" => named_children(n).last().is_some_and(|l| exits(*l, src)),
        "expression_statement" => n.named_child(0).is_some_and(|x| exits(x, src)),
        "builtin_function" => text(n, src).starts_with("@panic"),
        _ => {
            let t = text(n, src).trim();
            t == "unreachable" || t.starts_with("return") || t.starts_with("unreachable;")
        }
    }
}

/// The states for which `cond` may be true, and those for which it may be false. A condition
/// that does not test `target` allows every state either way.
fn sets(cond: Node, target: &str, e: &Enum, all: &States, src: &str) -> (States, States) {
    let unknown = || (all.clone(), all.clone());
    match cond.kind() {
        "parenthesized_expression" => cond.named_child(0).map(|c| sets(c, target, e, all, src)).unwrap_or_else(unknown),
        // `!(a)` parses as an error union type whose `ok` part is the operand.
        "error_union_type" if text(cond, src).starts_with('!') => match cond.child_by_field_name("ok") {
            Some(c) => {
                let (t, f) = sets(c, target, e, all, src);
                (f, t)
            }
            None => unknown(),
        },
        "unary_expression" | "prefix_expression" if text(cond, src).starts_with('!') => match cond.named_child(0) {
            Some(c) => {
                let (t, f) = sets(c, target, e, all, src);
                (f, t)
            }
            None => unknown(),
        },
        "binary_expression" => {
            let (Some(l), Some(r)) = (cond.child_by_field_name("left"), cond.child_by_field_name("right")) else { return unknown() };
            match src[l.end_byte()..r.start_byte()].trim() {
                op @ ("==" | "!=") => {
                    let state = if text(l, src) == target {
                        tag(r, e, src)
                    } else if text(r, src) == target {
                        tag(l, e, src)
                    } else {
                        None
                    };
                    let Some(s) = state else { return unknown() };
                    let one = BTreeSet::from([s.clone()]);
                    let rest: States = all.iter().filter(|x| **x != s).cloned().collect();
                    if op == "==" { (one, rest) } else { (rest, one) }
                }
                "and" => {
                    let ((ta, fa), (tb, fb)) = (sets(l, target, e, all, src), sets(r, target, e, all, src));
                    (&ta & &tb, &fa | &fb)
                }
                "or" => {
                    let ((ta, fa), (tb, fb)) = (sets(l, target, e, all, src), sets(r, target, e, all, src));
                    (&ta | &tb, &fa & &fb)
                }
                _ => unknown(),
            }
        }
        _ => unknown(),
    }
}

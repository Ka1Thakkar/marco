//! Collecting writes of state values and the guards around them.

use std::collections::{BTreeMap, BTreeSet};

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use crate::domains::{convex_union_values, enclosing_table};
use crate::model::{Domain, Guard, Transition};
use crate::recognize::{Facts, Store, WriteContext};
use crate::source::SourceFile;
use crate::syntax::{children, is_function, loc, named_children, one_line, property_name, state_value, string_value, text, unwrap_expr, walk};

/// The set of literal values an expression can evaluate to, or None if dynamic.
pub(crate) fn eval_values(node: Node, file: &SourceFile, depth: usize) -> Option<BTreeSet<String>> {
    let src = file.text.as_str();
    let node = unwrap_expr(node);
    match node.kind() {
        "string" | "member_expression" => Some(BTreeSet::from([state_value(node, src)?])),
        "ternary_expression" => {
            let mut a = eval_values(node.child_by_field_name("consequence")?, file, depth)?;
            a.extend(eval_values(node.child_by_field_name("alternative")?, file, depth)?);
            Some(a)
        }
        // `state()` where `const state = () => cond ? "idle" : "off"` lives in the same file.
        "call_expression" if depth < 3 => {
            let callee = crate::syntax::callee(node)?;
            if callee.kind() != "identifier" {
                return None;
            }
            let body = find_local_function_body(file, text(callee, src))?;
            eval_function_body(body, file, depth + 1)
        }
        _ => None,
    }
}

pub(crate) fn find_local_function_body<'t>(file: &'t SourceFile, name: &str) -> Option<Node<'t>> {
    file.function_body(name)
}

pub(crate) fn eval_function_body(body: Node, file: &SourceFile, depth: usize) -> Option<BTreeSet<String>> {
    if body.kind() != "statement_block" {
        return eval_values(body, file, depth);
    }
    let mut out = BTreeSet::new();
    let mut ok = true;
    let mut any = false;
    walk(body, &mut |n| {
        if n.kind() == "return_statement" {
            any = true;
            match n.named_child(0).and_then(|e| eval_values(e, file, depth)) {
                Some(v) => out.extend(v),
                None => ok = false,
            }
        }
    });
    (ok && any).then_some(out)
}

/// True when the object literal is a variable's initial value (`let s: T = { ... }`).
pub(crate) fn is_initializer(node: Node) -> bool {
    let mut cur = node.parent();
    while let Some(n) = cur {
        match n.kind() {
            "object" | "pair" | "parenthesized_expression" | "as_expression" | "satisfies_expression" => cur = n.parent(),
            "variable_declarator" => return true,
            _ => return false,
        }
    }
    false
}

/// True when the object literal holding this write is a value the function builds
/// and hands back: returned (directly, from an arrow body, or as a ternary branch),
/// or assigned to a local declared in the same function (`let change: T; change =
/// cond ? { ... } : { ... }`). An object passed to a call is not: the callee may
/// store it over an earlier value (`setStatus(id, { type: "busy" })`).
fn is_built_value(write_node: Node, src: &str) -> bool {
    let Some(mut cur) = write_node.parent().filter(|o| o.kind() == "object") else { return false };
    while let Some(parent) = cur.parent() {
        match parent.kind() {
            "parenthesized_expression" | "as_expression" | "satisfies_expression" => cur = parent,
            "ternary_expression" if parent.child_by_field_name("condition").map(|c| c.id()) != Some(cur.id()) => cur = parent,
            "return_statement" => return true,
            "arrow_function" => return parent.child_by_field_name("body").map(|b| b.id()) == Some(cur.id()),
            "assignment_expression" => {
                let Some(left) = parent.child_by_field_name("left").filter(|l| l.kind() == "identifier") else { return false };
                return parent.child_by_field_name("right").map(|r| r.id()) == Some(cur.id()) && declared_in_function(parent, text(left, src), src);
            }
            _ => return false,
        }
    }
    false
}

/// True when `name` is declared by a `let`/`var`/`const` in the function that holds `at`,
/// outside any nested function.
fn declared_in_function(at: Node, name: &str, src: &str) -> bool {
    let mut f = at.parent();
    while let Some(x) = f.filter(|x| !is_function_kind(x.kind())) {
        f = x.parent();
    }
    let Some(body) = f.and_then(|f| f.child_by_field_name("body")) else { return false };
    let mut found = false;
    walk_skipping_functions(body, &mut |n| {
        if n.kind() == "variable_declarator" && n.child_by_field_name("name").is_some_and(|v| v.kind() == "identifier" && text(v, src) == name) {
            found = true;
        }
    });
    found
}

fn walk_skipping_functions<'t>(node: Node<'t>, f: &mut impl FnMut(Node<'t>)) {
    f(node);
    for c in children(node) {
        if !is_function_kind(c.kind()) {
            walk_skipping_functions(c, f);
        }
    }
}

/// True when a call is given a function anywhere in its arguments.
fn wraps_function(call: Node) -> bool {
    fn any(n: Node) -> bool {
        is_function(n) || n.kind() == "method_definition" || named_children(n).into_iter().any(any)
    }
    call.child_by_field_name("arguments").is_some_and(any)
}

/// A readable name for the code that performs a write: the chain of named
/// enclosing functions, with entry points named by recognizers
/// (`mutation:setStatus`, `fetchBooks.pending`) in place of anonymous code.
pub(crate) fn trigger_name(node: Node, src: &str, entries: &BTreeMap<(usize, usize), String>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = node.parent();
    while let Some(n) = cur {
        if let Some(entry) = entries.get(&(n.start_byte(), n.end_byte())) {
            // `const setStatus = mutation(...)`: the entry `mutation:setStatus` replaces the plain name.
            let short = entry.rsplit(':').next().unwrap_or(entry);
            if parts.last().map(|p| p == short).unwrap_or(false) {
                parts.pop();
            }
            if parts.last() != Some(entry) {
                parts.push(entry.clone());
            }
            cur = n.parent();
            continue;
        }
        let name = match n.kind() {
            "function_declaration" | "method_definition" | "generator_function_declaration" => {
                n.child_by_field_name("name").map(|x| text(x, src).to_string())
            }
            "variable_declarator" => {
                // `const add = mutation({ handler })` and `const useStore = create((set) => ...)`
                // wrap a function; `const books = useQuery(...)` names a value.
                let value = n.child_by_field_name("value").map(unwrap_expr);
                let is_fn = value.is_some_and(|v| is_function(v) || (v.kind() == "call_expression" && wraps_function(v)));
                if is_fn { n.child_by_field_name("name").filter(|x| x.kind() == "identifier").map(|x| text(x, src).to_string()) } else { None }
            }
            "pair" => {
                let is_fn = n.child_by_field_name("value").map(is_function).unwrap_or(false);
                if is_fn { n.child_by_field_name("key").map(|k| property_name(k, src)) } else { None }
            }
            _ => None,
        };
        if let Some(name) = name
            && parts.last() != Some(&name)
        {
            parts.push(name);
        }
        cur = n.parent();
    }
    if parts.is_empty() {
        return "(module scope)".into();
    }
    parts.reverse();
    parts.join(" > ")
}

/// Facts a condition gives about the state field when it holds.
#[derive(Default, Debug, Clone)]
pub(crate) struct Constraint {
    /// Allowed prior values; None means unconstrained.
    pub(crate) allowed: Option<BTreeSet<String>>,
    /// The condition compares the field with a dynamic value (e.g. `book.status === args.status`):
    /// Some(true) when they are equal under the assumption, Some(false) when they differ.
    dynamic_eq: Option<bool>,
}

/// What `cond` (assumed true when `positive`) says about `<x>.<field>`.
pub(crate) fn constraint_from(cond: Node, field: &str, positive: bool, domain: &[String], src: &str) -> Constraint {
    let cond = unwrap_expr(cond);
    let all: BTreeSet<String> = domain.iter().cloned().collect();
    match cond.kind() {
        "unary_expression" if text(cond.child_by_field_name("operator").unwrap_or(cond), src) == "!" => match cond.child_by_field_name("argument") {
            Some(arg) => constraint_from(arg, field, !positive, domain, src),
            None => Constraint::default(),
        },
        "binary_expression" => {
            let op = cond.child_by_field_name("operator").map(|o| text(o, src)).unwrap_or("");
            let (Some(l), Some(r)) = (cond.child_by_field_name("left"), cond.child_by_field_name("right")) else {
                return Constraint::default();
            };
            match op {
                "&&" | "||" => {
                    let a = constraint_from(l, field, positive, domain, src);
                    let b = constraint_from(r, field, positive, domain, src);
                    // (A && B) true, or !(A || B) true: both hold, so intersect.
                    let both = (op == "&&") == positive;
                    let allowed = match (a.allowed, b.allowed) {
                        (Some(x), Some(y)) => Some(if both { &x & &y } else { &x | &y }),
                        (Some(x), None) | (None, Some(x)) => {
                            if both {
                                Some(x)
                            } else {
                                None
                            }
                        }
                        (None, None) => None,
                    };
                    Constraint { allowed, dynamic_eq: if both { a.dynamic_eq.or(b.dynamic_eq) } else { None } }
                }
                "===" | "==" | "!==" | "!=" => {
                    let eq = matches!(op, "===" | "==") == positive;
                    let is_field = |n: Node| {
                        let n = unwrap_expr(n);
                        n.kind() == "member_expression" && n.child_by_field_name("property").map(|p| text(p, src)) == Some(field)
                    };
                    let other = if is_field(l) {
                        r
                    } else if is_field(r) {
                        l
                    } else {
                        return Constraint::default();
                    };
                    match state_value(other, src) {
                        Some(v) if all.contains(&v) => {
                            let allowed = if eq { BTreeSet::from([v]) } else { all.iter().filter(|x| **x != v).cloned().collect() };
                            Constraint { allowed: Some(allowed), dynamic_eq: None }
                        }
                        Some(_) => Constraint::default(),
                        None => Constraint { allowed: None, dynamic_eq: Some(eq) },
                    }
                }
                _ => Constraint::default(),
            }
        }
        _ => Constraint::default(),
    }
}

/// True if a statement always leaves the function (return/throw, or a block ending in one).
pub(crate) fn exits(stmt: Node) -> bool {
    match stmt.kind() {
        "return_statement" | "throw_statement" => true,
        "statement_block" => named_children(stmt).last().map(|n| exits(*n)).unwrap_or(false),
        "expression_statement" => false,
        _ => false,
    }
}

/// Conditions that must hold for `node` to run, from enclosing `if`/ternary
/// branches and earlier `if (...) return/throw` statements, up to the function.
pub(crate) fn dominating_conditions<'t>(node: Node<'t>) -> Vec<(Node<'t>, bool)> {
    let mut out = Vec::new();
    let mut child = node;
    let mut cur = node.parent();
    while let Some(n) = cur {
        if is_function(n) {
            break;
        }
        match n.kind() {
            "if_statement" => {
                if let Some(cond) = n.child_by_field_name("condition") {
                    if n.child_by_field_name("consequence").map(|c| c.id()) == Some(child.id()) {
                        out.push((cond, true));
                    } else if n.child_by_field_name("alternative").map(|c| c.id()) == Some(child.id()) {
                        out.push((cond, false));
                    }
                }
            }
            "ternary_expression" => {
                if let Some(cond) = n.child_by_field_name("condition") {
                    if n.child_by_field_name("consequence").map(|c| c.id()) == Some(child.id()) {
                        out.push((cond, true));
                    } else if n.child_by_field_name("alternative").map(|c| c.id()) == Some(child.id()) {
                        out.push((cond, false));
                    }
                }
            }
            "statement_block" | "program" | "switch_body" => {
                for sib in children(n) {
                    if sib.id() == child.id() {
                        break;
                    }
                    if sib.kind() == "if_statement"
                        && sib.child_by_field_name("alternative").is_none()
                        && sib.child_by_field_name("consequence").map(exits).unwrap_or(false)
                        && let Some(cond) = sib.child_by_field_name("condition")
                    {
                        out.push((cond, false));
                    }
                }
            }
            _ => {}
        }
        child = n;
        cur = n.parent();
    }
    out
}

/// The entity a repository variable is named for: `draftOrderRepo` and
/// `this.draftOrderRepository_` hold `DraftOrder` records. Other names pass through.
fn repository_entity(name: &str) -> &str {
    let trimmed = name.trim_end_matches('_');
    let lower = trimmed.to_ascii_lowercase();
    for suffix in ["repository", "repo"] {
        if lower.ends_with(suffix) && lower.len() > suffix.len() {
            return &trimmed[..trimmed.len() - suffix.len()];
        }
    }
    name
}

/// The table a database write targets: the `table` capture (`insert("books", ...)`),
/// or for `patch(x._id, ...)` the table `x` was loaded from in the same function.
pub(crate) fn context_table(ctx: &WriteContext, file: &SourceFile, files: &[SourceFile]) -> Option<String> {
    let src = file.text.as_str();
    let root = file.tree_root();
    if let Some((a, b)) = ctx.table {
        // A string (`ctx.db.insert("books", ...)`), a client property (`prisma.book.update`)
        // or a repository named for its entity (`orderRepo`, `this.orderRepository_`).
        let node = unwrap_expr(root.descendant_for_byte_range(a, b)?);
        let node = if node.kind() == "member_expression" { node.child_by_field_name("property")? } else { node };
        return string_value(node, src)
            .or_else(|| matches!(node.kind(), "identifier" | "property_identifier").then(|| repository_entity(text(node, src)).to_string()));
    }
    let (a, b) = ctx.target?;
    let first = unwrap_expr(root.descendant_for_byte_range(a, b)?);
    let var = if first.kind() == "member_expression" {
        first.child_by_field_name("object").filter(|o| o.kind() == "identifier").map(|o| text(o, src))?
    } else if first.kind() == "identifier" {
        text(first, src)
    } else {
        return None;
    };
    // Find `const <var> = await ctx.db.query("table")...` in an enclosing function.
    let mut scope = first.parent();
    while let Some(n) = scope {
        if is_function(n) {
            // `patch(current._id, ..)` with `current: Doc<"notes">` or
            // `DocumentByName<DataModel, "notes">` as a parameter. Only `_id` is the document's own;
            // another field may hold an id of any table.
            let own_id = first.kind() == "member_expression" && first.child_by_field_name("property").is_some_and(|p| text(p, src) == "_id");
            if let Some(params) = n.child_by_field_name("parameters").filter(|_| own_id) {
                for p in named_children(params) {
                    if p.child_by_field_name("pattern").is_some_and(|x| text(x, src) == var)
                        && let Some(t) = p.child_by_field_name("type").and_then(|t| document_table(t, src))
                    {
                        return Some(t);
                    }
                }
            }
            let mut table = None;
            walk(n, &mut |d| {
                if table.is_none()
                    && d.kind() == "variable_declarator"
                    && d.child_by_field_name("name").map(|x| text(x, src)) == Some(var)
                    && let Some(v) = d.child_by_field_name("value")
                {
                    // `const book = await ctx.db.get(args.id)` with `id: v.id("books")`.
                    let mut get_arg = None;
                    walk(v, &mut |c| {
                        if get_arg.is_none()
                            && c.kind() == "call_expression"
                            && crate::syntax::callee(c).map(|f| text(f, src).ends_with("db.get")).unwrap_or(false)
                        {
                            get_arg = c.child_by_field_name("arguments").and_then(|a| a.named_child(0));
                        }
                    });
                    if let Some(arg) = get_arg
                        && let Some((validator, vsrc)) = convex_arg_validator(arg, src, files)
                    {
                        table = convex_id_table(validator, vsrc);
                        if table.is_some() {
                            return;
                        }
                    }
                    let t = text(v, src);
                    if let Some(i) = t.find(".query(") {
                        let rest = &t[i + 7..];
                        let rest = rest.trim_start();
                        if let Some(q) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') {
                            table = rest[1..].split(q).next().map(|x| x.to_string());
                        }
                    }
                }
            });
            if table.is_some() {
                return table;
            }
        }
        scope = n.parent();
    }
    None
}

/// The table a Convex document type names: `Doc<"notes">`, `DocumentByName<DataModel, "notes">`,
/// or either of them with `| null` or `| undefined`. Nothing else: not a type that merely contains one.
fn document_table(t: Node, src: &str) -> Option<String> {
    match t.kind() {
        "type_annotation" | "parenthesized_type" => document_table(t.named_child(0)?, src),
        "union_type" => {
            let mut table = None;
            for c in named_children(t) {
                let empty = matches!(text(c, src), "null" | "undefined");
                match document_table(c, src) {
                    Some(x) if table.is_none() => table = Some(x),
                    None if empty => {}
                    _ => return None,
                }
            }
            table
        }
        "generic_type" => {
            let name = text(t.child_by_field_name("name")?, src);
            if !matches!(name, "Doc" | "DocumentByName") {
                return None;
            }
            let arg = named_children(t.child_by_field_name("type_arguments")?).pop()?;
            let quoted = text(arg, src);
            let q = quoted.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            quoted.strip_prefix(q)?.strip_suffix(q).filter(|x| !x.is_empty()).map(str::to_string)
        }
        _ => None,
    }
}

/// For a dynamic value `args.<f>`, the validator of `<f>` in the enclosing
/// Convex function's `args: { ... }`: a named domain or inline literal values.
pub(crate) enum ArgType {
    Named(String),
    Values(BTreeSet<String>),
}

/// The `args: { ... }` object of the Convex function enclosing `node`. Follows an
/// identifier (`args: setBookReadingStatusArgs`) to its declaration in any file.
pub(crate) fn convex_args_object<'t>(node: Node<'t>, src: &str, files: &'t [SourceFile]) -> Option<(Node<'t>, &'t str)> {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if n.kind() == "call_expression" {
            let callee = crate::syntax::callee(n).map(|f| text(f, src)).unwrap_or("");
            if CONVEX_FUNCTIONS.contains(&callee) {
                let config = unwrap_expr(n.child_by_field_name("arguments")?.named_child(0)?);
                for pair in named_children(config) {
                    if pair.kind() != "pair" || pair.child_by_field_name("key").map(|k| property_name(k, src)).as_deref() != Some("args") {
                        continue;
                    }
                    let value = unwrap_expr(pair.child_by_field_name("value")?);
                    if value.kind() == "object" {
                        // `src` belongs to the file of `node`; find that file to return a 't str.
                        let file = files.iter().find(|f| std::ptr::eq(f.text.as_str(), src))?;
                        return Some((value, file.text.as_str()));
                    }
                    if value.kind() == "identifier" {
                        let name = text(value, src);
                        // Only a file whose text holds the name can declare it.
                        for f in files.iter().filter(|f| f.text.contains(name)) {
                            let found = f.declarations(name).find_map(|d| {
                                let value = d.child_by_field_name("value").filter(|_| d.kind() == "variable_declarator").map(unwrap_expr)?;
                                (value.kind() == "object").then_some(value)
                            });
                            if let Some(obj) = found {
                                return Some((obj, f.text.as_str()));
                            }
                        }
                    }
                    return None;
                }
                return None;
            }
        }
        cur = n.parent();
    }
    None
}

const CONVEX_FUNCTIONS: [&str; 6] = ["mutation", "internalMutation", "action", "internalAction", "query", "internalQuery"];

/// The validator node for `args.<field>`, if `value` is that member expression.
pub(crate) fn convex_arg_validator<'t>(value: Node<'t>, src: &str, files: &'t [SourceFile]) -> Option<(Node<'t>, &'t str)> {
    let value = unwrap_expr(value);
    if value.kind() != "member_expression" || value.child_by_field_name("object").map(|o| text(o, src)) != Some("args") {
        return None;
    }
    let field = text(value.child_by_field_name("property")?, src);
    let (obj, osrc) = convex_args_object(value, src, files)?;
    for fp in named_children(obj) {
        if fp.kind() == "pair" && fp.child_by_field_name("key").map(|k| property_name(k, osrc)).as_deref() == Some(field) {
            return Some((unwrap_expr(fp.child_by_field_name("value")?), osrc));
        }
    }
    None
}

pub(crate) fn convex_arg_type(value: Node, src: &str, files: &[SourceFile]) -> Option<ArgType> {
    let (v, vsrc) = convex_arg_validator(value, src, files)?;
    if v.kind() == "identifier" {
        return Some(ArgType::Named(text(v, vsrc).to_string()));
    }
    convex_union_values(v, vsrc).map(|vals| ArgType::Values(vals.into_iter().collect()))
}

/// `args.origin ?? "reader"`: the argument's validator values with the literal fallback.
fn fallback_arg_type(value: Node, file: &SourceFile, files: &[SourceFile]) -> Option<ArgType> {
    let src = file.text.as_str();
    let v = unwrap_expr(value);
    if v.kind() != "binary_expression" || !matches!(v.child_by_field_name("operator").map(|o| text(o, src)), Some("??" | "||")) {
        return None;
    }
    let fallback = eval_values(v.child_by_field_name("right")?, file, 0)?;
    let or = v.child_by_field_name("operator").is_some_and(|o| text(o, src) == "||");
    match convex_arg_type(v.child_by_field_name("left")?, src, files)? {
        ArgType::Values(mut values) => {
            // `||` replaces a falsy value; `??` keeps it.
            if or {
                values.remove("");
            }
            values.extend(fallback);
            Some(ArgType::Values(values))
        }
        named => Some(named),
    }
}

/// `v.id("books")` -> "books".
pub(crate) fn convex_id_table(v: Node, src: &str) -> Option<String> {
    let v = unwrap_expr(v);
    if v.kind() == "call_expression" && crate::syntax::callee(v).map(|f| text(f, src)) == Some("v.id") {
        return string_value(v.child_by_field_name("arguments")?.named_child(0)?, src);
    }
    None
}

/// The recognizer write context whose document is the object holding `write_node`.
fn context_for<'a>(write_node: Node, file_idx: usize, facts: &'a Facts) -> Option<&'a WriteContext> {
    if !matches!(write_node.kind(), "pair" | "shorthand_property_identifier") {
        return None;
    }
    // The object, or the same object wrapped in parentheses, `as`, or as a branch
    // of a ternary (`data: on ? { status: "a" } : { status: "b" }`).
    // An object inside an array or another object is a different value, not the document.
    let mut cur = write_node.parent();
    while let Some(n) =
        cur.filter(|n| matches!(n.kind(), "object" | "parenthesized_expression" | "as_expression" | "satisfies_expression" | "ternary_expression"))
    {
        if let Some(ctx) = facts.write_context(file_idx, (n.start_byte(), n.end_byte())) {
            return Some(ctx);
        }
        if n.kind() == "object" && n.id() != write_node.parent().map(|p| p.id()).unwrap_or(0) {
            return None;
        }
        cur = n.parent();
    }
    None
}

/// The states a recognizer's filter allows for `field`: the `where` pair next to
/// the written document, holding `field: v`, `{ equals: v }`, `{ in: [...] }`,
/// `{ not: v }` or `{ notIn: [...] }`. Returns the filter pair and the states.
fn filter_states<'t>(write: Node<'t>, ctx: &WriteContext, field: &str, domain: &[String], src: &str) -> Option<(Node<'t>, BTreeSet<String>)> {
    let key = ctx.filter.as_deref()?;
    // Up from the written pair to the pair that holds the document, then its object.
    let mut cur = write.parent()?;
    while cur.kind() != "pair" {
        cur = cur.parent()?;
    }
    let args = cur.parent().filter(|o| o.kind() == "object")?;
    let filter = named_children(args)
        .into_iter()
        .find(|p| p.kind() == "pair" && p.child_by_field_name("key").is_some_and(|k| property_name(k, src) == key))?;
    let object = unwrap_expr(filter.child_by_field_name("value")?);
    if object.kind() != "object" {
        return None;
    }
    let pair = named_children(object)
        .into_iter()
        .find(|p| p.kind() == "pair" && p.child_by_field_name("key").is_some_and(|k| property_name(k, src) == field))?;
    let all: BTreeSet<String> = domain.iter().cloned().collect();
    let list = |n: Node| -> Option<BTreeSet<String>> {
        let n = unwrap_expr(n);
        if n.kind() != "array" {
            return None;
        }
        named_children(n).into_iter().map(|v| state_value(v, src)).collect()
    };
    let value = unwrap_expr(pair.child_by_field_name("value")?);
    let set = if let Some(v) = state_value(value, src) {
        BTreeSet::from([v])
    } else if value.kind() == "object" {
        let mut set = all.clone();
        for op in named_children(value).into_iter().filter(|p| p.kind() == "pair") {
            let (Some(k), Some(v)) = (op.child_by_field_name("key"), op.child_by_field_name("value")) else { return None };
            let narrowed = match property_name(k, src).as_str() {
                "equals" => BTreeSet::from([state_value(v, src)?]),
                "in" => list(v)?,
                "not" => all.iter().filter(|x| Some(x.as_str()) != state_value(v, src).as_deref()).cloned().collect(),
                "notIn" => &all - &list(v)?,
                _ => return None,
            };
            set = &set & &narrowed;
        }
        set
    } else {
        return None;
    };
    (set.is_subset(&all) && set.len() < all.len()).then_some((pair, set))
}

/// Classify a write: by the recognizer context when there is one, else by syntax.
/// `owners` are the types or tables that hold the field.
fn write_kind(write_node: Node, ctx: Option<&WriteContext>, src: &str, owners: &[String]) -> WriteKind {
    if let Some(ctx) = ctx {
        return ctx.kind;
    }
    if write_node.kind() == "assignment_expression" {
        return WriteKind::Update;
    }
    let Some(obj) = write_node.parent() else { return WriteKind::Produce };
    // `{ ...status, state: "syncing" }` copies the old value and changes one field.
    // Only when the spread looks like the same kind of value (`...status` for
    // `SyncStatus`), not a bag of defaults such as `...EMPTY_COUNTS`, and only
    // when the spread comes first so the field overrides the old value.
    let siblings = named_children(obj);
    let pos = siblings.iter().position(|c| c.id() == write_node.id()).unwrap_or(0);
    let same_kind_spread = siblings[..pos].iter().any(|c| {
        if c.kind() != "spread_element" {
            return false;
        }
        let Some(inner) = c.named_child(0) else { return false };
        let name = text(inner, src).rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        !name.is_empty()
            && owners.iter().any(|o| {
                let o = o.to_ascii_lowercase();
                o.contains(&name) || (name.len() > 3 && name.contains(&o))
            })
    });
    if same_kind_spread {
        return WriteKind::Update;
    }
    if is_initializer(write_node) {
        return WriteKind::Create;
    }
    WriteKind::Produce
}

/// One write of a field, before it is attributed to domains.
struct RawWrite<'t> {
    node: Node<'t>,
    field: String,
    value: Node<'t>,
    /// Conditions of the ternary branches this value sits in, when they test the
    /// state itself (`status: s === "paid" ? "refunded" : "cancelled"`).
    branch: Vec<(Node<'t>, bool)>,
    /// For a React state variable: the component that owns it. The write then
    /// belongs to that one holder, and its kind is known.
    holder: Option<(String, WriteKind)>,
}

/// True when `cond` reads `<x>.<field>`.
fn mentions_field(cond: Node, field: &str, src: &str) -> bool {
    let mut found = false;
    walk(cond, &mut |n| {
        if n.kind() == "member_expression" && n.child_by_field_name("property").map(|p| text(p, src)) == Some(field) {
            found = true;
        }
    });
    found
}

/// Split a value into its ternary branches while the condition tests the state,
/// so each branch gets its own prior states.
fn split_branches<'t>(value: Node<'t>, field: &str, src: &str, branch: Vec<(Node<'t>, bool)>, out: &mut Vec<(Node<'t>, Vec<(Node<'t>, bool)>)>) {
    let v = unwrap_expr(value);
    if v.kind() == "ternary_expression"
        && let (Some(c), Some(yes), Some(no)) =
            (v.child_by_field_name("condition"), v.child_by_field_name("consequence"), v.child_by_field_name("alternative"))
        && mentions_field(c, field, src)
    {
        let mut b = branch.clone();
        b.push((c, true));
        split_branches(yes, field, src, b, out);
        let mut b = branch;
        b.push((c, false));
        split_branches(no, field, src, b, out);
        return;
    }
    out.push((value, branch));
}

/// A write attributed to a domain, with what it writes.
struct Attributed<'t> {
    raw: usize,
    domain: usize,
    to: Vec<String>,
    kind: WriteKind,
    basis: Basis,
    node: Node<'t>,
}

/// How a write was matched to its machine. This, not whether the prior state is
/// known, sets the transition's confidence.
#[derive(Debug, Clone)]
pub(crate) enum Basis {
    /// No other machine has this field with these values.
    Only,
    /// The TypeScript compiler resolves this property to the owner declaration.
    Type(String),
    /// A type written next to the value names this machine's owner.
    DeclaredType(String),
    /// Several machines fit; this one is declared in the same file.
    SameFile,
    /// Several machines fit; this file imports this one's owner.
    Imported(String),
    /// Several machines fit; this one is declared in the same folder.
    SameFolder,
    /// Several machines still fit; the write is listed under each.
    Ambiguous(Vec<String>),
}

impl Basis {
    pub(crate) fn confidence(&self) -> Confidence {
        match self {
            Basis::Type(_) => Confidence::High,
            Basis::Ambiguous(_) => Confidence::Low,
            Basis::Only | Basis::DeclaredType(_) => Confidence::High,
            Basis::SameFile | Basis::Imported(_) | Basis::SameFolder => Confidence::Medium,
        }
    }

    pub(crate) fn reason(&self) -> String {
        match self {
            Basis::Type(owner) => format!("TypeScript types this value as {owner}"),
            Basis::Only => "the only state machine with this field and value".to_string(),
            Basis::DeclaredType(t) => format!("the value is declared as {t}"),
            Basis::SameFile => "other machines also fit; this one is declared in the same file".to_string(),
            Basis::Imported(t) => format!("other machines also fit; this file imports {t}"),
            Basis::SameFolder => "other machines also fit; this one is declared in the same folder".to_string(),
            Basis::Ambiguous(names) => format!("could belong to any of {}", names.join(", ")),
        }
    }
}

/// What is known about where a write or read of `field` happens.
pub(crate) struct Evidence<'a> {
    pub file: &'a SourceFile,
    pub field: &'a str,
    pub imports: &'a BTreeSet<String>,
    /// The type tier resolves the property to this holder.
    pub typed: &'a dyn Fn(&crate::model::Holder) -> bool,
    /// Type names written next to the value.
    pub declared: Option<BTreeSet<String>>,
}

/// Several domains can allow the same value (`Opening.state` and
/// `UpdateStatus.state` both allow "failed"). Narrow with the strongest
/// evidence first: compiler types, a type written next to the value, then the
/// same file, an import of the owner, the same folder.
pub(crate) fn narrow(domains: &[Domain], mut candidates: Vec<usize>, e: &Evidence) -> (Vec<usize>, Basis) {
    let owns = |di: usize, f: &dyn Fn(&crate::model::Holder) -> bool| domains[di].holders.iter().any(|h| h.field == e.field && f(h));
    let owner = |c: &[usize], f: &dyn Fn(&crate::model::Holder) -> bool| {
        domains[c[0]].holders.iter().find(|h| h.field == e.field && f(h)).map(|h| h.owner.clone()).unwrap_or_default()
    };
    let typed: Vec<usize> = candidates.iter().copied().filter(|&di| owns(di, e.typed)).collect();
    if typed.len() > 1 {
        let names = typed.iter().map(|&di| domains[di].name.clone()).collect();
        return (typed, Basis::Ambiguous(names));
    }
    if let [_] = typed[..] {
        let o = owner(&typed, e.typed);
        return (typed, Basis::Type(o));
    }
    let mut basis = Basis::Only;
    if candidates.len() > 1
        && let Some(names) = &e.declared
    {
        let in_names = |h: &crate::model::Holder| names.contains(&h.owner);
        let typed: Vec<usize> = candidates.iter().copied().filter(|&di| owns(di, &in_names)).collect();
        if !typed.is_empty() {
            basis = Basis::DeclaredType(owner(&typed, &in_names));
            candidates = typed;
        }
    }
    let local = |h: &crate::model::Holder| h.location.file == e.file.rel;
    let imported = |h: &crate::model::Holder| e.imports.contains(&h.owner);
    let near = |h: &crate::model::Holder| folder(&h.location.file) == folder(&e.file.rel);
    for (test, kind) in [(&local as &dyn Fn(&crate::model::Holder) -> bool, 0), (&imported, 1), (&near, 2)] {
        if candidates.len() < 2 {
            break;
        }
        let kept: Vec<usize> = candidates.iter().copied().filter(|&di| owns(di, test)).collect();
        if !kept.is_empty() {
            basis = match kind {
                0 => Basis::SameFile,
                1 => Basis::Imported(owner(&kept, test)),
                _ => Basis::SameFolder,
            };
            candidates = kept;
        }
    }
    if candidates.len() > 1 {
        basis = Basis::Ambiguous(candidates.iter().map(|&di| domains[di].name.clone()).collect());
    }
    (candidates, basis)
}

/// Names a file imports: `import { Book as B } from "./x"` gives `Book` and `B`.
pub(crate) fn imported_names(file: &SourceFile) -> BTreeSet<String> {
    let src = file.text.as_str();
    let mut out = BTreeSet::new();
    walk(file.tree_root(), &mut |n| {
        if n.kind() == "import_statement" || n.kind() == "import_clause" {
            walk(n, &mut |m| {
                if matches!(m.kind(), "identifier" | "type_identifier") {
                    out.insert(text(m, src).to_string());
                }
            });
        }
    });
    out
}

fn folder(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

/// A property in an object literal: `status: x` or the shorthand `{ status }`.
fn is_property(n: Node) -> bool {
    matches!(n.kind(), "pair" | "shorthand_property_identifier")
}

/// The initializer of the `const name = ..` that `at` sees: declared earlier in a block around
/// it, the innermost first, within its function.
fn const_init<'t>(at: Node<'t>, name: &str, src: &str) -> Option<Node<'t>> {
    let mut cur = at.parent();
    while let Some(n) = cur {
        if matches!(n.kind(), "statement_block" | "program") {
            let declared = children(n)
                .into_iter()
                .filter(|c| c.kind() == "lexical_declaration" && c.end_byte() <= at.start_byte())
                .flat_map(|c| named_children(c).into_iter().filter(|d| d.kind() == "variable_declarator").map(move |d| (c, d)))
                .rfind(|(_, d)| d.child_by_field_name("name").is_some_and(|x| x.kind() == "identifier" && text(x, src) == name));
            if let Some((decl, d)) = declared {
                return text(decl, src).starts_with("const").then(|| d.child_by_field_name("value")).flatten();
            }
        }
        if is_function_kind(n.kind()) {
            return None;
        }
        cur = n.parent();
    }
    None
}

fn raw_writes<'t>(file: &'t SourceFile) -> Vec<RawWrite<'t>> {
    let src = file.text.as_str();
    let mut out = Vec::new();
    walk(file.tree_root(), &mut |node| {
        let (field, value) = match node.kind() {
            "pair" => {
                let (Some(k), Some(v)) = (node.child_by_field_name("key"), node.child_by_field_name("value")) else { return };
                if node.parent().map(|p| p.kind()) != Some("object") {
                    return;
                }
                (property_name(k, src), v)
            }
            // `{ role, updatedAt }`: the property is the local of that name.
            "shorthand_property_identifier" if node.parent().is_some_and(|p| p.kind() == "object") => {
                (text(node, src).to_string(), const_init(node, text(node, src), src).unwrap_or(node))
            }
            "assignment_expression" => {
                let (Some(l), Some(r)) = (node.child_by_field_name("left"), node.child_by_field_name("right")) else { return };
                if l.kind() != "member_expression" {
                    return;
                }
                let Some(p) = l.child_by_field_name("property") else { return };
                (text(p, src).to_string(), r)
            }
            _ => return,
        };
        if enclosing_table(node, src).is_some() {
            return; // schema definitions, not writes
        }
        let mut parts = Vec::new();
        split_branches(value, &field, src, Vec::new(), &mut parts);
        for (value, branch) in parts {
            out.push(RawWrite { node, field: field.clone(), value, branch, holder: None });
        }
    });
    // React state variables: the initial value, then each call of the setter
    // inside the owning component (`setStatus("error")`, `setStatus(() => "idle")`).
    walk(file.tree_root(), &mut |node| {
        let Some(state) = crate::domains::use_state(node, src) else { return };
        let mut push = |node: Node<'t>, value: Node<'t>, kind: WriteKind| {
            let mut parts = Vec::new();
            split_branches(value, &state.value, src, Vec::new(), &mut parts);
            for (value, branch) in parts {
                out.push(RawWrite { node, field: state.value.clone(), value, branch, holder: Some((state.owner.clone(), kind)) });
            }
        };
        if let Some(init) = state.init {
            push(state.declarator, init, WriteKind::Create);
        }
        walk(state.owner_node, &mut |call| {
            if call.kind() != "call_expression" || crate::syntax::callee(call).map(|f| text(f, src)) != Some(state.setter.as_str()) {
                return;
            }
            let Some(arg) = call.child_by_field_name("arguments").and_then(|a| a.named_child(0)) else { return };
            // An updater returns the new value: use its expression body.
            let arg = unwrap_expr(arg);
            let value =
                if arg.kind() == "arrow_function" { arg.child_by_field_name("body").filter(|b| b.kind() != "statement_block") } else { Some(arg) };
            if let Some(value) = value {
                push(call, value, WriteKind::Update);
            }
        });
    });
    out
}

/// Where a write sits unconditionally: the statement block and the index of the
/// statement that contains it, if nothing conditional lies in between.
fn unconditional_anchor(node: Node) -> Option<(usize, usize)> {
    let mut child = node;
    let mut cur = node.parent();
    while let Some(n) = cur {
        match n.kind() {
            "statement_block" | "program" => {
                let index = children(n).iter().position(|c| c.id() == child.id())?;
                return Some((n.id(), index));
            }
            "if_statement" | "ternary_expression" | "switch_statement" | "for_statement" | "for_in_statement" | "while_statement"
            | "do_statement" | "try_statement" | "catch_clause" | "binary_expression" => return None,
            k if is_function_kind(k) => return None,
            _ => {}
        }
        child = n;
        cur = n.parent();
    }
    None
}

/// `useEffect`, `React.useCallback`, ...: the callee's last name is `use` + a capital.
/// The type names written for the object literal that holds this write: the
/// enclosing function's return type when the object is returned (through
/// ternaries, parentheses and arrow bodies), a typed variable, or `as T` /
/// `satisfies T`. `Promise<UpdateStatus>` yields both `Promise` and `UpdateStatus`.
fn declared_types(write_node: Node, src: &str) -> Option<BTreeSet<String>> {
    let obj = write_node.parent().filter(|o| o.kind() == "object")?;
    let mut cur = obj;
    let annotation = loop {
        let parent = cur.parent()?;
        match parent.kind() {
            "parenthesized_expression" | "ternary_expression" => cur = parent,
            "as_expression" | "satisfies_expression" => break named_children(parent).into_iter().find(|c| c.id() != cur.id()),
            "variable_declarator" => break parent.child_by_field_name("type"),
            "return_statement" => {
                let mut f = parent.parent();
                while let Some(x) = f.filter(|x| !is_function(*x)) {
                    f = x.parent();
                }
                break f?.child_by_field_name("return_type");
            }
            "arrow_function" if parent.child_by_field_name("body").map(|b| b.id()) == Some(cur.id()) => {
                break parent.child_by_field_name("return_type");
            }
            _ => return None,
        }
    }?;
    let mut names = BTreeSet::new();
    walk(annotation, &mut |n| {
        if n.kind() == "type_identifier" {
            names.insert(text(n, src).to_string());
        }
    });
    (!names.is_empty()).then_some(names)
}

fn is_hook(callee: Node, src: &str) -> bool {
    let name = text(callee, src).rsplit('.').next().unwrap_or("");
    name.strip_prefix("use").and_then(|r| r.chars().next()).is_some_and(|c| c.is_ascii_uppercase())
}

fn is_function_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration" | "function_expression" | "function" | "arrow_function" | "method_definition" | "generator_function_declaration"
    )
}

/// The (block, index) positions on the way from `node` up to its function, also
/// crossing into the code around inline callbacks (`.then(() => ...)`, IIFEs),
/// which run after the statements before them.
fn enclosing_positions(node: Node, src: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut child = node;
    let mut cur = node.parent();
    while let Some(n) = cur {
        if matches!(n.kind(), "statement_block" | "program")
            && let Some(index) = children(n).iter().position(|c| c.id() == child.id())
        {
            out.push((n.id(), index));
        }
        if is_function_kind(n.kind()) {
            // Keep going only through callbacks used inline: an argument or an IIFE.
            let mut p = n.parent();
            while let Some(x) = p.filter(|x| x.kind() == "parenthesized_expression") {
                p = x.parent();
            }
            match p.map(|x| x.kind()) {
                Some("arguments") => {
                    // Hook callbacks (`useEffect(() => ...)`) run later, at a time of
                    // their own, not after the statements around the hook call.
                    let callee = p.and_then(|a| a.parent()).and_then(|c| crate::syntax::callee(c));
                    if callee.map(|c| is_hook(c, src)).unwrap_or(false) {
                        break;
                    }
                }
                Some("call_expression") => {}
                _ => break,
            }
        }
        child = n;
        cur = n.parent();
    }
    out
}

pub(crate) fn collect_writes(
    files: &[SourceFile],
    facts: &Facts,
    domains: &mut [Domain],
    types: &crate::types::TypeIndex,
    calls: &crate::callers::CallIndex,
) {
    for (file_idx, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        let entries = facts.entries_for(file_idx);
        let raws = raw_writes(file);
        let imports = imported_names(file);
        let mut attributed: Vec<Attributed> = Vec::new();

        for (ri, raw) in raws.iter().enumerate() {
            let values = eval_values(raw.value, file, 0);
            let ctx = context_for(raw.node, file_idx, facts);
            let database = ctx.map(|c| c.store == Store::Database).unwrap_or(false);
            let table = ctx.filter(|c| c.store == Store::Database).and_then(|c| context_table(c, file, files));
            let arg_type =
                if values.is_none() { convex_arg_type(raw.value, src, files).or_else(|| fallback_arg_type(raw.value, file, files)) } else { None };
            // Which domains this write could belong to, and the values it writes.
            let mut candidates: Vec<(usize, Vec<String>)> = Vec::new();
            for (di, d) in domains.iter().enumerate() {
                if d.explicit || !d.holders.iter().any(|h| h.field == raw.field) {
                    continue;
                }
                // A component's local state changes only through its setter, never
                // through an object elsewhere that happens to share the field.
                if raw.holder.is_none() && d.holders.iter().all(|h| h.local) {
                    continue;
                }
                // A state variable's writes belong only to its own holder.
                if let Some((owner, _)) = &raw.holder
                    && !d.holders.iter().any(|h| &h.owner == owner && h.field == raw.field)
                {
                    continue;
                }
                // A write to a known table only touches that table's holders. Database
                // writes otherwise belong to database domains, not to look-alike TS types;
                // an entity class whose fields are typed with a TS enum (TypeORM) is
                // the table itself, so its holders count.
                let holds = |t: &String| d.holders.iter().any(|h| h.owner.eq_ignore_ascii_case(t) && h.field == raw.field);
                if database && !d.realm.is_database() && !table.as_ref().is_some_and(holds) {
                    continue;
                }
                if d.realm.is_database() && table.as_ref().is_some_and(|t| !holds(t)) {
                    continue;
                }
                let domain_set: BTreeSet<String> = d.values.iter().cloned().collect();
                let to: Vec<String> = match &values {
                    Some(v) if v.is_subset(&domain_set) => v.iter().cloned().collect(),
                    Some(_) => continue,
                    // Dynamic values only count in a database write, and only when the
                    // table or the argument's validator ties them to this domain.
                    None if d.realm.is_database() && database => {
                        let by_arg = match &arg_type {
                            Some(ArgType::Named(n)) => *n == d.name,
                            Some(ArgType::Values(v)) => *v == domain_set,
                            None => false,
                        };
                        match &arg_type {
                            // A validator narrower than the column (`v.union(v.literal("reader"),
                            // v.literal("import"))`) gives the values the write can take.
                            Some(ArgType::Values(v)) if !v.is_empty() && v.is_subset(&domain_set) && *v != domain_set && table.is_some() => {
                                d.values.iter().filter(|x| v.contains(*x)).cloned().collect()
                            }
                            _ if by_arg || table.is_some() => vec!["*".into()],
                            _ => continue,
                        }
                    }
                    // A state variable's type fixes its values even when the expression is dynamic.
                    None if raw.holder.is_some() => vec!["*".into()],
                    None => continue,
                };
                if d.realm.is_database() && !database && is_property(raw.node) {
                    // A literal in an object that is not written to the database is a
                    // value shape, not a state change.
                    continue;
                }
                candidates.push((di, to));
            }
            // Several domains can allow the same value (`Opening.state` and
            // `UpdateStatus.state` both allow "failed"). Narrow with the strongest
            // evidence first: a type written next to the object (a function's return
            // type, a typed variable, `as` or `satisfies`), then the same file, an
            // import of the owner, the same folder. (SCIP types replace these guesses
            // when an index is available.)
            let evidence = Evidence {
                file,
                field: &raw.field,
                imports: &imports,
                typed: &|h| types.matches(file, raw.node, h, files),
                declared: match &raw.holder {
                    Some((owner, _)) => Some(BTreeSet::from([owner.clone()])),
                    None => declared_types(raw.node, src),
                },
            };
            let (chosen, basis) = narrow(domains, candidates.iter().map(|(di, _)| *di).collect(), &evidence);
            candidates.retain(|(di, _)| chosen.contains(di));
            // A literal in an object (`{ status: "running" }`) matched only because no
            // other machine has that field and value: keep it only when this file can
            // see the machine (declares it, imports its type, or sits beside it).
            // Unrelated objects in other parts of the code share field names freely.
            if matches!(basis, Basis::Only) && is_property(raw.node) && raw.holder.is_none() && ctx.is_none() {
                candidates.retain(|(di, _)| {
                    let d = &domains[*di];
                    d.realm.is_database()
                        || imports.contains(&d.name)
                        || d.location.file == file.rel
                        || folder(&d.location.file) == folder(&file.rel)
                        || d.holders
                            .iter()
                            .any(|h| imports.contains(&h.owner) || h.location.file == file.rel || folder(&h.location.file) == folder(&file.rel))
                });
            }
            for (di, to) in candidates {
                let owners: Vec<String> = domains[di].holders.iter().map(|h| h.owner.clone()).collect();
                let kind = match &raw.holder {
                    Some((_, kind)) => *kind,
                    None => write_kind(raw.node, ctx, src, &owners),
                };
                attributed.push(Attributed { raw: ri, domain: di, to, kind, basis: basis.clone(), node: raw.node });
            }
        }

        // Anchors for the sequence rule: unconditional literal writes, by position.
        let mut anchors: BTreeMap<(usize, usize, usize), (Vec<String>, usize)> = BTreeMap::new();
        for a in &attributed {
            // Only updates: an initial value (`useState(x)`) is not the prior state of
            // code that runs later, such as an effect. A ternary branch is conditional.
            if a.kind != WriteKind::Update || a.to.iter().any(|v| v == "*") || !raws[a.raw].branch.is_empty() {
                continue;
            }
            if let Some((block, index)) = unconditional_anchor(a.node) {
                let entry = anchors.entry((a.domain, block, index)).or_insert_with(|| (Vec::new(), a.node.start_byte()));
                entry.0.extend(a.to.iter().cloned());
            }
        }

        for a in &attributed {
            let raw = &raws[a.raw];
            let d = &mut domains[a.domain];
            // A value built and returned (`return { operation: "tombstone", ... }`) has no
            // earlier holder: like a new record, it starts in the values it is given.
            let initial = a.kind == WriteKind::Create || (a.kind == WriteKind::Produce && is_built_value(raw.node, src));

            let mut allowed: Option<BTreeSet<String>> = None;
            let mut excludes_self_loop = false;
            let mut guards = Vec::new();
            // Where the last condition that narrowed the state sits, to compare with earlier writes.
            let mut last_state_guard = 0;
            let conditions = dominating_conditions(raw.node).into_iter().chain(raw.branch.iter().copied());
            for (cond, positive) in conditions {
                let c = constraint_from(cond, &raw.field, positive, &d.values, src);
                let shown = one_line(text(cond, src).trim_start_matches('(').trim_end_matches(')'), 90);
                let about_state = c.allowed.is_some() || c.dynamic_eq.is_some();
                guards.push(Guard {
                    caller: None,
                    text: if positive { shown } else { format!("not ({shown})") },
                    about_state,
                    location: loc(file, cond),
                });
                if let Some(a) = c.allowed {
                    if !raw.branch.iter().any(|(b, _)| b.id() == cond.id()) {
                        last_state_guard = last_state_guard.max(cond.start_byte());
                    }
                    allowed = Some(match allowed {
                        Some(prev) => &prev & &a,
                        None => a,
                    });
                }
                // `if (x.status === args.status) return` before a dynamic write: no self loop.
                if c.dynamic_eq == Some(false) {
                    excludes_self_loop = true;
                }
            }
            // `update({ where: { status: "ACTIVE" }, data: { status: "RETIRED" } })`:
            // only records in the filtered states change.
            if !initial
                && let Some(ctx) = context_for(raw.node, file_idx, facts)
                && let Some((filter, set)) = filter_states(raw.node, ctx, &raw.field, &d.values, src)
            {
                guards.push(Guard { caller: None, text: one_line(text(filter, src), 90), about_state: true, location: loc(file, filter) });
                last_state_guard = last_state_guard.max(filter.start_byte());
                allowed = Some(match allowed {
                    Some(prev) => &prev & &set,
                    None => set,
                });
            }
            let mut from_source = if initial {
                FromSource::None
            } else if allowed.is_some() {
                FromSource::Guard
            } else {
                FromSource::Unknown
            };

            // Sequence rule: an earlier unconditional write of this state in the same
            // flow is the prior state (`set(syncing)` ... later `set(idle)`). It also
            // wins over a guard that comes before it: after `if (s !== "address") return;
            // set(paying)`, a later write starts from paying, not address.
            if !initial && a.kind == WriteKind::Update {
                for (block, index) in enclosing_positions(raw.node, src) {
                    let earlier = anchors.range((a.domain, block, 0)..(a.domain, block, index)).next_back();
                    if let Some((_, (values, at))) = earlier {
                        if allowed.is_none() || *at > last_state_guard {
                            let mut set: BTreeSet<String> = values.iter().cloned().collect();
                            // Ternary branches still narrow within the earlier write's values.
                            for (cond, positive) in &raw.branch {
                                if let Some(b) = constraint_from(*cond, &raw.field, *positive, &d.values, src).allowed {
                                    set = &set & &b;
                                }
                            }
                            allowed = Some(set);
                            from_source = FromSource::Sequence;
                        }
                        break;
                    }
                }
            }

            if !initial && allowed.is_none() {
                let object = raw
                    .node
                    .child_by_field_name("left")
                    .filter(|n| n.kind() == "member_expression")
                    .and_then(|n| n.child_by_field_name("object"))
                    .or_else(|| {
                        context_for(raw.node, file_idx, facts)
                            .and_then(|c| c.target)
                            .and_then(|(a, b)| file.tree_root().descendant_for_byte_range(a, b))
                            .map(|n| if n.kind() == "member_expression" { n.child_by_field_name("object").unwrap_or(n) } else { n })
                    });
                if let Some(object) = object
                    && let Some((set, caller_guards)) = calls.infer(file_idx, raw.node, object, &raw.field, &d.values)
                {
                    allowed = Some(set);
                    guards.extend(caller_guards);
                    from_source = FromSource::Caller;
                }
            }

            let from: Vec<String> = if initial {
                vec![]
            } else {
                match allowed {
                    Some(a) => a.into_iter().collect(),
                    None => vec!["*".into()],
                }
            };
            // A dynamic value reaches the database only through a validator or the
            // table's schema, both of which Convex enforces: it is one of the
            // domain's values, so list them rather than "unknown".
            let dynamic = a.to == ["*"];
            let to: Vec<String> = if dynamic { d.values.clone() } else { a.to.clone() };
            let confidence = a.basis.confidence();
            let mut reason = a.basis.reason();
            if dynamic {
                reason.push_str("; the value comes from a validated argument, so it can be any state");
            }
            if initial {
                for t in &to {
                    if !d.initial.contains(t) {
                        d.initial.push(t.clone());
                    }
                }
            }
            let ctx = context_for(raw.node, file_idx, facts);
            d.transitions.push(Transition {
                from,
                to,
                initial,
                trigger: trigger_name(raw.node, src, &entries),
                owner: crate::syntax::owner_type(raw.node, src),
                kind: a.kind,
                from_source,
                guards,
                excludes_self_loop,
                event: None,
                write: loc(file, raw.node),
                code: one_line(text(raw.node, src), 100),
                confidence,
                reason: Some(reason),
                rule: ctx.map(|c| c.rule.clone()),
            });
        }
    }
}

//! State moves made by repository queries: Spring Data methods annotated
//! `@Query("UPDATE Order o SET o.status = :next WHERE o.id = :id AND o.status = :expected")`.
//! Each call of such a method is a write. The new state is what the call
//! passes for the `SET` parameter, and the prior state what it passes for a
//! `WHERE` test of the same field, so `claim(id, PENDING, PROCESSING)` moves
//! PENDING to PROCESSING.
//!
//! An argument is a constant, a local the method sets to constants, or a
//! parameter of the calling method, followed to that method's callers (two
//! levels at most). Anything else leaves the write out (for the new state)
//! or unknown (`*`, for the prior state).

use std::collections::HashMap;

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use super::constants::Constants;
use super::domains::{constant, enclosing_method, trigger_of};
use crate::model::{Domain, Guard, Transition};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

/// One side of a comparison or assignment in a query.
#[derive(Debug, Clone, PartialEq)]
enum Val {
    /// `:name` or `?1` (zero-based index).
    Param(String),
    Index(usize),
    /// `'PAID'` or `com.shop.OrderState.PAID`.
    Literal(String),
    /// `status IN :states`
    InParam(String),
    Other,
}

#[derive(Debug)]
struct Update {
    sets: Vec<(String, Val)>,
    wheres: Vec<(String, Val)>,
}

fn val(s: &str) -> Val {
    let s = s.trim().trim_end_matches(')').trim();
    if let Some(p) = s.strip_prefix(':') {
        return Val::Param(p.trim().to_string());
    }
    if let Some(n) = s.strip_prefix('?').and_then(|n| n.trim().parse::<usize>().ok()) {
        return Val::Index(n.saturating_sub(1));
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return Val::Literal(s[1..s.len() - 1].to_string());
    }
    if s.contains('.')
        && s.rsplit('.').next().is_some_and(|c| !c.is_empty() && c.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
    {
        return Val::Literal(s.rsplit('.').next().unwrap_or(s).to_string());
    }
    Val::Other
}

/// `o.status` → `status`
fn field(s: &str) -> String {
    let s = s.trim().trim_start_matches('(');
    s.rsplit('.').next().unwrap_or(s).trim().to_string()
}

/// The `SET` and `WHERE` parts of a JPQL or SQL `UPDATE`.
fn parse(query: &str) -> Option<Update> {
    let lower = query.to_ascii_lowercase();
    if !lower.trim_start().starts_with("update") {
        return None;
    }
    let set = lower.find(" set ")? + 5;
    let wh = lower[set..].find(" where ").map(|w| set + w);
    let sets_part = &query[set..wh.unwrap_or(query.len())];
    let mut sets = Vec::new();
    let (mut depth, mut start) = (0, 0);
    let mut parts = Vec::new();
    for (i, c) in sets_part.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&sets_part[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&sets_part[start..]);
    for p in parts {
        if let Some((l, r)) = p.split_once('=') {
            sets.push((field(l), val(r)));
        }
    }
    let mut wheres = Vec::new();
    if let Some(w) = wh {
        let cond = &query[w + 7..];
        let lc = cond.to_ascii_lowercase();
        // An `OR` makes every test optional: no guard can be read from it.
        if !lc.contains(" or ") {
            let mut rest = cond;
            loop {
                let lr = rest.to_ascii_lowercase();
                let (part, next) = match lr.find(" and ") {
                    Some(a) => (&rest[..a], Some(&rest[a + 5..])),
                    None => (rest, None),
                };
                let lp = part.to_ascii_lowercase();
                if let Some(i) = lp.find(" in ") {
                    let rhs = part[i + 4..].trim();
                    wheres.push((
                        field(&part[..i]),
                        rhs.strip_prefix(':').map(|p| Val::InParam(p.trim_end_matches(')').trim().to_string())).unwrap_or(Val::Other),
                    ));
                } else if let Some((l, r)) = part.split_once('=').filter(|(l, _)| !l.ends_with(['!', '<', '>'])) {
                    wheres.push((field(l), val(r)));
                }
                match next {
                    Some(n) => rest = n,
                    None => break,
                }
            }
        }
    }
    Some(Update { sets, wheres })
}

/// A repository method that runs an `UPDATE`: its class, name, parameters
/// (query name and declared type, by position) and parsed query.
struct Method<'t> {
    class: String,
    name: String,
    params: Vec<(String, String)>,
    update: Update,
    query: String,
    at: (usize, Node<'t>),
}

fn methods<'t>(files: &'t [SourceFile], consts: &Constants) -> Vec<Method<'t>> {
    let mut out = Vec::new();
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |m| {
            if m.kind() != "method_declaration" {
                return;
            }
            let anns = super::annotations(m, src);
            let Some(query) = anns
                .iter()
                .find(|(a, _)| a == "Query")
                .and_then(|(_, args)| super::arguments(*args, &["value"], src).first().and_then(|v| consts.value(fi, *v)))
            else {
                return;
            };
            let Some(update) = parse(&query) else { return };
            let params = m
                .child_by_field_name("parameters")
                .map(named_children)
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p.kind() == "formal_parameter")
                .map(|p| {
                    let named = super::annotations(p, src)
                        .into_iter()
                        .find(|(a, _)| a == "Param")
                        .and_then(|(_, args)| super::arguments(args, &["value", "name"], src).first().and_then(|v| consts.value(fi, *v)));
                    let name = named.or_else(|| p.child_by_field_name("name").map(|v| text(v, src).to_string())).unwrap_or_default();
                    let ty = p.child_by_field_name("type").map(|t| text(t, src).to_string()).unwrap_or_default();
                    (name, ty)
                })
                .collect();
            let class = enclosing_decl(m).and_then(|d| d.child_by_field_name("name")).map(|v| text(v, src).to_string()).unwrap_or_default();
            let name = m.child_by_field_name("name").map(|v| text(v, src).to_string()).unwrap_or_default();
            out.push(Method { class, name, params, update, query, at: (fi, m) });
        });
    }
    out
}

fn enclosing_decl(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if matches!(p.kind(), "class_declaration" | "interface_declaration" | "enum_declaration" | "record_declaration") {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

fn args(call: Node) -> Vec<Node> {
    call.child_by_field_name("arguments").map(named_children).unwrap_or_default()
}

/// The declared type of a field of the class around `at`.
fn field_type(at: Node, name: &str, src: &str) -> Option<String> {
    let body = enclosing_decl(at)?.child_by_field_name("body")?;
    named_children(body).into_iter().filter(|m| m.kind() == "field_declaration").find_map(|m| {
        named_children(m)
            .iter()
            .any(|d| d.kind() == "variable_declarator" && d.child_by_field_name("name").is_some_and(|v| text(v, src) == name))
            .then(|| m.child_by_field_name("type").map(|t| text(t, src).to_string()))
            .flatten()
    })
}

/// The simple class a call runs on: the class around it for `m()` and
/// `this.m()`, else the declared type of the field or local it is called on.
fn receiver_type(files: &[SourceFile], fi: usize, call: Node) -> Option<String> {
    let src = files[fi].text.as_str();
    let simple = |t: &str| t.split('<').next().unwrap_or(t).rsplit('.').next().unwrap_or(t).trim().to_string();
    match call.child_by_field_name("object") {
        None => enclosing_decl(call).and_then(|d| d.child_by_field_name("name")).map(|v| text(v, src).to_string()),
        Some(o) if o.kind() == "this" => enclosing_decl(call).and_then(|d| d.child_by_field_name("name")).map(|v| text(v, src).to_string()),
        Some(o) if o.kind() == "identifier" => {
            let name = text(o, src);
            // A local or parameter of the calling method, else a field.
            let mut found = None;
            if let Some(m) = enclosing_method(call) {
                walk(m, &mut |d| {
                    if found.is_none()
                        && matches!(d.kind(), "formal_parameter" | "local_variable_declaration")
                        && (d.child_by_field_name("name").is_some_and(|v| text(v, src) == name)
                            || named_children(d)
                                .iter()
                                .any(|v| v.kind() == "variable_declarator" && v.child_by_field_name("name").is_some_and(|v| text(v, src) == name)))
                    {
                        found = d.child_by_field_name("type").map(|t| simple(text(t, src)));
                    }
                });
            }
            found.or_else(|| field_type(call, name, src).map(|t| simple(&t)))
        }
        _ => None,
    }
}

struct Ctx<'a, 't> {
    files: &'t [SourceFile],
    /// Method name → calls of it, for following a parameter to its callers.
    calls: &'a HashMap<String, Vec<(usize, Node<'t>)>>,
}

impl Ctx<'_, '_> {
    /// The states an argument can be, and whether a caller had to be followed.
    fn values(&self, fi: usize, arg: Node, states: &[String], depth: usize) -> Option<(Vec<String>, bool)> {
        let src = self.files[fi].text.as_str();
        if let Some(v) = constant(arg, src, states) {
            return Some((vec![v], false));
        }
        if arg.kind() != "identifier" || depth > 2 {
            return None;
        }
        let name = text(arg, src);
        let method = enclosing_method(arg)?;
        // A parameter: what every caller passes at its position.
        let params: Vec<Node> = method
            .child_by_field_name("parameters")
            .map(named_children)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.kind() == "formal_parameter")
            .collect();
        if let Some(index) = params.iter().position(|p| p.child_by_field_name("name").is_some_and(|v| text(v, src) == name)) {
            let mname = method.child_by_field_name("name").map(|v| text(v, src))?;
            let class = enclosing_decl(method).and_then(|d| d.child_by_field_name("name")).map(|v| text(v, src))?;
            // Calls of this method, not of another class's method with the same name.
            let mut calls: Vec<&(usize, Node)> = Vec::new();
            for c in self.calls.get(mname)?.iter().filter(|(_, c)| args(*c).len() == params.len()) {
                match receiver_type(self.files, c.0, c.1) {
                    Some(t) if t == class => calls.push(c),
                    Some(_) => {}
                    None => return None, // a caller we cannot place: the set is not known
                }
            }
            if calls.is_empty() {
                return None;
            }
            let mut out = Vec::new();
            for (cf, c) in calls {
                let (vs, _) = self.values(*cf, *args(*c).get(index)?, states, depth + 1)?;
                out.extend(vs);
            }
            out.sort();
            out.dedup();
            return Some((out, true));
        }
        // A local: every value the method gives it.
        let mut out = Vec::new();
        let mut ok = true;
        walk(method, &mut |n| {
            let value = match n.kind() {
                "variable_declarator" if n.child_by_field_name("name").is_some_and(|v| text(v, src) == name) => n.child_by_field_name("value"),
                "assignment_expression" if n.child_by_field_name("left").is_some_and(|l| text(l, src) == name) => n.child_by_field_name("right"),
                _ => return,
            };
            match value.and_then(|v| constant(v, src, states)) {
                Some(v) => out.push(v),
                None if value.is_none() => {} // `Status s;` declared, set later
                None => ok = false,
            }
        });
        out.sort();
        out.dedup();
        (ok && !out.is_empty()).then_some((out, false))
    }

    /// `List.of(A, B)` or `EnumSet.of(A, B)`: the states in a collection argument.
    fn list(&self, fi: usize, arg: Node, states: &[String]) -> Option<Vec<String>> {
        let src = self.files[fi].text.as_str();
        if arg.kind() != "method_invocation" {
            return None;
        }
        let items = args(arg);
        let vs: Vec<String> = items.iter().filter_map(|a| constant(*a, src, states)).collect();
        (!vs.is_empty() && vs.len() == items.len()).then_some(vs)
    }
}

/// Add a transition for each call of a repository `UPDATE` that sets a state field.
/// `domain_of_type` maps a declared type, in a file, to a domain.
pub(super) fn add(files: &[SourceFile], consts: &Constants, domains: &mut [Domain], domain_of_type: &dyn Fn(&SourceFile, &str) -> Option<usize>) {
    let methods = methods(files, consts);
    if methods.is_empty() {
        return;
    }
    let mut calls: HashMap<String, Vec<(usize, Node)>> = HashMap::new();
    for (fi, file) in files.iter().enumerate() {
        walk(file.tree_root(), &mut |n| {
            if n.kind() == "method_invocation"
                && let Some(name) = n.child_by_field_name("name")
            {
                calls.entry(text(name, &file.text).to_string()).or_default().push((fi, n));
            }
        });
    }
    let ctx = Ctx { files, calls: &calls };
    for m in &methods {
        let same_name: Vec<&Method> = methods.iter().filter(|o| o.name == m.name && o.params.len() == m.params.len()).collect();
        let index_of = |v: &Val| match v {
            Val::Param(p) => m.params.iter().position(|(n, _)| n == p),
            Val::Index(i) => Some(*i).filter(|i| *i < m.params.len()),
            _ => None,
        };
        let (mf, mnode) = m.at;
        for (set_field, set_val) in &m.update.sets {
            // The domain: the declared type of the SET parameter, else the one
            // domain that holds this field and has the literal state.
            let domain = match set_val {
                Val::Literal(v) => {
                    let found: Vec<usize> = (0..domains.len())
                        .filter(|&d| domains[d].values.contains(v) && domains[d].holders.iter().any(|h| h.field == *set_field))
                        .collect();
                    match found.as_slice() {
                        [d] => Some(*d),
                        _ => None,
                    }
                }
                other => index_of(other).and_then(|i| domain_of_type(&files[mf], &m.params[i].1)),
            };
            let Some(d) = domain.filter(|&d| domains[d].holders.iter().any(|h| h.field == *set_field || snake(&h.field) == *set_field)) else {
                continue;
            };
            let states = domains[d].values.clone();
            for (cf, call) in calls.get(&m.name).into_iter().flatten() {
                let a = args(*call);
                if a.len() != m.params.len() {
                    continue;
                }
                // Several repositories with this method: the receiver's declared type decides.
                if same_name.len() > 1 && receiver_type(files, *cf, *call).as_deref() != Some(m.class.as_str()) {
                    continue;
                }
                let to = match set_val {
                    Val::Literal(v) => Some((vec![v.clone()], false)),
                    other => index_of(other).and_then(|i| ctx.values(*cf, a[i], &states, 0)),
                };
                let Some((mut to, followed)) = to else { continue };
                to.sort();
                let from = m.update.wheres.iter().find(|(f, _)| f == set_field).and_then(|(_, w)| match w {
                    Val::Literal(v) => Some(vec![v.clone()]),
                    Val::InParam(p) => m.params.iter().position(|(n, _)| n == p).and_then(|i| ctx.list(*cf, a[i], &states)),
                    other => index_of(other).and_then(|i| ctx.values(*cf, a[i], &states, 0)).map(|(v, _)| v),
                });
                let Some(method) = enclosing_method(*call) else { continue };
                let src = files[*cf].text.as_str();
                let guard = Guard { caller: None, text: one_line(&m.query, 80), about_state: true, location: loc(&files[mf], mnode) };
                let (from, from_source, guards) = match from {
                    Some(mut f) => {
                        f.sort();
                        (f, FromSource::Guard, vec![guard])
                    }
                    None => (vec!["*".to_string()], FromSource::Unknown, vec![]),
                };
                let statement = {
                    let mut s = *call;
                    while let Some(p) = s.parent().filter(|p| !p.kind().ends_with("statement") && p.kind() != "block") {
                        s = p;
                    }
                    s.parent().filter(|p| p.kind().ends_with("statement")).unwrap_or(s)
                };
                domains[d].transitions.push(Transition {
                    from,
                    to,
                    initial: false,
                    trigger: trigger_of(method, src),
                    kind: WriteKind::Update,
                    from_source,
                    guards,
                    excludes_self_loop: false,
                    event: None,
                    write: loc(&files[*cf], *call),
                    code: one_line(text(statement, src), 100),
                    confidence: if from_source == FromSource::Unknown || followed { Confidence::Medium } else { Confidence::High },
                    reason: Some(format!(
                        "`{}.{}` runs an UPDATE that sets `{set_field}`{}",
                        m.class,
                        m.name,
                        if followed { "; the new state is what this method's callers pass" } else { "" }
                    )),
                    rule: None,
                });
            }
        }
    }
}

fn snake(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_set_and_where() {
        let u = parse("UPDATE run_trigger_event e SET e.status = :newStatus, e.attemptCount = e.attemptCount + 1, e.lastAttemptAt = :now WHERE e.id = :id AND e.status = :expectedStatus").unwrap();
        assert!(u.sets.contains(&("status".into(), Val::Param("newStatus".into()))));
        assert!(u.wheres.contains(&("status".into(), Val::Param("expectedStatus".into()))));
        let u = parse("update orders set state = 'PAID' where state in :from and id = ?1").unwrap();
        assert_eq!(u.sets, vec![("state".into(), Val::Literal("PAID".into()))]);
        assert!(u.wheres.contains(&("state".into(), Val::InParam("from".into()))));
        assert!(u.wheres.contains(&("id".into(), Val::Index(0))));
        let u = parse("UPDATE Order o SET o.state = com.shop.OrderState.DONE WHERE o.state = :a OR o.id = :b").unwrap();
        assert_eq!(u.sets, vec![("state".into(), Val::Literal("DONE".into()))]);
        assert!(u.wheres.is_empty(), "an OR guards nothing");
        assert!(parse("SELECT o FROM Order o").is_none());
    }
}

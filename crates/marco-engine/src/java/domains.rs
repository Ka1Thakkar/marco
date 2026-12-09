//! Java: enums as state domains, fields typed with them as holders, and the
//! writes to those fields as transitions. The prior state comes from the
//! guard around a write: the `case` of a `switch` on the field, an `if` that
//! tests it, or an earlier `if (state != X) throw` in the same method.
use std::collections::HashMap;

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use super::constants::Constants;
use super::migrations::Defaults;
use crate::domains::new_domain;
use crate::model::{Domain, Guard, Holder, Realm, Transition};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

pub(super) fn is_method(n: Node) -> bool {
    matches!(n.kind(), "method_declaration" | "constructor_declaration" | "lambda_expression" | "compact_constructor_declaration")
}

/// A Java enum: where it is declared and what it is called.
struct Enum {
    package: String,
    name: String,
    domain: usize,
}

pub(super) fn package_of(file: &SourceFile) -> String {
    named_children(file.tree_root())
        .into_iter()
        .find(|n| n.kind() == "package_declaration")
        .and_then(|p| named_children(p).into_iter().find(|c| matches!(c.kind(), "scoped_identifier" | "identifier")))
        .map(|p| text(p, &file.text).to_string())
        .unwrap_or_default()
}

/// A field of a class that holds a state: the class body it belongs to, its name and domain.
struct Field {
    class_body: usize,
    name: String,
    domain: usize,
}

pub(crate) fn domains(sources: &[SourceFile], db: &Defaults) -> Vec<Domain> {
    let consts = Constants::new(sources);
    let files: Vec<&SourceFile> = sources.iter().collect();
    let mut domains: Vec<Domain> = Vec::new();
    let mut enums: Vec<Enum> = Vec::new();
    for file in &files {
        let package = package_of(file);
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |n| {
            if n.kind() != "enum_declaration" {
                return;
            }
            let Some(name) = n.child_by_field_name("name").map(|v| text(v, src).to_string()) else { return };
            let Some(body) = n.child_by_field_name("body") else { return };
            let values: Vec<String> = named_children(body)
                .into_iter()
                .filter(|c| c.kind() == "enum_constant")
                .filter_map(|c| c.child_by_field_name("name").map(|v| text(v, src).to_string()))
                .collect();
            if values.len() < 2 {
                return;
            }
            enums.push(Enum { package: package.clone(), name: name.clone(), domain: domains.len() });
            domains.push(new_domain(&name, Realm::Lang("java"), values, loc(file, n)));
        });
    }
    if domains.is_empty() {
        return domains;
    }
    let decls: Vec<(&str, &str)> = enums.iter().map(|e| (e.package.as_str(), e.name.as_str())).collect();

    // Holders: fields typed with a state enum.
    let mut fields: Vec<(usize, Field)> = Vec::new();
    for (fi, file) in files.iter().enumerate() {
        let package = package_of(file);
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |n| {
            if n.kind() != "field_declaration" {
                return;
            }
            let Some(ty) = n.child_by_field_name("type") else { return };
            let Some(d) = super::resolve(&decls, file, &package, text(ty, src)).map(|i| enums[i].domain) else { return };
            let Some(body) = n.parent().filter(|p| matches!(p.kind(), "class_body" | "enum_body_declarations")) else { return };
            let owner = body.parent().and_then(|c| c.child_by_field_name("name")).map(|v| text(v, src).to_string()).unwrap_or_default();
            for decl in named_children(n).into_iter().filter(|c| c.kind() == "variable_declarator") {
                let Some(name) = decl.child_by_field_name("name").map(|v| text(v, src).to_string()) else { continue };
                let default = decl
                    .child_by_field_name("value")
                    .and_then(|v| constant(v, src, &domains[d].values))
                    .or_else(|| column_default(n, src, &domains[d].values))
                    .or_else(|| migration_default(body, n, &name, &Schema { db, consts: &consts, fi }, &domains[d].values));
                if let Some(v) = &default
                    && !domains[d].initial.contains(v)
                {
                    domains[d].initial.push(v.clone());
                }
                domains[d].holders.push(Holder { owner: owner.clone(), field: name.clone(), location: loc(file, decl), default, local: false });
                fields.push((fi, Field { class_body: body.id(), name, domain: d }));
            }
        });
    }

    // Writes to those fields.
    for (fi, file) in files.iter().enumerate() {
        let mine: Vec<&Field> = fields.iter().filter(|(f, _)| *f == fi).map(|(_, f)| f).collect();
        let src = file.text.as_str();
        let package = package_of(file);
        walk(file.tree_root(), &mut |n| {
            // Set on an object this method just made (`x = new Order(); x.setState(A)`): a create.
            let mut fresh = false;
            let (target, value) = match n.kind() {
                "assignment_expression" if text(n.child_by_field_name("operator").unwrap_or(n), src) == "=" => {
                    let (Some(l), Some(r)) = (n.child_by_field_name("left"), n.child_by_field_name("right")) else { return };
                    let name = match l.kind() {
                        "identifier" => text(l, src),
                        "field_access" if l.child_by_field_name("object").is_some_and(|o| o.kind() == "this") => {
                            l.child_by_field_name("field").map(|f| text(f, src)).unwrap_or("")
                        }
                        _ => return,
                    };
                    // The field of the class around the write.
                    let Some(field) = enclosing_body(n).and_then(|b| mine.iter().find(|f| f.class_body == b.id() && f.name == name)) else { return };
                    (field.domain, r)
                }
                // `order.setState(OrderState.APPROVED)`: a setter named for a holder field.
                "method_invocation" => {
                    let Some(name) = n.child_by_field_name("name").map(|v| text(v, src)) else { return };
                    let Some(field) = name.strip_prefix("set").filter(|f| !f.is_empty()) else { return };
                    let field = format!("{}{}", field[..1].to_ascii_lowercase(), &field[1..]);
                    let Some(arg) = n.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().next()) else { return };
                    let Some(v) = constant(arg, src, &[]) else { return };
                    // `OrderState.PAID` names its enum; a bare constant leaves only the value.
                    let named = (arg.kind() == "field_access")
                        .then(|| arg.child_by_field_name("object"))
                        .flatten()
                        .and_then(|o| super::resolve(&decls, file, &package, text(o, src)))
                        .map(|i| enums[i].domain);
                    // The one domain with a holder of that name and that value.
                    let candidates: Vec<usize> = (0..domains.len())
                        .filter(|&d| named.is_none_or(|x| x == d))
                        .filter(|&d| domains[d].values.contains(&v) && domains[d].holders.iter().any(|h| h.field == field))
                        .collect();
                    let [d] = candidates.as_slice() else { return };
                    fresh = n.child_by_field_name("object").is_some_and(|o| o.kind() == "identifier" && made_here(n, text(o, src), src));
                    (*d, arg)
                }
                _ => return,
            };
            let field_names: Vec<String> = domains[target].holders.iter().map(|h| h.field.clone()).collect();
            let mut to = values_of(value, src, &domains[target].values);
            let mut restores = None;
            if to.is_empty() {
                // `state = this.previousState`: the states that field was saved in.
                let saved = field_name(value, src).filter(|f| field_names.iter().any(|x| x == f));
                let Some((states, field)) = saved
                    .and_then(|f| enclosing_body(n).and_then(|b| saved_in(b, f, src, file, &field_names, &domains[target].values)).map(|v| (v, f)))
                else {
                    return; // dynamic: not resolved
                };
                to = states;
                restores = Some(field.to_string());
            }
            let Some(method) = enclosing_method(n) else { return };
            // A constructor, or JPA's `@PrePersist` hook that runs before the first insert.
            let creates =
                fresh || method.kind() == "constructor_declaration" || super::annotations(method, src).iter().any(|(a, _)| a == "PrePersist");
            let (from, from_source, guards) = if creates {
                (vec![], FromSource::None, vec![])
            } else {
                match guard(n, method, src, file, &field_names, &domains[target].values) {
                    Some((from, guards)) => (from, FromSource::Guard, guards),
                    None => (vec!["*".to_string()], FromSource::Unknown, vec![]),
                }
            };
            let trigger = trigger_of(method, src);
            let statement = statement_of(n);
            let d = &mut domains[target];
            if creates {
                for v in &to {
                    if !d.initial.contains(v) {
                        d.initial.push(v.clone());
                    }
                }
            }
            let reason = match (&restores, from_source) {
                (Some(f), _) => format!("restores `{f}`, which is only saved while the state is one of these"),
                (None, from_source) => match from_source {
                    FromSource::Guard => format!("the write is guarded by a check of `{}`", field_names.join("`/`")),
                    FromSource::None => "set when the object is created".to_string(),
                    _ => "no check of the state guards this write".to_string(),
                },
            };
            d.transitions.push(Transition {
                from,
                to,
                initial: creates,
                trigger,
                kind: if creates { WriteKind::Create } else { WriteKind::Update },
                from_source,
                guards,
                excludes_self_loop: false,
                event: None,
                write: loc(file, n),
                code: one_line(text(statement, src), 100),
                confidence: if from_source == FromSource::Unknown { Confidence::Medium } else { Confidence::High },
                reason: Some(reason),
                rule: None,
            });
        });
    }
    // Repository queries that UPDATE a state field.
    let domain_of_type = |file: &SourceFile, ty: &str| super::resolve(&decls, file, &package_of(file), ty.trim()).map(|i| enums[i].domain);
    super::queries::add(sources, &consts, &mut domains, &domain_of_type);

    // Two held enums with one name keep apart by package; unused copies (an API
    // client's, a test's) are dropped first so they never force that.
    let mut held: Vec<(Domain, &Enum)> = domains.into_iter().zip(&enums).filter(|(d, _)| !d.holders.is_empty()).collect();
    let mut count: HashMap<String, usize> = HashMap::new();
    for (d, _) in &held {
        *count.entry(d.name.clone()).or_default() += 1;
    }
    for (d, e) in &mut held {
        if count[&d.name] > 1 {
            d.id = format!("java:{}.{}", e.package, e.name);
        }
    }
    held.into_iter().map(|(d, _)| d).collect()
}

/// A constant of the domain: `OrderState.APPROVED` or a statically imported `APPROVED`.
pub(super) fn constant(n: Node, src: &str, values: &[String]) -> Option<String> {
    let name = match n.kind() {
        "field_access" => n.child_by_field_name("field").map(|f| text(f, src))?,
        "identifier" => text(n, src),
        _ => return None,
    };
    let upperish = name.chars().next().is_some_and(|c| c.is_ascii_uppercase());
    (values.is_empty() && upperish || values.iter().any(|v| v == name)).then(|| name.to_string())
}

/// The database default a JPA field declares: Hibernate's `@ColumnDefault("'NEW'")`
/// or `@Column(columnDefinition = "varchar(16) default 'NEW'")`.
fn column_default(field: Node, src: &str, values: &[String]) -> Option<String> {
    let clean = |s: &str| s.trim().trim_matches(|c| c == '\'' || c == '"').to_string();
    for (name, args) in super::annotations(field, src) {
        let found = match name.as_str() {
            "ColumnDefault" => super::arguments(args, &["value"], src).first().and_then(|v| super::string(*v, src)).map(|v| clean(&v)),
            "Column" => super::arguments(args, &["columnDefinition"], src).first().and_then(|v| super::string(*v, src)).and_then(|d| {
                let lower = d.to_ascii_lowercase();
                let at = lower.find("default ")? + "default ".len();
                d[at..].split_whitespace().next().map(clean)
            }),
            _ => None,
        };
        if let Some(v) = found.filter(|v| values.contains(v)) {
            return Some(v);
        }
    }
    None
}

/// Is `name` a local this method set to a new object before `at`
/// (`Order order = new Order();`, `order = new Order();`)?
fn made_here(at: Node, name: &str, src: &str) -> bool {
    let Some(method) = enclosing_method(at) else { return false };
    let mut made = false;
    walk(method, &mut |n| {
        if n.start_byte() >= at.start_byte() {
            return;
        }
        let value = match n.kind() {
            "variable_declarator" if n.child_by_field_name("name").is_some_and(|v| text(v, src) == name) => n.child_by_field_name("value"),
            "assignment_expression" if n.child_by_field_name("left").is_some_and(|l| text(l, src) == name) => n.child_by_field_name("right"),
            _ => None,
        };
        if let Some(v) = value {
            made = v.kind() == "object_creation_expression";
        }
    });
    made
}

/// `OrderLine` → `order_line`, as Spring Boot names tables and columns.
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

/// What a migration default is matched through: the defaults, the string
/// constants that may name tables and columns, and the file being read.
struct Schema<'a, 't> {
    db: &'a Defaults,
    consts: &'a Constants<'t>,
    fi: usize,
}

/// The `name` an annotation gives (`@Table(name = "orders")`, or a constant), if any.
fn named(decl: Node, annotation: &str, src: &str, schema: &Schema) -> Option<String> {
    super::annotations(decl, src)
        .into_iter()
        .find(|(a, _)| a == annotation)
        .and_then(|(_, args)| super::arguments(args, &["name"], src).first().and_then(|v| schema.consts.value(schema.fi, *v)))
}

/// The default a schema migration gives the field's column. The table is
/// `@Table(name)` or the entity name, the column `@Column(name)` or the field
/// name, each also tried in snake case. An ordinal (`@Enumerated` without
/// `EnumType.STRING`) default of `0` is the first constant.
fn migration_default(body: Node, field: Node, name: &str, schema: &Schema, values: &[String]) -> Option<String> {
    if schema.db.is_empty() {
        return None;
    }
    let src = schema.consts.source(schema.fi);
    let class = body.parent()?;
    let entity = class.child_by_field_name("name").map(|v| text(v, src))?;
    let mut tables: Vec<String> = named(class, "Table", src, schema).into_iter().collect();
    tables.extend([snake(entity), entity.to_ascii_lowercase()]);
    let mut columns: Vec<String> = named(field, "Column", src, schema).into_iter().collect();
    columns.extend([snake(name), name.to_ascii_lowercase()]);
    let v =
        tables.iter().flat_map(|t| columns.iter().map(move |c| (t.to_ascii_lowercase(), c.to_ascii_lowercase()))).find_map(|k| schema.db.get(&k))?;
    if values.contains(v) {
        return Some(v.clone());
    }
    let string = super::annotations(field, src).iter().any(|(a, args)| a == "Enumerated" && args.is_some_and(|x| text(x, src).contains("STRING")));
    let ordinal: usize = v.parse().ok()?;
    (!string).then(|| values.get(ordinal).cloned()).flatten()
}

/// `previousState` or `this.previousState`: the field a value reads, if any.
fn field_name<'s>(n: Node, src: &'s str) -> Option<&'s str> {
    match n.kind() {
        "identifier" => Some(text(n, src)),
        "field_access" if n.child_by_field_name("object").is_some_and(|o| o.kind() == "this") => n.child_by_field_name("field").map(|f| text(f, src)),
        _ => None,
    }
}

/// Every state `field` is saved in: each `field = state` in the class must sit
/// under a guard on the state, and the guards' states are the answer.
fn saved_in(body: Node, field: &str, src: &str, file: &SourceFile, fields: &[String], values: &[String]) -> Option<Vec<String>> {
    let others: Vec<String> = fields.iter().filter(|f| *f != field).cloned().collect();
    let mut out: Vec<String> = Vec::new();
    let mut ok = true;
    let mut any = false;
    walk(body, &mut |n| {
        if n.kind() != "assignment_expression" || n.child_by_field_name("left").and_then(|l| field_name(l, src)) != Some(field) {
            return;
        }
        any = true;
        let from_state = n.child_by_field_name("right").is_some_and(|r| reads_state(r, src, &others));
        let guarded = enclosing_method(n).and_then(|m| guard(n, m, src, file, &others, values));
        match (from_state, guarded) {
            (true, Some((from, _))) if !from.iter().any(|f| f == "*") => out.extend(from),
            _ => ok = false,
        }
    });
    out.sort();
    out.dedup();
    (ok && any && !out.is_empty()).then_some(out)
}

/// The states a written value can be: a constant, or either side of `c ? A : B`.
fn values_of(n: Node, src: &str, values: &[String]) -> Vec<String> {
    match n.kind() {
        "parenthesized_expression" => named_children(n).first().map(|c| values_of(*c, src, values)).unwrap_or_default(),
        "ternary_expression" => {
            let (Some(a), Some(b)) = (n.child_by_field_name("consequence"), n.child_by_field_name("alternative")) else { return vec![] };
            let (a, b) = (values_of(a, src, values), values_of(b, src, values));
            if a.is_empty() || b.is_empty() {
                return vec![];
            }
            let mut out = [a, b].concat();
            out.sort();
            out.dedup();
            out
        }
        _ => constant(n, src, values).into_iter().collect(),
    }
}

pub(super) fn enclosing_body(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if p.kind() == "class_body" || p.kind() == "enum_body_declarations" {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

pub(super) fn enclosing_method(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if is_method(p) && p.kind() != "lambda_expression" {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

pub(super) fn trigger_of(method: Node, src: &str) -> String {
    let name = method.child_by_field_name("name").map(|v| text(v, src)).unwrap_or("?");
    if method.kind() == "constructor_declaration" { format!("new {name}") } else { name.to_string() }
}

fn statement_of(n: Node) -> Node {
    let mut cur = n;
    while let Some(p) = cur.parent() {
        if p.kind().ends_with("statement") || p.kind() == "block" || is_method(p) {
            return if p.kind().ends_with("statement") { p } else { cur };
        }
        cur = p;
    }
    n
}

/// Is `n` a read of the state: `state`, `this.state`, `getState()`, `x.getState()`?
fn reads_state(n: Node, src: &str, fields: &[String]) -> bool {
    match n.kind() {
        "parenthesized_expression" => named_children(n).first().is_some_and(|c| reads_state(*c, src, fields)),
        "identifier" => fields.iter().any(|f| f == text(n, src)),
        "field_access" => n.child_by_field_name("field").is_some_and(|f| fields.iter().any(|x| x == text(f, src))),
        "method_invocation" => n.child_by_field_name("name").is_some_and(|m| {
            let m = text(m, src);
            fields.iter().any(|f| m.len() == f.len() + 3 && m.starts_with("get") && m[3..].eq_ignore_ascii_case(f))
        }),
        _ => false,
    }
}

/// The states a condition says the field is in when it holds (`state == A || state == B`),
/// or, negated, the states it excludes (`state != A && state != B` holds outside A and B).
fn tested(cond: Node, src: &str, fields: &[String], values: &[String]) -> Option<(Vec<String>, bool)> {
    let cond = if cond.kind() == "parenthesized_expression" { named_children(cond).first().copied()? } else { cond };
    match cond.kind() {
        "binary_expression" => {
            let op = text(cond.child_by_field_name("operator")?, src);
            let (l, r) = (cond.child_by_field_name("left")?, cond.child_by_field_name("right")?);
            match op {
                "==" | "!=" => {
                    let v = if reads_state(l, src, fields) {
                        constant(r, src, values)?
                    } else if reads_state(r, src, fields) {
                        constant(l, src, values)?
                    } else {
                        return None;
                    };
                    Some((vec![v], op == "!="))
                }
                "||" | "&&" => {
                    let (a, an) = tested(l, src, fields, values)?;
                    let (b, bn) = tested(r, src, fields, values)?;
                    // `A || B` with both positive, or `!A && !B` with both negated.
                    let ok = (op == "||" && !an && !bn) || (op == "&&" && an && bn);
                    ok.then(|| ([a, b].concat(), an))
                }
                _ => None,
            }
        }
        "unary_expression" if text(cond, src).starts_with('!') => {
            let (v, neg) = tested(cond.child_by_field_name("operand")?, src, fields, values)?;
            Some((v, !neg))
        }
        // `state.equals(A)`, `A.equals(state)`
        "method_invocation" if cond.child_by_field_name("name").is_some_and(|m| text(m, src) == "equals") => {
            let obj = cond.child_by_field_name("object")?;
            let arg = named_children(cond.child_by_field_name("arguments")?).into_iter().next()?;
            let v = if reads_state(obj, src, fields) {
                constant(arg, src, values)?
            } else if reads_state(arg, src, fields) {
                constant(obj, src, values)?
            } else {
                return None;
            };
            Some((vec![v], false))
        }
        _ => None,
    }
}

/// Does running this statement always leave the method (`throw`, `return`)?
fn exits(n: Node) -> bool {
    match n.kind() {
        "throw_statement" | "return_statement" => true,
        "block" => named_children(n).last().is_some_and(|s| exits(*s)),
        _ => false,
    }
}

/// The prior states a guard allows at `write`, and the guards that say so.
fn guard(write: Node, method: Node, src: &str, file: &SourceFile, fields: &[String], values: &[String]) -> Option<(Vec<String>, Vec<Guard>)> {
    let g = |n: Node| Guard { caller: None, text: one_line(text(n, src), 80), about_state: true, location: loc(file, n) };
    let mut cur = write;
    while let Some(p) = cur.parent() {
        if p.id() == method.id() {
            break;
        }
        match p.kind() {
            // `switch (state) { case A: case B: ...write... }` and `case A, B -> ...`
            "switch_block_statement_group" | "switch_rule" => {
                let switch = p.parent().and_then(|b| b.parent()).filter(|s| matches!(s.kind(), "switch_expression" | "switch_statement"));
                if let Some(switch) = switch
                    && switch.child_by_field_name("condition").is_some_and(|c| reads_state(c, src, fields))
                {
                    // Empty groups just before fall through into this one (`case A: case B: ...`).
                    let mut groups = vec![p];
                    let mut prev = p.prev_named_sibling();
                    while let Some(g) =
                        prev.filter(|g| g.kind() == "switch_block_statement_group" && named_children(*g).iter().all(|c| c.kind() == "switch_label"))
                    {
                        groups.push(g);
                        prev = g.prev_named_sibling();
                    }
                    groups.reverse();
                    let mut from = Vec::new();
                    for label in groups.iter().flat_map(|g| named_children(*g)).filter(|l| l.kind() == "switch_label") {
                        if text(label, src).trim_start().starts_with("default") {
                            return Some((vec!["*".into()], vec![g(label)]));
                        }
                        for c in named_children(label) {
                            if let Some(v) = constant(c, src, values) {
                                from.push(v);
                            }
                        }
                    }
                    if !from.is_empty() {
                        return Some((from, vec![g(switch.child_by_field_name("condition").unwrap_or(switch))]));
                    }
                }
            }
            // `if (state == A) { ...write... }`, or the `else` of `if (state != A)`.
            "if_statement" => {
                if let Some(cond) = p.child_by_field_name("condition")
                    && let Some((v, negated)) = tested(cond, src, fields, values)
                {
                    let in_then = p.child_by_field_name("consequence").is_some_and(|c| c.id() == cur.id());
                    if in_then != negated {
                        return Some((v, vec![g(cond)]));
                    }
                }
            }
            // `if (state != A) throw ...;` earlier in the same block.
            "block" | "constructor_body" => {
                for s in named_children(p).into_iter().take_while(|s| s.start_byte() < cur.start_byte()).collect::<Vec<_>>().into_iter().rev() {
                    if s.kind() != "if_statement" || !s.child_by_field_name("consequence").is_some_and(exits) {
                        continue;
                    }
                    if let Some(cond) = s.child_by_field_name("condition")
                        && let Some((v, true)) = tested(cond, src, fields, values)
                    {
                        return Some((v, vec![g(cond)]));
                    }
                }
            }
            _ => {}
        }
        cur = p;
    }
    None
}

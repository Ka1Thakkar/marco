//! Finding closed value sets (state domains) and the fields that hold them.

use std::collections::{BTreeMap, BTreeSet};

use marco_graph::Location;
use tree_sitter::Node;

use crate::model::{Domain, Holder, Realm};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, property_name, string_value, text, unwrap_expr, walk};

/// Values of a Convex validator: `v.union(v.literal("a"), ...)`, possibly in `v.optional(...)`.
pub(crate) fn convex_union_values(node: Node, src: &str) -> Option<Vec<String>> {
    let node = unwrap_expr(node);
    if node.kind() != "call_expression" {
        return None;
    }
    let callee = text(node.child_by_field_name("function")?, src);
    let args = node.child_by_field_name("arguments")?;
    match callee {
        "v.optional" => convex_union_values(named_children(args).into_iter().next()?, src),
        "v.union" => {
            let mut values = Vec::new();
            for arg in named_children(args) {
                let arg = unwrap_expr(arg);
                if arg.kind() != "call_expression" || text(arg.child_by_field_name("function")?, src) != "v.literal" {
                    return None;
                }
                let lit = named_children(arg.child_by_field_name("arguments")?).into_iter().next()?;
                values.push(string_value(lit, src)?);
            }
            (values.len() >= 2).then_some(values)
        }
        _ => None,
    }
}

/// Values of a TS type that is a union of string literals: `"a" | "b"`.
pub(crate) fn ts_union_values(node: Node, src: &str) -> Option<Vec<String>> {
    let mut node = node;
    if node.kind() == "type_annotation" {
        node = node.named_child(0)?;
    }
    if node.kind() != "union_type" {
        return None;
    }
    let mut values = Vec::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if n.kind() == "union_type" {
            let mut kids = named_children(n);
            kids.reverse();
            stack.extend(kids);
        } else if n.kind() == "literal_type" {
            values.push(string_value(n.named_child(0)?, src)?);
        } else {
            return None;
        }
    }
    (values.len() >= 2).then_some(values)
}

/// Literal values of a property type: `"a"` or `"a" | "b"`.
pub(crate) fn ts_literal_values(ty: Node, src: &str) -> Option<Vec<String>> {
    let mut node = ty;
    if node.kind() == "type_annotation" {
        node = node.named_child(0)?;
    }
    if node.kind() == "literal_type" {
        return Some(vec![string_value(node.named_child(0)?, src)?]);
    }
    let mut values = Vec::new();
    if node.kind() != "union_type" {
        return None;
    }
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "union_type" => {
                let mut kids = named_children(n);
                kids.reverse();
                stack.extend(kids);
            }
            "literal_type" => values.push(string_value(n.named_child(0)?, src)?),
            _ => return None,
        }
    }
    Some(values)
}

/// Members of a union type, flattened (`A | B | C`).
pub(crate) fn union_members<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "union_type" => {
                let mut kids = named_children(n);
                kids.reverse();
                stack.extend(kids);
            }
            "parenthesized_type" => stack.extend(n.named_child(0)),
            _ => out.push(n),
        }
    }
    out
}

/// A discriminated union `type S = { status: "a" | "b" } | { status: "c"; x: X }`:
/// fields that every variant declares with literal values, and all their values.
pub(crate) fn discriminated_fields<'t>(value: Node<'t>, src: &str) -> Vec<(String, Vec<String>, Node<'t>)> {
    if value.kind() != "union_type" {
        return Vec::new();
    }
    let members = union_members(value);
    if members.len() < 2 || members.iter().any(|m| m.kind() != "object_type") {
        return Vec::new();
    }
    let mut per_field: BTreeMap<String, (Vec<String>, usize, Node<'t>)> = BTreeMap::new();
    for m in &members {
        for prop in named_children(*m) {
            if prop.kind() != "property_signature" {
                continue;
            }
            let (Some(name), Some(ty)) = (prop.child_by_field_name("name"), prop.child_by_field_name("type")) else { continue };
            let Some(vals) = ts_literal_values(ty, src) else { continue };
            let entry = per_field.entry(property_name(name, src)).or_insert((Vec::new(), 0, prop));
            for v in vals {
                if !entry.0.contains(&v) {
                    entry.0.push(v);
                }
            }
            entry.1 += 1;
        }
    }
    per_field
        .into_iter()
        .filter(|(_, (vals, count, _))| *count == members.len() && vals.len() >= 2)
        .map(|(f, (vals, _, node))| (f, vals, node))
        .collect()
}

/// True when a property signature is one variant's field in a discriminated union.
pub(crate) fn in_discriminated_variant(node: Node) -> bool {
    let Some(obj) = node.parent().filter(|p| p.kind() == "object_type") else { return false };
    let mut cur = obj.parent();
    let mut in_union = false;
    while let Some(n) = cur {
        match n.kind() {
            "union_type" => {
                in_union = true;
                cur = n.parent();
            }
            "parenthesized_type" => cur = n.parent(),
            "type_alias_declaration" => return in_union,
            _ => return false,
        }
    }
    false
}

/// Name of the table when `node` sits inside `<table>: defineTable({...})`.
pub(crate) fn enclosing_table(node: Node, src: &str) -> Option<String> {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if n.kind() == "call_expression"
            && let Some(f) = n.child_by_field_name("function")
            && text(f, src) == "defineTable"
        {
            // defineTable(...) may be followed by .index(...) chains.
            let mut up = n.parent();
            while let Some(p) = up {
                match p.kind() {
                    "pair" => return Some(property_name(p.child_by_field_name("key")?, src)),
                    "variable_declarator" => return Some(text(p.child_by_field_name("name")?, src).to_string()),
                    _ => up = p.parent(),
                }
            }
            return Some("table".into());
        }
        cur = n.parent();
    }
    None
}

/// Name of the interface or type alias that declares a property signature.
pub(crate) fn enclosing_type_name(node: Node, src: &str) -> String {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if matches!(n.kind(), "interface_declaration" | "type_alias_declaration")
            && let Some(name) = n.child_by_field_name("name")
        {
            return text(name, src).to_string();
        }
        cur = n.parent();
    }
    "(anonymous type)".into()
}

pub(crate) fn discover_domains(files: &[SourceFile]) -> Vec<Domain> {
    // Pass 1: named domains (`const x = v.union(...)`, `type X = "a" | "b"`).
    let mut named: BTreeMap<String, usize> = BTreeMap::new();
    let mut domains: Vec<Domain> = Vec::new();
    for file in files {
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |node| match node.kind() {
            "variable_declarator" => {
                let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) else { return };
                if let Some(values) = convex_union_values(value, src) {
                    let name = text(name, src).to_string();
                    named.insert(name.clone(), domains.len());
                    domains.push(new_domain(&name, Realm::Convex, values, loc(file, node)));
                }
            }
            "type_alias_declaration" => {
                let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) else { return };
                if let Some(values) = ts_union_values(value, src) {
                    let name = text(name, src).to_string();
                    named.insert(name.clone(), domains.len());
                    domains.push(new_domain(&name, Realm::Typescript, values, loc(file, node)));
                }
            }
            _ => {}
        });
    }

    // Pass 2: holders (fields typed with a domain) and inline anonymous domains.
    for file in files {
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |node| match node.kind() {
            "pair" => {
                let Some(table) = enclosing_table(node, src) else { return };
                let (Some(key), Some(value)) = (node.child_by_field_name("key"), node.child_by_field_name("value")) else { return };
                let field = property_name(key, src);
                let holder = Holder { owner: table.clone(), field: field.clone(), location: loc(file, node) };
                let value = unwrap_expr(value);
                // `status: readingStatus` or `status: v.optional(readingStatus)`
                let ident = if value.kind() == "identifier" {
                    Some(text(value, src).to_string())
                } else if value.kind() == "call_expression" && value.child_by_field_name("function").map(|f| text(f, src)) == Some("v.optional") {
                    value
                        .child_by_field_name("arguments")
                        .and_then(|a| a.named_child(0))
                        .filter(|a| a.kind() == "identifier")
                        .map(|a| text(a, src).to_string())
                } else {
                    None
                };
                if let Some(idx) = ident.and_then(|i| named.get(&i).copied()) {
                    domains[idx].holders.push(holder);
                } else if let Some(values) = convex_union_values(value, src) {
                    let mut d = new_domain(&format!("{table}.{field}"), Realm::Convex, values, loc(file, node));
                    d.holders.push(holder);
                    domains.push(d);
                }
            }
            "type_alias_declaration" => {
                let (Some(alias), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) else { return };
                let alias = text(alias, src).to_string();
                for (field, values, prop) in discriminated_fields(value, src) {
                    let mut d = new_domain(&format!("{alias}.{field}"), Realm::Typescript, values, loc(file, node));
                    d.holders.push(Holder { owner: alias.clone(), field, location: loc(file, prop) });
                    domains.push(d);
                }
            }
            "property_signature" => {
                if in_discriminated_variant(node) {
                    return;
                }
                let (Some(name), Some(ty)) = (node.child_by_field_name("name"), node.child_by_field_name("type")) else { return };
                let field = property_name(name, src);
                let owner = enclosing_type_name(node, src);
                let holder = Holder { owner: owner.clone(), field: field.clone(), location: loc(file, node) };
                let inner = ty.named_child(0);
                if let Some(idx) = inner.filter(|t| t.kind() == "type_identifier").and_then(|t| named.get(text(t, src)).copied()) {
                    domains[idx].holders.push(holder);
                } else if let Some(values) = ts_union_values(ty, src) {
                    let mut d = new_domain(&format!("{owner}.{field}"), Realm::Typescript, values, loc(file, node));
                    d.holders.push(holder);
                    domains.push(d);
                }
            }
            _ => {}
        });
    }

    domains.retain(|d| !d.holders.is_empty());
    merge_duplicate_domains(domains)
}

pub(crate) fn new_domain(name: &str, realm: Realm, values: Vec<String>, location: Location) -> Domain {
    Domain {
        id: format!(
            "{}:{}",
            match realm {
                Realm::Convex => "convex",
                Realm::Typescript => "ts",
            },
            name
        ),
        name: name.to_string(),
        realm,
        values,
        location,
        holders: Vec::new(),
        initial: Vec::new(),
        transitions: Vec::new(),
        shapes: Vec::new(),
        explicit: false,
    }
}

/// The same union is often declared twice (a Convex validator and a matching
/// TS type in a contracts package). Merge anonymous domains whose field name
/// and value set match, keeping every holder.
pub(crate) fn merge_duplicate_domains(domains: Vec<Domain>) -> Vec<Domain> {
    let mut out: Vec<Domain> = Vec::new();
    for d in domains {
        let key: BTreeSet<&String> = d.values.iter().collect();
        if let Some(existing) = out.iter_mut().find(|e| {
            e.values.iter().collect::<BTreeSet<_>>() == key
                && e.realm == d.realm
                && e.holders.iter().any(|h| d.holders.iter().any(|g| g.field == h.field))
        }) {
            // Name the merged domain after a declared type when one exists.
            if existing.name.starts_with("(anonymous") && !d.name.starts_with("(anonymous") {
                existing.name = d.name.clone();
                existing.id = d.id.clone();
                existing.location = d.location.clone();
                let mut holders = d.holders;
                holders.append(&mut existing.holders);
                existing.holders = holders;
                continue;
            }
            existing.holders.extend(d.holders);
        } else {
            out.push(d);
        }
    }
    out
}

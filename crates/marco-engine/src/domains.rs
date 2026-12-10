//! Finding closed value sets (state domains) and the fields that hold them.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use marco_graph::Location;
use tree_sitter::Node;

use crate::model::{Domain, Holder, Realm};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, property_name, state_value, string_value, text, unwrap_expr, walk};

/// Values of a Convex validator: `v.union(v.literal("a"), ...)`, possibly in `v.optional(...)`.
pub(crate) fn convex_union_values(node: Node, src: &str) -> Option<Vec<String>> {
    let node = unwrap_expr(node);
    if node.kind() != "call_expression" {
        return None;
    }
    let callee = text(crate::syntax::callee(node)?, src);
    let args = node.child_by_field_name("arguments")?;
    match callee {
        "v.optional" => convex_union_values(named_children(args).into_iter().next()?, src),
        "v.union" => {
            let mut values = Vec::new();
            for arg in named_children(args) {
                let arg = unwrap_expr(arg);
                if arg.kind() != "call_expression" || text(crate::syntax::callee(arg)?, src) != "v.literal" {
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
        } else if n.kind() == "comment" {
            // A comment on a member is not one.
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
            "comment" => {}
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
            "comment" => {}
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
            && let Some(f) = crate::syntax::callee(n)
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

/// Name of the interface, type alias or class that declares a property.
/// The `default` a field decorator gives a class field: TypeORM and MikroORM
/// columns (`@Column({ type: "enum", enum: Status, default: Status.Open })`),
/// Mongoose `@Prop({ default: "draft" })`. Any decorator counts, since the
/// option means the same in each of them.
fn decorator_default(field: Node, src: &str) -> Option<String> {
    named_children(field).into_iter().filter(|c| c.kind() == "decorator").find_map(|d| {
        let call = d.named_child(0).filter(|c| c.kind() == "call_expression")?;
        let options = named_children(call.child_by_field_name("arguments")?).into_iter().find(|a| a.kind() == "object")?;
        let pair = named_children(options)
            .into_iter()
            .find(|p| p.kind() == "pair" && p.child_by_field_name("key").is_some_and(|k| property_name(k, src) == "default"))?;
        state_value(pair.child_by_field_name("value")?, src)
    })
}

pub(crate) fn enclosing_type_name(node: Node, src: &str) -> String {
    // A class field belongs to its class; only fields declared on the class body count.
    if node.kind() == "public_field_definition" {
        return node
            .parent()
            .filter(|b| b.kind() == "class_body")
            .and_then(|b| b.parent())
            .and_then(|c| c.child_by_field_name("name"))
            .map(|n| text(n, src).to_string())
            .unwrap_or_else(|| "(anonymous class)".into());
    }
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

/// Values of `z.enum(["a", "b"])`.
fn zod_enum_values(node: Node, src: &str) -> Option<Vec<String>> {
    let node = unwrap_expr(node);
    let f = crate::syntax::callee(node).filter(|_| node.kind() == "call_expression")?;
    let name: String = text(f, src).split_whitespace().collect();
    if !matches!(name.as_str(), "z.enum" | "zod.enum") {
        return None;
    }
    let array = unwrap_expr(node.child_by_field_name("arguments")?.named_child(0)?);
    string_array(array, src)
}

/// Values of `["a", "b"] as const`.
fn const_string_array(node: Node, src: &str) -> Option<Vec<String>> {
    if node.kind() != "as_expression" || !text(node, src).trim_end().ends_with("as const") {
        return None;
    }
    string_array(node.named_child(0)?, src)
}

fn string_array(node: Node, src: &str) -> Option<Vec<String>> {
    if node.kind() != "array" {
        return None;
    }
    let values: Vec<String> = named_children(node).into_iter().map(|n| string_value(n, src)).collect::<Option<_>>()?;
    (values.len() >= 2).then_some(values)
}

/// The constant a type alias names through `typeof`: `(typeof X)[number]`,
/// `typeof X[number]`, or a Zod `z.infer<typeof X>` (also `z.input`, `z.output`).
fn type_of_constant(value: &str) -> Option<String> {
    let v: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    let inner = if let Some(rest) = v.strip_suffix("[number]") {
        rest.trim_start_matches('(').trim_end_matches(')').strip_prefix("typeof")?
    } else {
        let rest = ["z.infer<", "z.input<", "z.output<"].iter().find_map(|p| v.strip_prefix(p))?;
        rest.strip_suffix('>')?.strip_prefix("typeof")?
    };
    (!inner.is_empty() && inner.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')).then(|| inner.to_string())
}

/// The TypeScript namespaces around `node`, outermost first, as a name prefix:
/// `Pty.` for code inside `namespace Pty { ... }`. Names declared in different
/// namespaces are different machines even when they read the same.
pub(crate) fn namespace_prefix(node: Node, src: &str) -> String {
    let mut parts = Vec::new();
    let mut cur = node.parent();
    while let Some(n) = cur {
        if matches!(n.kind(), "internal_module" | "module")
            && let Some(name) = n.child_by_field_name("name")
        {
            parts.push(text(name, src).to_string());
        }
        cur = n.parent();
    }
    parts.reverse();
    parts.into_iter().map(|p| p + ".").collect()
}

/// The schema under Zod modifiers that keep its shape: `.meta()`, `.describe()`,
/// `.strict()`, `.optional()` and the like.
fn zod_core<'t>(mut node: Node<'t>, src: &str) -> Node<'t> {
    loop {
        node = unwrap_expr(node);
        let Some(f) = crate::syntax::callee(node).filter(|f| node.kind() == "call_expression" && f.kind() == "member_expression") else {
            return node;
        };
        let method = f.child_by_field_name("property").map(|p| text(p, src)).unwrap_or("");
        if !matches!(
            method,
            "meta"
                | "describe"
                | "strict"
                | "passthrough"
                | "strip"
                | "openapi"
                | "brand"
                | "readonly"
                | "optional"
                | "nullable"
                | "nullish"
                | "default"
                | "catch"
        ) {
            return node;
        }
        let Some(inner) = f.child_by_field_name("object") else { return node };
        node = inner;
    }
}

/// The function a Zod schema is built with (`z.object`) and its arguments.
fn zod_call<'t, 's>(node: Node<'t>, src: &'s str) -> Option<(&'s str, Vec<Node<'t>>)> {
    let node = zod_core(node, src);
    // `z.object(...)`, also written across lines (`z\n  .object(...)`).
    let f = crate::syntax::callee(node).filter(|f| node.kind() == "call_expression" && f.kind() == "member_expression")?;
    f.child_by_field_name("object").filter(|o| matches!(text(*o, src), "z" | "zod"))?;
    let name = text(f.child_by_field_name("property")?, src);
    let args = named_children(node.child_by_field_name("arguments")?);
    Some((name, args))
}

/// Fields of a Zod object schema that hold a closed set: `{ status: z.enum([...]) }`
/// gives the values, `{ status: StatusSchema }` names a domain. For a union of
/// objects (`z.union`, `z.discriminatedUnion`), the fields every member gives
/// a literal (`type: z.literal("idle")`), with all their values.
enum ZodField<'t> {
    Values(Vec<String>, Node<'t>),
    Named(String, Node<'t>),
}

fn zod_fields<'t>(schema: Node<'t>, src: &str) -> Vec<(String, ZodField<'t>)> {
    let Some((kind, args)) = zod_call(schema, src) else { return Vec::new() };
    let pairs = |obj: Node<'t>| -> Vec<(String, Node<'t>, Node<'t>)> {
        named_children(unwrap_expr(obj))
            .into_iter()
            .filter(|p| p.kind() == "pair")
            .filter_map(|p| Some((property_name(p.child_by_field_name("key")?, src), zod_core(p.child_by_field_name("value")?, src), p)))
            .collect()
    };
    match kind {
        "object" => {
            let Some(obj) = args.first().filter(|o| unwrap_expr(**o).kind() == "object") else { return Vec::new() };
            pairs(*obj)
                .into_iter()
                .filter_map(|(field, value, pair)| {
                    if let Some(values) = zod_enum_values(value, src) {
                        Some((field, ZodField::Values(values, pair)))
                    } else if value.kind() == "identifier" {
                        Some((field, ZodField::Named(text(value, src).to_string(), pair)))
                    } else {
                        None
                    }
                })
                .collect()
        }
        "union" | "discriminatedUnion" => {
            let Some(list) = args.iter().copied().map(unwrap_expr).find(|a| a.kind() == "array") else { return Vec::new() };
            let members = named_children(list);
            let mut per_field: BTreeMap<String, (Vec<String>, usize, Node<'t>)> = BTreeMap::new();
            for m in &members {
                let Some(("object", margs)) = zod_call(*m, src) else { return Vec::new() };
                let Some(obj) = margs.first() else { return Vec::new() };
                for (field, value, pair) in pairs(*obj) {
                    let Some(("literal", lit)) = zod_call(value, src) else { continue };
                    let Some(v) = lit.first().and_then(|l| string_value(*l, src)) else { continue };
                    let e = per_field.entry(field).or_insert((Vec::new(), 0, pair));
                    if !e.0.contains(&v) {
                        e.0.push(v);
                    }
                    e.1 += 1;
                }
            }
            per_field
                .into_iter()
                .filter(|(_, (values, count, _))| *count == members.len() && values.len() >= 2)
                .map(|(f, (values, _, pair))| (f, ZodField::Values(values, pair)))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// `const [status, setStatus] = useState<T>(init)` in a component or hook.
pub(crate) struct UseState<'t> {
    pub declarator: Node<'t>,
    /// The function that owns the state (the component or hook).
    pub owner: String,
    pub owner_node: Node<'t>,
    pub value: String,
    pub setter: String,
    pub ty: Option<Node<'t>>,
    pub init: Option<Node<'t>>,
}

/// A React state binding, when `node` is one. The state variable is the holder:
/// its owner is the enclosing named function, its field the variable's name.
pub(crate) fn use_state<'t>(node: Node<'t>, src: &str) -> Option<UseState<'t>> {
    if node.kind() != "variable_declarator" {
        return None;
    }
    let pattern = node.child_by_field_name("name").filter(|p| p.kind() == "array_pattern")?;
    let names = named_children(pattern);
    let [value, setter] = names[..] else { return None };
    if value.kind() != "identifier" || setter.kind() != "identifier" {
        return None;
    }
    let call = unwrap_expr(node.child_by_field_name("value")?);
    let f = crate::syntax::callee(call).filter(|_| call.kind() == "call_expression")?;
    if !matches!(text(f, src), "useState" | "React.useState") {
        return None;
    }
    let ty = call.child_by_field_name("type_arguments").and_then(|t| t.named_child(0));
    let init = call.child_by_field_name("arguments").and_then(|a| a.named_child(0));
    let mut cur = node.parent();
    let (owner, owner_node) = loop {
        let n = cur?;
        if crate::syntax::is_function(n) {
            let name = n
                .child_by_field_name("name")
                .or_else(|| n.parent().filter(|p| p.kind() == "variable_declarator").and_then(|p| p.child_by_field_name("name")));
            if let Some(name) = name {
                break (text(name, src).to_string(), n);
            }
        }
        cur = n.parent();
    };
    Some(UseState { declarator: node, owner, owner_node, value: text(value, src).into(), setter: text(setter, src).into(), ty, init })
}

/// Members of a TS `enum`, as (member name, state value). A string initializer
/// is the value; otherwise the member name is (numeric enums read as names).
fn enum_members(node: Node, src: &str) -> Option<Vec<(String, String)>> {
    let body = node.child_by_field_name("body")?;
    let mut out = Vec::new();
    for m in named_children(body) {
        match m.kind() {
            "property_identifier" => out.push((text(m, src).to_string(), text(m, src).to_string())),
            "enum_assignment" => {
                let name = property_name(m.child_by_field_name("name")?, src);
                let value = m.child_by_field_name("value").and_then(|v| string_value(unwrap_expr(v), src)).unwrap_or_else(|| name.clone());
                out.push((name, value));
            }
            _ => {}
        }
    }
    (out.len() >= 2).then_some(out)
}

/// Every TS enum in the workspace by name. Enums that share a name but not
/// their members are left out: a member could mean either.
pub(crate) fn enums(files: &[SourceFile]) -> HashMap<String, HashMap<String, String>> {
    let mut out: HashMap<String, Option<HashMap<String, String>>> = HashMap::new();
    for file in files {
        walk(file.tree_root(), &mut |node| {
            if node.kind() != "enum_declaration" {
                return;
            }
            let (Some(name), Some(members)) = (node.child_by_field_name("name"), enum_members(node, &file.text)) else { return };
            let members: HashMap<String, String> = members.into_iter().collect();
            out.entry(text(name, &file.text).to_string())
                .and_modify(|e| {
                    if e.as_ref() != Some(&members) {
                        *e = None;
                    }
                })
                .or_insert(Some(members));
        });
    }
    out.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect()
}

pub(crate) fn discover_domains(files: &[SourceFile]) -> Vec<Domain> {
    // Pass 1: named domains (`const x = v.union(...)`, `type X = "a" | "b"`,
    // `enum X {...}`, `const X = z.enum([...])`), and constant string arrays
    // (`const X = ["a", "b"] as const`) that a type can name with `typeof X[number]`.
    let mut named: BTreeMap<String, usize> = BTreeMap::new();
    let mut domains: Vec<Domain> = Vec::new();
    let mut arrays: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut aliases: Vec<(String, String, Location)> = Vec::new();
    for file in files {
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |node| match node.kind() {
            "variable_declarator" => {
                let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) else { return };
                let name = text(name, src).to_string();
                if let Some(values) = convex_union_values(value, src) {
                    named.insert(name.clone(), domains.len());
                    domains.push(new_domain(&name, Realm::Convex, values, loc(file, node)));
                } else if let Some(values) = zod_enum_values(value, src) {
                    named.insert(name.clone(), domains.len());
                    domains.push(new_domain(&format!("{}{name}", namespace_prefix(node, src)), Realm::Typescript, values, loc(file, node)));
                } else if let Some(values) = const_string_array(value, src) {
                    arrays.insert(name, values);
                }
            }
            "type_alias_declaration" => {
                let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) else { return };
                let name = text(name, src).to_string();
                if let Some(values) = ts_union_values(value, src) {
                    named.insert(name.clone(), domains.len());
                    domains.push(new_domain(&format!("{}{name}", namespace_prefix(node, src)), Realm::Typescript, values, loc(file, node)));
                } else if let Some(target) = type_of_constant(text(value, src)) {
                    aliases.push((name, target, loc(file, node)));
                }
            }
            "enum_declaration" => {
                let (Some(name), Some(members)) = (node.child_by_field_name("name"), enum_members(node, src)) else { return };
                let name = text(name, src).to_string();
                let mut values: Vec<String> = Vec::new();
                for (_, v) in members {
                    if !values.contains(&v) {
                        values.push(v);
                    }
                }
                named.insert(name.clone(), domains.len());
                domains.push(new_domain(&format!("{}{name}", namespace_prefix(node, src)), Realm::Typescript, values, loc(file, node)));
            }
            _ => {}
        });
    }

    // `type Status = (typeof STATUSES)[number]` and `type Status = z.infer<typeof StatusSchema>`.
    for (alias, target, location) in aliases {
        if let Some(&idx) = named.get(&target) {
            named.entry(alias).or_insert(idx);
        } else if let Some(values) = arrays.get(&target) {
            named.insert(alias.clone(), domains.len());
            domains.push(new_domain(&alias, Realm::Typescript, values.clone(), location));
        }
    }

    // Pass 2: holders (fields typed with a domain) and inline anonymous domains.
    for file in files {
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |node| match node.kind() {
            "variable_declarator" => {
                // `const Info = z.object({ status: z.enum([...]) })`: Info.status.
                if let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value"))
                    && name.kind() == "identifier"
                {
                    let owner = text(name, src).to_string();
                    let prefix = namespace_prefix(node, src);
                    for (field, f) in zod_fields(value, src) {
                        match f {
                            ZodField::Values(values, pair) => {
                                let mut d = new_domain(&format!("{prefix}{owner}.{field}"), Realm::Typescript, values, loc(file, pair));
                                d.holders.push(Holder { owner: owner.clone(), field, location: loc(file, pair), default: None, local: false });
                                domains.push(d);
                            }
                            ZodField::Named(schema, pair) => {
                                if let Some(&idx) = named.get(&schema) {
                                    domains[idx].holders.push(Holder {
                                        owner: owner.clone(),
                                        field,
                                        location: loc(file, pair),
                                        default: None,
                                        local: false,
                                    });
                                }
                            }
                        }
                    }
                }
                // `useState<Status>(...)` or `useState<"a" | "b">(...)`.
                let Some(state) = use_state(node, src) else { return };
                let Some(ty) = state.ty else { return };
                let holder = Holder { owner: state.owner.clone(), field: state.value.clone(), location: loc(file, node), default: None, local: true };
                if ty.kind() == "type_identifier"
                    && let Some(&idx) = named.get(text(ty, src))
                {
                    domains[idx].holders.push(holder);
                } else if let Some(values) = ts_union_values(ty, src) {
                    let mut d = new_domain(&format!("{}.{}", state.owner, state.value), Realm::Typescript, values, loc(file, node));
                    d.holders.push(holder);
                    domains.push(d);
                }
            }
            "pair" => {
                let Some(table) = enclosing_table(node, src) else { return };
                let (Some(key), Some(value)) = (node.child_by_field_name("key"), node.child_by_field_name("value")) else { return };
                let field = property_name(key, src);
                let holder = Holder { owner: table.clone(), field: field.clone(), location: loc(file, node), default: None, local: false };
                let value = unwrap_expr(value);
                // `status: readingStatus` or `status: v.optional(readingStatus)`
                let ident = if value.kind() == "identifier" {
                    Some(text(value, src).to_string())
                } else if value.kind() == "call_expression" && crate::syntax::callee(value).map(|f| text(f, src)) == Some("v.optional") {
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
                    let mut d = new_domain(&format!("{}{alias}.{field}", namespace_prefix(node, src)), Realm::Typescript, values, loc(file, node));
                    d.holders.push(Holder { owner: alias.clone(), field, location: loc(file, prop), default: None, local: false });
                    domains.push(d);
                }
            }
            "property_signature" | "public_field_definition" => {
                if in_discriminated_variant(node) {
                    return;
                }
                let (Some(name), Some(ty)) = (node.child_by_field_name("name"), node.child_by_field_name("type")) else { return };
                let field = property_name(name, src);
                let owner = enclosing_type_name(node, src);
                let holder = Holder {
                    owner: owner.clone(),
                    field: field.clone(),
                    location: loc(file, node),
                    default: decorator_default(node, src),
                    local: false,
                };
                let inner = ty.named_child(0);
                if let Some(idx) = inner.filter(|t| t.kind() == "type_identifier").and_then(|t| named.get(text(t, src)).copied()) {
                    domains[idx].holders.push(holder);
                } else if let Some(values) = ts_union_values(ty, src) {
                    let mut d = new_domain(&format!("{}{owner}.{field}", namespace_prefix(node, src)), Realm::Typescript, values, loc(file, node));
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
                Realm::Prisma => "prisma",
                Realm::Typescript => "ts",
                Realm::Lang(id) => id,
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

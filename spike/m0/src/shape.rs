//! The structure of the value that holds a state: a Convex table's document or
//! a TypeScript interface/type, as a JSON Schema plus example JSON.
//!
//! For discriminated unions (`{ status: "a" } | { status: "b"; data: D }`) each
//! state gets its own example, because each state carries different fields.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;
use serde_json::{Map, Value, json};
use tree_sitter::Node;

use super::{Domain, Location, Realm, SourceFile, named_children, property_name, string_value, text, unwrap_expr, walk};

/// Named types expand until they repeat (a recursive type) or this safety
/// limit is reached; in practice only recursion stops expansion.
const MAX_DEPTH: usize = 16;

#[derive(Debug, Clone)]
enum Shape {
    String,
    Number,
    Boolean,
    Null,
    Any,
    Id(String),
    Literal(String),
    Enum(Vec<String>),
    Array(Box<Shape>),
    Object(Vec<Field>),
    Union(Vec<Shape>),
    /// A named type we did not expand (too deep, external, or unknown).
    Ref(String),
}

#[derive(Debug, Clone)]
struct Field {
    name: String,
    shape: Shape,
    optional: bool,
}

/// The shape of one holder's owner, ready to print.
#[derive(Debug, Clone, Serialize)]
pub struct ShapeOut {
    pub owner: String,
    pub location: Location,
    /// JSON Schema (2020-12) for the whole value.
    pub schema: Value,
    /// One example per state value when the shape differs by state
    /// (discriminated unions); otherwise a single example under "*".
    pub examples: BTreeMap<String, Value>,
    pub optional_fields: Vec<String>,
    /// Fields inside the value that can take several shapes, with every shape.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<Alternatives>,
}

/// A nested field whose type is a union of objects (`lastResult` in `SyncStatus`).
#[derive(Debug, Clone, Serialize)]
pub struct Alternatives {
    /// Dotted path to the field, e.g. `lastResult` or `progress.problem`.
    pub path: String,
    /// The field that tells the shapes apart, when there is one (e.g. `status`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discriminator: Option<String>,
    /// One example per shape, labelled by the discriminator value when known.
    pub variants: Vec<(String, Value)>,
}

struct Decl<'t> {
    node: Node<'t>,
    file: &'t SourceFile,
}

struct Index<'t> {
    /// TS interfaces and type aliases: name -> body/value node.
    types: HashMap<String, Decl<'t>>,
    /// Convex validators held in constants: `const x = v.union(...)`.
    validators: HashMap<String, Decl<'t>>,
    /// Convex tables: name -> the object passed to `defineTable`.
    tables: HashMap<String, Decl<'t>>,
}

fn build_index(files: &[SourceFile]) -> Index<'_> {
    let mut index = Index { types: HashMap::new(), validators: HashMap::new(), tables: HashMap::new() };
    for file in files {
        let src = file.text.as_str();
        walk(file.tree.root_node(), &mut |node| match node.kind() {
            "interface_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    index.types.entry(text(name, src).to_string()).or_insert(Decl { node, file });
                }
            }
            "type_alias_declaration" => {
                if let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) {
                    index.types.entry(text(name, src).to_string()).or_insert(Decl { node: value, file });
                }
            }
            "variable_declarator" => {
                let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) else { return };
                let value = unwrap_expr(value);
                if value.kind() == "call_expression"
                    && value.child_by_field_name("function").map(|f| text(f, src).starts_with("v.")).unwrap_or(false)
                {
                    index.validators.entry(text(name, src).to_string()).or_insert(Decl { node: value, file });
                }
            }
            "pair" => {
                let (Some(key), Some(value)) = (node.child_by_field_name("key"), node.child_by_field_name("value")) else { return };
                if let Some(obj) = define_table_object(value, src) {
                    index.tables.entry(property_name(key, src)).or_insert(Decl { node: obj, file });
                }
            }
            _ => {}
        });
    }
    index
}

/// The object argument of `defineTable({...})`, also behind `.index(...)` chains.
fn define_table_object<'t>(value: Node<'t>, src: &str) -> Option<Node<'t>> {
    let mut found = None;
    walk(value, &mut |n| {
        if found.is_none()
            && n.kind() == "call_expression"
            && n.child_by_field_name("function").map(|f| text(f, src)) == Some("defineTable")
        {
            found = n.child_by_field_name("arguments").and_then(|a| a.named_child(0)).map(unwrap_expr).filter(|o| o.kind() == "object");
        }
    });
    found
}

// ------------------------------------------------------------ Convex ---

fn convex_shape(node: Node, file: &SourceFile, index: &Index, depth: usize, seen: &mut HashSet<String>) -> (Shape, bool) {
    let src = file.text.as_str();
    let node = unwrap_expr(node);
    if node.kind() == "identifier" {
        let name = text(node, src).to_string();
        if let Some(decl) = index.validators.get(&name) {
            if seen.contains(&name) {
                return (Shape::Ref(format!("{name}, recursive")), false);
            }
            if depth < MAX_DEPTH {
                seen.insert(name.clone());
                let out = convex_shape(decl.node, decl.file, index, depth + 1, seen);
                seen.remove(&name);
                return out;
            }
        }
        return (Shape::Ref(name), false);
    }
    if node.kind() != "call_expression" {
        return (Shape::Any, false);
    }
    let callee = node.child_by_field_name("function").map(|f| text(f, src)).unwrap_or("");
    let args: Vec<Node> = node.child_by_field_name("arguments").map(named_children).unwrap_or_default();
    let shape = match callee {
        "v.string" | "v.bytes" => Shape::String,
        "v.number" | "v.float64" | "v.int64" => Shape::Number,
        "v.boolean" => Shape::Boolean,
        "v.null" => Shape::Null,
        "v.any" => Shape::Any,
        "v.id" => Shape::Id(args.first().and_then(|a| string_value(*a, src)).unwrap_or_default()),
        "v.literal" => match args.first() {
            Some(a) => string_value(*a, src).map(Shape::Literal).unwrap_or(Shape::Any),
            None => Shape::Any,
        },
        "v.optional" => {
            let inner = args.first().map(|a| convex_shape(*a, file, index, depth, seen).0).unwrap_or(Shape::Any);
            return (inner, true);
        }
        "v.array" => Shape::Array(Box::new(args.first().map(|a| convex_shape(*a, file, index, depth, seen).0).unwrap_or(Shape::Any))),
        "v.object" => match args.first().map(|a| unwrap_expr(*a)) {
            Some(obj) if obj.kind() == "object" => convex_object(obj, file, index, depth + 1, seen),
            _ => Shape::Object(Vec::new()),
        },
        "v.record" => Shape::Object(Vec::new()),
        "v.union" => {
            let members: Vec<Shape> = args.iter().map(|a| convex_shape(*a, file, index, depth, seen).0).collect();
            union_of(members)
        }
        _ => Shape::Any,
    };
    (shape, false)
}

fn convex_object(obj: Node, file: &SourceFile, index: &Index, depth: usize, seen: &mut HashSet<String>) -> Shape {
    let src = file.text.as_str();
    let mut fields = Vec::new();
    for pair in named_children(obj) {
        if pair.kind() != "pair" {
            continue;
        }
        let (Some(k), Some(v)) = (pair.child_by_field_name("key"), pair.child_by_field_name("value")) else { continue };
        let (shape, optional) = convex_shape(v, file, index, depth, seen);
        fields.push(Field { name: property_name(k, src), shape, optional });
    }
    Shape::Object(fields)
}

// -------------------------------------------------------- TypeScript ---

fn ts_shape(node: Node, file: &SourceFile, index: &Index, depth: usize, seen: &mut HashSet<String>) -> Shape {
    let src = file.text.as_str();
    match node.kind() {
        "type_annotation" | "parenthesized_type" | "readonly_type" => match node.named_child(0) {
            Some(inner) => ts_shape(inner, file, index, depth, seen),
            None => Shape::Any,
        },
        "predefined_type" => match text(node, src) {
            "string" => Shape::String,
            "number" | "bigint" => Shape::Number,
            "boolean" => Shape::Boolean,
            "null" | "undefined" | "void" => Shape::Null,
            _ => Shape::Any,
        },
        "literal_type" => match node.named_child(0) {
            Some(lit) if lit.kind() == "string" => string_value(lit, src).map(Shape::Literal).unwrap_or(Shape::Any),
            Some(lit) if lit.kind() == "number" => Shape::Number,
            Some(lit) if matches!(lit.kind(), "true" | "false") => Shape::Boolean,
            Some(lit) if matches!(lit.kind(), "null" | "undefined") => Shape::Null,
            _ => Shape::Any,
        },
        "array_type" => Shape::Array(Box::new(node.named_child(0).map(|n| ts_shape(n, file, index, depth, seen)).unwrap_or(Shape::Any))),
        "union_type" => {
            let members: Vec<Shape> = named_children(node).into_iter().map(|n| ts_shape(n, file, index, depth, seen)).collect();
            union_of(members)
        }
        "object_type" | "interface_body" => ts_object(node, file, index, depth + 1, seen),
        // `interface A extends B, C { ... }`: B's and C's fields, then A's own.
        "interface_declaration" => {
            let mut parts = Vec::new();
            for child in named_children(node) {
                if child.kind() == "extends_type_clause" {
                    for base in named_children(child) {
                        parts.push(ts_shape(base, file, index, depth, seen));
                    }
                }
            }
            if let Some(body) = node.child_by_field_name("body") {
                parts.push(ts_object(body, file, index, depth + 1, seen));
            }
            intersect(parts)
        }
        // `A & B`: merge the fields; a union inside distributes (`A & (B | C)`).
        "intersection_type" => {
            let parts: Vec<Shape> = named_children(node).into_iter().map(|n| ts_shape(n, file, index, depth, seen)).collect();
            intersect(parts)
        }
        "generic_type" => {
            let name = node.child_by_field_name("name").map(|n| text(n, src)).unwrap_or("");
            let args: Vec<Node> = node.child_by_field_name("type_arguments").map(named_children).unwrap_or_default();
            match name {
                "Array" | "ReadonlyArray" => {
                    Shape::Array(Box::new(args.first().map(|a| ts_shape(*a, file, index, depth, seen)).unwrap_or(Shape::Any)))
                }
                "Partial" | "Readonly" => args.first().map(|a| ts_shape(*a, file, index, depth, seen)).unwrap_or(Shape::Any),
                "Record" | "Map" => Shape::Object(Vec::new()),
                // A generic type declared in the repo (`EntityId<"note">`): expand its
                // declaration, ignoring the type arguments.
                _ => match index.types.get(name) {
                    Some(decl) if depth < MAX_DEPTH && !seen.contains(name) => {
                        seen.insert(name.to_string());
                        let out = ts_shape(decl.node, decl.file, index, depth + 1, seen);
                        seen.remove(name);
                        out
                    }
                    _ => Shape::Ref(text(node, src).to_string()),
                },
            }
        }
        "type_identifier" | "nested_type_identifier" => {
            let name = text(node, src).to_string();
            if let Some(decl) = index.types.get(&name) {
                if seen.contains(&name) {
                    return Shape::Ref(format!("{name}, recursive"));
                }
                if depth < MAX_DEPTH {
                    seen.insert(name.clone());
                    let out = ts_shape(decl.node, decl.file, index, depth + 1, seen);
                    seen.remove(&name);
                    return out;
                }
            }
            // Not declared in this repo (a library type) or recursive.
            Shape::Ref(name)
        }
        _ => Shape::Any,
    }
}

fn ts_object(node: Node, file: &SourceFile, index: &Index, depth: usize, seen: &mut HashSet<String>) -> Shape {
    let src = file.text.as_str();
    let mut fields = Vec::new();
    for prop in named_children(node) {
        if prop.kind() != "property_signature" {
            continue; // methods and index signatures are not data
        }
        let Some(name) = prop.child_by_field_name("name") else { continue };
        let optional = {
            let mut cursor = prop.walk();
            prop.children(&mut cursor).any(|c| c.kind() == "?")
        };
        let shape = match prop.child_by_field_name("type") {
            Some(t) => ts_shape(t, file, index, depth, seen),
            None => Shape::Any,
        };
        // `x: T | undefined` is optional too.
        let (shape, optional) = match shape {
            Shape::Union(members) if members.iter().any(|m| matches!(m, Shape::Null)) && members.len() == 2 => {
                (members.into_iter().find(|m| !matches!(m, Shape::Null)).unwrap_or(Shape::Any), true)
            }
            other => (other, optional),
        };
        fields.push(Field { name: property_name(name, src), shape, optional });
    }
    Shape::Object(fields)
}

/// Merge object shapes; a union member distributes over the others.
fn intersect(parts: Vec<Shape>) -> Shape {
    // A branded primitive (`string & { readonly __brand: "x" }`) is still that primitive.
    if let Some(p) = parts.iter().find(|p| matches!(p, Shape::String | Shape::Number | Shape::Boolean | Shape::Id(_))) {
        return p.clone();
    }
    let mut variants: Vec<Vec<Field>> = vec![Vec::new()];
    for part in parts {
        match part {
            Shape::Object(fields) => {
                for v in variants.iter_mut() {
                    merge_fields(v, &fields);
                }
            }
            Shape::Union(members) if members.iter().all(|m| matches!(m, Shape::Object(_))) => {
                let mut next = Vec::new();
                for v in &variants {
                    for m in &members {
                        if let Shape::Object(fields) = m {
                            let mut merged = v.clone();
                            merge_fields(&mut merged, fields);
                            next.push(merged);
                        }
                    }
                }
                variants = next;
            }
            _ => {}
        }
    }
    if variants.len() == 1 {
        Shape::Object(variants.pop().unwrap_or_default())
    } else {
        Shape::Union(variants.into_iter().map(Shape::Object).collect())
    }
}

fn merge_fields(into: &mut Vec<Field>, fields: &[Field]) {
    for f in fields {
        match into.iter_mut().find(|g| g.name == f.name) {
            Some(existing) => *existing = f.clone(),
            None => into.push(f.clone()),
        }
    }
}

/// Literal-only unions become enums; others stay unions.
fn union_of(members: Vec<Shape>) -> Shape {
    // `A | B | C` parses as nested unions; flatten them.
    let members: Vec<Shape> = members
        .into_iter()
        .flat_map(|m| match m {
            Shape::Union(inner) => inner,
            other => vec![other],
        })
        .collect();
    if !members.is_empty() && members.iter().all(|m| matches!(m, Shape::Literal(_) | Shape::Enum(_))) {
        let mut values = Vec::new();
        for m in members {
            match m {
                Shape::Literal(v) => values.push(v),
                Shape::Enum(vs) => values.extend(vs),
                _ => {}
            }
        }
        return Shape::Enum(values);
    }
    Shape::Union(members)
}

// ------------------------------------------------------------ output ---

fn schema(shape: &Shape) -> Value {
    match shape {
        Shape::String => json!({ "type": "string" }),
        Shape::Number => json!({ "type": "number" }),
        Shape::Boolean => json!({ "type": "boolean" }),
        Shape::Null => json!({ "type": "null" }),
        Shape::Any => json!({}),
        Shape::Id(t) => json!({ "type": "string", "description": format!("Id of a {t} document") }),
        Shape::Literal(v) => json!({ "const": v }),
        Shape::Enum(vs) => json!({ "enum": vs }),
        Shape::Array(inner) => json!({ "type": "array", "items": schema(inner) }),
        Shape::Object(fields) => {
            let mut props = Map::new();
            let mut required = Vec::new();
            for f in fields {
                props.insert(f.name.clone(), schema(&f.shape));
                if !f.optional {
                    required.push(Value::String(f.name.clone()));
                }
            }
            json!({ "type": "object", "properties": props, "required": required })
        }
        Shape::Union(members) => json!({ "oneOf": members.iter().map(schema).collect::<Vec<_>>() }),
        Shape::Ref(name) => json!({ "description": format!("{name} (not expanded)") }),
    }
}

/// An example value. `state` pins the state field to one value.
fn example(shape: &Shape, state: Option<(&str, &str)>) -> Value {
    match shape {
        Shape::String => json!("text"),
        Shape::Number => json!(0),
        Shape::Boolean => json!(false),
        Shape::Null => Value::Null,
        Shape::Any => json!({}),
        Shape::Id(t) => json!(format!("<{t} id>")),
        Shape::Literal(v) => json!(v),
        Shape::Enum(vs) => json!(vs.first().cloned().unwrap_or_default()),
        Shape::Array(inner) => json!([example(inner, None)]),
        Shape::Object(fields) => {
            let mut obj = Map::new();
            for f in fields {
                let value = match state {
                    Some((field, value)) if field == f.name => json!(value),
                    _ => example(&f.shape, None),
                };
                obj.insert(f.name.clone(), value);
            }
            Value::Object(obj)
        }
        Shape::Union(members) => members
            .iter()
            .find(|m| !matches!(m, Shape::Null))
            .map(|m| example(m, state))
            .unwrap_or(Value::Null),
        Shape::Ref(name) => json!(format!("<{name}>")),
    }
}

/// For a union of objects, the variant whose state field allows `value`.
fn variant_for<'a>(members: &'a [Shape], field: &str, value: &str) -> Option<&'a Shape> {
    members.iter().find(|m| match m {
        Shape::Object(fields) => fields.iter().any(|f| {
            f.name == field
                && match &f.shape {
                    Shape::Literal(v) => v == value,
                    Shape::Enum(vs) => vs.iter().any(|v| v == value),
                    _ => false,
                }
        }),
        _ => false,
    })
}

/// The field every object variant declares with literal values, if any.
fn discriminator(members: &[Shape]) -> Option<String> {
    let Shape::Object(first) = members.first()? else { return None };
    first
        .iter()
        .filter(|f| matches!(f.shape, Shape::Literal(_) | Shape::Enum(_)))
        .map(|f| f.name.clone())
        .find(|name| {
            members.iter().all(|m| match m {
                Shape::Object(fields) => fields.iter().any(|f| &f.name == name && matches!(f.shape, Shape::Literal(_) | Shape::Enum(_))),
                _ => false,
            })
        })
}

/// Nested fields (not the top level) whose type is a union of two or more objects.
fn collect_alternatives(shape: &Shape, path: &str, out: &mut Vec<Alternatives>) {
    let Shape::Object(fields) = shape else { return };
    for f in fields {
        let field_path = if path.is_empty() { f.name.clone() } else { format!("{path}.{}", f.name) };
        let inner = match &f.shape {
            Shape::Array(item) => item.as_ref(),
            other => other,
        };
        match inner {
            Shape::Union(members) => {
                let objects: Vec<Shape> = members.iter().filter(|m| matches!(m, Shape::Object(_))).cloned().collect();
                if objects.len() >= 2 {
                    let disc = discriminator(&objects);
                    let mut variants = Vec::new();
                    for (i, m) in objects.iter().enumerate() {
                        let label = match (&disc, m) {
                            (Some(d), Shape::Object(fs)) => fs
                                .iter()
                                .find(|x| &x.name == d)
                                .map(|x| match &x.shape {
                                    Shape::Literal(v) => v.clone(),
                                    Shape::Enum(vs) => vs.join(" | "),
                                    _ => format!("shape {}", i + 1),
                                })
                                .unwrap_or_else(|| format!("shape {}", i + 1)),
                            _ => format!("shape {}", i + 1),
                        };
                        variants.push((label, example(m, None)));
                    }
                    out.push(Alternatives { path: field_path.clone(), discriminator: disc, variants });
                }
                for m in &objects {
                    collect_alternatives(m, &field_path, out);
                }
            }
            Shape::Object(_) => collect_alternatives(inner, &field_path, out),
            _ => {}
        }
    }
}

fn optional_fields(shape: &Shape) -> Vec<String> {
    match shape {
        Shape::Object(fields) => fields.iter().filter(|f| f.optional).map(|f| f.name.clone()).collect(),
        _ => Vec::new(),
    }
}

/// Attach the owner's shape to every domain: the table document for Convex
/// domains, the interface or type for TS domains.
pub fn attach_shapes(files: &[SourceFile], domains: &mut [Domain]) {
    let index = build_index(files);
    for d in domains.iter_mut() {
        let mut done: HashSet<String> = HashSet::new();
        for h in d.holders.clone() {
            if done.len() >= 3 || !done.insert(h.owner.clone()) {
                continue;
            }
            let mut seen = HashSet::new();
            let (shape, decl) = match d.realm {
                Realm::Convex => match index.tables.get(&h.owner) {
                    Some(decl) => (convex_object(decl.node, decl.file, &index, 1, &mut seen), decl),
                    None => continue,
                },
                Realm::Typescript => match index.types.get(&h.owner) {
                    Some(decl) => {
                        seen.insert(h.owner.clone());
                        (ts_shape(decl.node, decl.file, &index, 0, &mut seen), decl)
                    }
                    None => continue,
                },
            };
            let mut examples = BTreeMap::new();
            match &shape {
                Shape::Union(members) => {
                    // A discriminated union: each state has its own fields.
                    for value in &d.values {
                        if let Some(variant) = variant_for(members, &h.field, value) {
                            examples.insert(value.clone(), example(variant, Some((&h.field, value))));
                        }
                    }
                }
                _ => {
                    examples.insert("*".to_string(), example(&shape, None));
                }
            }
            let location = Location { file: decl.file.rel.clone(), line: decl.node.start_position().row + 1 };
            let mut alternatives = Vec::new();
            match &shape {
                Shape::Union(members) => {
                    for m in members {
                        collect_alternatives(m, "", &mut alternatives);
                    }
                }
                other => collect_alternatives(other, "", &mut alternatives),
            }
            // The same nested union can appear in several top-level variants.
            let mut seen_paths = HashSet::new();
            alternatives.retain(|a| seen_paths.insert(a.path.clone()));
            d.shapes.push(ShapeOut {
                owner: h.owner.clone(),
                location,
                schema: schema(&shape),
                optional_fields: optional_fields(&shape),
                examples,
                alternatives,
            });
        }
    }
}

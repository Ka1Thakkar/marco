//! Small tree-sitter helpers shared by the analyses.

use marco_graph::Location;
use tree_sitter::Node;

use crate::source::SourceFile;

pub(crate) fn text<'a>(node: Node, src: &'a str) -> &'a str {
    node.utf8_text(src.as_bytes()).unwrap_or("")
}

pub(crate) fn loc(file: &SourceFile, node: Node) -> Location {
    let p = node.start_position();
    Location { file: file.rel.clone(), line: p.row + 1, column: p.column + 1 }
}

pub(crate) fn children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}

pub(crate) fn named_children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

pub(crate) fn walk<'t>(node: Node<'t>, f: &mut dyn FnMut(Node<'t>)) {
    f(node);
    for child in named_children(node) {
        walk(child, f);
    }
}

/// The unquoted value of a string literal node.
pub(crate) fn string_value(node: Node, src: &str) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let raw = text(node, src);
    Some(raw.trim_matches(|c| c == '"' || c == '\'').to_string())
}

/// Strip wrappers that don't change the value: parentheses, `as const`, `satisfies`, `!`.
pub(crate) fn unwrap_expr(mut node: Node) -> Node {
    loop {
        match node.kind() {
            "parenthesized_expression" | "as_expression" | "satisfies_expression" | "non_null_expression" => match node.named_child(0) {
                Some(inner) => node = inner,
                None => return node,
            },
            _ => return node,
        }
    }
}

pub(crate) fn property_name(key: Node, src: &str) -> String {
    string_value(key, src).unwrap_or_else(|| text(key, src).to_string())
}

pub(crate) fn one_line(s: &str, max: usize) -> String {
    // Before its lines are joined, as a comment ends with one, and before it is cut:
    // half of a URL does not show that it has a secret.
    let shown = crate::secrets::code::hide_in_code(s);
    let collapsed = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > max { format!("{}…", collapsed.chars().take(max).collect::<String>()) } else { collapsed }
}

pub(crate) fn is_function(node: Node) -> bool {
    matches!(
        node.kind(),
        "function_declaration" | "function_expression" | "function" | "arrow_function" | "method_definition" | "generator_function_declaration"
    )
}

std::thread_local! {
    /// Enum members by enum name, then member name, for the analysis running on
    /// this thread. Set by [`EnumScope`]; empty outside an analysis.
    static ENUMS: std::cell::RefCell<std::collections::HashMap<String, std::collections::HashMap<String, String>>> = Default::default();
}

/// Makes enum members readable as state values while it lives.
pub(crate) struct EnumScope;

impl EnumScope {
    pub(crate) fn new(enums: std::collections::HashMap<String, std::collections::HashMap<String, String>>) -> Self {
        ENUMS.with(|e| *e.borrow_mut() = enums);
        EnumScope
    }
}

impl Drop for EnumScope {
    fn drop(&mut self) {
        ENUMS.with(|e| e.borrow_mut().clear());
    }
}

/// A literal state value: a string literal, or an enum member (`Status.Paid`)
/// whose enum was found in the workspace.
pub(crate) fn state_value(node: Node, src: &str) -> Option<String> {
    let node = unwrap_expr(node);
    if node.kind() == "member_expression" {
        let object = node.child_by_field_name("object").filter(|o| o.kind() == "identifier")?;
        let member = node.child_by_field_name("property")?;
        return ENUMS.with(|e| e.borrow().get(text(object, src)).and_then(|m| m.get(text(member, src))).cloned());
    }
    string_value(node, src)
}

/// A call's arguments, without comments.
/// A call's callee. tree-sitter-typescript reads `await f<T>(x)` as a call of `await f`, so the
/// `await` is looked through.
pub(crate) fn callee(call: Node<'_>) -> Option<Node<'_>> {
    let f = call.child_by_field_name("function")?;
    Some(if f.kind() == "await_expression" { f.named_child(0).unwrap_or(f) } else { f })
}

/// The type a function at `n` belongs to: the nearest enclosing class (TypeScript, Python,
/// Java) or `impl`/`trait` (Rust). Methods' graph ids name it (see `lang::fn_id`).
pub(crate) fn owner_type(n: Node, src: &str) -> Option<String> {
    let mut cur = Some(n);
    while let Some(p) = cur {
        let receiver = p.child_by_field_name("receiver").filter(|_| p.kind() == "method_declaration");
        if p.id() == n.id() && receiver.is_none() {
            cur = p.parent();
            continue;
        }
        match p.kind() {
            // Go: `func (j *Job) Start()`, the receiver's type without `*` or type parameters.
            "method_declaration" if let Some(receiver) = receiver => {
                let param = named_children(receiver).into_iter().find(|c| c.kind() == "parameter_declaration")?;
                let t = text(param.child_by_field_name("type")?, src).trim_start_matches('*');
                return Some(t.split('[').next().unwrap_or(t).trim().to_string());
            }
            "class_declaration"
            | "abstract_class_declaration"
            | "class"
            | "class_definition"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
            | "trait_item" => {
                if let Some(name) = p.child_by_field_name("name") {
                    return Some(text(name, src).to_string());
                }
            }
            "impl_item" => {
                // `impl<T> Trait for path::Type<T>`: the type, without its path or generics.
                let t = text(p.child_by_field_name("type")?, src);
                let t = t.split('<').next().unwrap_or(t).trim();
                return Some(t.rsplit("::").next().unwrap_or(t).to_string());
            }
            _ => {}
        }
        cur = p.parent();
    }
    None
}

pub(crate) fn args(call: Node<'_>) -> Vec<Node<'_>> {
    call.child_by_field_name("arguments").map(named_children).unwrap_or_default().into_iter().filter(|n| n.kind() != "comment").collect()
}

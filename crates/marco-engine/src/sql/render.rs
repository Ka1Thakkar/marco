//! Rendering SQL written in code: the strings that hold a statement, with
//! their interpolations, concatenations and helper calls followed back to
//! text, plus a map from each rendered character to where it came from.
//!
//! What cannot be followed becomes a placeholder the SQL reader treats as a
//! name: `{table}` for an unknown variable or property, `{?}` for anything else.

use std::cell::OnceCell;
use std::collections::HashMap;

use tree_sitter::Node;

use crate::syntax::{children, named_children, text};

/// Rendered text and where each piece came from.
#[derive(Debug, Clone, Default)]
pub(super) struct Text {
    pub s: String,
    /// (offset in `s`, source byte): text from that offset on comes from
    /// that byte onward, until the next span.
    pub spans: Vec<(usize, usize)>,
}

impl Text {
    fn literal(s: &str, at: usize) -> Text {
        Text { s: s.to_string(), spans: vec![(0, at)] }
    }

    fn push(&mut self, other: &Text) {
        let base = self.s.len();
        self.s.push_str(&other.s);
        self.spans.extend(other.spans.iter().map(|&(o, b)| (o + base, b)));
    }

    /// The source byte a rendered offset came from.
    pub fn origin(&self, at: usize) -> Option<usize> {
        let i = self.spans.partition_point(|&(o, _)| o <= at).checked_sub(1)?;
        let (o, b) = self.spans[i];
        Some(b + (at - o))
    }
}

/// Alternatives a value may take (ternaries, several callers), at most this many.
const ALTERNATIVES: usize = 16;
const DEPTH: usize = 12;

/// `a` followed by `b`. Variants are unioned downstream, so what matters is
/// that every choice on each side appears in some variant, not every
/// combination: variant `k` takes choice `k` of each side, cycling the shorter.
fn product(a: Vec<Text>, b: Vec<Text>) -> Vec<Text> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    (0..a.len().max(b.len()).min(ALTERNATIVES))
        .map(|k| {
            let mut t = a[k % a.len()].clone();
            t.push(&b[k % b.len()]);
            t
        })
        .collect()
}

/// The alternatives of several sources, taken in turn so each source is seen.
fn interleave(lists: Vec<Vec<Text>>) -> Vec<Text> {
    let mut out: Vec<Text> = Vec::new();
    let longest = lists.iter().map(Vec::len).max().unwrap_or(0);
    for i in 0..longest {
        for t in lists.iter().filter_map(|l| l.get(i)) {
            if out.len() == ALTERNATIVES {
                return out;
            }
            if !out.iter().any(|x| x.s == t.s) {
                out.push(t.clone());
            }
        }
    }
    out
}

fn union(a: Vec<Text>, b: Vec<Text>) -> Vec<Text> {
    interleave(vec![a, b])
}

/// The branches of a condition. An empty branch comes first: the piece is
/// optional, and leaving every optional piece out is the variant that
/// narrows a `WHERE` least, so the first variant keeps it out everywhere.
fn branches(a: Vec<Text>, b: Vec<Text>) -> Vec<Text> {
    let mut out = union(a, b);
    out.sort_by_key(|t| !t.s.trim().is_empty());
    out
}

pub(super) fn is_string(kind: &str) -> bool {
    matches!(kind, "string" | "template_string" | "string_literal" | "raw_string_literal" | "text_block" | "concatenated_string")
}

fn is_function(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "function_expression"
            | "function"
            | "arrow_function"
            | "method_definition"
            | "generator_function_declaration"
            | "function_definition"
            | "method_declaration"
            | "constructor_declaration"
            | "lambda_expression"
            | "lambda"
            | "function_item"
            | "closure_expression"
    )
}

pub(super) fn is_arguments(kind: &str) -> bool {
    matches!(kind, "arguments" | "argument_list")
}

pub(super) fn is_list(kind: &str) -> bool {
    matches!(kind, "array" | "list" | "tuple" | "array_initializer")
}

pub(super) fn enclosing_function(n: Node) -> Option<Node> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if is_function(p.kind()) {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

/// A function's name: its own, or the variable it is assigned to.
pub(super) fn function_name<'s>(f: Node, src: &'s str) -> Option<&'s str> {
    if let Some(n) = f.child_by_field_name("name") {
        return Some(text(n, src));
    }
    let p = f.parent()?;
    match p.kind() {
        "variable_declarator" | "pair" | "assignment_expression" | "public_field_definition" => {
            p.child_by_field_name("name").or_else(|| p.child_by_field_name("key")).or_else(|| p.child_by_field_name("left")).map(|n| text(n, src))
        }
        _ => None,
    }
}

/// The names of a function's parameters, in order, without `self`/`cls`.
pub(super) fn params<'s>(f: Node, src: &'s str) -> Vec<&'s str> {
    let Some(list) = f.child_by_field_name("parameters").or_else(|| f.child_by_field_name("parameter")) else { return vec![] };
    let mut out = Vec::new();
    let one = |p: Node| -> Option<&'s str> {
        match p.kind() {
            "identifier" => Some(text(p, src)),
            _ => p
                .child_by_field_name("name")
                .or_else(|| p.child_by_field_name("pattern"))
                .or_else(|| named_children(p).into_iter().find(|c| c.kind() == "identifier"))
                .filter(|n| n.kind() == "identifier")
                .map(|n| text(n, src)),
        }
    };
    if list.kind() == "identifier" {
        return vec![text(list, src)];
    }
    for p in named_children(list) {
        if p.kind() == "comment" {
            continue;
        }
        // Rust `&self` is not passed by position.
        if p.kind() == "self_parameter" {
            continue;
        }
        // A destructured parameter binds nothing by position.
        out.push(one(p).unwrap_or(""));
    }
    if matches!(out.first(), Some(&"self") | Some(&"cls")) {
        out.remove(0);
    }
    out
}

/// Constants every file can name, by qualified name (`JOB_STATES.active`,
/// `Status.DONE`, `DEFAULT_STATE`), with their string values.
pub(super) type Consts = HashMap<String, String>;

pub(super) struct Renderer<'a> {
    pub src: &'a str,
    pub root: Node<'a>,
    /// Constants of the whole workspace, for names this file imports: filled once every
    /// file has given its own.
    consts: &'a OnceCell<Consts>,
    /// Functions in the file by name.
    functions: HashMap<&'a str, Vec<Node<'a>>>,
    /// Calls in the file by callee name.
    pub calls: HashMap<&'a str, Vec<Node<'a>>>,
    /// Bindings outside any function by name (module constants, class attributes, static fields).
    globals: HashMap<&'a str, Node<'a>>,
}

/// Bindings in scope: parameters bound while inlining a call.
type Env<'a> = HashMap<&'a str, Vec<Text>>;

impl<'a> Renderer<'a> {
    pub fn new(root: Node<'a>, src: &'a str, consts: &'a OnceCell<Consts>) -> Renderer<'a> {
        let mut r = Renderer { src, root, consts, functions: HashMap::new(), calls: HashMap::new(), globals: HashMap::new() };
        let mut stack = vec![(root, false)];
        while let Some((n, in_fn)) = stack.pop() {
            let kind = n.kind();
            if is_function(kind)
                && let Some(name) = function_name(n, src)
            {
                r.functions.entry(name).or_default().push(n);
            }
            if matches!(kind, "call_expression" | "call" | "method_invocation")
                && let Some(name) = callee_name(n, src)
            {
                r.calls.entry(name).or_default().push(n);
            }
            if !in_fn && let Some((name, value)) = r.bound(n) {
                r.globals.entry(name).or_insert(value);
            }
            let inside = in_fn || is_function(kind);
            for c in named_children(n) {
                stack.push((c, inside));
            }
        }
        r
    }

    fn bound(&self, n: Node<'a>) -> Option<(&'a str, Node<'a>)> {
        let (name, value) = match n.kind() {
            "variable_declarator" => (n.child_by_field_name("name")?, n.child_by_field_name("value")?),
            "assignment" | "assignment_expression" => (n.child_by_field_name("left")?, n.child_by_field_name("right")?),
            "let_declaration" => (n.child_by_field_name("pattern")?, n.child_by_field_name("value")?),
            "const_item" | "static_item" => (n.child_by_field_name("name")?, n.child_by_field_name("value")?),
            _ => return None,
        };
        (name.kind() == "identifier").then(|| (text(name, self.src), value))
    }

    /// The last binding of `name` before `at` in the function `f` (not in nested functions).
    fn local(&self, f: Node<'a>, name: &str, at: usize) -> Option<Node<'a>> {
        let mut best: Option<Node<'a>> = None;
        let mut stack = vec![f.child_by_field_name("body").unwrap_or(f)];
        while let Some(n) = stack.pop() {
            if n.start_byte() >= at {
                continue;
            }
            if let Some((b, value)) = self.bound(n)
                && b == name
                && n.end_byte() <= at
                && best.is_none_or(|x| x.start_byte() < value.start_byte())
            {
                best = Some(value);
            }
            for c in named_children(n) {
                if !is_function(c.kind()) {
                    stack.push(c);
                }
            }
        }
        best
    }

    /// The expression a string root sits in: up through concatenation,
    /// parentheses, ternaries, interpolation and string formatting calls.
    pub fn top(&self, mut n: Node<'a>) -> Node<'a> {
        while let Some(p) = n.parent() {
            let lift = match p.kind() {
                "binary_expression" | "binary_operator" => p.child_by_field_name("operator").is_some_and(|o| text(o, self.src) == "+"),
                "parenthesized_expression"
                | "concatenated_string"
                | "template_substitution"
                | "interpolation"
                | "ternary_expression"
                | "conditional_expression" => true,
                k if is_string(k) => true,
                // `"...".format(x)`, `sql.SQL("...")`
                "attribute" | "member_expression" => {
                    p.child_by_field_name("object") == Some(n) && p.parent().is_some_and(|c| matches!(c.kind(), "call" | "call_expression"))
                }
                k if is_arguments(k) || is_list(k) => {
                    let call = if is_arguments(k) { p.parent() } else { Some(p) };
                    let strings = named_children(p).iter().filter(|c| is_string(c.kind())).count();
                    if let Some(c) = call
                        && (strings >= 2 || self.formats(c))
                    {
                        n = c;
                        continue;
                    }
                    false
                }
                "call" | "call_expression" => self.formats(p),
                _ => false,
            };
            if !lift {
                break;
            }
            n = p;
        }
        n
    }

    /// `sql.SQL(x)`, `"...".format(...)`, `x.format(...)`: calls that build a string from a string.
    fn formats(&self, call: Node) -> bool {
        matches!(callee_name(call, self.src), Some("SQL" | "format" | "dedent" | "strip" | "text" | "trim"))
    }

    pub fn render(&self, n: Node<'a>) -> Vec<Text> {
        self.expr(n, &Env::new(), 0)
    }

    fn placeholder(&self, name: &str, at: usize) -> Vec<Text> {
        vec![Text::literal(&format!("{{{name}}}"), at)]
    }

    fn expr(&self, n: Node<'a>, env: &Env<'a>, depth: usize) -> Vec<Text> {
        let src = self.src;
        let at = n.start_byte();
        if depth > DEPTH {
            return self.placeholder("?", at);
        }
        match n.kind() {
            k if is_string(k) => self.string(n, env, depth),
            "binary_expression" | "binary_operator" if n.child_by_field_name("operator").is_some_and(|o| text(o, src) == "+") => {
                match (n.child_by_field_name("left"), n.child_by_field_name("right")) {
                    (Some(l), Some(r)) => product(self.expr(l, env, depth + 1), self.expr(r, env, depth + 1)),
                    _ => self.placeholder("?", at),
                }
            }
            "parenthesized_expression" => match named_children(n).into_iter().find(|c| c.kind() != "comment") {
                Some(c) => self.expr(c, env, depth),
                None => self.placeholder("?", at),
            },
            "ternary_expression" => {
                let (a, b) = (n.child_by_field_name("consequence"), n.child_by_field_name("alternative"));
                match (a, b) {
                    (Some(a), Some(b)) => branches(self.expr(a, env, depth + 1), self.expr(b, env, depth + 1)),
                    _ => self.placeholder("?", at),
                }
            }
            // Python: `a if cond else b`
            "conditional_expression" => {
                let parts = named_children(n);
                match (parts.first(), parts.get(2)) {
                    (Some(&a), Some(&b)) => branches(self.expr(a, env, depth + 1), self.expr(b, env, depth + 1)),
                    _ => self.placeholder("?", at),
                }
            }
            "number" | "integer" | "float" | "decimal_integer_literal" => vec![Text::literal(text(n, src), at)],
            "identifier" => self.name(n, env, depth),
            "member_expression" | "attribute" | "field_access" => self.member(n, env, depth),
            "call_expression" | "call" | "method_invocation" => self.call(n, env, depth),
            "as_expression" | "satisfies_expression" | "non_null_expression" | "await_expression" => match named_children(n).first() {
                Some(&c) => self.expr(c, env, depth),
                None => self.placeholder("?", at),
            },
            k if is_arguments(k) || is_list(k) => {
                // Pieces of one statement passed side by side (`statement(cte1, cte2)`).
                let mut out = vec![Text::default()];
                for (i, c) in named_children(n).into_iter().filter(|c| c.kind() != "comment").enumerate() {
                    if i > 0 {
                        out = product(out, vec![Text::literal(",\n", c.start_byte())]);
                    }
                    out = product(out, self.expr(c, env, depth + 1));
                }
                out
            }
            _ => self.placeholder("?", at),
        }
    }

    /// A string literal with its interpolations rendered.
    fn string(&self, n: Node<'a>, env: &Env<'a>, depth: usize) -> Vec<Text> {
        if n.kind() == "concatenated_string" {
            let mut out = vec![Text::default()];
            for c in named_children(n) {
                out = product(out, self.expr(c, env, depth + 1));
            }
            return out;
        }
        let all = children(n);
        let delimiter = |c: &Node| !c.is_named() || matches!(c.kind(), "string_start" | "string_end");
        let (start, end) = match (all.first(), all.last()) {
            (Some(f), Some(l)) if all.len() >= 2 && delimiter(f) && delimiter(l) => (f.end_byte(), l.start_byte()),
            // A Rust raw string `r#"..."#` keeps only its content as a child.
            _ if n.kind() == "raw_string_literal" && all.len() == 1 => (all[0].start_byte(), all[0].end_byte()),
            _ => {
                // A single token: strip the quotes by hand.
                let raw = text(n, self.src);
                let q = ["\"\"\"", "\"", "'", "`"].into_iter().find(|q| raw.starts_with(q)).unwrap_or("");
                let a = n.start_byte() + q.len();
                let b = (n.end_byte().saturating_sub(q.len())).max(a);
                (a, b)
            }
        };
        let mut out = vec![Text::default()];
        let mut pos = start;
        for c in all.iter().filter(|c| matches!(c.kind(), "template_substitution" | "interpolation")) {
            if c.start_byte() < pos || c.end_byte() > end {
                continue;
            }
            out = product(out, vec![Text::literal(&self.src[pos..c.start_byte()], pos)]);
            // `${x}` / `{x!r:>10}`: the expression is the first named child.
            let value = match named_children(*c).into_iter().find(|e| !matches!(e.kind(), "type_conversion" | "format_specifier" | "comment")) {
                Some(e) => self.expr(e, env, depth + 1),
                None => self.placeholder("?", c.start_byte()),
            };
            out = product(out, value);
            pos = c.end_byte();
        }
        if pos < end {
            out = product(out, vec![Text::literal(&self.src[pos..end], pos)]);
        }
        out
    }

    fn name(&self, n: Node<'a>, env: &Env<'a>, depth: usize) -> Vec<Text> {
        let name = text(n, self.src);
        if let Some(v) = env.get(name) {
            return v.clone();
        }
        let at = n.start_byte();
        if let Some(f) = enclosing_function(n) {
            if let Some(value) = self.local(f, name, at) {
                return self.expr(value, env, depth + 1);
            }
            // A parameter: what this file's callers pass.
            let ps = params(f, self.src);
            if let Some(i) = ps.iter().position(|p| *p == name) {
                return self.passed_by_callers(f, i, name, at, depth);
            }
        }
        match self.globals.get(name) {
            Some(&value) if value.start_byte() != at => self.expr(value, env, depth + 1),
            _ => match self.consts.get().and_then(|c| c.get(name)) {
                Some(v) => vec![Text::literal(v, at)],
                None => self.placeholder(name, at),
            },
        }
    }

    fn passed_by_callers(&self, f: Node<'a>, index: usize, name: &str, at: usize, depth: usize) -> Vec<Text> {
        let Some(fname) = function_name(f, self.src) else { return self.placeholder(name, at) };
        let lists: Vec<Vec<Text>> = self
            .calls
            .get(fname)
            .into_iter()
            .flatten()
            .filter_map(|call| positional(*call, index))
            .map(|arg| self.expr(arg, &Env::new(), depth + 2))
            .collect();
        if lists.is_empty() { self.placeholder(name, at) } else { interleave(lists) }
    }

    fn member(&self, n: Node<'a>, env: &Env<'a>, depth: usize) -> Vec<Text> {
        let src = self.src;
        let at = n.start_byte();
        let prop = n
            .child_by_field_name("property")
            .or_else(|| n.child_by_field_name("attribute"))
            .or_else(|| n.child_by_field_name("field"))
            .map(|p| text(p, src))
            .unwrap_or("?");
        let Some(object) = n.child_by_field_name("object") else { return self.placeholder(prop, at) };
        if object.kind() == "identifier" {
            let oname = text(object, src);
            // `STATES.active` on a constant object literal.
            if let Some(&value) = self.globals.get(oname)
                && let Some(v) = property(unwrap(value, src), prop, src)
            {
                return self.expr(v, env, depth + 1);
            }
            // `Status.ACTIVE` on a class attribute or a static field.
            if let Some(class) = self.class(oname)
                && let Some(v) = class_member(class, prop, src)
            {
                return self.expr(v, env, depth + 1);
            }
        }
        // A constant another file declares: `JOB_STATES.active`, `models.Status.DONE.value`.
        if let Some(v) = self.constant(n) {
            return vec![Text::literal(v, at)];
        }
        self.placeholder(prop, at)
    }

    /// The workspace constant a member expression names, by its last two parts.
    fn constant(&self, n: Node) -> Option<&'a String> {
        let path: String = text(n, self.src).chars().filter(|c| !c.is_whitespace() && *c != '?' && *c != '!').collect();
        let path = path.strip_suffix(".value").unwrap_or(&path);
        let parts: Vec<&str> = path.rsplit('.').take(2).collect();
        let key = parts.iter().rev().copied().collect::<Vec<_>>().join(".");
        self.consts.get()?.get(&key)
    }

    /// The string constants this file declares, for other files: module-level strings, the string
    /// properties of module-level objects, enum members and class attributes.
    pub fn constants(&self) -> Vec<(String, String)> {
        let src = self.src;
        let single = |n: Node<'a>| -> Option<String> {
            if !is_string(n.kind()) {
                return None;
            }
            let t = self.render(n);
            (t.len() == 1 && !t[0].s.contains('{')).then(|| t[0].s.clone())
        };
        let mut out = Vec::new();
        for (name, &value) in &self.globals {
            let value = unwrap(value, src);
            if let Some(v) = single(value) {
                out.push((name.to_string(), v));
            } else if matches!(value.kind(), "object" | "dictionary") {
                for pair in named_children(value).into_iter().filter(|p| p.kind() == "pair") {
                    if let (Some(k), Some(v)) = (pair.child_by_field_name("key"), pair.child_by_field_name("value").and_then(single)) {
                        out.push((format!("{name}.{}", text(k, src).trim_matches(|c| c == '"' || c == '\'')), v));
                    }
                }
            }
        }
        let mut stack = vec![self.root];
        while let Some(n) = stack.pop() {
            if matches!(n.kind(), "class_definition" | "class_declaration" | "enum_declaration")
                && let Some(class) = n.child_by_field_name("name").map(|x| text(x, src))
                && let Some(body) = n.child_by_field_name("body")
            {
                let mut members = named_children(body);
                while let Some(m) = members.pop() {
                    match m.kind() {
                        "expression_statement" | "field_declaration" | "enum_body_declarations" => members.extend(named_children(m)),
                        // Python `DONE = "done"`, Java `static final String DONE = "done"`, TS `Done = 'done'`
                        "assignment" | "variable_declarator" | "enum_assignment" => {
                            let name = m.child_by_field_name("left").or_else(|| m.child_by_field_name("name"));
                            let value = m.child_by_field_name("right").or_else(|| m.child_by_field_name("value"));
                            if let (Some(k), Some(v)) = (name, value.and_then(single)) {
                                out.push((format!("{class}.{}", text(k, src)), v));
                            }
                        }
                        // A Java enum constant is its own name.
                        "enum_constant" => {
                            if let Some(k) = m.child_by_field_name("name") {
                                out.push((format!("{class}.{}", text(k, src)), text(k, src).to_string()));
                            }
                        }
                        _ => {}
                    }
                }
            }
            // A Rust enum's variants, as sqlx stores them (`#[sqlx(rename_all = "snake_case")]`).
            if n.kind() == "enum_item"
                && let Some(name) = n.child_by_field_name("name").map(|x| text(x, src))
                && let Some(body) = n.child_by_field_name("body")
            {
                let all = rust_rename(n, "rename_all", src);
                for v in named_children(body).into_iter().filter(|v| v.kind() == "enum_variant") {
                    if let Some(k) = v.child_by_field_name("name").map(|x| text(x, src)) {
                        let value = rust_rename(v, "rename", src).unwrap_or_else(|| renamed(k, all.as_deref()));
                        out.push((format!("{name}.{k}"), value));
                    }
                }
            }
            stack.extend(named_children(n).into_iter().filter(|c| !is_function(c.kind())));
        }
        out
    }

    /// The workspace's constants, once every file has given its own.
    pub fn consts(&self) -> Option<&'a Consts> {
        self.consts.get()
    }

    fn class(&self, name: &str) -> Option<Node<'a>> {
        let mut stack = vec![self.root];
        while let Some(n) = stack.pop() {
            if matches!(n.kind(), "class_definition" | "class_declaration" | "class" | "enum_declaration")
                && n.child_by_field_name("name").is_some_and(|x| text(x, self.src) == name)
            {
                return Some(n);
            }
            stack.extend(named_children(n).into_iter().filter(|c| !is_function(c.kind())));
        }
        None
    }

    fn call(&self, n: Node<'a>, env: &Env<'a>, depth: usize) -> Vec<Text> {
        let src = self.src;
        let at = n.start_byte();
        let Some(callee) = n.child_by_field_name("function").or_else(|| n.child_by_field_name("name")) else { return self.placeholder("?", at) };
        let args = n.child_by_field_name("arguments");
        let arg_list: Vec<Node<'a>> = args.map(named_children).unwrap_or_default().into_iter().filter(|c| c.kind() != "comment").collect();
        let name = callee_name(n, src).unwrap_or("");
        // The receiver of a method call.
        let object = match n.kind() {
            "method_invocation" => n.child_by_field_name("object"),
            _ => callee.child_by_field_name("object"),
        };
        match name {
            "SQL" | "Identifier" | "Literal" | "dedent" | "text" if !arg_list.is_empty() => {
                // `sql.Identifier("x")` names a table: no quotes.
                return self.expr(arg_list[0], env, depth + 1);
            }
            "strip" | "trim" | "rstrip" | "lstrip" if object.is_some() => return self.expr(object.unwrap(), env, depth + 1),
            "format" if object.is_some() => return self.format(object.unwrap(), &arg_list, env, depth),
            "join" if object.is_some() => {
                let object = object.unwrap();
                // `[a, b].filter(Boolean).join(' AND ')`, `" AND ".join([a, b])`
                let (list, sep) =
                    if is_string(object.kind()) { (arg_list.first().copied(), Some(object)) } else { (Some(object), arg_list.first().copied()) };
                if let Some(items) = list.and_then(|l| self.items(l, at)) {
                    let sep = sep.map(|s| self.expr(s, env, depth + 1)).and_then(|v| v.into_iter().next()).unwrap_or_else(|| Text::literal(",", at));
                    let mut out = vec![Text::default()];
                    for (i, item) in items.into_iter().enumerate() {
                        if i > 0 {
                            out = product(out, vec![sep.clone()]);
                        }
                        out = product(out, self.expr(item, env, depth + 1));
                    }
                    return out;
                }
            }
            _ => {}
        }
        // A function in this file: inline what it returns.
        if object.is_none_or(|o| matches!(text(o, src), "self" | "this" | "cls"))
            && let Some(fs) = self.functions.get(name)
            && let Some(&f) = fs.first()
        {
            let ps = params(f, src);
            let mut inner = Env::new();
            for (i, p) in ps.iter().enumerate() {
                if p.is_empty() {
                    continue;
                }
                let arg = arg_list
                    .iter()
                    .find(|a| a.kind() == "keyword_argument" && a.child_by_field_name("name").is_some_and(|k| text(k, src) == *p))
                    .and_then(|a| a.child_by_field_name("value"))
                    .or_else(|| positional(n, i));
                if let Some(a) = arg {
                    inner.insert(*p, self.expr(a, env, depth + 1));
                }
            }
            let out = interleave(returns(f).into_iter().map(|r| self.expr(r, &inner, depth + 1)).collect());
            // `statement(*ctes)` joins pieces it cannot be followed through: read them side by side.
            let pieces = arg_list.iter().any(|a| is_string(a.kind()));
            if pieces && variadic(f, src) {
                return self.expr(args.unwrap_or(n), env, depth + 1);
            }
            if !out.is_empty() {
                return out;
            }
        }
        self.placeholder("?", at)
    }

    /// The elements of a literal list, through `.filter(...)` and a variable bound to it.
    fn items(&self, mut n: Node<'a>, at: usize) -> Option<Vec<Node<'a>>> {
        for _ in 0..4 {
            match n.kind() {
                k if is_list(k) => return Some(named_children(n).into_iter().filter(|c| c.kind() != "comment").collect()),
                "call_expression" if callee_name(n, self.src) == Some("filter") => {
                    n = n.child_by_field_name("function")?.child_by_field_name("object")?;
                }
                "identifier" => {
                    let name = text(n, self.src);
                    n = match enclosing_function(n) {
                        Some(f) => self.local(f, name, at).or_else(|| self.globals.get(name).copied())?,
                        None => *self.globals.get(name)?,
                    };
                }
                _ => return None,
            }
        }
        None
    }

    /// `"... {} ... {name}".format(a, name=b)`
    fn format(&self, template: Node<'a>, args: &[Node<'a>], env: &Env<'a>, depth: usize) -> Vec<Text> {
        let src = self.src;
        let positional: Vec<Node<'a>> = args.iter().filter(|a| a.kind() != "keyword_argument").copied().collect();
        let keyword = |key: &str| {
            args.iter()
                .find(|a| a.kind() == "keyword_argument" && a.child_by_field_name("name").is_some_and(|k| text(k, src) == key))
                .and_then(|a| a.child_by_field_name("value"))
        };
        let mut out = Vec::new();
        for t in self.expr(template, env, depth + 1) {
            let mut parts = vec![Text::default()];
            let (mut pos, mut next) = (0, 0);
            while let Some(open) = t.s[pos..].find('{').map(|i| pos + i) {
                let Some(close) = t.s[open..].find('}').map(|i| open + i) else { break };
                let key = t.s[open + 1..close].split([':', '!']).next().unwrap_or("");
                let arg = if key.is_empty() {
                    next += 1;
                    positional.get(next - 1).copied()
                } else if let Ok(i) = key.parse::<usize>() {
                    positional.get(i).copied()
                } else {
                    keyword(key)
                };
                parts = product(parts, vec![slice(&t, pos, open)]);
                parts = product(
                    parts,
                    match arg {
                        Some(a) => self.expr(a, env, depth + 1),
                        None => vec![slice(&t, open, close + 1)],
                    },
                );
                pos = close + 1;
            }
            out = union(out, product(parts, vec![slice(&t, pos, t.s.len())]));
        }
        out
    }
}

/// The part `[a, b)` of a rendered text, keeping its origins.
fn slice(t: &Text, a: usize, b: usize) -> Text {
    let mut out = Text { s: t.s[a..b].to_string(), spans: Vec::new() };
    if let Some(o) = t.origin(a) {
        out.spans.push((0, o));
    }
    for &(o, byte) in &t.spans {
        if o > a && o < b {
            out.spans.push((o - a, byte));
        }
    }
    out
}

/// The name a call is made by: `f(...)`, `x.f(...)`.
pub(super) fn callee_name<'s>(call: Node, src: &'s str) -> Option<&'s str> {
    if call.kind() == "method_invocation" {
        return call.child_by_field_name("name").map(|n| text(n, src));
    }
    let f = call.child_by_field_name("function")?;
    match f.kind() {
        "identifier" => Some(text(f, src)),
        "member_expression" => f.child_by_field_name("property").map(|n| text(n, src)),
        "attribute" => f.child_by_field_name("attribute").map(|n| text(n, src)),
        // Rust `x.f()`, `Type::f()`
        "field_expression" => f.child_by_field_name("field").map(|n| text(n, src)),
        "scoped_identifier" => f.child_by_field_name("name").map(|n| text(n, src)),
        _ => None,
    }
}

/// The `i`th positional argument of a call.
pub(super) fn positional(call: Node, i: usize) -> Option<Node> {
    let args = call.child_by_field_name("arguments")?;
    named_children(args).into_iter().filter(|a| !matches!(a.kind(), "comment" | "keyword_argument")).nth(i)
}

/// Does the function take any number of arguments (`*args`, `*ctes: str`, `...rest`)?
fn variadic(f: Node, src: &str) -> bool {
    f.child_by_field_name("parameters").is_some_and(|ps| {
        named_children(ps).iter().any(|p| {
            let t = text(*p, src);
            (t.starts_with('*') && !t.starts_with("**")) || t.starts_with("...")
        })
    })
}

/// What a function returns: an arrow's expression body, or its `return` values.
fn returns(f: Node) -> Vec<Node> {
    if let Some(body) = f.child_by_field_name("body")
        && !matches!(body.kind(), "statement_block" | "block")
    {
        return vec![body];
    }
    let mut out = Vec::new();
    let mut stack = vec![f.child_by_field_name("body").unwrap_or(f)];
    while let Some(n) = stack.pop() {
        if n.kind() == "return_statement" {
            out.extend(named_children(n).into_iter().find(|c| c.kind() != "comment"));
            continue;
        }
        for c in named_children(n) {
            if !is_function(c.kind()) {
                stack.push(c);
            }
        }
    }
    out.sort_by_key(|n| n.start_byte());
    out
}

/// `Object.freeze({...})`, `{...} as const` → the object.
fn unwrap<'t>(mut n: Node<'t>, src: &str) -> Node<'t> {
    loop {
        match n.kind() {
            "as_expression" | "satisfies_expression" | "parenthesized_expression" => match named_children(n).first() {
                Some(&c) => n = c,
                None => return n,
            },
            "call_expression" if n.child_by_field_name("function").is_some_and(|f| text(f, src).ends_with("freeze")) => {
                match n.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().next()) {
                    Some(c) => n = c,
                    None => return n,
                }
            }
            _ => return n,
        }
    }
}

/// A property of an object literal (or a Python dict literal).
fn property<'t>(object: Node<'t>, prop: &str, src: &str) -> Option<Node<'t>> {
    if !matches!(object.kind(), "object" | "dictionary") {
        return None;
    }
    named_children(object).into_iter().filter(|p| p.kind() == "pair").find_map(|p| {
        let key = p.child_by_field_name("key")?;
        let k = text(key, src).trim_matches(|c| c == '"' || c == '\'');
        (k == prop).then(|| p.child_by_field_name("value")).flatten()
    })
}

/// A class attribute (`ACTIVE = "active"`) or a static field (`static final String ACTIVE = "active"`).
fn class_member<'t>(class: Node<'t>, prop: &str, src: &str) -> Option<Node<'t>> {
    let body = class.child_by_field_name("body")?;
    let mut stack = named_children(body);
    while let Some(n) = stack.pop() {
        match n.kind() {
            "expression_statement" | "field_declaration" | "public_field_definition" => stack.extend(named_children(n)),
            "assignment" | "variable_declarator" => {
                let Some(name) = n.child_by_field_name("left").or_else(|| n.child_by_field_name("name")) else { continue };
                if text(name, src) == prop {
                    return n.child_by_field_name("right").or_else(|| n.child_by_field_name("value"));
                }
            }
            _ => {}
        }
        if n.kind() == "public_field_definition" && n.child_by_field_name("name").is_some_and(|x| text(x, src) == prop) {
            return n.child_by_field_name("value");
        }
    }
    None
}

/// The `key = "value"` a Rust item's `#[sqlx(...)]` attribute gives (`rename_all`,
/// `rename`), or else its `#[serde(...)]` one.
fn rust_rename(item: Node, key: &str, src: &str) -> Option<String> {
    let mut attrs = Vec::new();
    let mut prev = item.prev_named_sibling();
    while let Some(a) = prev.filter(|a| matches!(a.kind(), "attribute_item" | "line_comment" | "block_comment")) {
        if a.kind() == "attribute_item" {
            attrs.push(text(a, src));
        }
        prev = a.prev_named_sibling();
    }
    let find = |tool: &str| {
        attrs.iter().filter(|a| a.trim_start_matches("#[").starts_with(tool)).find_map(|a| {
            let at = a.find(key)?;
            let rest = a[at + key.len()..].trim_start();
            // `rename` must not match the start of `rename_all`.
            let rest = rest.strip_prefix('=')?.trim_start().strip_prefix('"')?;
            Some(rest[..rest.find('"')?].to_string())
        })
    };
    find("sqlx").or_else(|| find("serde"))
}

/// A Rust variant name under a `rename_all` rule, split into words as `heck` does for sqlx
/// and serde: `HTTPError` is `http` and `error`, digits stay in their word.
pub(super) fn renamed(name: &str, rule: Option<&str>) -> String {
    let words = || {
        let chars: Vec<char> = name.chars().collect();
        let mut out: Vec<String> = Vec::new();
        for (i, &c) in chars.iter().enumerate() {
            if c == '_' {
                out.push(String::new());
                continue;
            }
            let prev = i.checked_sub(1).map(|p| chars[p]);
            let next = chars.get(i + 1);
            let boundary = c.is_uppercase()
                && prev.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit() || (p.is_uppercase() && next.is_some_and(|n| n.is_lowercase())));
            if out.is_empty() || boundary {
                out.push(String::new());
            }
            out.last_mut().unwrap().push(c);
        }
        out.retain(|w| !w.is_empty());
        out
    };
    match rule {
        Some("lowercase") => name.to_lowercase(),
        Some("UPPERCASE") => name.to_uppercase(),
        Some("snake_case") => words().join("_").to_lowercase(),
        Some("SCREAMING_SNAKE_CASE") => words().join("_").to_uppercase(),
        Some("kebab-case") => words().join("-").to_lowercase(),
        Some("SCREAMING-KEBAB-CASE") => words().join("-").to_uppercase(),
        Some(rule @ ("camelCase" | "PascalCase")) => {
            let title = |w: &String| {
                let mut c = w.chars();
                c.next().map(|f| f.to_uppercase().chain(c.flat_map(char::to_lowercase)).collect::<String>()).unwrap_or_default()
            };
            let ws = words();
            ws.iter().enumerate().map(|(i, w)| if i == 0 && rule == "camelCase" { w.to_lowercase() } else { title(w) }).collect()
        }
        _ => name.to_string(),
    }
}

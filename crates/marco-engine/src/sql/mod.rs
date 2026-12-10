//! State machines kept in raw SQL: a status column that `UPDATE ... SET`
//! statements move, read from SQL strings in any language's code and from
//! `.sql` files. The prior state comes from the statement's own `WHERE`, and
//! from the CTEs that pick its rows; states come from the column's enum type,
//! its `CHECK`, and the values written and tested.

mod parse;
mod render;

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use marco_graph::{Confidence, FromSource, Location, WriteKind};
use tree_sitter::Node;

use crate::domains::new_domain;
use crate::lang::LangFiles;
use crate::model::{Domain, Holder, Realm, Transition};
use crate::recognize::Facts;
use crate::source::{SourceFile, TextFile};
use crate::syntax::{one_line, text, walk};
use parse::{Prior, base_name, is_placeholder};
use render::{Consts, Renderer, Text, callee_name, enclosing_function, function_name, is_arguments, is_list, is_string, params, positional};

/// What a column's writes in one place add up to, across the ways the statement is built.
struct Site {
    file: String,
    byte: usize,
    location: Location,
    code: String,
    trigger: String,
    owner: Option<String>,
    table: String,
    column: String,
    kind: parse::WriteKind,
    literals: BTreeSet<String>,
    /// Values bound to written parameters by the code that runs the statement.
    bound: BTreeSet<String>,
    /// The subset bound to fields of the records a caller builds (`json_to_recordset($1)` over
    /// `[{ state: 'completed' }]`): new rows, so an insert of them starts there.
    built: BTreeSet<String>,
    dynamic: bool,
    /// Parameters written, with the statement root that binds them.
    params: Vec<(usize, String)>,
    /// What the rows were before, with the root whose parameters bind them.
    priors: Vec<(usize, Prior)>,
}

/// An `INSERT` that creates rows: the table as written and the columns it names.
struct Create {
    table: String,
    named: BTreeSet<String>,
    location: Location,
    code: String,
    trigger: String,
    owner: Option<String>,
}

/// One file's text and how to name the code at a byte.
struct Source<'a> {
    rel: &'a str,
    text: &'a str,
    /// The function at a byte: its trigger name and its class or `impl`.
    trigger: Box<dyn Fn(usize) -> (String, Option<String>) + 'a>,
}

/// Does this string hold (part of) a statement marco reads?
fn sql_like(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).collect();
    words
        .windows(2)
        .any(|w| matches!((w[0], w[1]), ("insert", "into") | ("create", "type") | ("create", "table") | ("alter", "table") | ("alter", "type")))
        || (words.contains(&"update") && words.contains(&"set"))
}

/// The outermost expressions that build SQL strings in a file.
fn tops<'a>(r: &Renderer<'a>) -> Vec<Node<'a>> {
    if !sql_like(r.src) {
        return Vec::new();
    }
    let mut tops: BTreeMap<(usize, usize), Node> = BTreeMap::new();
    walk(r.root, &mut |n| {
        if is_string(n.kind()) && !n.parent().is_some_and(|p| is_string(p.kind())) && sql_like(text(n, r.src)) && !crate::rust::in_test(n, r.src) {
            let top = r.top(n);
            tops.insert((top.start_byte(), top.end_byte()), top);
        }
    });
    // A top inside another top is rendered as part of it.
    let ranges: Vec<(usize, usize)> = tops.keys().copied().collect();
    tops.into_iter().filter(|((s, e), _)| !ranges.iter().any(|(a, b)| a <= s && e <= b && (a, b) != (s, e))).map(|(_, n)| n).collect()
}

/// A parsed code file with its renderer.
struct Unit<'a> {
    file: &'a SourceFile,
    r: Renderer<'a>,
    /// Entry names, for TypeScript files.
    entries: Option<BTreeMap<(usize, usize), String>>,
}

/// Calls across the workspace by callee name: (unit, call).
type Calls<'a> = HashMap<&'a str, Vec<(usize, Node<'a>)>>;

/// A name called from more places than this is too common to follow by name alone.
const CALLERS: usize = 24;

/// A call that runs a statement: its arguments after `after` bind the parameters.
struct Run<'a> {
    unit: usize,
    call: Node<'a>,
    after: usize,
}

/// The calls that run the statement `n` builds: it is passed to one (`db.query(sql, [...])`,
/// `prepare(sql).run(...)`), kept in a variable that is, or returned by a function whose
/// callers do the same.
fn runs<'a>(units: &[Unit<'a>], calls: &Calls<'a>, ui: usize, n: Node<'a>, depth: usize, out: &mut Vec<Run<'a>>) {
    if depth > 3 || out.len() > 64 {
        return;
    }
    let r = &units[ui].r;
    // Widen the statement's own string to the whole expression; a later node (a variable's
    // use, a call) is already what runs or holds it.
    let mut n = if depth == 0 { r.top(n) } else { n };
    let mut parent = n.parent();
    while let Some(p) = parent.filter(|p| {
        matches!(p.kind(), "parenthesized_expression" | "await_expression" | "as_expression" | "non_null_expression" | "satisfies_expression")
    }) {
        n = p;
        parent = p.parent();
    }
    let Some(p) = parent else { return };
    match p.kind() {
        k if is_arguments(k) => {
            if let Some(call) = p.parent() {
                // `db.prepare(sql)` builds a statement: what runs it is what the result reaches.
                if callee_name(call, r.src).is_some_and(|c| PREPARE.contains(&c)) {
                    let method = call
                        .parent()
                        .filter(|m| matches!(m.kind(), "member_expression" | "attribute") && m.child_by_field_name("object") == Some(call));
                    match method.and_then(|m| m.parent()).filter(|c| matches!(c.kind(), "call_expression" | "call")) {
                        Some(run) => out.push(Run { unit: ui, call: run, after: 0 }),
                        None => runs(units, calls, ui, call, depth + 1, out),
                    }
                    return;
                }
                let args: Vec<Node> = named_args(call);
                let at = args.iter().position(|a| *a == n).map_or(0, |i| i + 1);
                out.push(Run { unit: ui, call, after: at });
            }
        }
        // Rust `sqlx::query!(sql, args...)`: the macro's tokens are its arguments.
        "token_tree" if p.parent().is_some_and(|m| m.kind() == "macro_invocation") => {
            let call = p.parent().unwrap();
            let at = named_args(call).iter().position(|a| *a == n).map_or(0, |i| i + 1);
            out.push(Run { unit: ui, call, after: at });
        }
        "member_expression" | "attribute" if p.child_by_field_name("object") == Some(n) => {
            if let Some(call) = p.parent().filter(|c| matches!(c.kind(), "call_expression" | "call")) {
                out.push(Run { unit: ui, call, after: 0 });
            }
        }
        "variable_declarator" | "assignment" | "assignment_expression" => {
            let Some(name) = p.child_by_field_name("name").or_else(|| p.child_by_field_name("left")).filter(|x| x.kind() == "identifier") else {
                return;
            };
            let name = text(name, r.src);
            let scope = enclosing_function(p).unwrap_or(r.root);
            // The variable holds this statement until it is assigned again.
            let mut until = usize::MAX;
            walk(scope, &mut |x| {
                if matches!(x.kind(), "assignment" | "assignment_expression")
                    && x.start_byte() >= p.end_byte()
                    && x.child_by_field_name("left").is_some_and(|l| text(l, r.src) == name)
                {
                    until = until.min(x.start_byte());
                }
            });
            let mut uses = Vec::new();
            walk(scope, &mut |x| {
                if x.kind() == "identifier" && x.start_byte() >= p.end_byte() && x.start_byte() < until && text(x, r.src) == name {
                    uses.push(x);
                }
            });
            for u in uses {
                runs(units, calls, ui, u, depth + 1, out);
            }
        }
        // node-postgres's query config, `{ text: sql, values: [..] }` (and `sql`/`query` keys): the
        // object runs the statement with its own parameter list.
        "pair"
            if p.child_by_field_name("value") == Some(n)
                && p.child_by_field_name("key").is_some_and(|k| matches!(text(k, r.src).trim_matches(['"', '\'']), "text" | "sql" | "query")) =>
        {
            if let Some(object) = p.parent().filter(|o| matches!(o.kind(), "object" | "dictionary")) {
                out.push(Run { unit: ui, call: object, after: 0 });
            }
        }
        "return_statement" | "arrow_function" => {
            let Some(name) = enclosing_function(n).and_then(|f| function_name(f, r.src)) else { return };
            let callers = calls.get(name).map(Vec::as_slice).unwrap_or_default();
            if callers.len() <= CALLERS {
                for &(uj, call) in callers {
                    runs(units, calls, uj, call, depth + 1, out);
                }
            }
        }
        _ => {}
    }
}

/// Calls that build a prepared statement rather than run it.
const PREPARE: &[&str] = &["prepare", "prepareStatement", "prepare_cached"];

fn named_args(call: Node) -> Vec<Node> {
    if call.kind() == "macro_invocation" {
        return macro_args(call).into_iter().filter_map(|g| g.first().copied()).collect();
    }
    call.child_by_field_name("arguments")
        .map(crate::syntax::named_children)
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.kind() != "comment")
        .collect()
}

/// The parameter each argument of a run binds: a list binds `1`, `2`, ...; an object or dict
/// binds by key; plain arguments bind by position and keyword.
fn arguments<'a>(run: &Run<'a>, src: &str) -> Vec<(String, Node<'a>)> {
    // A query config object: its `values` (or `params`) list, by position.
    if matches!(run.call.kind(), "object" | "dictionary") {
        let list = crate::syntax::named_children(run.call).into_iter().filter(|p| p.kind() == "pair").find_map(|p| {
            let key = text(p.child_by_field_name("key")?, src).trim_matches(['"', '\'']);
            matches!(key, "values" | "params" | "parameters").then(|| p.child_by_field_name("value")).flatten()
        });
        return list
            .filter(|l| is_list(l.kind()))
            .map(|l| {
                crate::syntax::named_children(l)
                    .into_iter()
                    .filter(|c| c.kind() != "comment")
                    .enumerate()
                    .map(|(i, e)| ((i + 1).to_string(), e))
                    .collect()
            })
            .unwrap_or_default();
    }
    let args = named_args(run.call);
    let rest = &args[run.after.min(args.len())..];
    match rest.first() {
        Some(list) if is_list(list.kind()) => crate::syntax::named_children(*list)
            .into_iter()
            .filter(|c| c.kind() != "comment")
            .enumerate()
            .map(|(i, e)| ((i + 1).to_string(), e))
            .collect(),
        Some(object) if matches!(object.kind(), "object" | "dictionary") => crate::syntax::named_children(*object)
            .into_iter()
            .filter_map(|p| match p.kind() {
                "pair" => Some((
                    text(p.child_by_field_name("key")?, src).trim_matches(|c| c == '"' || c == '\'').to_string(),
                    p.child_by_field_name("value")?,
                )),
                "shorthand_property_identifier" => Some((text(p, src).to_string(), p)),
                _ => None,
            })
            .collect(),
        _ => {
            // After a spread the positions are unknown, so later plain arguments bind nothing.
            let mut position = Some(0);
            rest.iter()
                .filter_map(|a| match a.kind() {
                    "keyword_argument" => Some((text(a.child_by_field_name("name")?, src).to_string(), a.child_by_field_name("value")?)),
                    "list_splat" | "dictionary_splat" | "spread_element" => {
                        position = None;
                        None
                    }
                    _ => {
                        let at = position.as_mut()?;
                        *at += 1;
                        Some((at.to_string(), *a))
                    }
                })
                .collect()
        }
    }
}

/// A Rust macro's arguments: its tokens split at top-level commas. Commas inside generic
/// arguments (`f::<A, B>()`, `as HashMap<A, B>`) do not split.
fn macro_args(call: Node) -> Vec<Vec<Node>> {
    let Some(tt) = crate::syntax::named_children(call).into_iter().find(|c| c.kind() == "token_tree") else { return Vec::new() };
    let mut cursor = tt.walk();
    let tokens: Vec<Node> = tt.children(&mut cursor).collect();
    let inner = tokens.get(1..tokens.len().saturating_sub(1)).unwrap_or_default();
    let mut out = vec![Vec::new()];
    let mut generics = 0usize;
    for (k, t) in inner.iter().enumerate() {
        let before = |back: usize| k.checked_sub(back).map(|b| inner[b].kind());
        match t.kind() {
            // `::<` opens generic arguments, as does `<` after a type named by `as`.
            "<" if generics > 0 || before(1) == Some("::") || (before(1) == Some("identifier") && before(2) == Some("as")) => generics += 1,
            ">" if generics > 0 => generics -= 1,
            ">>" if generics > 0 => generics = generics.saturating_sub(2),
            "," if generics == 0 => {
                out.push(Vec::new());
                continue;
            }
            "line_comment" | "block_comment" => continue,
            _ => {}
        }
        out.last_mut().unwrap().push(*t);
    }
    out.retain(|g| !g.is_empty());
    out
}

/// The value of one Rust macro argument, given its first token: a string, an enum variant
/// (`TaskState::Failed as TaskState`, through a `use ... as` alias) or a plain name.
/// `None` for a plain name, read like any other expression, or for anything else.
fn macro_value(r: &Renderer, first: Node) -> Option<Option<BTreeSet<String>>> {
    let call = first.parent()?.parent()?;
    let group = macro_args(call).into_iter().find(|g| g.first() == Some(&first))?;
    let words: Vec<&str> = group.iter().map(|t| text(*t, r.src)).collect();
    let words = &words[..words.iter().position(|w| *w == "as").unwrap_or(words.len())];
    match words {
        [.., ty, "::", variant] => {
            let consts = r.consts();
            let key = |ty: &str| consts.and_then(|c| c.get(&format!("{ty}.{variant}")));
            let value = key(ty).or_else(|| key(crate::rust::alias(first, r.src, ty)?));
            Some(value.map(|v| BTreeSet::from([v.clone()])))
        }
        _ => None,
    }
}

/// The literal values an expression may take: rendered in its file, or, for a parameter of the
/// enclosing function, what that function's callers pass. `None` when some value is unknown.
fn values<'a>(units: &[Unit<'a>], calls: &Calls<'a>, ui: usize, n: Node<'a>, depth: usize) -> Option<BTreeSet<String>> {
    let r = &units[ui].r;
    if n.parent().is_some_and(|p| p.kind() == "token_tree")
        && !matches!(n.kind(), "string_literal" | "raw_string_literal")
        && let Some(v) = macro_value(r, n)
    {
        return v;
    }
    let texts = if n.kind() == "shorthand_property_identifier" { Vec::new() } else { r.render(n) };
    // A state is a short word: anything else is not a value we read.
    let word = |s: &str| !s.is_empty() && s.len() <= 64 && !s.contains(['{', ' ', '\n', '\t']);
    if !texts.is_empty() && texts.iter().all(|t| word(&t.s)) {
        return Some(texts.into_iter().map(|t| t.s).collect());
    }
    if depth >= 2 || !matches!(n.kind(), "identifier" | "shorthand_property_identifier") {
        return None;
    }
    let f = enclosing_function(n)?;
    let index = params(f, r.src).iter().position(|p| *p == text(n, r.src))?;
    let callers = calls.get(function_name(f, r.src)?)?;
    if callers.is_empty() || callers.len() > CALLERS {
        return None;
    }
    let mut out = BTreeSet::new();
    for &(uj, call) in callers {
        out.extend(values(units, calls, uj, positional(call, index)?, depth + 1)?);
    }
    Some(out)
}

/// What each run of a statement binds its parameters to.
type Binding = HashMap<String, Option<BTreeSet<String>>>;

/// The columns a table declared in code has, with their defaults: a `Table(..)` call (a schema
/// DSL, SQLAlchemy Core) named by its first argument or `name=`, holding
/// `column("status", .., default="'queued'")` or `Column("status", server_default="queued")`.
/// Every column counts, so a placeholder table that names one resolves among all that have it. The table is the name's last part
/// (`TableName(settings.schedules_table)` → `schedules_table`), as statements that interpolate it
/// name it. Each is (table, column, default, offset).
fn dsl_columns(file: &SourceFile) -> Vec<(String, String, Option<String>, usize)> {
    let src = file.text.as_str();
    let mut out = Vec::new();
    // A keyword argument's value, and the first positional argument.
    fn kwarg<'t>(call: Node<'t>, name: &str, src: &str) -> Option<Node<'t>> {
        crate::syntax::named_children(call.child_by_field_name("arguments")?)
            .into_iter()
            .find(|a| a.kind() == "keyword_argument" && a.child_by_field_name("name").is_some_and(|n| text(n, src) == name))
            .and_then(|a| a.child_by_field_name("value"))
    }
    fn first(call: Node<'_>) -> Option<Node<'_>> {
        named_args(call).into_iter().find(|a| a.kind() != "keyword_argument")
    }
    // `'queued'::status_type` or `"queued"`: the first quoted word.
    let literal = |n: Node| {
        let t = text(n, src);
        let t = t.trim_start_matches(['f', 'r', 'b', 'F', 'R', 'B']);
        let q = t.chars().next()?;
        let inner = t.strip_prefix(q)?.strip_suffix(q)?;
        // Only the literal part: `{..}` interpolations (the cast's type) are not the value.
        let mut literal = String::new();
        let mut depth = 0usize;
        for c in inner.chars() {
            match c {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                _ if depth == 0 => literal.push(c),
                _ => {}
            }
        }
        let inner = literal.as_str();
        let word = match inner.split_once('\'') {
            Some((_, rest)) => rest.split('\'').next().unwrap_or(""),
            None => inner,
        };
        (!word.is_empty() && word.len() <= 64 && word.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')).then(|| word.to_string())
    };
    // Schema imports: `from sqlalchemy import Table`, `import sqlalchemy as sa`, `from app.schema.model import Table`.
    let mut imports: Vec<&str> = Vec::new();
    walk(file.tree_root(), &mut |n| {
        if matches!(n.kind(), "import_from_statement" | "import_statement") {
            let t = text(n, src);
            if t.contains("sqlalchemy") || t.contains("schema") {
                imports.push(t);
            }
        }
    });
    if imports.is_empty() {
        return out;
    }
    // The name the call starts from (`Table`, or `sa` in `sa.Table`) comes from one of them.
    let imported = |call: Node| {
        let Some(f) = call.child_by_field_name("function") else { return false };
        let root = text(f, src).split('.').next().unwrap_or("").trim();
        imports.iter().any(|i| i.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| w == root))
    };
    walk(file.tree_root(), &mut |n| {
        if !matches!(n.kind(), "call" | "call_expression") || !matches!(callee_name(n, src), Some("Table" | "table")) || !imported(n) {
            return;
        }
        let Some(name) = kwarg(n, "name", src).or_else(|| first(n)) else { return };
        let table = match literal(name) {
            Some(t) if is_string(name.kind()) => t,
            _ => {
                let mut last = None;
                walk(name, &mut |x| {
                    if matches!(x.kind(), "identifier" | "property_identifier") {
                        last = Some(text(x, src));
                    }
                });
                match last {
                    Some(l) => l.to_string(),
                    None => return,
                }
            }
        };
        walk(n, &mut |c| {
            if !matches!(c.kind(), "call" | "call_expression") || !matches!(callee_name(c, src), Some("column" | "Column")) {
                return;
            }
            let Some(col) = first(c).filter(|f| is_string(f.kind())).and_then(literal) else { return };
            let default = kwarg(c, "default", src).or_else(|| kwarg(c, "server_default", src)).and_then(literal);
            out.push((table.clone(), col, default, c.start_byte()));
        });
    });
    out
}

/// The values each property takes in the objects an argument serializes, for a statement that
/// reads them back with `json_to_recordset`: `JSON.stringify(jobs)` (or `json.dumps`), where
/// `jobs` is an array literal or is filled by `jobs.push({..})` in the same function.
fn fields<'a>(units: &[Unit<'a>], calls: &Calls<'a>, ui: usize, n: Node<'a>) -> HashMap<String, BTreeSet<String>> {
    let src = units[ui].r.src;
    let mut out: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut n = n;
    if n.kind() == "call" || n.kind() == "call_expression" {
        if !matches!(callee_name(n, src), Some("stringify" | "dumps")) {
            return out;
        }
        let Some(&first) = named_args(n).first() else { return out };
        n = first;
    }
    let mut objects = Vec::new();
    let elements = |list: Node<'a>, objects: &mut Vec<Node<'a>>| {
        objects.extend(crate::syntax::named_children(list).into_iter().filter(|e| matches!(e.kind(), "object" | "dictionary")));
    };
    if is_list(n.kind()) {
        elements(n, &mut objects);
    } else if n.kind() == "identifier" {
        // The array's literal and pushes before it is serialized, in this function or a callback
        // in it that does not declare its own `name`.
        let name = text(n, src);
        let Some(f) = enclosing_function(n) else { return out };
        let at = n.start_byte();
        let shadowed = |x: Node| {
            let mut g = enclosing_function(x);
            while let Some(h) = g.filter(|h| *h != f) {
                let mut declares = h.child_by_field_name("parameters").is_some_and(|p| {
                    let mut hit = false;
                    crate::syntax::walk(p, &mut |i| hit |= i.kind() == "identifier" && text(i, src) == name);
                    hit
                });
                crate::syntax::walk(h, &mut |d| {
                    declares |= d.kind() == "variable_declarator"
                        && d.child_by_field_name("name").is_some_and(|v| text(v, src) == name)
                        && enclosing_function(d) == Some(h);
                });
                if declares {
                    return true;
                }
                g = enclosing_function(h);
            }
            false
        };
        crate::syntax::walk(f, &mut |x| {
            if x.start_byte() >= at {
                return;
            }
            let mut found = Vec::new();
            match x.kind() {
                "variable_declarator" | "assignment"
                    if x.child_by_field_name("name").or_else(|| x.child_by_field_name("left")).is_some_and(|v| text(v, src) == name) =>
                {
                    if let Some(v) = x.child_by_field_name("value").or_else(|| x.child_by_field_name("right")).filter(|v| is_list(v.kind())) {
                        elements(v, &mut found);
                    }
                }
                "call_expression" | "call" => {
                    let Some(f) = x.child_by_field_name("function") else { return };
                    let target = f.child_by_field_name("object").or_else(|| f.child_by_field_name("value"));
                    let method = f.child_by_field_name("property").or_else(|| f.child_by_field_name("attribute"));
                    if target.is_some_and(|t| text(t, src) == name) && method.is_some_and(|m| matches!(text(m, src), "push" | "append")) {
                        found.extend(named_args(x).into_iter().filter(|e| matches!(e.kind(), "object" | "dictionary")));
                    }
                }
                _ => {}
            }
            // Checked last: it walks the enclosing functions, too slow for every node.
            if !found.is_empty() && !shadowed(x) {
                objects.extend(found);
            }
        });
    }
    for o in objects {
        for p in crate::syntax::named_children(o).into_iter().filter(|p| p.kind() == "pair") {
            let (Some(k), Some(v)) = (p.child_by_field_name("key"), p.child_by_field_name("value")) else { continue };
            let key = text(k, src).trim_matches(['"', '\'']);
            if let Some(vals) = values(units, calls, ui, v, 0) {
                out.entry(key.to_string()).or_default().extend(vals);
            }
        }
    }
    out
}
/// A statement root: its source, the code node it was rendered from (unit, node), and its texts.
type Root<'a> = (usize, Option<(usize, Node<'a>)>, Vec<Text>);

/// The 1-based line and column of a byte.
fn location(rel: &str, text: &str, byte: usize) -> Location {
    let before = &text[..byte.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let column = before.len() - before.rfind('\n').map(|i| i + 1).unwrap_or(0) + 1;
    Location { file: rel.to_string(), line, column }
}

fn line_at(text: &str, byte: usize) -> String {
    let start = text[..byte.min(text.len())].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let end = text[start..].find('\n').map(|i| start + i).unwrap_or(text.len());
    one_line(text[start..end].trim(), 100)
}

fn stem(rel: &str) -> String {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name.split('.').next().unwrap_or(name).to_string()
}

/// The function a byte of a parsed file is in.
fn code_trigger<'a>(file: &'a SourceFile, entries: Option<BTreeMap<(usize, usize), String>>) -> Box<dyn Fn(usize) -> (String, Option<String>) + 'a> {
    Box::new(move |byte| {
        let src = file.text.as_str();
        let Some(node) = file.tree_root().descendant_for_byte_range(byte, byte + 1) else { return (stem(&file.rel), None) };
        let owner = crate::syntax::owner_type(node, src);
        if let Some(entries) = &entries {
            let name = crate::writes::trigger_name(node, src, entries);
            if !name.is_empty() {
                return (name, owner);
            }
        }
        let mut f = render::enclosing_function(node);
        while let Some(x) = f {
            if let Some(name) = render::function_name(x, src) {
                return (name.to_string(), owner);
            }
            f = render::enclosing_function(x);
        }
        (stem(&file.rel), None)
    })
}

/// The SQL function a byte of a `.sql` file is in: `CREATE FUNCTION name`.
fn sql_trigger(file: &TextFile) -> Box<dyn Fn(usize) -> (String, Option<String>) + '_> {
    let tokens = parse::lex(&file.text);
    let mut starts: Vec<(usize, String)> = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        if t.text == "function" || t.text == "procedure" {
            let before = tokens[..i].iter().rev().take(3).any(|x| x.text == "create");
            if before && let Some(name) = tokens.get(i + 1) {
                let mut name = name.text.clone();
                // `schema.name`
                if tokens.get(i + 2).is_some_and(|d| d.text == ".")
                    && let Some(n) = tokens.get(i + 3)
                {
                    name = n.text.clone();
                }
                starts.push((t.at, name));
            }
        }
    }
    Box::new(move |byte| (starts.iter().rev().find(|(at, _)| *at <= byte).map(|(_, n)| n.clone()).unwrap_or_else(|| stem(&file.rel)), None))
}

/// Test suites, benchmarks and developer tools hold SQL the application never runs.
fn skipped(rel: &str) -> bool {
    let mut parts = rel.split('/');
    let file = parts.next_back().unwrap_or("");
    let stem = file.split('.').next().unwrap_or(file);
    parts.any(|p| {
        matches!(p.to_ascii_lowercase().as_str(), "test" | "tests" | "testing" | "spec" | "benchmarks" | "bench" | "examples" | "example" | "tools")
    }) || stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("Test")
        || stem == "conftest"
}

fn state_like(column: &str) -> bool {
    ["status", "state", "stage", "phase"].iter().any(|k| column == *k || column.ends_with(&format!("_{k}")))
}

pub(crate) fn domains(files: &[SourceFile], facts: &Facts, langs: &[LangFiles], sql: &[TextFile]) -> Vec<Domain> {
    let code: Vec<(&SourceFile, Option<usize>)> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (f, Some(i)))
        .chain(langs.iter().flat_map(|l| &l.sources).map(|f| (f, None)))
        .filter(|(f, _)| !skipped(&f.rel))
        .collect();
    // Constants any file may name; a name two files give different values is left out.
    let consts: OnceCell<Consts> = OnceCell::new();
    let units: Vec<Unit> = code
        .iter()
        .map(|&(f, fi)| Unit { file: f, r: Renderer::new(f.tree_root(), &f.text, &consts), entries: fi.map(|i| facts.entries_for(i)) })
        .collect();
    let mut all: HashMap<String, Option<String>> = HashMap::new();
    for u in &units {
        for (k, v) in u.r.constants() {
            all.entry(k)
                .and_modify(|old| {
                    if old.as_ref() != Some(&v) {
                        *old = None;
                    }
                })
                .or_insert(Some(v));
        }
    }
    let _ = consts.set(all.into_iter().filter_map(|(k, v)| Some((k, v?))).collect());
    let mut calls: Calls = HashMap::new();
    for (ui, u) in units.iter().enumerate() {
        for (name, list) in &u.r.calls {
            calls.entry(name).or_default().extend(list.iter().map(|c| (ui, *c)));
        }
    }

    // Each source with its rendered statements, and the code each statement root is.
    let mut sources: Vec<Source> = Vec::new();
    let mut roots: Vec<Root> = Vec::new();
    for (ui, u) in units.iter().enumerate() {
        let tops = tops(&u.r);
        if tops.is_empty() {
            continue;
        }
        sources.push(Source { rel: &u.file.rel, text: &u.file.text, trigger: code_trigger(u.file, u.entries.clone()) });
        for top in tops {
            roots.push((sources.len() - 1, Some((ui, top)), u.r.render(top)));
        }
    }
    for f in sql.iter().filter(|f| !skipped(&f.rel) && sql_like(&f.text)) {
        sources.push(Source { rel: &f.rel, text: &f.text, trigger: sql_trigger(f) });
        roots.push((sources.len() - 1, None, vec![Text { s: f.text.clone(), spans: vec![(0, 0)] }]));
    }

    let mut sites: BTreeMap<(String, usize, String), Site> = BTreeMap::new();
    // Inserts by where they are: the table as written, the columns they name, and the site.
    let mut creates: BTreeMap<(String, usize), Create> = BTreeMap::new();
    let mut enums: HashMap<String, (Vec<String>, Location)> = HashMap::new();
    // (table as written, column) → definitions.
    let mut columns: BTreeMap<(String, String), Vec<(parse::Column, Location)>> = BTreeMap::new();
    let mut added: Vec<parse::Added> = Vec::new();
    for (ri, (si, _, texts)) in roots.iter().enumerate() {
        let source = &sources[*si];
        for t in texts {
            let read = parse::read(&t.s);
            for (name, labels, at) in read.ddl.enums {
                let byte = t.origin(at).unwrap_or(0);
                enums.entry(name).or_insert_with(|| (labels, location(source.rel, source.text, byte)));
            }
            added.extend(read.ddl.added);
            for (table, column, def) in read.ddl.tables {
                let byte = t.origin(def.at).unwrap_or(0);
                columns.entry((table, column)).or_default().push((def, location(source.rel, source.text, byte)));
            }
            for (table, named, at) in read.inserts {
                let Some(byte) = t.origin(at) else { continue };
                creates.entry((source.rel.to_string(), byte)).or_insert_with(|| {
                    let (trigger, owner) = (source.trigger)(byte);
                    Create { table, named, location: location(source.rel, source.text, byte), code: line_at(source.text, byte), trigger, owner }
                });
            }
            for w in read.writes {
                if w.column.starts_with('{') {
                    continue;
                }
                let Some(byte) = t.origin(w.at) else { continue };
                let site = sites.entry((source.rel.to_string(), byte, w.column.clone())).or_insert_with(|| {
                    let (trigger, owner) = (source.trigger)(byte);
                    Site {
                        file: source.rel.to_string(),
                        byte,
                        location: location(source.rel, source.text, byte),
                        code: line_at(source.text, byte),
                        trigger,
                        owner,
                        table: w.table.clone(),
                        column: w.column.clone(),
                        kind: w.kind.clone(),
                        literals: BTreeSet::new(),
                        bound: BTreeSet::new(),
                        built: BTreeSet::new(),
                        dynamic: false,
                        params: Vec::new(),
                        priors: Vec::new(),
                    }
                });
                if w.kind == parse::WriteKind::Update {
                    site.kind = parse::WriteKind::Update;
                }
                site.literals.extend(w.value.literals);
                site.dynamic |= w.value.dynamic;
                site.params.extend(w.value.params.into_iter().map(|p| (ri, p)));
                // Rows picked from a source this text does not define (a CTE from branches that
                // never go together, a helper that could not be followed) may well be narrowed: an
                // unnarrowed prior there says nothing. With no prior left, the write is from `*`.
                if !(w.prior == Prior::Any && w.reads.iter().any(|n| base_name(n) != base_name(&w.table))) {
                    site.priors.push((ri, w.prior));
                }
            }
        }
    }

    // Tables declared in code: a schema DSL or SQLAlchemy Core, `Table(name, Column("status", default=...))`.
    for u in &units {
        for (table, column, default, at) in dsl_columns(u.file) {
            let def = parse::Column { kind: String::new(), default, check: BTreeSet::new(), at };
            columns.entry((table, column)).or_default().push((def, location(&u.file.rel, &u.file.text, at)));
        }
    }

    // Values a later migration adds to an enum another one creates.
    for (name, value, place) in &added {
        if let Some((labels, _)) = enums.get_mut(name) {
            parse::add_label(labels, value, place.as_ref());
        }
    }

    // Parameters take the values the code that runs the statement passes.
    let mut bindings: HashMap<usize, Vec<Binding>> = HashMap::new();
    for site in sites.values() {
        for &ri in site.params.iter().map(|(r, _)| r).chain(site.priors.iter().filter(|(_, p)| parse::has_param(p)).map(|(r, _)| r)) {
            bindings.entry(ri).or_insert_with(|| {
                let Some((ui, top)) = roots[ri].1 else { return Vec::new() };
                let mut found = Vec::new();
                runs(&units, &calls, ui, top, 0, &mut found);
                found
                    .iter()
                    .map(|run| {
                        let mut b: Binding = HashMap::new();
                        for (k, n) in arguments(run, units[run.unit].r.src) {
                            for (field, v) in fields(&units, &calls, run.unit, n) {
                                b.insert(format!("{k}.{field}"), Some(v));
                            }
                            b.insert(k, values(&units, &calls, run.unit, n, 0));
                        }
                        b
                    })
                    .collect()
            });
        }
    }
    let none: Vec<Binding> = Vec::new();
    for site in sites.values_mut() {
        for (ri, key) in std::mem::take(&mut site.params) {
            let runs = bindings.get(&ri).unwrap_or(&none);
            // A recordset field (`2.state`) nothing binds keeps the statement's own fallback
            // (`COALESCE(x.state, 'created')`); a plain parameter is unknown.
            site.dynamic |= runs.is_empty() && !key.contains('.');
            for b in runs {
                match b.get(&key) {
                    Some(Some(v)) => {
                        site.bound.extend(v.iter().cloned());
                        if key.contains('.') {
                            site.built.extend(v.iter().cloned());
                        }
                    }
                    // A recordset field (`2.state`) the elements do not set keeps the statement's
                    // own fallback (`COALESCE(x.state, 'created')`).
                    _ if key.contains('.') => {}
                    _ => site.dynamic = true,
                }
            }
        }
        site.priors = std::mem::take(&mut site.priors)
            .into_iter()
            .flat_map(|(ri, p)| {
                let runs = bindings.get(&ri).filter(|b| !b.is_empty() && parse::has_param(&p));
                match runs {
                    None => vec![(ri, parse::bind(&p, &|_| None))],
                    Some(runs) => runs.iter().map(|b| (ri, parse::bind(&p, &|k| b.get(k).cloned().flatten()))).collect(),
                }
            })
            .collect();
    }

    // A table named by a placeholder (`{schema}.{table}`) is the one declared table with that column.
    let declared: BTreeMap<&str, BTreeSet<String>> = columns.keys().filter(|(t, _)| !is_placeholder(t)).fold(BTreeMap::new(), |mut m, (t, c)| {
        m.entry(c.as_str()).or_insert_with(BTreeSet::new).insert(base_name(t));
        m
    });
    let resolve = |table: &str, column: &str| -> String {
        if is_placeholder(table)
            && let Some(names) = declared.get(column)
            && names.len() == 1
        {
            return names.iter().next().cloned().unwrap_or_default();
        }
        base_name(table)
    };
    let mut defs: BTreeMap<(String, String), Vec<&(parse::Column, Location)>> = BTreeMap::new();
    for ((table, column), list) in &columns {
        defs.entry((resolve(table, column), column.clone())).or_default().extend(list);
    }
    let mut machines: BTreeMap<(String, String), Vec<Site>> = BTreeMap::new();
    for site in sites.into_values() {
        machines.entry((resolve(&site.table, &site.column), site.column.clone())).or_default().push(site);
    }

    let mut out = Vec::new();
    for ((table, column), sites) in machines {
        if table.is_empty() || table == "?" || !sites.iter().any(|s| s.kind == parse::WriteKind::Update) {
            continue;
        }
        let defs = defs.get(&(table.clone(), column.clone())).cloned().unwrap_or_default();
        let enum_type = defs.iter().find_map(|(d, _)| enums.get(&d.kind));
        let check: BTreeSet<String> = defs.iter().flat_map(|(d, _)| d.check.iter().cloned()).collect();
        if !state_like(&column) && enum_type.is_none() && check.is_empty() {
            continue;
        }
        // States in declared order, then the rest as found.
        let mut values: Vec<String> = Vec::new();
        let add = |v: &String, values: &mut Vec<String>| {
            if !values.contains(v) {
                values.push(v.clone());
            }
        };
        let ordered = enum_type.is_some();
        for v in enum_type.iter().flat_map(|(labels, _)| labels) {
            add(v, &mut values);
        }
        let mut found: BTreeSet<String> = check.clone();
        let defaults: Vec<String> = defs.iter().filter_map(|(d, _)| d.default.clone()).fold(Vec::new(), |mut v, d| {
            if !v.contains(&d) {
                v.push(d);
            }
            v
        });
        found.extend(defaults.iter().cloned());
        for s in &sites {
            found.extend(s.literals.iter().chain(&s.bound).cloned());
            s.priors.iter().for_each(|(_, p)| parse::tested(p, &mut found));
        }
        for v in &found {
            add(v, &mut values);
        }
        if values.len() < 2 {
            continue;
        }
        let location =
            defs.iter().map(|(_, l)| l.clone()).next().or_else(|| enum_type.map(|(_, l)| l.clone())).unwrap_or_else(|| sites[0].location.clone());
        let mut d = new_domain(&format!("{table}.{column}"), Realm::Lang("sql"), values.clone(), location.clone());
        d.holders.push(Holder { owner: table.clone(), field: column.clone(), location, default: defaults.first().cloned(), local: false });
        let mut initial: Vec<String> = defaults.clone();
        let mut sites = sites;
        sites.sort_by(|a, b| (&a.file, a.byte).cmp(&(&b.file, b.byte)));
        for s in &sites {
            // `*`: some branch writes a value that is not a literal (a parameter, another column).
            let mut to: Vec<String> = s.literals.union(&s.bound).cloned().collect();
            if s.dynamic || to.is_empty() {
                to.push("*".into());
            }
            let creates = s.kind == parse::WriteKind::Insert;
            // A new record starts at a literal the statement writes, or one the caller sets on the
            // records it builds. A plain parameter bound on insert usually carries an existing
            // record's state over (a restore, a re-insert).
            if creates {
                initial.extend(s.literals.iter().chain(&s.built).cloned());
            }
            let allowed: Option<BTreeSet<String>> = if creates {
                Some(BTreeSet::new())
            } else {
                s.priors.iter().map(|(_, p)| parse::allowed(p, &values, ordered)).try_fold(BTreeSet::new(), |mut acc, a| {
                    acc.extend(a?);
                    Some(acc)
                })
            };
            let (from, from_source) = match allowed {
                _ if creates => (vec![], FromSource::None),
                Some(a) if !a.is_empty() => (a.into_iter().collect(), FromSource::Guard),
                _ => (vec!["*".to_string()], FromSource::Unknown),
            };
            let reason = match from_source {
                FromSource::None => "an INSERT sets the column".to_string(),
                FromSource::Guard => format!("the statement selects rows by `{column}`"),
                _ => format!("the statement does not select rows by `{column}`"),
            };
            d.transitions.push(Transition {
                from,
                to,
                initial: creates,
                trigger: s.trigger.clone(),
                owner: s.owner.clone(),
                kind: if creates { WriteKind::Create } else { WriteKind::Update },
                from_source,
                guards: Vec::new(),
                excludes_self_loop: false,
                event: None,
                write: s.location.clone(),
                code: s.code.clone(),
                confidence: if from_source == FromSource::Unknown { Confidence::Medium } else { Confidence::High },
                reason: Some(reason),
                rule: Some("sql".into()),
            });
        }
        // An insert that leaves the column out creates the row at its default.
        if !defaults.is_empty() {
            for c in creates.values() {
                if resolve(&c.table, &column) != table || c.named.iter().any(|n| n.eq_ignore_ascii_case(&column)) {
                    continue;
                }
                d.transitions.push(Transition {
                    from: vec![],
                    to: defaults.clone(),
                    initial: true,
                    trigger: c.trigger.clone(),
                    owner: c.owner.clone(),
                    kind: WriteKind::Create,
                    from_source: FromSource::None,
                    guards: Vec::new(),
                    excludes_self_loop: false,
                    event: None,
                    write: c.location.clone(),
                    code: c.code.clone(),
                    confidence: Confidence::High,
                    reason: Some(format!("an INSERT leaves `{column}` to its default")),
                    rule: Some("sql".into()),
                });
            }
        }
        initial.sort();
        initial.dedup();
        d.initial = initial.into_iter().filter(|v| values.contains(v)).collect();
        out.push(d);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(rel: &str, src: &str) -> Vec<String> {
        let file = SourceFile::parse(rel, src.to_string());
        let consts = OnceCell::new();
        let r = Renderer::new(file.tree_root(), &file.text, &consts);
        tops(&r).into_iter().flat_map(|n| r.render(n)).map(|t| t.s).collect()
    }

    #[test]
    fn rust_macro_arguments_keep_generics_whole() {
        let src = r#"fn f() { sqlx::query!("UPDATE jobs SET state = $2 WHERE id = $1", make::<A, B>(), x as HashMap<K, V>, State::Done as _); }"#;
        let file = SourceFile::parse("src/lib.rs", src.to_string());
        let mut call = None;
        walk(file.tree_root(), &mut |n| {
            if n.kind() == "macro_invocation" {
                call = Some(n);
            }
        });
        let groups: Vec<String> = macro_args(call.unwrap()).iter().map(|g| g.iter().map(|t| text(*t, src)).collect::<Vec<_>>().join("")).collect();
        assert_eq!(groups, ["\"UPDATE jobs SET state = $2 WHERE id = $1\"", "make::<A,B>()", "xasHashMap<K,V>", "State::Doneas_"]);
    }

    #[test]
    fn rust_renames_split_words_like_heck() {
        use render::renamed;
        assert_eq!(renamed("HTTPError", Some("snake_case")), "http_error");
        assert_eq!(renamed("InProgress", Some("snake_case")), "in_progress");
        assert_eq!(renamed("Version2Beta", Some("kebab-case")), "version2-beta");
        assert_eq!(renamed("HTTPError", Some("camelCase")), "httpError");
        assert_eq!(renamed("InProgress", Some("SCREAMING_SNAKE_CASE")), "IN_PROGRESS");
        assert_eq!(renamed("InProgress", None), "InProgress");
    }

    #[test]
    fn rust_aliases_resolve_in_their_own_module() {
        let create = "create type s as enum ('alpha_run', 'beta_run', 'idle'); create table jobs (id int, state s not null default 'idle');";
        let states = r#"
#[sqlx(rename_all = "snake_case")]
pub enum AlphaState { Idle, #[sqlx(rename = "alpha_run")] Running }
#[sqlx(rename_all = "snake_case")]
pub enum BetaState { Idle, #[sqlx(rename = "beta_run")] Running }
"#;
        let queue = r#"
mod alpha {
    use crate::states::AlphaState as State;
    pub fn start_alpha() { sqlx::query!("UPDATE jobs SET state = $1", State::Running as _); }
}
mod beta {
    use crate::states::BetaState as State;
    pub fn start_beta() { sqlx::query!("UPDATE jobs SET state = $1", State::Running as _); }
}
"#;
        let g = crate::index_sources(&[("db/0.sql", create), ("src/states.rs", states), ("src/queue.rs", queue)], &[]).unwrap();
        let m = g.state_machines.iter().find(|m| m.name == "jobs.state").unwrap();
        let to = |trigger: &str| m.transitions.iter().find(|t| t.trigger == trigger).map(|t| t.to.clone());
        assert_eq!(to("start_alpha"), Some(vec!["alpha_run".to_string()]));
        assert_eq!(to("start_beta"), Some(vec!["beta_run".to_string()]));
    }

    #[test]
    fn python_helpers_and_aliases_render() {
        let src = r#"
def due(alias: str = "") -> str:
    column = f"{alias}.execute_after" if alias else "execute_after"
    return f"{column} <= NOW()"

def claim(names):
    queue = names.queue_table
    return f"UPDATE {queue} SET status = 'picked' WHERE {due('c')}"

def other(names):
    return f"""
        UPDATE {names.queue_table} SET status = 'picked'
        WHERE x = 1
          AND {due("candidate")}
    """
"#;
        let out = rendered("q.py", src);
        assert!(out.iter().any(|s| s == "UPDATE {queue_table} SET status = 'picked' WHERE c.execute_after <= NOW()"), "{out:?}");
        assert!(out.iter().any(|s| s.contains("AND candidate.execute_after <= NOW()")), "{out:?}");
    }
}

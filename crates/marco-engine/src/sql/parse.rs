//! Reading SQL text: the statements that write a state column, the state
//! tests that select their rows, and the DDL that declares states.
//!
//! The reader is forgiving: it looks for statement shapes in a token stream
//! rather than parsing the full grammar, so it copes with fragments, CTEs,
//! PL/pgSQL bodies and the placeholders the renderer leaves (`{table}`).

use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum K {
    Word,
    Str,
    Num,
    Param,
    Op,
    Open,
    Close,
    Comma,
    Semi,
    Dot,
}

#[derive(Debug, Clone)]
pub(super) struct Tok {
    pub kind: K,
    /// A word is lowercased unless quoted; a string is its value.
    pub text: String,
    /// Byte offset in the text.
    pub at: usize,
}

impl Tok {
    fn is(&self, word: &str) -> bool {
        self.kind == K::Word && self.text == word
    }
    fn op(&self, op: &str) -> bool {
        self.kind == K::Op && self.text == op
    }
}

pub(super) fn lex(s: &str) -> Vec<Tok> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    // `?` and `%s` are numbered by position, as `$n` is.
    let mut ordinal = 0;
    let push = |out: &mut Vec<Tok>, kind, text: String, at| out.push(Tok { kind, text, at });
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            // An escape left from the host language's string (`'\n  AND '`): whitespace to SQL.
            b'\\' => i += 1 + s[i + 1..].chars().next().map_or(0, char::len_utf8),
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b'\'' => {
                let at = i;
                let mut v = Vec::new();
                i += 1;
                while i < b.len() {
                    if b[i] == b'\'' {
                        if b.get(i + 1) == Some(&b'\'') {
                            v.push(b'\'');
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    v.push(b[i]);
                    i += 1;
                }
                i += 1;
                push(&mut out, K::Str, String::from_utf8_lossy(&v).into_owned(), at);
            }
            b'"' | b'`' => {
                let at = i;
                let q = c;
                i += 1;
                let start = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                push(&mut out, K::Word, s[start..i.min(b.len())].to_string(), at);
                i += 1;
            }
            // A placeholder the renderer left: `{table}`, `{?}`.
            b'{' => {
                let at = i;
                match s[i..].find('}') {
                    Some(e) if e < 80 && !s[i + 1..i + e].contains(['{', '\n', ',', ' ']) => {
                        push(&mut out, K::Word, s[i..i + e + 1].to_string(), at);
                        i += e + 1;
                    }
                    _ => {
                        push(&mut out, K::Op, "{".into(), at);
                        i += 1;
                    }
                }
            }
            b'$' => {
                let at = i;
                let mut j = i + 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                if j > i + 1 {
                    push(&mut out, K::Param, s[i + 1..j].to_string(), at);
                    i = j;
                    continue;
                }
                // `$tag$ ... $tag$`: a dollar-quoted body is code (PL/pgSQL); read through it.
                let mut j = i + 1;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                i = if b.get(j) == Some(&b'$') { j + 1 } else { i + 1 };
            }
            b'%' if matches!(b.get(i + 1), Some(b's') | Some(b'(')) => {
                let at = i;
                let mut j = i + 1;
                if b[j] == b'(' {
                    while j < b.len() && b[j] != b')' {
                        j += 1;
                    }
                    j += 1;
                }
                j += 1;
                let key = match s.get(i + 2..j.min(b.len()).saturating_sub(2)) {
                    Some(name) if b[i + 1] == b'(' => name.to_string(),
                    _ => {
                        ordinal += 1;
                        ordinal.to_string()
                    }
                };
                push(&mut out, K::Param, key, at);
                i = j;
            }
            b'?' => {
                ordinal += 1;
                push(&mut out, K::Param, ordinal.to_string(), i);
                i += 1;
            }
            b':' if b.get(i + 1) == Some(&b':') => {
                push(&mut out, K::Op, "::".into(), i);
                i += 2;
            }
            b':' if b.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic() || *n == b'_') => {
                let at = i;
                let mut j = i + 1;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                push(&mut out, K::Param, s[i + 1..j].to_string(), at);
                i = j;
            }
            b'(' | b'[' => {
                push(&mut out, K::Open, (c as char).to_string(), i);
                i += 1;
            }
            b')' | b']' => {
                push(&mut out, K::Close, (c as char).to_string(), i);
                i += 1;
            }
            b',' => {
                push(&mut out, K::Comma, ",".into(), i);
                i += 1;
            }
            b';' => {
                push(&mut out, K::Semi, ";".into(), i);
                i += 1;
            }
            b'.' => {
                push(&mut out, K::Dot, ".".into(), i);
                i += 1;
            }
            b'<' | b'>' | b'!' | b'=' | b'|' => {
                let two = s.get(i..i + 2).unwrap_or("");
                let op = if matches!(two, "<=" | ">=" | "<>" | "!=" | "||") { two } else { &s[i..i + 1] };
                push(&mut out, K::Op, op.to_string(), i);
                i += op.len();
            }
            c if c.is_ascii_digit() => {
                let at = i;
                while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                    i += 1;
                }
                push(&mut out, K::Num, s[at..i].to_string(), at);
            }
            c if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 => {
                let at = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] >= 0x80) {
                    i += 1;
                }
                push(&mut out, K::Word, s[at..i].to_ascii_lowercase(), at);
            }
            _ => {
                push(&mut out, K::Op, (c as char).to_string(), i);
                i += 1;
            }
        }
    }
    out
}

/// A state column's value in a write.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Value {
    pub literals: BTreeSet<String>,
    /// Some branch is neither a literal nor a parameter (another column, an expression).
    pub dynamic: bool,
    /// The statement parameters some branch writes (`$2` → `2`, `:status` → `status`).
    pub params: BTreeSet<String>,
}

/// A test on the state column in a `WHERE`.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Test {
    In(BTreeSet<String>),
    NotIn(BTreeSet<String>),
    /// `state < 'active'`: an order comparison, meaningful for an enum.
    Order(String, String),
    /// `state = $2` (`<>`, `<`, ...): the operator and a parameter the caller binds.
    Param(String, String),
}

/// What a query says about the prior state: tests that must all hold, or a
/// union of such alternatives (`UNION ALL` branches, `OR`).
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Prior {
    /// The rows are not narrowed by state.
    Any,
    All(Vec<Test>),
    AnyOf(Vec<Prior>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WriteKind {
    Update,
    Insert,
}

#[derive(Debug, Clone)]
pub(super) struct Write {
    pub kind: WriteKind,
    /// The table as written: `{schema}.{table}`, `public.job`.
    pub table: String,
    pub column: String,
    /// Offset of the column's name in the statement: where the write is.
    pub at: usize,
    pub value: Value,
    /// For an update (or a delete re-inserted): which rows it moves.
    pub prior: Prior,
    /// Names the update reads rows from that are not CTEs of this text.
    pub reads: BTreeSet<String>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Column {
    pub kind: String,
    pub default: Option<String>,
    pub check: BTreeSet<String>,
    pub at: usize,
}

#[derive(Debug, Default)]
pub(super) struct Ddl {
    /// Enum type (last name part), labels in declared order, offset.
    pub enums: Vec<(String, Vec<String>, usize)>,
    /// Table as written, column, definition.
    pub tables: Vec<(String, String, Column)>,
    /// `ALTER TYPE e ADD VALUE 'x' [BEFORE | AFTER 'y']` on an enum another text creates:
    /// the enum, the value, and the label it goes before (`false`) or after (`true`).
    pub added: Vec<Added>,
}

/// An `INSERT` that creates rows: the table as written, the columns it names, and where it starts.
pub(super) type Inserted = (String, BTreeSet<String>, usize);

/// An enum, a value added to it, and the label it goes before (`false`) or after (`true`).
pub(super) type Added = (String, String, Option<(bool, String)>);

/// Add a value to an enum's labels where `ALTER TYPE ... ADD VALUE` puts it.
pub(super) fn add_label(labels: &mut Vec<String>, value: &str, place: Option<&(bool, String)>) {
    if labels.iter().any(|l| l == value) {
        return;
    }
    let at = place.and_then(|(after, anchor)| labels.iter().position(|l| l == anchor).map(|p| p + usize::from(*after))).unwrap_or(labels.len());
    labels.insert(at, value.to_string());
}

/// The last part of a qualified name, without placeholder braces: `{schema}.{table}` → `table`.
pub(super) fn base_name(parts: &str) -> String {
    let last = parts.rsplit('.').next().unwrap_or(parts);
    last.trim_matches(|c| c == '{' || c == '}').to_ascii_lowercase()
}

/// Is this a placeholder for a name the renderer could not resolve?
pub(super) fn is_placeholder(name: &str) -> bool {
    name.rsplit('.').next().is_some_and(|l| l.starts_with('{'))
}

struct Reader<'a> {
    t: &'a [Tok],
    /// CTE name → token range of its body.
    ctes: HashMap<String, Vec<(usize, usize)>>,
    /// The statement (count of `;` before it) each token is in.
    statement: Vec<usize>,
}

/// Index of the token that closes the group opened at `open`.
fn close_of(t: &[Tok], open: usize) -> usize {
    let mut depth = 0;
    for (i, x) in t.iter().enumerate().skip(open) {
        match x.kind {
            K::Open => depth += 1,
            K::Close => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    t.len()
}

/// The end of the clause that starts at `from`: the first of `stops` at depth
/// zero, a closing bracket below it, a `;`, or the end.
fn clause_end(t: &[Tok], from: usize, stops: &[&str]) -> usize {
    let mut depth = 0i32;
    for (i, x) in t.iter().enumerate().skip(from) {
        match x.kind {
            K::Open => depth += 1,
            K::Close => {
                depth -= 1;
                if depth < 0 {
                    return i;
                }
            }
            K::Semi if depth == 0 => return i,
            K::Word if depth == 0 && stops.contains(&x.text.as_str()) => return i,
            _ => {}
        }
    }
    t.len()
}

/// Split `[a, b)` at depth-zero tokens that `sep` accepts.
fn split(t: &[Tok], a: usize, b: usize, sep: impl Fn(&Tok) -> bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, a);
    for (i, x) in t.iter().enumerate().take(b).skip(a) {
        match x.kind {
            K::Open => depth += 1,
            K::Close => depth -= 1,
            _ if depth == 0 && sep(x) => {
                out.push((start, i));
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push((start, b.min(t.len())));
    out
}

/// A qualified name starting at `i`: its text and the index after it.
fn name_at(t: &[Tok], mut i: usize) -> Option<(String, usize)> {
    let mut parts = Vec::new();
    while let Some(x) = t.get(i) {
        if x.kind != K::Word {
            break;
        }
        parts.push(x.text.clone());
        i += 1;
        if t.get(i).is_some_and(|d| d.kind == K::Dot) && t.get(i + 1).is_some_and(|w| w.kind == K::Word) {
            i += 1;
        } else {
            break;
        }
    }
    (!parts.is_empty()).then(|| (parts.join("."), i))
}

const CLAUSES: &[&str] = &[
    "set",
    "from",
    "where",
    "returning",
    "using",
    "on",
    "order",
    "limit",
    "group",
    "having",
    "union",
    "except",
    "intersect",
    "for",
    "window",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "natural",
    "lateral",
    "values",
    "select",
    "default",
];

/// An optional alias after a table name: `job j`, `job AS j`.
fn alias_at(t: &[Tok], i: usize) -> (Option<String>, usize) {
    match t.get(i) {
        Some(x) if x.is("as") => match t.get(i + 1) {
            Some(a) if a.kind == K::Word => (Some(a.text.clone()), i + 2),
            _ => (None, i + 1),
        },
        Some(x) if x.kind == K::Word && !CLAUSES.contains(&x.text.as_str()) => (Some(x.text.clone()), i + 1),
        _ => (None, i),
    }
}

/// A literal value with any casts: `'failed'::job_state`.
fn literal(t: &[Tok], a: usize, b: usize) -> Option<String> {
    let x = t.get(a)?;
    if x.kind != K::Str {
        return None;
    }
    // Only casts may follow: `:: name [. name]`.
    let mut i = a + 1;
    while i < b {
        if !t[i].op("::") {
            return None;
        }
        let (_, next) = name_at(t, i + 1)?;
        i = next;
    }
    Some(x.text.clone())
}

/// A statement parameter with any casts: `$2::job_state`.
fn param(t: &[Tok], a: usize, b: usize) -> Option<String> {
    let x = t.get(a).filter(|x| x.kind == K::Param)?;
    let mut i = a + 1;
    while i < b {
        if !t[i].op("::") {
            return None;
        }
        i = name_at(t, i + 1)?.1;
    }
    Some(x.text.clone())
}

impl Reader<'_> {
    fn new(t: &[Tok]) -> Reader<'_> {
        let mut ctes = HashMap::new();
        // `name [(cols)] AS [NOT] [MATERIALIZED] ( body )`
        for i in 0..t.len() {
            if !t[i].is("as") || i == 0 {
                continue;
            }
            let mut n = i - 1;
            if t[n].kind == K::Close {
                // `name (a, b) AS (`
                let mut depth = 0;
                let mut j = n as isize;
                while j >= 0 {
                    match t[j as usize].kind {
                        K::Close => depth += 1,
                        K::Open => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j -= 1;
                }
                if j <= 0 {
                    continue;
                }
                n = j as usize - 1;
            }
            if t[n].kind != K::Word {
                continue;
            }
            let mut o = i + 1;
            while t.get(o).is_some_and(|x| x.is("not") || x.is("materialized")) {
                o += 1;
            }
            if t.get(o).is_some_and(|x| x.kind == K::Open && x.text == "(") {
                // The word before a CTE name is WITH, a comma, or a closing bracket of the previous one.
                let before = n.checked_sub(1).map(|p| &t[p]);
                if before.is_none_or(|p| p.is("with") || p.is("recursive") || p.kind == K::Comma) {
                    ctes.entry(t[n].text.clone()).or_insert_with(Vec::new).push((o + 1, close_of(t, o)));
                }
            }
        }
        let statement = t
            .iter()
            .scan(0, |n, x| {
                let here = *n;
                *n += usize::from(x.kind == K::Semi);
                Some(here)
            })
            .collect();
        Reader { t, ctes, statement }
    }

    /// Is the token a reference to the column (`status`, `j.status`, `job.status`)?
    fn column_at(&self, i: usize, column: &str, quals: &[String]) -> Option<usize> {
        let t = self.t;
        let x = t.get(i)?;
        if x.kind != K::Word {
            return None;
        }
        if t.get(i + 1).is_some_and(|d| d.kind == K::Dot) {
            let c = t.get(i + 2)?;
            return (c.kind == K::Word && c.text == column && quals.contains(&x.text)).then_some(i + 3);
        }
        // Not the tail of another qualifier: `other.status`.
        if i > 0 && t[i - 1].kind == K::Dot {
            return None;
        }
        (x.text == column).then_some(i + 1)
    }

    /// The tests a `WHERE` (or `ON`) region `[a, b)` puts on the column.
    fn tests(&self, a: usize, b: usize, column: &str, quals: &[String]) -> Prior {
        let t = self.t;
        let (a, b) = unwrap_parens(t, a, b);
        // `OR` binds looser than `AND`: any branch that leaves the column untested lets every state through.
        let ors = split(t, a, b, |x| x.is("or"));
        if ors.len() > 1 {
            return any_of(ors.into_iter().map(|(s, e)| self.tests(s, e, column, quals)).collect());
        }
        let mut prior = Prior::Any;
        for (s, e) in split(t, a, b, |x| x.is("and")) {
            let (s, e) = unwrap_parens(t, s, e);
            let p = if split(t, s, e, |x| x.is("or")).len() > 1 {
                self.tests(s, e, column, quals)
            } else {
                self.test(s, e, column, quals).map_or(Prior::Any, |x| Prior::All(vec![x]))
            };
            prior = and(prior, p);
        }
        prior
    }

    /// One comparison on the column, either way round.
    fn test(&self, s: usize, e: usize, column: &str, quals: &[String]) -> Option<Test> {
        let t = self.t;
        let flip = |op: &str| {
            match op {
                "<" => ">",
                ">" => "<",
                "<=" => ">=",
                ">=" => "<=",
                o => o,
            }
            .to_string()
        };
        if let Some(after) = self.column_at(s, column, quals) {
            return self.compare(after, e, false);
        }
        // `'active' = status`
        if t.get(s).is_some_and(|x| x.kind == K::Str) {
            let mut i = s + 1;
            while t.get(i).is_some_and(|x| x.op("::")) {
                i = name_at(t, i + 1)?.1;
            }
            let op = t.get(i).filter(|x| x.kind == K::Op)?;
            if self.column_at(i + 1, column, quals).is_some_and(|end| end >= e) {
                return Some(match op.text.as_str() {
                    "=" => Test::In(BTreeSet::from([t[s].text.clone()])),
                    "<>" | "!=" => Test::NotIn(BTreeSet::from([t[s].text.clone()])),
                    o => Test::Order(flip(o), t[s].text.clone()),
                });
            }
        }
        None
    }

    /// What follows the column: `= 'x'`, `IN ('a', 'b')`, `= ANY(ARRAY['a'])`, `< 'x'`.
    fn compare(&self, mut i: usize, e: usize, _flip: bool) -> Option<Test> {
        let t = self.t;
        // `status::text = 'x'`
        while t.get(i).is_some_and(|x| x.op("::")) {
            i = name_at(t, i + 1)?.1;
        }
        let negated = t.get(i).is_some_and(|x| x.is("not"));
        if negated {
            i += 1;
        }
        let x = t.get(i)?;
        if x.is("in") {
            let open = i + 1;
            if t.get(open).is_none_or(|o| o.kind != K::Open) {
                return None;
            }
            let values = self.literals(open + 1, close_of(t, open))?;
            return Some(if negated { Test::NotIn(values) } else { Test::In(values) });
        }
        if x.kind != K::Op {
            return None;
        }
        let op = x.text.as_str();
        let rhs = i + 1;
        // `= ANY (ARRAY['a', 'b'])`, `<> ALL (...)`
        if t.get(rhs).is_some_and(|w| w.is("any") || w.is("all")) {
            let open = rhs + 1;
            let close = close_of(t, open);
            let values = self.literals(open + 1, close)?;
            return match (op, t[rhs].text.as_str()) {
                ("=", "any") => Some(Test::In(values)),
                ("<>" | "!=", "all") => Some(Test::NotIn(values)),
                _ => None,
            };
        }
        if let Some(p) = param(t, rhs, e) {
            return match op {
                "=" | "<>" | "<" | "<=" | ">" | ">=" => Some(Test::Param(p, op.to_string())),
                "!=" => Some(Test::Param(p, "<>".to_string())),
                _ => None,
            };
        }
        let value = literal(t, rhs, e)?;
        Some(match op {
            "=" => Test::In(BTreeSet::from([value])),
            "<>" | "!=" => Test::NotIn(BTreeSet::from([value])),
            "<" | "<=" | ">" | ">=" => Test::Order(op.to_string(), value),
            _ => return None,
        })
    }

    /// String literals in a list (`'a', 'b'`, `ARRAY['a', 'b']`), all or nothing.
    fn literals(&self, a: usize, b: usize) -> Option<BTreeSet<String>> {
        let t = self.t;
        let mut out = BTreeSet::new();
        let (a, b) = if t.get(a).is_some_and(|x| x.is("array")) && t.get(a + 1).is_some_and(|x| x.kind == K::Open) {
            (a + 2, close_of(t, a + 1))
        } else {
            (a, b)
        };
        for (s, e) in split(t, a, b, |x| x.kind == K::Comma) {
            out.insert(literal(t, s, e)?);
        }
        (!out.is_empty()).then_some(out)
    }

    /// A written value: a literal, `CASE ... THEN 'a' ELSE 'b' END`, `COALESCE(x, 'a')`, `CAST('a' AS t)`.
    fn value(&self, a: usize, b: usize) -> Value {
        let t = self.t;
        let (a, b) = unwrap_parens(t, a, b);
        // `'x' AS state` in a select list
        let b = (a..b).find(|&i| t[i].is("as") && split(t, a, i, |_| false).len() == 1 && depth_at(t, a, i) == 0).unwrap_or(b);
        if let Some(v) = literal(t, a, b) {
            return Value { literals: BTreeSet::from([v]), ..Value::default() };
        }
        if let Some(p) = param(t, a, b) {
            return Value { params: BTreeSet::from([p]), ..Value::default() };
        }
        // `x.state` or `state`, a column of `json_to_recordset($2) AS x (state text, ...)`: the
        // `state` of each element the code serializes into `$2`.
        let column = (b == a + 1 || (b == a + 3 && t[a + 1].kind == K::Dot)) && t[a].kind == K::Word && t[b - 1].kind == K::Word;
        let qualifier = (b == a + 3).then(|| t[a].text.as_str());
        if column && let Some(p) = self.recordset(qualifier, &t[b - 1].text) {
            return Value { params: BTreeSet::from([format!("{p}.{}", t[b - 1].text)]), ..Value::default() };
        }
        let Some(head) = t.get(a) else { return Value { dynamic: true, ..Value::default() } };
        if head.is("case") {
            let mut out = Value::default();
            let end = (a..b).rev().find(|&i| t[i].is("end")).unwrap_or(b);
            let mut i = a + 1;
            while i < end {
                if depth_at(t, a + 1, i) == 0 && (t[i].is("then") || t[i].is("else")) {
                    let stop =
                        (i + 1..end).find(|&j| depth_at(t, i + 1, j) == 0 && (t[j].is("when") || t[j].is("else") || t[j].is("end"))).unwrap_or(end);
                    let v = self.value(i + 1, stop);
                    out.literals.extend(v.literals);
                    out.params.extend(v.params);
                    out.dynamic |= v.dynamic;
                    i = stop;
                } else {
                    i += 1;
                }
            }
            return out;
        }
        if (head.is("coalesce") || head.is("cast")) && t.get(a + 1).is_some_and(|x| x.kind == K::Open) {
            let close = close_of(t, a + 1);
            let mut out = Value::default();
            if head.is("cast") {
                let stop = (a + 2..close).find(|&i| t[i].is("as") && depth_at(t, a + 2, i) == 0).unwrap_or(close);
                return self.value(a + 2, stop);
            }
            // A COALESCE falls back to its literals; the columns before them are the input.
            for (s, e) in split(t, a + 2, close, |x| x.kind == K::Comma) {
                let v = self.value(s, e);
                out.literals.extend(v.literals);
                out.params.extend(v.params);
            }
            out.dynamic = out.literals.is_empty() && out.params.is_empty();
            return out;
        }
        Value { dynamic: true, ..Value::default() }
    }

    /// The parameter whose JSON elements define `column`:
    /// `json_to_recordset($2::json) AS x (name text, state text)` gives `2` for `x.state`, for
    /// `j.state` when `(SELECT * FROM json_to_recordset(..) AS x (..)) j` wraps it, and for
    /// `state` when no other recordset declares it.
    fn recordset(&self, qualifier: Option<&str>, column: &str) -> Option<String> {
        let t = self.t;
        // Does the subquery opened at `o` pass `column` through: `SELECT *`, `SELECT x.state, ..`?
        let passes = |o: usize| {
            if !t.get(o + 1).is_some_and(|x| x.is("select")) {
                return false;
            }
            let end = close_of(t, o);
            let from = (o + 2..end).find(|&k| t[k].is("from") && depth_at(t, o + 2, k) == 0).unwrap_or(end);
            split(t, o + 2, from, |x| x.kind == K::Comma).into_iter().any(|(s, e)| {
                let item = &t[s..e];
                matches!(item, [x] if x.text == "*" || x.text == column)
                    || matches!(item, [_, d, x] if d.kind == K::Dot && (x.text == "*" || x.text == column))
            })
        };
        // Is the recordset at `i` named `q`, by its own alias or a passthrough subquery's around it?
        let named = |i: usize, alias: &str, q: &str| {
            alias.eq_ignore_ascii_case(q)
                || (0..i).any(|o| {
                    t[o].kind == K::Open
                        && close_of(t, o) > i
                        && alias_at(t, close_of(t, o) + 1).0.is_some_and(|a| a.eq_ignore_ascii_case(q))
                        && passes(o)
                })
        };
        let found: Vec<(usize, &str, String)> = (0..t.len())
            .filter_map(|i| {
                if !(t[i].is("json_to_recordset") || t[i].is("jsonb_to_recordset")) || !t.get(i + 1).is_some_and(|x| x.kind == K::Open) {
                    return None;
                }
                let close = close_of(t, i + 1);
                let p = t.get(i + 2).filter(|x| x.kind == K::Param)?.text.clone();
                // `AS alias (` or `alias (`, then the column definitions.
                let mut j = close + 1;
                if t.get(j).is_some_and(|x| x.is("as")) {
                    j += 1;
                }
                let alias = t.get(j).filter(|x| x.kind == K::Word)?.text.as_str();
                let open = j + 1;
                if !t.get(open).is_some_and(|x| x.kind == K::Open) {
                    return None;
                }
                let end = close_of(t, open);
                split(t, open + 1, end, |x| x.kind == K::Comma)
                    .into_iter()
                    .any(|(s, _)| t.get(s).is_some_and(|x| x.text == column))
                    .then_some((i, alias, p))
            })
            .collect();
        match qualifier {
            Some(q) => found.into_iter().find(|(i, alias, _)| named(*i, alias, q)).map(|(_, _, p)| p),
            None if found.len() == 1 => found.into_iter().next().map(|(_, _, p)| p),
            None => None,
        }
    }

    /// The prior-state tests of the rows a query region selects from `table`:
    /// each `FROM table [alias] ... WHERE ...` inside it, and the CTEs it reads.
    fn selected(&self, a: usize, b: usize, table: &str, column: &str, depth: usize) -> Option<Prior> {
        let t = self.t;
        if depth > 6 {
            return None;
        }
        let mut found: Vec<Prior> = Vec::new();
        // For each open bracket: do its rows feed the query (`FROM (`, `LATERAL (`, `IN (`), rather
        // than a scalar (`LIMIT (SELECT ...)`, `(SELECT count(*) ...) < 5`)?
        let mut rows: Vec<bool> = Vec::new();
        let mut i = a;
        while i < b {
            let x = &t[i];
            match x.kind {
                K::Open => {
                    let before = i.checked_sub(1).map(|p| &t[p]);
                    rows.push(before.is_none_or(|p| {
                        i == a
                            || p.kind == K::Open
                            || p.kind == K::Comma
                            || ["from", "join", "lateral", "in", "as", "union", "all", "exists"].iter().any(|w| p.is(w))
                    }));
                }
                K::Close => {
                    rows.pop();
                }
                _ => {}
            }
            if (x.is("from") || x.is("join")) && i + 1 < b && rows.iter().all(|r| *r) {
                let Some((name, after)) = name_at(t, i + 1) else {
                    i += 1;
                    continue;
                };
                if base_name(&name) == table && !self.aggregate(a, i, after) {
                    let (alias, _) = alias_at(t, after);
                    let quals: Vec<String> = [Some(base_name(&name)), alias, Some(name.clone())].into_iter().flatten().collect();
                    // This SELECT's WHERE, at the FROM's depth.
                    let stop = clause_end(t, after, &["where", "union", "except", "intersect"]);
                    let prior = if t.get(stop).is_some_and(|w| w.is("where")) {
                        let end = clause_end(
                            t,
                            stop + 1,
                            &["order", "limit", "group", "having", "union", "except", "intersect", "for", "returning", "window"],
                        );
                        self.tests(stop + 1, end, column, &quals)
                    } else {
                        Prior::Any
                    };
                    found.push(prior);
                } else if let Some((s, e)) = self.cte(&name, i).filter(|_| !name.contains('.'))
                    && let Some(p) = self.selected(s, e, table, column, depth + 1)
                {
                    found.push(p);
                }
                i = after;
                continue;
            }
            i += 1;
        }
        (!found.is_empty()).then(|| any_of(found))
    }

    /// Does the SELECT whose `FROM` is at `from` count rows (`COUNT(*)`, `GROUP BY`) rather than pick them?
    fn aggregate(&self, start: usize, from: usize, after: usize) -> bool {
        let t = self.t;
        let mut depth = 0i32;
        let mut select = None;
        for k in (start..from).rev() {
            match t[k].kind {
                K::Close => depth += 1,
                K::Open => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                _ if depth == 0 && t[k].is("select") => {
                    select = Some(k);
                    break;
                }
                _ => {}
            }
        }
        let Some(select) = select else { return false };
        let counts = (select + 1..from).any(|k| {
            t[k].kind == K::Word
                && ["count", "sum", "avg", "min", "max", "array_agg", "bool_and", "bool_or"].contains(&t[k].text.as_str())
                && t.get(k + 1).is_some_and(|x| x.kind == K::Open)
        });
        let end = clause_end(t, after, &["union", "except", "intersect"]);
        counts || (after..end).any(|k| t[k].is("group") && depth_at(t, after, k) == 0)
    }

    /// The body of the CTE `name` as the statement holding token `at` defines it.
    fn cte(&self, name: &str, at: usize) -> Option<(usize, usize)> {
        let here = self.statement.get(at)?;
        self.ctes.get(name)?.iter().find(|(s, _)| self.statement.get(*s) == Some(here)).copied()
    }

    /// The names a region reads rows from (`FROM x`, `JOIN x`) that are not CTEs here.
    fn reads(&self, a: usize, b: usize) -> BTreeSet<String> {
        (a..b.min(self.t.len()))
            .filter(|&i| self.t[i].is("from") || self.t[i].is("join"))
            .filter_map(|i| name_at(self.t, i + 1).map(|(n, _)| (n, i)))
            .filter(|(n, at)| self.cte(n, *at).is_none())
            .map(|(n, _)| n)
            .collect()
    }

    /// The CTEs a region names (`WHERE id IN (SELECT id FROM picked)`, `FROM picked p`).
    fn referenced(&self, a: usize, b: usize) -> Vec<(usize, usize)> {
        (a..b)
            .filter(|&i| self.t[i].kind == K::Word && !(i + 1 < self.t.len() && self.t[i + 1].kind == K::Dot))
            .filter_map(|i| self.cte(&self.t[i].text, i))
            .collect()
    }

    fn update(&self, i: usize) -> Vec<Write> {
        let t = self.t;
        let mut j = i + 1;
        if t.get(j).is_some_and(|x| x.is("only")) {
            j += 1;
        }
        let Some((name, after)) = name_at(t, j) else { return vec![] };
        let (alias, after) = alias_at(t, after);
        if t.get(after).is_none_or(|x| !x.is("set")) {
            return vec![];
        }
        let table = base_name(&name);
        let quals: Vec<String> = [Some(table.clone()), alias, Some(name.clone())].into_iter().flatten().collect();
        let set_end = clause_end(t, after + 1, &["from", "where", "returning"]);
        let end = clause_end(t, after + 1, &["returning"]);
        let where_at = (set_end..end).find(|&k| t[k].is("where") && depth_at(t, set_end, k) == 0);
        let from = (set_end..end).find(|&k| t[k].is("from") && depth_at(t, set_end, k) == 0);
        let mut out = Vec::new();
        for (s, e) in split(t, after + 1, set_end, |x| x.kind == K::Comma) {
            let Some(c) = t.get(s).filter(|x| x.kind == K::Word) else { continue };
            // `SET j.status = ...` is not valid SQL, but `status = ...` is the form.
            if !t.get(s + 1).is_some_and(|x| x.op("=")) {
                continue;
            }
            let column = c.text.clone();
            let mut prior = match where_at {
                Some(w) => self.tests(w + 1, end, &column, &quals),
                None => Prior::Any,
            };
            // Rows picked in a CTE: `FROM picked WHERE j.id = picked.id`, `WHERE id IN (SELECT id FROM picked)`.
            let region = (from.unwrap_or(where_at.unwrap_or(end)), end);
            for (cs, ce) in self.referenced(region.0, region.1) {
                if let Some(p) = self.selected(cs, ce, &table, &column, 0) {
                    prior = and(prior, p);
                }
            }
            let reads = self.reads(region.0, region.1);
            out.push(Write { kind: WriteKind::Update, table: name.clone(), column, at: c.at, value: self.value(s + 2, e), prior, reads });
        }
        out
    }

    /// The writes of an `INSERT`, and the insert itself when it creates rows.
    fn insert(&self, i: usize) -> (Vec<Write>, Option<Inserted>) {
        let t = self.t;
        if t.get(i + 1).is_none_or(|x| !x.is("into")) {
            return (vec![], None);
        }
        let Some((name, after)) = name_at(t, i + 2) else { return (vec![], None) };
        // The `INSERT` keyword is where the statement's own text is, even when the table is not.
        let name_at_byte = t[i].at;
        let (_, after) = match t.get(after) {
            Some(x) if x.is("as") => alias_at(t, after),
            _ => (None, after),
        };
        if t.get(after).is_none_or(|x| x.kind != K::Open) {
            return (vec![], None);
        }
        let close = close_of(t, after);
        let columns: Vec<(String, usize)> = split(t, after + 1, close, |x| x.kind == K::Comma)
            .into_iter()
            .filter_map(|(s, _)| t.get(s).filter(|x| x.kind == K::Word).map(|x| (x.text.clone(), x.at)))
            .collect();
        let table = base_name(&name);
        let body = close + 1;
        let end = clause_end(t, body + 1, &["on", "returning"]);
        let mut rows: Vec<Vec<(usize, usize)>> = Vec::new();
        let mut source = None;
        if t.get(body).is_some_and(|x| x.is("values")) {
            let mut k = body + 1;
            while t.get(k).is_some_and(|x| x.kind == K::Open) {
                let c = close_of(t, k);
                rows.push(split(t, k + 1, c, |x| x.kind == K::Comma));
                k = c + 1;
                if t.get(k).is_some_and(|x| x.kind == K::Comma) {
                    k += 1;
                }
            }
        } else if t.get(body).is_some_and(|x| x.is("select")) {
            let mut s = body + 1;
            if t.get(s).is_some_and(|x| x.is("distinct")) {
                s += 1;
            }
            let from = clause_end(t, s, &["from"]);
            rows.push(split(t, s, from, |x| x.kind == K::Comma));
            source = Some((from, end));
        } else {
            return (vec![], None);
        }
        // `INSERT ... SELECT ... FROM deleted`, where `deleted` deletes from the same table: a move.
        let moved = source.and_then(|(s, e)| {
            self.referenced(s, e).into_iter().find_map(|(cs, ce)| {
                (t.get(cs).is_some_and(|x| x.is("delete")) && t.get(cs + 1).is_some_and(|x| x.is("from")))
                    .then(|| name_at(t, cs + 2))
                    .flatten()
                    .filter(|(n, _)| base_name(n) == table)
                    .map(|(n, after)| (cs, ce, n, after))
            })
        });
        let mut out = Vec::new();
        for (ci, (column, at)) in columns.iter().enumerate() {
            let mut value = Value::default();
            for row in &rows {
                if let Some(&(s, e)) = row.get(ci) {
                    let v = self.value(s, e);
                    value.literals.extend(v.literals);
                    value.params.extend(v.params);
                    value.dynamic |= v.dynamic;
                }
            }
            let (kind, prior) = match &moved {
                Some((cs, ce, n, after)) => {
                    let (alias, after) = alias_at(t, *after);
                    let quals: Vec<String> = [Some(base_name(n)), alias, Some(n.clone())].into_iter().flatten().collect();
                    let w = (after..*ce).find(|&k| t[k].is("where") && depth_at(t, *cs, k) == 0);
                    let prior = w.map(|w| self.tests(w + 1, clause_end(t, w + 1, &["returning"]), column, &quals)).unwrap_or(Prior::Any);
                    (WriteKind::Update, prior)
                }
                None => (WriteKind::Insert, Prior::Any),
            };
            let reads = source.map(|(s, e)| self.reads(s, e)).unwrap_or_default();
            out.push(Write { kind, table: name.clone(), column: column.clone(), at: *at, value, prior, reads });
        }
        let created = (moved.is_none() && !is_placeholder(&name))
            .then(|| (name.clone(), columns.iter().map(|(c, _)| c.to_ascii_lowercase()).collect(), name_at_byte));
        (out, created)
    }

    fn ddl(&self, ddl: &mut Ddl) {
        let t = self.t;
        for i in 0..t.len() {
            if !t[i].is("create") && !t[i].is("alter") {
                continue;
            }
            let mut j = i + 1;
            while t.get(j).is_some_and(|x| x.is("or") || x.is("replace") || x.is("unlogged") || x.is("temporary") || x.is("temp")) {
                j += 1;
            }
            match (t[i].text.as_str(), t.get(j).map(|x| x.text.as_str())) {
                ("create", Some("type")) => {
                    let Some((name, after)) = name_at(t, j + 1) else { continue };
                    if t.get(after).is_some_and(|x| x.is("as")) && t.get(after + 1).is_some_and(|x| x.is("enum")) {
                        let open = after + 2;
                        if let Some(values) = self.ordered(open + 1, close_of(t, open)) {
                            ddl.enums.push((base_name(&name), values, t[i].at));
                        }
                    }
                }
                ("alter", Some("type")) => {
                    // `ALTER TYPE s ADD VALUE [IF NOT EXISTS] 'x' [BEFORE | AFTER 'y']`
                    let Some((name, after)) = name_at(t, j + 1) else { continue };
                    if let Some(v) = (after..(after + 6).min(t.len())).find(|&k| t[k].kind == K::Str) {
                        let base = base_name(&name);
                        let place = match (t.get(v + 1), t.get(v + 2).filter(|x| x.kind == K::Str)) {
                            (Some(w), Some(y)) if w.is("before") || w.is("after") => Some((w.is("after"), y.text.clone())),
                            _ => None,
                        };
                        match ddl.enums.iter_mut().find(|e| e.0 == base) {
                            Some(e) => add_label(&mut e.1, &t[v].text, place.as_ref()),
                            None => ddl.added.push((base, t[v].text.clone(), place)),
                        }
                    }
                }
                ("create", Some("table")) => {
                    let mut k = j + 1;
                    while t.get(k).is_some_and(|x| x.is("if") || x.is("not") || x.is("exists")) {
                        k += 1;
                    }
                    let Some((name, after)) = name_at(t, k) else { continue };
                    if t.get(after).is_none_or(|x| x.kind != K::Open) {
                        continue;
                    }
                    let close = close_of(t, after);
                    for (s, e) in split(t, after + 1, close, |x| x.kind == K::Comma) {
                        self.definition(&name, s, e, ddl);
                    }
                }
                ("alter", Some("table")) => {
                    let mut k = j + 1;
                    while t.get(k).is_some_and(|x| x.is("if") || x.is("exists") || x.is("only")) {
                        k += 1;
                    }
                    let Some((table, after)) = name_at(t, k) else { continue };
                    let end = clause_end(t, after, &[]);
                    for (s, e) in split(t, after, end, |x| x.kind == K::Comma) {
                        let mut s = s;
                        if t.get(s).is_some_and(|x| x.is("add")) {
                            s += 1;
                            while t.get(s).is_some_and(|x| x.is("column") || x.is("if") || x.is("not") || x.is("exists")) {
                                s += 1;
                            }
                            self.definition(&table, s, e, ddl);
                        } else if t.get(s).is_some_and(|x| x.is("alter")) {
                            // `ALTER [COLUMN] c SET DEFAULT 'x'`
                            s += 1;
                            if t.get(s).is_some_and(|x| x.is("column")) {
                                s += 1;
                            }
                            let Some(c) = t.get(s).filter(|x| x.kind == K::Word) else { continue };
                            if let Some(d) = (s..e).find(|&k| t[k].is("default")).and_then(|d| {
                                literal(t, d + 1, e.min(d + 4)).or_else(|| t.get(d + 1).filter(|x| x.kind == K::Str).map(|x| x.text.clone()))
                            }) {
                                let column = Column { default: Some(d), at: c.at, ..Column::default() };
                                ddl.tables.push((table.clone(), c.text.clone(), column));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// A column definition or a table constraint in `CREATE TABLE`.
    fn definition(&self, table: &str, s: usize, e: usize, ddl: &mut Ddl) {
        let t = self.t;
        let Some(first) = t.get(s).filter(|x| x.kind == K::Word) else { return };
        if matches!(first.text.as_str(), "constraint" | "check" | "primary" | "unique" | "foreign" | "exclude" | "like") {
            // `CHECK (status IN ('a', 'b'))`
            if let Some(c) = (s..e).find(|&k| t[k].is("check")) {
                let open = c + 1;
                let close = close_of(t, open);
                if let Some(col) = t.get(open + 1).filter(|x| x.kind == K::Word)
                    && let Some(Test::In(values)) = self.compare(open + 2, close, false)
                {
                    let column = Column { check: values, at: col.at, ..Column::default() };
                    ddl.tables.push((table.to_string(), col.text.clone(), column));
                }
            }
            return;
        }
        let kind = name_at(t, s + 1).map(|(n, _)| base_name(&n)).unwrap_or_default();
        let mut column = Column { kind, at: first.at, ..Column::default() };
        let mut k = s + 1;
        while k < e {
            if t[k].is("default") {
                let stop = (k + 1..e)
                    .find(|&j| {
                        depth_at(t, k + 1, j) == 0
                            && t[j].kind == K::Word
                            && matches!(
                                t[j].text.as_str(),
                                "not" | "null" | "check" | "constraint" | "references" | "primary" | "unique" | "generated"
                            )
                    })
                    .unwrap_or(e);
                column.default = literal(t, k + 1, stop);
                k = stop;
                continue;
            }
            if t[k].is("check") && t.get(k + 1).is_some_and(|x| x.kind == K::Open) {
                let close = close_of(t, k + 1);
                if self.column_at(k + 2, &first.text, &[]).is_some()
                    && let Some(Test::In(values)) = self.compare(k + 3, close, false)
                {
                    column.check = values;
                }
                k = close;
            }
            k += 1;
        }
        ddl.tables.push((table.to_string(), first.text.clone(), column));
    }

    /// String literals in declared order.
    fn ordered(&self, a: usize, b: usize) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for (s, e) in split(self.t, a, b, |x| x.kind == K::Comma) {
            out.push(literal(self.t, s, e)?);
        }
        (!out.is_empty()).then_some(out)
    }
}

/// Depth of brackets at `at`, counting from `from` (0 at `from`).
fn depth_at(t: &[Tok], from: usize, at: usize) -> i32 {
    let mut depth = 0;
    for x in &t[from..at.min(t.len())] {
        match x.kind {
            K::Open => depth += 1,
            K::Close => depth -= 1,
            _ => {}
        }
    }
    depth
}

/// `(a)` → `a`, when the brackets wrap the whole range.
fn unwrap_parens(t: &[Tok], mut s: usize, mut e: usize) -> (usize, usize) {
    while e > s + 1 && t[s].kind == K::Open && t[s].text == "(" && close_of(t, s) == e - 1 {
        s += 1;
        e -= 1;
    }
    (s, e)
}

/// One of these holds: flattened, without repeats; unnarrowed if any branch is.
fn any_of(list: Vec<Prior>) -> Prior {
    let mut out: Vec<Prior> = Vec::new();
    for p in list {
        match p {
            Prior::Any => return Prior::Any,
            Prior::AnyOf(xs) => match any_of(xs) {
                Prior::AnyOf(xs) => xs.into_iter().for_each(|x| {
                    if !out.contains(&x) {
                        out.push(x)
                    }
                }),
                Prior::Any => return Prior::Any,
                x => {
                    if !out.contains(&x) {
                        out.push(x)
                    }
                }
            },
            Prior::All(mut tests) => {
                tests.dedup();
                let x = Prior::All(tests);
                if !out.contains(&x) {
                    out.push(x);
                }
            }
        }
    }
    if out.len() == 1 { out.remove(0) } else { Prior::AnyOf(out) }
}

/// Both must hold.
pub(super) fn and(a: Prior, b: Prior) -> Prior {
    match (a, b) {
        (Prior::Any, x) | (x, Prior::Any) => x,
        (Prior::All(mut x), Prior::All(y)) => {
            x.extend(y);
            Prior::All(x)
        }
        (Prior::AnyOf(xs), other) | (other, Prior::AnyOf(xs)) => any_of(xs.into_iter().map(|x| and(x, other.clone())).collect()),
    }
}

/// What one SQL text holds.
pub(super) struct Read {
    pub writes: Vec<Write>,
    /// Every `INSERT` that creates rows in a named table: the table as written, the columns
    /// it names, and where the statement starts. A state column it leaves out takes its default.
    pub inserts: Vec<Inserted>,
    pub ddl: Ddl,
}

/// The statements in one SQL text.
pub(super) fn read(text: &str) -> Read {
    let t = lex(text);
    let r = Reader::new(&t);
    let mut writes = Vec::new();
    let mut inserts = Vec::new();
    for i in 0..t.len() {
        let prev = i.checked_sub(1).map(|p| t[p].text.as_str());
        if t[i].is("update") && !matches!(prev, Some("for") | Some("do") | Some("on") | Some("key")) {
            writes.extend(r.update(i));
        } else if t[i].is("insert") {
            let (w, created) = r.insert(i);
            writes.extend(w);
            inserts.extend(created);
        }
    }
    let mut ddl = Ddl::default();
    r.ddl(&mut ddl);
    Read { writes, inserts, ddl }
}

/// The states a prior allows, given the column's known states in declared
/// order (for `<`); `None` when it does not narrow them.
pub(super) fn allowed(prior: &Prior, states: &[String], ordered: bool) -> Option<BTreeSet<String>> {
    match prior {
        Prior::Any => None,
        Prior::All(tests) => {
            let mut set: Option<BTreeSet<String>> = None;
            for test in tests {
                let these: BTreeSet<String> = match test {
                    Test::In(v) => v.clone(),
                    Test::NotIn(v) => states.iter().filter(|s| !v.contains(*s)).cloned().collect(),
                    Test::Param(..) => continue,
                    Test::Order(op, v) => {
                        if !ordered {
                            continue;
                        }
                        let Some(at) = states.iter().position(|s| s == v) else { continue };
                        states
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| match op.as_str() {
                                "<" => *i < at,
                                "<=" => *i <= at,
                                ">" => *i > at,
                                _ => *i >= at,
                            })
                            .map(|(_, s)| s.clone())
                            .collect()
                    }
                };
                set = Some(match set {
                    Some(s) => s.intersection(&these).cloned().collect(),
                    None => these,
                });
            }
            set
        }
        Prior::AnyOf(alternatives) => {
            let mut out = BTreeSet::new();
            for a in alternatives {
                out.extend(allowed(a, states, ordered)?);
            }
            Some(out)
        }
    }
}

/// The prior with its parameter tests bound: to the values a caller passes,
/// or dropped (they narrow nothing) when the value is not known.
pub(super) fn bind(prior: &Prior, value: &dyn Fn(&str) -> Option<BTreeSet<String>>) -> Prior {
    match prior {
        Prior::Any => Prior::Any,
        Prior::AnyOf(xs) => any_of(xs.iter().map(|x| bind(x, value)).collect()),
        Prior::All(tests) => {
            let tests: Vec<Test> = tests
                .iter()
                .filter_map(|t| match t {
                    // Each run tests one value: `<> $1` bound to several leaves every state possible.
                    // Each run tests one value: `<> $1` or `< $1` bound to several says nothing.
                    Test::Param(p, op) => value(p).and_then(|v| match op.as_str() {
                        "=" => Some(Test::In(v)),
                        _ if v.len() != 1 => None,
                        "<>" => Some(Test::NotIn(v)),
                        _ => Some(Test::Order(op.clone(), v.into_iter().next()?)),
                    }),
                    t => Some(t.clone()),
                })
                .collect();
            if tests.is_empty() { Prior::Any } else { Prior::All(tests) }
        }
    }
}

/// Does the prior test a parameter?
pub(super) fn has_param(prior: &Prior) -> bool {
    match prior {
        Prior::Any => false,
        Prior::All(tests) => tests.iter().any(|t| matches!(t, Test::Param(..))),
        Prior::AnyOf(xs) => xs.iter().any(has_param),
    }
}

/// Every literal a prior tests, for the column's states.
pub(super) fn tested(prior: &Prior, out: &mut BTreeSet<String>) {
    match prior {
        Prior::Any => {}
        Prior::All(tests) => {
            for t in tests {
                match t {
                    Test::In(v) | Test::NotIn(v) => out.extend(v.iter().cloned()),
                    Test::Order(_, v) => {
                        out.insert(v.clone());
                    }
                    Test::Param(..) => {}
                }
            }
        }
        Prior::AnyOf(xs) => xs.iter().for_each(|x| tested(x, out)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn updates_with_cases_casts_and_tests() {
        let w = read(
            "UPDATE {schema}.{table} j SET state = CASE WHEN retry_count < retry_limit THEN 'retry'::{schema}.job_state ELSE 'failed' END, x = 1 WHERE j.name = $1 AND j.state IN ('active', 'created')",
        )
        .writes;
        let s = w.iter().find(|w| w.column == "state").unwrap();
        assert_eq!(base_name(&s.table), "table");
        assert_eq!(s.value.literals, set(&["failed", "retry"]));
        assert_eq!(allowed(&s.prior, &[], false), Some(set(&["active", "created"])));
    }

    #[test]
    fn rows_picked_in_ctes() {
        let sql = "WITH next AS (SELECT id FROM job c WHERE c.state < 'active' AND c.name = $1 UNION ALL SELECT id FROM stale), \
                   stale AS (SELECT id FROM job s WHERE s.state = 'active' FOR UPDATE SKIP LOCKED) \
                   UPDATE job SET state = 'active' WHERE id IN (SELECT id FROM next) RETURNING *";
        let w = read(sql).writes;
        let s = &w[0];
        let order = ["created", "retry", "active", "done"].map(String::from);
        assert_eq!(allowed(&s.prior, &order, true), Some(set(&["active", "created", "retry"])));
    }

    #[test]
    fn inserts_and_reinserts() {
        let w = read("INSERT INTO q AS job (id, status) SELECT id, 'queued' FROM input ON CONFLICT DO NOTHING").writes;
        assert_eq!((w[1].kind.clone(), w[1].value.literals.clone()), (WriteKind::Insert, set(&["queued"])));
        let w = read(
            "WITH gone AS (DELETE FROM job WHERE state = 'active' RETURNING *), back AS (INSERT INTO job (id, state) SELECT id, 'failed'::job_state as state FROM gone) SELECT 1",
        )
        .writes;
        let s = w.iter().find(|w| w.column == "state").unwrap();
        assert_eq!(s.kind, WriteKind::Update);
        assert_eq!(s.value.literals, set(&["failed"]));
        assert_eq!(allowed(&s.prior, &[], false), Some(set(&["active"])));
    }

    #[test]
    fn coalesce_falls_back_to_its_literal() {
        let w = read("INSERT INTO job (name, state) SELECT j.name, CAST(COALESCE(j.state, 'created') as job_state) FROM input j").writes;
        assert_eq!(w[1].value.literals, set(&["created"]));
    }

    #[test]
    fn declarations() {
        let d = read(
            "CREATE TYPE {schema}.job_state AS ENUM ('created', 'active', 'done'); \
             CREATE TABLE IF NOT EXISTS {schema}.job (id uuid, state {schema}.job_state not null default 'created', \
               kind text CHECK (kind IN ('a', 'b')), CONSTRAINT c CHECK (stage IN ('x', 'y'))); \
             ALTER TABLE job ALTER COLUMN stage SET DEFAULT 'x'",
        )
        .ddl;
        assert_eq!(d.enums[0].1, vec!["created", "active", "done"]);
        let col = |n: &str| d.tables.iter().filter(|t| t.1 == n).map(|t| t.2.clone()).collect::<Vec<_>>();
        assert_eq!(col("state")[0].kind, "job_state");
        assert_eq!(col("state")[0].default.as_deref(), Some("created"));
        assert_eq!(col("kind")[0].check, set(&["a", "b"]));
        assert!(col("stage").iter().any(|c| c.check == set(&["x", "y"])));
        assert!(col("stage").iter().any(|c| c.default.as_deref() == Some("x")));
    }

    #[test]
    fn parameters_are_keyed() {
        let w = read("UPDATE jobs SET status = $3::job_state WHERE id = $1 AND status <> $2").writes;
        assert_eq!(w[0].value.params, BTreeSet::from(["3".to_string()]));
        assert_eq!(w[0].prior, Prior::All(vec![Test::Param("2".into(), "<>".into())]));
        let w = read("UPDATE jobs SET status = ? WHERE id = ? AND status = ?").writes;
        assert_eq!(
            (w[0].value.params.clone(), w[0].prior.clone()),
            (BTreeSet::from(["1".to_string()]), Prior::All(vec![Test::Param("3".into(), "=".into())]))
        );
        let w = read("UPDATE jobs SET status = %(next)s WHERE status = :prev").writes;
        assert_eq!(
            (w[0].value.params.clone(), w[0].prior.clone()),
            (BTreeSet::from(["next".to_string()]), Prior::All(vec![Test::Param("prev".into(), "=".into())]))
        );
        let bound = bind(&w[0].prior, &|k| (k == "prev").then(|| BTreeSet::from(["a".to_string()])));
        assert_eq!(allowed(&bound, &[], false), Some(BTreeSet::from(["a".to_string()])));
    }

    #[test]
    fn or_binds_looser_than_and() {
        let w = read("UPDATE jobs SET status = 'done' WHERE status = 'ready' AND priority = 1 OR force = true").writes;
        assert_eq!(allowed(&w[0].prior, &[], false), None);
        let w = read("UPDATE jobs SET status = 'done' WHERE x = 1 AND (status = 'a' OR status = 'b') AND status <> 'b'").writes;
        assert_eq!(allowed(&w[0].prior, &["a", "b", "c"].map(String::from), false), Some(set(&["a"])));
    }

    #[test]
    fn ctes_belong_to_their_statement() {
        let w = read(
            "WITH picked AS (SELECT id FROM jobs WHERE status = 'ready') UPDATE jobs SET status = 'running' WHERE id IN (SELECT id FROM picked); \
             WITH picked AS (SELECT id FROM jobs WHERE status = 'failed') UPDATE jobs SET status = 'retry' WHERE id IN (SELECT id FROM picked);",
        )
        .writes;
        assert_eq!(allowed(&w[0].prior, &[], false), Some(set(&["ready"])));
        assert_eq!(allowed(&w[1].prior, &[], false), Some(set(&["failed"])));
    }

    #[test]
    fn escapes_skip_whole_characters() {
        let w = read("UPDATE jobs SET status = 'done'; \\é é").writes;
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn locks_and_upserts_are_not_updates() {
        let w = read("SELECT * FROM job WHERE state = 'a' FOR UPDATE SKIP LOCKED").writes;
        assert!(w.is_empty());
        let w = read("UPDATE job SET status = %s WHERE status != 'done' AND (status = 'a' OR status = 'b')").writes;
        assert_eq!(w[0].value.params, BTreeSet::from(["1".to_string()]));
        assert_eq!(allowed(&w[0].prior, &["a", "b", "done"].map(String::from), false), Some(set(&["a", "b"])));
    }
}

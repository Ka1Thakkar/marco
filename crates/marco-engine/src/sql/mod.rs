//! State machines kept in raw SQL: a status column that `UPDATE ... SET`
//! statements move, read from SQL strings in any language's code and from
//! `.sql` files. The prior state comes from the statement's own `WHERE`, and
//! from the CTEs that pick its rows; states come from the column's enum type,
//! its `CHECK`, and the values written and tested.

mod parse;
mod render;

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
use render::{Renderer, Text, is_string};

/// What a column's writes in one place add up to, across the ways the statement is built.
struct Site {
    file: String,
    byte: usize,
    location: Location,
    code: String,
    trigger: String,
    table: String,
    column: String,
    kind: parse::WriteKind,
    literals: BTreeSet<String>,
    dynamic: bool,
    priors: Vec<Prior>,
}

/// One file's text and how to name the code at a byte.
struct Source<'a> {
    rel: &'a str,
    text: &'a str,
    trigger: Box<dyn Fn(usize) -> String + 'a>,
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

/// The rendered SQL strings in a parsed source file.
fn strings(file: &SourceFile) -> Vec<Text> {
    let src = file.text.as_str();
    if !sql_like(src) {
        return Vec::new();
    }
    let root = file.tree_root();
    let r = Renderer::new(root, src);
    let mut tops: BTreeMap<(usize, usize), Node> = BTreeMap::new();
    walk(root, &mut |n| {
        if is_string(n.kind()) && !n.parent().is_some_and(|p| is_string(p.kind())) && sql_like(text(n, src)) {
            let top = r.top(n);
            tops.insert((top.start_byte(), top.end_byte()), top);
        }
    });
    // A top inside another top is rendered as part of it.
    let ranges: Vec<(usize, usize)> = tops.keys().copied().collect();
    tops.into_iter().filter(|((s, e), _)| !ranges.iter().any(|(a, b)| a <= s && e <= b && (a, b) != (s, e))).flat_map(|(_, n)| r.render(n)).collect()
}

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
fn code_trigger<'a>(file: &'a SourceFile, entries: Option<BTreeMap<(usize, usize), String>>) -> Box<dyn Fn(usize) -> String + 'a> {
    Box::new(move |byte| {
        let src = file.text.as_str();
        let Some(node) = file.tree_root().descendant_for_byte_range(byte, byte + 1) else { return stem(&file.rel) };
        if let Some(entries) = &entries {
            let name = crate::writes::trigger_name(node, src, entries);
            if !name.is_empty() {
                return name;
            }
        }
        let mut f = render::enclosing_function(node);
        while let Some(x) = f {
            if let Some(name) = render::function_name(x, src) {
                return name.to_string();
            }
            f = render::enclosing_function(x);
        }
        stem(&file.rel)
    })
}

/// The SQL function a byte of a `.sql` file is in: `CREATE FUNCTION name`.
fn sql_trigger(file: &TextFile) -> Box<dyn Fn(usize) -> String + '_> {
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
    Box::new(move |byte| starts.iter().rev().find(|(at, _)| *at <= byte).map(|(_, n)| n.clone()).unwrap_or_else(|| stem(&file.rel)))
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
    // Each source with its rendered statements.
    let mut sources: Vec<(Source, Vec<Text>)> = Vec::new();
    for (fi, f) in files.iter().enumerate().filter(|(_, f)| !skipped(&f.rel)) {
        let texts = strings(f);
        if !texts.is_empty() {
            sources.push((Source { rel: &f.rel, text: &f.text, trigger: code_trigger(f, Some(facts.entries_for(fi))) }, texts));
        }
    }
    for f in langs.iter().flat_map(|l| &l.sources).filter(|f| !skipped(&f.rel)) {
        let texts = strings(f);
        if !texts.is_empty() {
            sources.push((Source { rel: &f.rel, text: &f.text, trigger: code_trigger(f, None) }, texts));
        }
    }
    for f in sql.iter().filter(|f| !skipped(&f.rel)) {
        if sql_like(&f.text) {
            sources.push((Source { rel: &f.rel, text: &f.text, trigger: sql_trigger(f) }, vec![Text { s: f.text.clone(), spans: vec![(0, 0)] }]));
        }
    }

    let mut sites: BTreeMap<(String, usize, String), Site> = BTreeMap::new();
    let mut enums: HashMap<String, (Vec<String>, Location)> = HashMap::new();
    // (table as written, column) → definitions.
    let mut columns: BTreeMap<(String, String), Vec<(parse::Column, Location)>> = BTreeMap::new();
    for (source, texts) in &sources {
        for t in texts {
            let read = parse::read(&t.s);
            for (name, labels, at) in read.ddl.enums {
                let byte = t.origin(at).unwrap_or(0);
                enums.entry(name).or_insert_with(|| (labels, location(source.rel, source.text, byte)));
            }
            for (table, column, def) in read.ddl.tables {
                let byte = t.origin(def.at).unwrap_or(0);
                columns.entry((table, column)).or_default().push((def, location(source.rel, source.text, byte)));
            }
            for w in read.writes {
                if w.column.starts_with('{') {
                    continue;
                }
                let Some(byte) = t.origin(w.at) else { continue };
                let site = sites.entry((source.rel.to_string(), byte, w.column.clone())).or_insert_with(|| Site {
                    file: source.rel.to_string(),
                    byte,
                    location: location(source.rel, source.text, byte),
                    code: line_at(source.text, byte),
                    trigger: (source.trigger)(byte),
                    table: w.table.clone(),
                    column: w.column.clone(),
                    kind: w.kind.clone(),
                    literals: BTreeSet::new(),
                    dynamic: false,
                    priors: Vec::new(),
                });
                if w.kind == parse::WriteKind::Update {
                    site.kind = parse::WriteKind::Update;
                }
                site.literals.extend(w.value.literals);
                site.dynamic |= w.value.dynamic;
                // Rows picked from a source this text does not define (a CTE from branches that
                // never go together, a helper that could not be followed) may well be narrowed: an
                // unnarrowed prior there says nothing. With no prior left, the write is from `*`.
                if !(w.prior == Prior::Any && w.reads.iter().any(|n| base_name(n) != base_name(&w.table))) {
                    site.priors.push(w.prior);
                }
            }
        }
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
        let defaults: Vec<String> = defs.iter().filter_map(|(d, _)| d.default.clone()).collect();
        found.extend(defaults.iter().cloned());
        for s in &sites {
            found.extend(s.literals.iter().cloned());
            s.priors.iter().for_each(|p| parse::tested(p, &mut found));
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
            let mut to: Vec<String> = s.literals.iter().cloned().collect();
            if s.dynamic || to.is_empty() {
                to.push("*".into());
            }
            let creates = s.kind == parse::WriteKind::Insert;
            if creates {
                initial.extend(s.literals.iter().cloned());
            }
            let allowed: Option<BTreeSet<String>> = if creates {
                Some(BTreeSet::new())
            } else {
                s.priors.iter().map(|p| parse::allowed(p, &values, ordered)).try_fold(BTreeSet::new(), |mut acc, a| {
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
        strings(&SourceFile::parse(rel, src.to_string())).into_iter().map(|t| t.s).collect()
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

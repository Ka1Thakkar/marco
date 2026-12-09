//! Column defaults from schema migrations: Liquibase changelogs (XML, YAML)
//! and SQL migrations (Flyway, Liquibase formatted SQL). The answer maps a
//! (table, column) pair, lower-cased, to the default the database fills in;
//! `domains.rs` matches it to entity fields through `@Table` and `@Column`.
//!
//! These are small readers for the statements that set a default, not full
//! parsers: a default they cannot read is left out. Later migrations win, in
//! the order the database runs them: a Liquibase master changelog's
//! `include`, `includeAll` and `sqlFile` entries as written (`includeAll` takes
//! its folder alphabetically, as Liquibase does), and files nothing includes,
//! such as Flyway's, by version (`V2` before `V10`, `2.4` before `2.31`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::source::TextFile;

pub(super) type Defaults = HashMap<(String, String), String>;

fn name(s: &str) -> String {
    // `public.orders`, `"orders"`, `` `orders` ``, `[orders]` → `orders`
    let s = s.trim().trim_matches(|c| matches!(c, '"' | '`' | '[' | ']' | '\''));
    s.rsplit('.').next().unwrap_or(s).trim_matches(|c| matches!(c, '"' | '`' | '[' | ']')).to_ascii_lowercase()
}

fn literal(s: &str) -> Option<String> {
    let s = s.trim().trim_end_matches([',', ';', ')']);
    let s = s.split("::").next().unwrap_or(s); // `'NEW'::character varying`
    let v = s.trim().trim_matches('\'').trim_matches('"');
    (!v.is_empty() && !v.eq_ignore_ascii_case("null")).then(|| v.to_string())
}

pub(super) fn defaults(files: &[TextFile]) -> Defaults {
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|&a, &b| match (flyway(&files[a].rel), flyway(&files[b].rel)) {
        (Some(x), Some(y)) if x.0 == y.0 => (x.1, x.2).cmp(&(y.1, y.2)).then_with(|| files[a].rel.cmp(&files[b].rel)),
        _ => natural(&files[a].rel, &files[b].rel),
    });
    // First learn which files another one includes; those run where they are included.
    let mut scan = Reader { files, seen: HashSet::new(), included: HashSet::new(), out: Defaults::new() };
    for &i in &order {
        scan.read(i);
    }
    let included = scan.included;
    let mut reader = Reader { files, seen: HashSet::new(), included: HashSet::new(), out: Defaults::new() };
    for &i in order.iter().filter(|i| !included.contains(i)) {
        reader.read(i);
    }
    for &i in &order {
        reader.read(i); // included only from a cycle
    }
    reader.out
}

/// A Flyway migration's folder, kind (versioned first, repeatable after) and
/// version: `V2_1__fix.sql` → `(dir, 0, [2, 1])`, `R__views.sql` → `(dir, 1, [])`.
fn flyway(rel: &str) -> Option<(&str, u8, Vec<u64>)> {
    let (dir, file) = rel.rsplit_once('/').unwrap_or(("", rel));
    let (head, _) = file.split_once("__")?;
    if head == "R" {
        return Some((dir, 1, Vec::new()));
    }
    let version = head.strip_prefix('V')?;
    let parts: Option<Vec<u64>> = version.split(['_', '.']).map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty()).map(|p| (dir, 0, p))
}

/// Compare paths with runs of digits as numbers: `V2__a` < `V10__a`, `2.4` < `2.31`.
fn natural(a: &str, b: &str) -> Ordering {
    fn chunks(s: &str) -> Vec<(bool, &str)> {
        let mut out = Vec::new();
        let mut start = 0;
        let bytes = s.as_bytes();
        for i in 1..=bytes.len() {
            if i == bytes.len() || bytes[i].is_ascii_digit() != bytes[start].is_ascii_digit() {
                out.push((bytes[start].is_ascii_digit(), &s[start..i]));
                start = i;
            }
        }
        out
    }
    let (ca, cb) = (chunks(a), chunks(b));
    for ((da, x), (db, y)) in ca.iter().zip(&cb) {
        let o = if *da && *db {
            let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
            x.len().cmp(&y.len()).then_with(|| x.cmp(y))
        } else {
            x.cmp(y)
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    ca.len().cmp(&cb.len()).then_with(|| a.cmp(b))
}

/// What a changelog pulls in at its place: one file, a folder, or an SQL file.
enum Include {
    File(String, bool),
    All(String, bool),
}

/// `../a/./b` → `a/b` against `dir`; `classpath:` and leading slashes dropped.
fn join(dir: &str, path: &str, relative: bool) -> String {
    let path = path.trim().trim_start_matches("classpath*:").trim_start_matches("classpath:").trim_start_matches('/');
    let full = if relative && !dir.is_empty() { format!("{dir}/{path}") } else { path.to_string() };
    let mut parts: Vec<&str> = Vec::new();
    for p in full.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

fn dir_of(rel: &str) -> &str {
    rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn shared_prefix(a: &str, b: &str) -> usize {
    a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
}

struct Reader<'a> {
    files: &'a [TextFile],
    seen: HashSet<usize>,
    /// Files reached through an include.
    included: HashSet<usize>,
    out: Defaults,
}

impl<'a> Reader<'a> {
    fn read(&mut self, i: usize) {
        if !self.seen.insert(i) {
            return;
        }
        let files = self.files;
        let f = &files[i];
        match f.rel.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
            "xml" => xml(&f.text, i, self),
            "yaml" | "yml" => yaml(&f.text, i, self),
            "sql" => sql(&f.text, &mut self.out),
            _ => {}
        }
    }

    /// Read what an include names, where it is named. A classpath path may sit
    /// under any resources folder; with several matches, the one nearest the
    /// including file wins.
    fn include(&mut self, from: usize, inc: Include) {
        let from_rel = self.files[from].rel.clone();
        let matches_at = |rel: &str, path: &str| rel == path || rel.ends_with(&format!("/{path}"));
        let targets: Vec<usize> = match inc {
            Include::File(path, relative) => {
                let path = join(dir_of(&from_rel), &path, relative);
                let mut found: Vec<usize> = (0..self.files.len()).filter(|&i| matches_at(&self.files[i].rel, &path)).collect();
                found.sort_by_key(|&i| std::cmp::Reverse(shared_prefix(&self.files[i].rel, &from_rel)));
                found.into_iter().take(1).collect()
            }
            Include::All(path, relative) => {
                let path = join(dir_of(&from_rel), &path, relative);
                let inside = |rel: &str| rel.starts_with(&format!("{path}/")) || rel.contains(&format!("/{path}/"));
                let mut found: Vec<usize> = (0..self.files.len()).filter(|&i| i != from && inside(&self.files[i].rel)).collect();
                // One folder: the copy nearest the including file.
                let best = found.iter().map(|&i| shared_prefix(&self.files[i].rel, &from_rel)).max().unwrap_or(0);
                let root = |rel: &str| rel.find(&format!("{path}/")).map(|at| rel[..at].to_string());
                let keep = found.iter().find(|&&i| shared_prefix(&self.files[i].rel, &from_rel) == best).and_then(|&i| root(&self.files[i].rel));
                found.retain(|&i| root(&self.files[i].rel) == keep);
                found.sort_by(|&a, &b| self.files[a].rel.cmp(&self.files[b].rel));
                found
            }
        };
        for t in targets {
            self.included.insert(t);
            self.read(t);
        }
    }
}

/// The attributes of one XML tag: `name="x"` pairs.
fn attrs(tag: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = tag;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].split_whitespace().last().unwrap_or("").to_string();
        let after = rest[eq + 1..].trim_start();
        let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
        let Some(end) = after[1..].find(q) else { break };
        out.insert(key, after[1..1 + end].to_string());
        rest = &after[end + 2..];
    }
    out
}

const DEFAULT_KEYS: [&str; 3] = ["defaultValue", "defaultValueNumeric", "defaultValueBoolean"];

/// `<createTable tableName="orders"><column name="state" defaultValue="NEW"/>`,
/// `<addColumn tableName="orders">…`, `<addDefaultValue tableName columnName defaultValue/>`.
fn xml(text: &str, me: usize, r: &mut Reader) {
    let mut table: Option<String> = None;
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        // A commented-out change does not run.
        if rest[open..].starts_with("<!--") {
            let Some(end) = rest[open..].find("-->") else { break };
            rest = &rest[open + end + 3..];
            continue;
        }
        let Some(close) = rest[open..].find('>') else { break };
        let tag = &rest[open + 1..open + close];
        rest = &rest[open + close + 1..];
        let tag_name = tag.split_whitespace().next().unwrap_or("").trim_end_matches('/');
        let local = tag_name.rsplit(':').next().unwrap_or(tag_name);
        // `<sql>CREATE TABLE ...</sql>`: raw SQL inside a change set.
        if local == "sql" && !tag.ends_with('/') {
            let closes = |e: &usize| rest[e + 2..].split('>').next().and_then(|t| t.rsplit(':').next()) == Some("sql");
            let Some(end) = rest.match_indices("</").map(|(e, _)| e).find(closes) else { break };
            let body = rest[..end].trim().trim_start_matches("<![CDATA[").trim_end_matches("]]>");
            sql(body, &mut r.out);
            rest = &rest[end..];
            continue;
        }
        match local {
            "createTable" | "addColumn" => table = attrs(tag).get("tableName").map(|t| name(t)),
            "column" => {
                let a = attrs(tag);
                if let (Some(t), Some(c), Some(v)) = (&table, a.get("name"), DEFAULT_KEYS.iter().find_map(|k| a.get(*k))) {
                    r.out.insert((t.clone(), name(c)), v.clone());
                }
            }
            "addDefaultValue" => {
                let a = attrs(tag);
                if let (Some(t), Some(c), Some(v)) = (a.get("tableName"), a.get("columnName"), DEFAULT_KEYS.iter().find_map(|k| a.get(*k))) {
                    r.out.insert((name(t), name(c)), v.clone());
                }
            }
            "include" | "sqlFile" | "includeAll" => {
                let a = attrs(tag);
                let relative = a.get("relativeToChangelogFile").is_some_and(|v| v == "true");
                match (local, a.get("file").or_else(|| a.get("path"))) {
                    ("includeAll", Some(p)) => r.include(me, Include::All(p.clone(), relative)),
                    (_, Some(p)) => r.include(me, Include::File(p.clone(), relative)),
                    _ => {}
                }
            }
            "dropDefaultValue" => {
                let a = attrs(tag);
                if let (Some(t), Some(c)) = (a.get("tableName"), a.get("columnName")) {
                    r.out.remove(&(name(t), name(c)));
                }
            }
            _ if tag_name.starts_with('/') && matches!(tag_name.trim_start_matches('/').rsplit(':').next(), Some("createTable" | "addColumn")) => {
                table = None
            }
            _ => {}
        }
    }
}

/// The same changes in YAML, read line by line: the latest `tableName`, the
/// current `- column:` and its `name` and `defaultValue`.
fn yaml(text: &str, me: usize, r: &mut Reader) {
    let mut table: Option<String> = None;
    let mut column: Option<String> = None;
    let mut value: Option<String> = None;
    // Inside a `dropDefaultValue` change: the column it names loses its default.
    let mut dropping = false;
    let flush = |out: &mut Defaults, table: &Option<String>, column: &mut Option<String>, value: &mut Option<String>, dropping: bool| match (
        table,
        column.take(),
        value.take(),
    ) {
        (Some(t), Some(c), Some(v)) if !dropping => {
            out.insert((t.clone(), c), v);
        }
        (Some(t), Some(c), _) if dropping => {
            out.remove(&(t.clone(), c));
        }
        _ => {}
    };
    // An include being read: its kind, path and whether the path is relative.
    let mut pending: Option<(String, Option<String>, bool)> = None;
    let finish = |r: &mut Reader, pending: &mut Option<(String, Option<String>, bool)>| {
        if let Some((kind, Some(path), relative)) = pending.take() {
            let inc = if kind == "includeAll" { Include::All(path, relative) } else { Include::File(path, relative) };
            r.include(me, inc);
        }
    };
    for line in text.lines() {
        let l = line.trim().trim_start_matches("- ").trim();
        let Some((key, v)) = l.split_once(':') else { continue };
        let v = v.trim().trim_matches('"').trim_matches('\'');
        let key = key.trim();
        if let Some((_, path, relative)) = pending.as_mut() {
            match key {
                "file" | "path" => {
                    *path = Some(v.to_string());
                    continue;
                }
                "relativeToChangelogFile" => {
                    *relative = v == "true";
                    continue;
                }
                _ => finish(r, &mut pending),
            }
        }
        match key {
            k @ ("include" | "includeAll" | "sqlFile") => {
                flush(&mut r.out, &table, &mut column, &mut value, dropping);
                pending = Some((k.to_string(), None, false));
            }
            k @ ("createTable" | "addColumn" | "addDefaultValue" | "dropDefaultValue" | "changeSet") => {
                flush(&mut r.out, &table, &mut column, &mut value, dropping);
                table = None;
                dropping = k == "dropDefaultValue";
            }
            "column" => flush(&mut r.out, &table, &mut column, &mut value, dropping),
            "tableName" => table = Some(name(v)),
            "name" | "columnName" if !v.is_empty() => column = Some(name(v)),
            k if DEFAULT_KEYS.contains(&k) && !v.is_empty() => value = Some(v.to_string()),
            _ => {}
        }
    }
    flush(&mut r.out, &table, &mut column, &mut value, dropping);
    finish(r, &mut pending);
}

/// `CREATE TABLE t (c type DEFAULT 'X', …)`, `ALTER TABLE t ADD [COLUMN] c type
/// DEFAULT 'X'`, `ALTER TABLE t ALTER [COLUMN] c SET DEFAULT 'X'`.
fn sql(text: &str, out: &mut Defaults) {
    // Drop `--` comments, then take one statement at a time.
    let clean: String = text.lines().map(|l| l.split("--").next().unwrap_or("")).collect::<Vec<_>>().join("\n");
    for stmt in clean.split(';') {
        let words: Vec<&str> = stmt.split_whitespace().collect();
        let upper: Vec<String> = words.iter().map(|w| w.to_ascii_uppercase()).collect();
        let is = |i: usize, w: &str| upper.get(i).is_some_and(|u| u == w);
        if is(0, "CREATE") && upper.iter().take(4).any(|u| u == "TABLE") {
            let Some(open) = stmt.find('(') else { continue };
            let Some(close) = stmt.rfind(')') else { continue };
            let head: Vec<&str> = stmt[..open].split_whitespace().collect();
            let Some(table) = head.last().map(|t| name(t)) else { continue };
            // Column definitions, split on commas outside parentheses.
            let body = &stmt[open + 1..close];
            let mut depth = 0;
            let mut start = 0;
            let mut parts = Vec::new();
            for (i, c) in body.char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    ',' if depth == 0 => {
                        parts.push(&body[start..i]);
                        start = i + 1;
                    }
                    _ => {}
                }
            }
            parts.push(&body[start..]);
            for part in parts {
                column_default(&table, part, out);
            }
        } else if is(0, "ALTER") && is(1, "TABLE") {
            let mut i = 2;
            if is(i, "IF") || is(i, "ONLY") {
                i += if is(i, "IF") { 2 } else { 1 };
            }
            let Some(table) = words.get(i).map(|t| name(t)) else { continue };
            let rest = &words[i + 1..];
            let rest_upper = &upper[i + 1..];
            let at = |w: &str| rest_upper.iter().position(|u| u == w);
            match rest_upper.first().map(String::as_str) {
                Some("ADD") => {
                    let skip = if rest_upper.get(1).is_some_and(|u| u == "COLUMN") { 2 } else { 1 };
                    column_default(&table, &rest[skip..].join(" "), out);
                }
                Some("ALTER") | Some("MODIFY") => {
                    let skip = if rest_upper.get(1).is_some_and(|u| u == "COLUMN") { 2 } else { 1 };
                    let (Some(c), Some(d)) = (rest.get(skip), at("DEFAULT")) else { continue };
                    if d > 0 && rest_upper[d - 1] == "DROP" {
                        out.remove(&(table, name(c)));
                    } else if let Some(v) = rest.get(d + 1).and_then(|v| literal(v)) {
                        out.insert((table, name(c)), v);
                    }
                }
                _ => {}
            }
        }
    }
}

/// `state varchar(16) not null default 'NEW'` inside a table.
fn column_default(table: &str, def: &str, out: &mut Defaults) {
    let words: Vec<&str> = def.split_whitespace().collect();
    let Some(col) = words.first() else { return };
    if matches!(col.to_ascii_uppercase().as_str(), "PRIMARY" | "CONSTRAINT" | "FOREIGN" | "UNIQUE" | "KEY" | "INDEX" | "CHECK") {
        return;
    }
    if let Some(d) = words.iter().position(|w| w.eq_ignore_ascii_case("DEFAULT"))
        && let Some(v) = words.get(d + 1).and_then(|v| literal(v))
    {
        out.insert((table.to_string(), name(col)), v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(rel: &str, text: &str) -> Defaults {
        defaults(&[TextFile { rel: rel.into(), text: text.into() }])
    }
    fn get<'a>(d: &'a Defaults, t: &str, c: &str) -> Option<&'a str> {
        d.get(&(t.into(), c.into())).map(String::as_str)
    }

    #[test]
    fn liquibase_xml() {
        let d = read(
            "db/changelog/1.xml",
            r#"<databaseChangeLog><changeSet id="1">
                <createTable tableName="jhi_order"><column name="id" type="bigint"/>
                  <column name="status" type="varchar(16)" defaultValue="NEW"><constraints nullable="false"/></column></createTable>
                <addColumn tableName="ticket"><column name="stage" type="int" defaultValueNumeric="0"/></addColumn>
                <addDefaultValue tableName="public.ticket" columnName="kind" defaultValue="A"/>
                <createTable tableName="hook"><column name="path_type" type="varchar(32)" defaultValue="REGEX"/></createTable>
                <dropDefaultValue tableName="hook" columnName="path_type"/>
            </changeSet></databaseChangeLog>"#,
        );
        assert_eq!(get(&d, "jhi_order", "status"), Some("NEW"));
        assert_eq!(get(&d, "ticket", "stage"), Some("0"));
        assert_eq!(get(&d, "ticket", "kind"), Some("A"));
        assert_eq!(get(&d, "jhi_order", "id"), None);
        assert_eq!(get(&d, "hook", "path_type"), None, "a later dropDefaultValue removes it");
    }

    #[test]
    fn liquibase_yaml() {
        let d = read(
            "db/changelog/1.yaml",
            "databaseChangeLog:\n  - changeSet:\n      changes:\n        - createTable:\n            tableName: orders\n            columns:\n              - column:\n                  name: id\n                  type: bigint\n              - column:\n                  name: state\n                  type: varchar(16)\n                  defaultValue: 'NEW'\n        - addDefaultValue:\n            tableName: ticket\n            columnName: kind\n            defaultValue: A\n        - dropDefaultValue:\n            tableName: orders\n            columnName: state\n",
        );
        assert_eq!(get(&d, "orders", "state"), None, "dropped later");
        assert_eq!(get(&d, "orders", "id"), None);
        assert_eq!(get(&d, "ticket", "kind"), Some("A"));
    }

    #[test]
    fn sql_migrations() {
        let d = read(
            "src/main/resources/db/migration/V1__init.sql",
            "-- orders\nCREATE TABLE IF NOT EXISTS public.\"orders\" (\n  id bigint PRIMARY KEY,\n  amount numeric(10, 2) DEFAULT 0,\n  state varchar(16) NOT NULL DEFAULT 'NEW'::character varying,\n  CONSTRAINT x CHECK (amount > 0)\n);\nALTER TABLE ticket ADD COLUMN stage varchar(8) DEFAULT 'OPEN';\nALTER TABLE ONLY ticket ALTER COLUMN kind SET DEFAULT 'A';\nALTER TABLE ticket ALTER COLUMN stage DROP DEFAULT;\n",
        );
        assert_eq!(get(&d, "orders", "state"), Some("NEW"));
        assert_eq!(get(&d, "orders", "amount"), Some("0"));
        assert_eq!(get(&d, "ticket", "stage"), None, "DROP DEFAULT");
        assert_eq!(get(&d, "ticket", "kind"), Some("A"));
    }

    fn files(list: &[(&str, &str)]) -> Defaults {
        defaults(&list.iter().map(|(rel, text)| TextFile { rel: rel.to_string(), text: text.to_string() }).collect::<Vec<_>>())
    }
    fn set(table: &str, value: &str) -> String {
        format!(
            r#"<databaseChangeLog><changeSet id="x"><addDefaultValue tableName="{table}" columnName="state" defaultValue="{value}"/></changeSet></databaseChangeLog>"#
        )
    }

    #[test]
    fn the_master_changelog_sets_the_order() {
        let (late, early) = (set("orders", "LATE"), set("orders", "EARLY"));
        let master = r#"<databaseChangeLog>
            <include file="db/changelog/changes/b-early.xml"/>
            <include file="changes/a-late.xml" relativeToChangelogFile="true"/>
        </databaseChangeLog>"#;
        // By name, a-late runs first and b-early would win; the master runs a-late last.
        let d = files(&[
            ("svc/src/main/resources/db/changelog/changes/a-late.xml", &late),
            ("svc/src/main/resources/db/changelog/changes/b-early.xml", &early),
            ("svc/src/main/resources/db/changelog/db.changelog-master.xml", master),
        ]);
        assert_eq!(get(&d, "orders", "state"), Some("LATE"));
    }

    #[test]
    fn include_all_runs_its_folder_alphabetically_where_it_is_included() {
        let master = "databaseChangeLog:\n  - includeAll:\n      path: releases/\n      relativeToChangelogFile: true\n  - include:\n      file: db/changelog/fix.xml\n";
        let d = files(&[
            ("app/src/main/resources/db/changelog/master.yaml", master),
            ("app/src/main/resources/db/changelog/releases/2.31/x.xml", &set("orders", "B")),
            ("app/src/main/resources/db/changelog/releases/2.4/x.xml", &set("orders", "A")),
            ("app/src/main/resources/db/changelog/fix.xml", &set("ticket", "FIX")),
            ("app/src/main/resources/db/changelog/releases/2.31/y.xml", &set("ticket", "OLD")),
        ]);
        // Liquibase sorts `includeAll` by plain name: 2.31 before 2.4.
        assert_eq!(get(&d, "orders", "state"), Some("A"));
        assert_eq!(get(&d, "ticket", "state"), Some("FIX"), "the include after includeAll runs last");
    }

    #[test]
    fn flyway_runs_by_version() {
        let d = files(&[
            ("db/migration/V10__late.sql", "ALTER TABLE orders ALTER COLUMN state SET DEFAULT 'TEN';"),
            ("db/migration/V2__early.sql", "ALTER TABLE orders ALTER COLUMN state SET DEFAULT 'TWO';"),
            ("db/migration/V2_1__fix.sql", "ALTER TABLE ticket ALTER COLUMN state SET DEFAULT 'FIXED';"),
            ("db/migration/V2__ticket.sql", "ALTER TABLE ticket ALTER COLUMN state SET DEFAULT 'FIRST';"),
        ]);
        assert_eq!(get(&d, "orders", "state"), Some("TEN"));
        assert_eq!(get(&d, "ticket", "state"), Some("FIXED"), "2.1 after 2");
    }

    #[test]
    fn a_classpath_include_takes_the_copy_in_its_own_module() {
        let master = r#"<databaseChangeLog><include file="db/changelog/x.xml"/></databaseChangeLog>"#;
        let d = files(&[
            ("a/src/main/resources/db/changelog/master.xml", master),
            ("a/src/main/resources/db/changelog/x.xml", &set("orders", "MINE")),
            ("b/src/main/resources/db/changelog/x.xml", &set("other", "THEIRS")),
        ]);
        assert_eq!(get(&d, "orders", "state"), Some("MINE"));
        assert_eq!(get(&d, "other", "state"), Some("THEIRS"), "a file nothing includes still runs");
    }

    #[test]
    fn raw_sql_in_a_changeset_and_comments() {
        let d = read(
            "db/changelog/1.xml",
            r#"<databaseChangeLog><changeSet id="1">
                <sql><![CDATA[CREATE TABLE reprocess_job (id bigint, status VARCHAR(20) NOT NULL DEFAULT 'SCHEDULED');]]></sql>
                <!-- <addDefaultValue tableName="reprocess_job" columnName="status" defaultValue="OLD"/> -->
                <sql>ALTER TABLE job ALTER COLUMN state SET DEFAULT 'NEW'</sql>
            </changeSet></databaseChangeLog>"#,
        );
        assert_eq!(get(&d, "reprocess_job", "status"), Some("SCHEDULED"));
        assert_eq!(get(&d, "job", "state"), Some("NEW"));
    }
}

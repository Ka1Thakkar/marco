//! Column defaults from schema migrations: Liquibase changelogs (XML, YAML)
//! and SQL migrations (Flyway, Liquibase formatted SQL). The answer maps a
//! (table, column) pair, lower-cased, to the default the database fills in;
//! `domains.rs` matches it to entity fields through `@Table` and `@Column`.
//!
//! These are small readers for the statements that set a default, not full
//! parsers: a default they cannot read is left out. Later migrations win.

use std::collections::HashMap;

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
    let mut out = Defaults::new();
    for f in files {
        let ext = f.rel.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        match ext.as_str() {
            "xml" => xml(&f.text, &mut out),
            "yaml" | "yml" => yaml(&f.text, &mut out),
            "sql" => sql(&f.text, &mut out),
            _ => {}
        }
    }
    out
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
fn xml(text: &str, out: &mut Defaults) {
    let mut table: Option<String> = None;
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        let Some(close) = rest[open..].find('>') else { break };
        let tag = &rest[open + 1..open + close];
        rest = &rest[open + close + 1..];
        let tag_name = tag.split_whitespace().next().unwrap_or("").trim_end_matches('/');
        let local = tag_name.rsplit(':').next().unwrap_or(tag_name);
        match local {
            "createTable" | "addColumn" => table = attrs(tag).get("tableName").map(|t| name(t)),
            "column" => {
                let a = attrs(tag);
                if let (Some(t), Some(c), Some(v)) = (&table, a.get("name"), DEFAULT_KEYS.iter().find_map(|k| a.get(*k))) {
                    out.insert((t.clone(), name(c)), v.clone());
                }
            }
            "addDefaultValue" => {
                let a = attrs(tag);
                if let (Some(t), Some(c), Some(v)) = (a.get("tableName"), a.get("columnName"), DEFAULT_KEYS.iter().find_map(|k| a.get(*k))) {
                    out.insert((name(t), name(c)), v.clone());
                }
            }
            "dropDefaultValue" => {
                let a = attrs(tag);
                if let (Some(t), Some(c)) = (a.get("tableName"), a.get("columnName")) {
                    out.remove(&(name(t), name(c)));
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
fn yaml(text: &str, out: &mut Defaults) {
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
    for line in text.lines() {
        let l = line.trim().trim_start_matches("- ").trim();
        let Some((key, v)) = l.split_once(':') else { continue };
        let v = v.trim().trim_matches('"').trim_matches('\'');
        match key.trim() {
            k @ ("createTable" | "addColumn" | "addDefaultValue" | "dropDefaultValue" | "changeSet") => {
                flush(out, &table, &mut column, &mut value, dropping);
                table = None;
                dropping = k == "dropDefaultValue";
            }
            "column" => flush(out, &table, &mut column, &mut value, dropping),
            "tableName" => table = Some(name(v)),
            "name" | "columnName" if !v.is_empty() => column = Some(name(v)),
            k if DEFAULT_KEYS.contains(&k) && !v.is_empty() => value = Some(v.to_string()),
            _ => {}
        }
    }
    flush(out, &table, &mut column, &mut value, dropping);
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
}

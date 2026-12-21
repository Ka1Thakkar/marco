//! Configuration a codebase deploys with: docker-compose files, `.env` files,
//! Helm charts, Dockerfiles, and the package manifests that mark where a
//! service's code starts. Read as text and never run. Every value keeps the
//! line it was set on, so a link resolved through it can show where a URL came
//! from.

use std::collections::HashMap;

use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_language::SupportLang;
use tree_sitter::Node;

use crate::syntax::{named_children, text};

/// A configuration file, by path relative to the workspace root.
pub(crate) struct ConfigFile {
    pub rel: String,
    pub text: String,
}

/// What a configuration file is, from its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Compose,
    Env,
    /// A Helm `Chart.yaml`.
    Chart,
    /// A `values*.yaml`; only read beside a `Chart.yaml`.
    Values,
    Dockerfile,
    /// A package or build manifest: where a module's code starts.
    Manifest,
}

const MANIFESTS: [&str; 11] = [
    "package.json",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "pyproject.toml",
    "requirements.txt",
    "setup.py",
    "setup.cfg",
    "Pipfile",
    "go.mod",
    "Cargo.toml",
];

pub(crate) fn kind(rel: &str) -> Option<Kind> {
    if crate::source::is_excluded(rel) {
        return None;
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let lower = name.to_ascii_lowercase();
    let yaml = lower.ends_with(".yml") || lower.ends_with(".yaml");
    if yaml && (lower.starts_with("docker-compose") || lower.starts_with("compose")) {
        return Some(Kind::Compose);
    }
    if lower == ".env"
        || lower.starts_with(".env.")
        || matches!(lower.as_str(), "env.template" | "env.example" | "env.sample")
        || (lower.ends_with(".env") && !lower.starts_with('.'))
    {
        return Some(Kind::Env);
    }
    if matches!(name, "Chart.yaml" | "Chart.yml") {
        return Some(Kind::Chart);
    }
    if yaml && lower.starts_with("values") {
        return Some(Kind::Values);
    }
    if lower == "dockerfile" || lower.starts_with("dockerfile.") || lower.ends_with(".dockerfile") {
        return Some(Kind::Dockerfile);
    }
    if MANIFESTS.contains(&name) {
        return Some(Kind::Manifest);
    }
    None
}

/// Hidden files worth reading: `.env` and its variants. Other hidden files and
/// folders are not walked.
pub(crate) fn hidden_wanted(name: &str) -> bool {
    name == ".env" || name.starts_with(".env.")
}

/// The folder a path is in (`""` at the root).
pub(crate) fn dir(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(d, _)| d)
}

/// `base` joined with a relative path, `.` and `..` resolved. `None` when the
/// path leaves the workspace or is absolute.
pub(crate) fn join(base: &str, path: &str) -> Option<String> {
    if path.starts_with('/') || path.contains("://") {
        return None;
    }
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

// YAML ------------------------------------------------------------------------

/// A YAML value with the line and column (1-based) it starts at.
#[derive(Clone, Debug, Default)]
pub(crate) struct Yaml {
    pub line: usize,
    pub column: usize,
    pub value: Value,
}

#[derive(Clone, Debug, Default)]
pub(crate) enum Value {
    Map(Vec<(String, Yaml)>),
    List(Vec<Yaml>),
    Str(String),
    #[default]
    Null,
}

impl Yaml {
    pub fn get(&self, key: &str) -> Option<&Yaml> {
        match &self.value {
            Value::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match &self.value {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn entries(&self) -> &[(String, Yaml)] {
        match &self.value {
            Value::Map(entries) => entries,
            _ => &[],
        }
    }

    pub fn items(&self) -> &[Yaml] {
        match &self.value {
            Value::List(items) => items,
            _ => &[],
        }
    }
}

/// The documents of a YAML file. Anchors, aliases and `<<` merge keys are
/// followed; tags are ignored.
pub(crate) fn yaml(src: &str) -> Vec<Yaml> {
    let grep = SupportLang::Yaml.ast_grep(src);
    let root = grep.root().get_inner_node();
    let mut anchors = HashMap::new();
    named_children(root)
        .into_iter()
        .filter(|d| d.kind() == "document")
        .filter_map(|d| named_children(d).into_iter().find(|c| matches!(c.kind(), "block_node" | "flow_node")))
        .map(|n| convert(n, src, &mut anchors, 0))
        .collect()
}

fn at(n: Node, value: Value) -> Yaml {
    let p = n.start_position();
    Yaml { line: p.row + 1, column: p.column + 1, value }
}

fn convert(n: Node, src: &str, anchors: &mut HashMap<String, Yaml>, depth: usize) -> Yaml {
    if depth > 64 {
        return at(n, Value::Null);
    }
    match n.kind() {
        "block_node" | "flow_node" => {
            let mut anchor = None;
            let mut out = at(n, Value::Null);
            for c in named_children(n) {
                match c.kind() {
                    "anchor" => anchor = c.named_child(0).map(|a| text(a, src).to_string()),
                    "tag" => {}
                    _ => out = convert(c, src, anchors, depth + 1),
                }
            }
            if let Some(a) = anchor {
                anchors.insert(a, out.clone());
            }
            out
        }
        "alias" => {
            let name = n.named_child(0).map(|a| text(a, src)).unwrap_or("");
            anchors
                .get(name)
                .cloned()
                .map(|mut v| {
                    let p = n.start_position();
                    (v.line, v.column) = (p.row + 1, p.column + 1);
                    v
                })
                .unwrap_or_else(|| at(n, Value::Null))
        }
        "block_mapping" | "flow_mapping" => {
            let mut entries: Vec<(String, Yaml)> = Vec::new();
            let mut merged: Vec<(String, Yaml)> = Vec::new();
            for pair in named_children(n).into_iter().filter(|p| matches!(p.kind(), "block_mapping_pair" | "flow_pair")) {
                let Some(key) = pair.child_by_field_name("key") else { continue };
                let key = match convert(key, src, anchors, depth + 1).value {
                    Value::Str(s) => s,
                    _ => continue,
                };
                let value = match pair.child_by_field_name("value") {
                    Some(v) => convert(v, src, anchors, depth + 1),
                    None => at(pair, Value::Null),
                };
                if key == "<<" {
                    let maps = match &value.value {
                        Value::List(items) => items.clone(),
                        _ => vec![value],
                    };
                    for m in maps {
                        merged.extend(m.entries().iter().cloned());
                    }
                } else {
                    entries.retain(|(k, _)| *k != key);
                    entries.push((key, value));
                }
            }
            // Keys the mapping sets itself win over merged ones; earlier merges win over later.
            for (k, v) in merged {
                if !entries.iter().any(|(e, _)| *e == k) {
                    entries.push((k, v));
                }
            }
            at(n, Value::Map(entries))
        }
        "block_sequence" => at(
            n,
            Value::List(
                named_children(n)
                    .into_iter()
                    .filter(|i| i.kind() == "block_sequence_item")
                    .filter_map(|i| i.named_child(0))
                    .map(|v| convert(v, src, anchors, depth + 1))
                    .collect(),
            ),
        ),
        "flow_sequence" => at(
            n,
            Value::List(named_children(n).into_iter().filter(|i| i.kind() == "flow_node").map(|v| convert(v, src, anchors, depth + 1)).collect()),
        ),
        "plain_scalar" => match n.named_child(0) {
            Some(c) if c.kind() == "null_scalar" => at(n, Value::Null),
            _ => at(n, Value::Str(text(n, src).trim().to_string())),
        },
        "double_quote_scalar" => {
            let raw = text(n, src);
            let s = serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.trim_matches('"').to_string());
            at(n, Value::Str(s))
        }
        "single_quote_scalar" => {
            let raw = text(n, src);
            at(n, Value::Str(raw[1..raw.len().saturating_sub(1).max(1)].replace("''", "'")))
        }
        "block_scalar" => at(n, Value::Str(block_scalar(text(n, src)))),
        _ => at(n, Value::Null),
    }
}

/// A `|` or `>` block: its lines dedented; folded blocks join lines with spaces.
fn block_scalar(raw: &str) -> String {
    let mut lines = raw.lines();
    let header = lines.next().unwrap_or("");
    let body: Vec<&str> = lines.collect();
    let indent = body.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    let body: Vec<&str> = body.iter().map(|l| l.get(indent..).unwrap_or("")).collect();
    if header.starts_with('>') { body.join(" ").trim().to_string() } else { body.join("\n").trim_end().to_string() }
}

// .env and Dockerfiles --------------------------------------------------------

/// One `KEY=value` setting and the line (1-based) it is on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Line {
    pub key: String,
    pub value: String,
    pub line: usize,
}

/// The settings of a `.env` file: `KEY=value`, `export KEY=value`, quoted
/// values, and `#` comments.
pub(crate) fn dotenv(src: &str) -> Vec<Line> {
    let mut out = Vec::new();
    for (i, raw) in src.lines().enumerate() {
        let l = raw.trim();
        let l = l.strip_prefix("export ").unwrap_or(l).trim_start();
        if l.starts_with('#') {
            continue;
        }
        let Some((key, value)) = l.split_once('=') else { continue };
        let key = key.trim();
        if !env_name(key) {
            continue;
        }
        out.push(Line { key: key.into(), value: unquote_env(value.trim()), line: i + 1 });
    }
    out
}

/// A plausible environment variable name.
pub(crate) fn env_name(key: &str) -> bool {
    !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
        && !key.starts_with(|c: char| c.is_ascii_digit())
}

fn unquote_env(v: &str) -> String {
    for q in ['"', '\''] {
        if let Some(rest) = v.strip_prefix(q)
            && let Some(end) = rest.find(q)
        {
            return rest[..end].to_string();
        }
    }
    // An unquoted value ends at a comment.
    match v.find(" #") {
        Some(i) => v[..i].trim_end().to_string(),
        None => v.to_string(),
    }
}

/// `ENV` settings in a Dockerfile: `ENV KEY=value OTHER=x` and the older
/// `ENV KEY value`.
pub(crate) fn dockerfile_env(src: &str) -> Vec<Line> {
    let mut out = Vec::new();
    for (i, raw) in src.lines().enumerate() {
        let l = raw.trim();
        let Some(rest) = l.strip_prefix("ENV ").or_else(|| l.strip_prefix("env ")) else { continue };
        let rest = rest.trim().trim_end_matches('\\').trim();
        if rest.contains('=') {
            for word in split_words(rest) {
                if let Some((k, v)) = word.split_once('=')
                    && env_name(k)
                {
                    out.push(Line { key: k.into(), value: v.into(), line: i + 1 });
                }
            }
        } else if let Some((k, v)) = rest.split_once(char::is_whitespace)
            && env_name(k)
        {
            out.push(Line { key: k.into(), value: unquote_env(v.trim()), line: i + 1 });
        }
    }
    out
}

/// Words separated by spaces, with double or single quotes kept together and removed.
fn split_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = None;
    for c in s.chars() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Compose-style interpolation: `${VAR}`, `${VAR:-default}`, `${VAR-default}`
/// and `$VAR`, looked up with `lookup`. A variable with no value and no
/// default is left as written.
pub(crate) fn interpolate(value: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(stripped) = after.strip_prefix('$') {
            out.push('$');
            rest = stripped;
        } else if let Some(body) = after.strip_prefix('{')
            && let Some(end) = body.find('}')
        {
            let inner = &body[..end];
            let (name, default) = match inner.find([':', '-', '?']) {
                Some(j) => {
                    let d = inner[j..].trim_start_matches(':');
                    (&inner[..j], d.strip_prefix('-'))
                }
                None => (inner, None),
            };
            match lookup(name).or_else(|| default.map(String::from)) {
                Some(v) => out.push_str(&v),
                None => out.push_str(&format!("${{{inner}}}")),
            }
            rest = &body[end + 1..];
        } else {
            let len = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(after.len());
            if len == 0 {
                out.push('$');
            } else {
                match lookup(&after[..len]) {
                    Some(v) => out.push_str(&v),
                    None => out.push_str(&rest[i..i + 1 + len]),
                }
            }
            rest = &after[len..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_follows_anchors_merges_and_both_styles() {
        let src = "x-env: &env\n  A: \"1\"\n  B: two\nservices:\n  web:\n    <<: *env\n    B: three\n    build: ./web\n    environment:\n      - KEY=v\n      - 'Q=it''s'\n    ports: [\"8000:80\", 9000]\n    labels: {a: b, \"c\": d}\n    empty:\n    cmd: >\n      folded\n      text\n";
        let doc = &yaml(src)[0];
        let web = doc.get("services").and_then(|s| s.get("web")).unwrap();
        assert_eq!(web.get("A").and_then(Yaml::str), Some("1"));
        assert_eq!(web.get("B").and_then(Yaml::str), Some("three"));
        assert_eq!(web.get("build").and_then(Yaml::str), Some("./web"));
        let env: Vec<&str> = web.get("environment").unwrap().items().iter().filter_map(Yaml::str).collect();
        assert_eq!(env, ["KEY=v", "Q=it's"]);
        assert_eq!(web.get("environment").unwrap().items()[0].line, 10);
        let ports: Vec<&str> = web.get("ports").unwrap().items().iter().filter_map(Yaml::str).collect();
        assert_eq!(ports, ["8000:80", "9000"]);
        assert_eq!(web.get("labels").and_then(|l| l.get("c")).and_then(Yaml::str), Some("d"));
        assert!(matches!(web.get("empty").unwrap().value, Value::Null));
        assert_eq!(web.get("cmd").and_then(Yaml::str), Some("folded text"));
    }

    #[test]
    fn dotenv_and_dockerfile_settings() {
        let env = dotenv("# c\nexport API_URL=http://api:8000 # note\nQUOTED=\"a # b\"\nnot a line\n1BAD=x\nEMPTY=\n");
        let keys: Vec<(&str, &str, usize)> = env.iter().map(|l| (l.key.as_str(), l.value.as_str(), l.line)).collect();
        assert_eq!(keys, [("API_URL", "http://api:8000", 2), ("QUOTED", "a # b", 3), ("EMPTY", "", 6)]);
        let docker = dockerfile_env("FROM x\nENV A=1 B=\"two words\"\nENV OLD value here\n");
        let keys: Vec<(&str, &str)> = docker.iter().map(|l| (l.key.as_str(), l.value.as_str())).collect();
        assert_eq!(keys, [("A", "1"), ("B", "two words"), ("OLD", "value here")]);
    }

    #[test]
    fn compose_interpolation() {
        let look = |k: &str| (k == "HOST").then(|| "orders".to_string());
        assert_eq!(interpolate("http://${HOST}:${PORT:-8000}/x", &look), "http://orders:8000/x");
        assert_eq!(interpolate("$HOST/$$/${MISSING}", &look), "orders/$/${MISSING}");
    }

    #[test]
    fn kinds_by_name() {
        assert_eq!(kind("docker-compose.override.yml"), Some(Kind::Compose));
        assert_eq!(kind("deploy/compose.yaml"), Some(Kind::Compose));
        assert_eq!(kind("svc/.env.example"), Some(Kind::Env));
        assert_eq!(kind("svc/env.template"), Some(Kind::Env));
        assert_eq!(kind("svc/.envrc"), None);
        assert_eq!(kind("charts/api/Chart.yaml"), Some(Kind::Chart));
        assert_eq!(kind("charts/api/values-prod.yaml"), Some(Kind::Values));
        assert_eq!(kind("svc/Dockerfile"), Some(Kind::Dockerfile));
        assert_eq!(kind("svc/api.Dockerfile"), Some(Kind::Dockerfile));
        assert_eq!(kind("svc/pyproject.toml"), Some(Kind::Manifest));
        assert_eq!(kind("tests/fixtures/docker-compose.yml"), None);
        assert_eq!(join("deploy", "../services/order"), Some("services/order".into()));
        assert_eq!(join("", "../x"), None);
    }
}

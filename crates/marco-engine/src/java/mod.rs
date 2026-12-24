//! The Java adapter: enums as state domains (`domains.rs`), and Spring
//! endpoints, events, schedules and resolved calls as the flow (`flow.rs`).

mod constants;
mod domains;
mod flow;
mod gateway;
mod http;
mod migrations;
mod queries;
mod shape;

pub(crate) use flow::{MAPPINGS, service, spring_path};
pub(crate) use http::{REST_TEMPLATE, UNKNOWN_PATH, VERBS, format_spec, join, overloads, placeholders};

use ast_grep_language::SupportLang;
use marco_graph::Graph;
use tree_sitter::Node;

use crate::lang::{Flow, LangFiles, Language};
use crate::model::Domain;
use crate::source::SourceFile;
use crate::syntax::{named_children, text};

pub(crate) struct Java;

impl Language for Java {
    fn id(&self) -> &'static str {
        "java"
    }
    fn domain_label(&self) -> &'static str {
        "Java enum"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["java"]
    }
    fn grammar(&self) -> SupportLang {
        SupportLang::Java
    }
    /// Tests and fixtures live under `src/test`, `src/integrationTest` and the
    /// like; `build/` and `target/` hold generated output.
    fn skips(&self, rel: &str) -> bool {
        let parts: Vec<&str> = rel.split('/').collect();
        parts.windows(2).any(|w| w[0] == "src" && w[1].to_ascii_lowercase().contains("test"))
            || parts.iter().any(|p| *p == "build" || *p == "target")
            || ["Test.java", "Tests.java", "IT.java", "TestCase.java"].iter().any(|t| rel.ends_with(t))
    }
    /// Liquibase changelogs and Flyway migrations, for column defaults;
    /// Spring `application*.yml`, for gateway routes.
    fn resource(&self, rel: &str) -> bool {
        if matches!(crate::config::kind(rel), Some(crate::config::Kind::Spring | crate::config::Kind::Shared)) {
            return true;
        }
        let lower = rel.to_ascii_lowercase();
        let ext = lower.rsplit('.').next().unwrap_or("");
        matches!(ext, "xml" | "yaml" | "yml" | "sql")
            && (lower.contains("changelog") || lower.contains("liquibase") || lower.contains("db/migration") || lower.contains("flyway"))
    }
    fn domains(&self, files: &LangFiles) -> Vec<Domain> {
        let migrations: Vec<crate::source::TextFile> = files
            .resources
            .iter()
            .filter(|f| crate::config::spring_profile(&f.rel).is_none() && crate::config::kind(&f.rel) != Some(crate::config::Kind::Shared))
            .map(|f| crate::source::TextFile { rel: f.rel.clone(), text: f.text.clone() })
            .collect();
        let mut found = domains::domains(&files.sources, &migrations::defaults(&migrations));
        shape::attach(&files.sources, &mut found);
        found
    }
    fn flow(&self, files: &LangFiles, graph: &Graph) -> Flow {
        flow::flow(&files.sources, &files.resources, graph)
    }
    fn is_function(&self, n: Node) -> bool {
        matches!(n.kind(), "method_declaration" | "constructor_declaration" | "compact_constructor_declaration")
    }
}

/// Which of the declared types called `name` a file means: one imported by
/// name, one under a wildcard import, one in the same package, or the only
/// one so named. `decls` are (package, name) pairs; the answer is an index.
pub(super) fn resolve(decls: &[(&str, &str)], file: &SourceFile, package: &str, name: &str) -> Option<usize> {
    let name = name.rsplit('.').next().unwrap_or(name);
    let named: Vec<usize> = (0..decls.len()).filter(|&i| decls[i].1 == name).collect();
    match named.as_slice() {
        [] => return None,
        [only] => return Some(*only),
        _ => {}
    }
    let src = file.text.as_str();
    for imp in named_children(file.tree_root()).into_iter().filter(|n| n.kind() == "import_declaration") {
        let path = text(imp, src).trim_start_matches("import").trim().trim_start_matches("static").trim().trim_end_matches(';').trim();
        for &i in &named {
            let (p, n) = decls[i];
            if path == format!("{p}.{n}") || path.starts_with(&format!("{p}.{n}.")) || path == format!("{p}.*") {
                return Some(i);
            }
        }
    }
    named.into_iter().find(|&i| decls[i].0 == package)
}

/// An annotation on a declaration: its simple name and argument list.
pub(super) fn annotations<'t>(decl: Node<'t>, src: &str) -> Vec<(String, Option<Node<'t>>)> {
    let Some(mods) = named_children(decl).into_iter().find(|c| c.kind() == "modifiers") else { return Vec::new() };
    named_children(mods)
        .into_iter()
        .filter(|a| matches!(a.kind(), "annotation" | "marker_annotation"))
        .filter_map(|a| {
            let name = a.child_by_field_name("name").map(|n| text(n, src))?;
            Some((name.rsplit('.').next().unwrap_or(name).to_string(), a.child_by_field_name("arguments")))
        })
        .collect()
}

/// The values given for any of `keys` (`value` also takes the unnamed
/// argument), with `{a, b}` arrays opened up.
pub(super) fn arguments<'t>(args: Option<Node<'t>>, keys: &[&str], src: &str) -> Vec<Node<'t>> {
    let Some(args) = args else { return Vec::new() };
    let mut out = Vec::new();
    for a in named_children(args) {
        let value = if a.kind() == "element_value_pair" {
            let key = a.child_by_field_name("key").map(|k| text(k, src)).unwrap_or("");
            if !keys.contains(&key) {
                continue;
            }
            a.child_by_field_name("value")
        } else if keys.contains(&"value") {
            Some(a)
        } else {
            None
        };
        let Some(v) = value else { continue };
        if v.kind() == "element_value_array_initializer" {
            out.extend(named_children(v));
        } else {
            out.push(v);
        }
    }
    out
}

pub(super) fn string(n: Node, src: &str) -> Option<String> {
    (n.kind() == "string_literal").then(|| text(n, src).trim_matches('"').to_string())
}

//! marco's indexing engine: tree-sitter builds the code graph offline, with
//! optional compiler symbols refining attribution. Framework knowledge comes from
//! recognizers written as ast-grep rules (`recognizers/*.yml`).

mod build;
mod domains;
mod explicit;
pub mod export;
mod model;
mod recognize;
mod shape;
pub mod snippet;
mod source;
mod syntax;
mod types;
mod writes;

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Result;
use marco_graph::Graph;

use crate::source::{SourceFile, Workspace};

/// Index the workspace at `root`.
pub fn index(root: &Path) -> Result<Graph> {
    index_with_options(root, &IndexOptions::default())
}

/// Controls optional compiler-backed attribution. `MARCO_NO_TYPES=1` (also
/// `true` or `yes`) disables it for every caller, including the desktop app.
#[derive(Debug, Clone)]
pub struct IndexOptions {
    pub types: bool,
}

impl Default for IndexOptions {
    fn default() -> Self {
        Self { types: true }
    }
}

pub fn index_with_options(root: &Path, options: &IndexOptions) -> Result<Graph> {
    let ws = source::load(root)?;
    let disabled = std::env::var("MARCO_NO_TYPES").is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let types = if options.types && !disabled { types::load(root, &ws.files) } else { types::TypeIndex::default() };
    analyze(root.display().to_string(), ws, &types)
}

/// Index in-memory sources (path, text), as if the workspace depended on the
/// given npm packages. Used by tests and by clients that hold files in memory.
pub fn index_sources(sources: &[(&str, &str)], npm: &[&str]) -> Result<Graph> {
    let files = sources.iter().map(|(rel, text)| SourceFile::parse(rel, text.to_string())).collect();
    let ws = Workspace { files, npm_dependencies: npm.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>(), has_package_json: !npm.is_empty() };
    analyze("(memory)".into(), ws, &types::TypeIndex::default())
}

fn analyze(root: String, ws: Workspace, types: &types::TypeIndex) -> Result<Graph> {
    let recognizers = recognize::builtin_for(&ws.npm_dependencies, ws.has_package_json)?;
    let facts = recognize::run(&recognizers, &ws.files);
    let mut domains = domains::discover_domains(&ws.files);
    writes::collect_writes(&ws.files, &facts, &mut domains, types);
    shape::attach_shapes(&ws.files, &mut domains);
    domains.extend(explicit::explicit_machines(&ws.files, &facts));
    build::sort_domains(&mut domains);
    Ok(build::graph(root, ws.files.len(), facts.recognizers_run.clone(), &domains))
}

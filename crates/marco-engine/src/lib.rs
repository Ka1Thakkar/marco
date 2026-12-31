//! marco's indexing engine: reads a codebase and builds the code graph, fully
//! offline by default. Syntax comes from tree-sitter, optionally refined by
//! TypeScript compiler symbols (`types`); framework knowledge comes from
//! recognizers written as ast-grep rules (`recognizers/*.yml`).

mod angular;
mod build;
mod callers;
mod config;
mod defaults;
mod domains;
mod explicit;
pub mod export;
mod feign;
mod flow;
mod go;
mod grpc;
mod http;
mod java;
mod lang;
mod links;
mod model;
mod prisma;
mod python;
mod recognize;
mod rust;
mod secrets;
mod services;
mod shape;
pub mod snippet;
mod source;
pub use source::reads;
mod kotlin;
mod sql;
mod syntax;
mod topics;
mod types;
mod ui;
mod writes;
mod zig;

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

/// Options for indexing. `types` runs scip-typescript (through npx, which may
/// download it, and about two minutes on a first run of a mid-sized repo) to
/// attribute writes by compiler types. Off by default so indexing stays offline
/// and fast; `MARCO_TYPES=1` (or `true`, `yes`) turns it on for every caller.
#[derive(Debug, Clone, Default)]
pub struct IndexOptions {
    pub types: bool,
}

pub fn index_with_options(root: &Path, options: &IndexOptions) -> Result<Graph> {
    let ws = source::load(root)?;
    let enabled = std::env::var("MARCO_TYPES").is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let types = if options.types || enabled { types::load(root, &ws.files) } else { types::TypeIndex::default() };
    analyze(root.display().to_string(), ws, &types)
}

/// Index in-memory sources (path, text), as if the workspace depended on the
/// given npm packages. Used by tests and by clients that hold files in memory.
pub fn index_sources(sources: &[(&str, &str)], npm: &[&str]) -> Result<Graph> {
    let text = |(rel, text): &&(&str, &str)| source::TextFile { rel: rel.to_string(), text: text.to_string() };
    let schemas = sources.iter().filter(|(rel, _)| rel.ends_with(".prisma")).map(|s| text(&s)).collect();
    let sql = sources.iter().filter(|(rel, _)| rel.ends_with(".sql")).map(|s| text(&s)).collect();
    let protos = sources.iter().filter(|(rel, _)| rel.ends_with(".proto")).map(|s| text(&s)).collect();
    let mut langs = lang::files();
    let mut claimed = BTreeSet::new();
    for (rel, text) in sources {
        if lang::add(&mut langs, rel, || Some(text.to_string())) {
            claimed.insert(*rel);
        }
    }
    let files = sources
        .iter()
        .filter(|(rel, _)| {
            !rel.ends_with(".prisma")
                && !rel.ends_with(".rs")
                && !rel.ends_with(".sql")
                && !rel.ends_with(".proto")
                && !claimed.contains(rel)
                && config::kind(rel).is_none()
        })
        .map(|(rel, text)| SourceFile::parse(rel, text.to_string()))
        .collect();
    let mut configs = sources
        .iter()
        .filter(|(rel, _)| config::kind(rel).is_some())
        .map(|(rel, text)| config::ConfigFile { rel: rel.to_string(), text: text.to_string() })
        .collect();
    config::drop_copies(&mut configs);
    let ws = Workspace {
        files,
        npm_dependencies: npm.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>(),
        packages: sources
            .iter()
            .filter(|(rel, _)| *rel == "package.json" || rel.ends_with("/package.json"))
            .map(|(rel, text)| source::Package::new(rel, text))
            .collect(),
        has_package_json: !npm.is_empty(),
        schemas,
        sql,
        protos,
        langs,
        configs,
    };
    analyze("(memory)".into(), ws, &types::TypeIndex::default())
}

fn analyze(root: String, mut ws: Workspace, types: &types::TypeIndex) -> Result<Graph> {
    // `MARCO_TIMINGS=1` prints how long each phase took, to stderr.
    let timings = std::env::var_os("MARCO_TIMINGS").is_some();
    let mut last = std::time::Instant::now();
    let mut lap = |phase: &str| {
        if timings {
            eprintln!("{phase:>10} {:>8.2?}", last.elapsed());
        }
        last = std::time::Instant::now();
    };
    let protos = std::sync::Arc::new(grpc::Protos::new(&ws.protos));
    for l in &mut ws.langs {
        l.protos = protos.clone();
    }
    let recognizers = recognize::builtin_for(&ws.npm_dependencies, ws.has_package_json)?;
    let mut facts = recognize::run(&recognizers, &ws.files);
    lap("recognize");
    let mut enums = domains::enums(&ws.files);
    enums.extend(prisma::enums(&ws.schemas));
    let _enums = syntax::EnumScope::new(enums);
    let mut domains = domains::discover_domains(&ws.files);
    domains.extend(prisma::domains(&ws.schemas));
    let langs: Vec<(&dyn lang::Language, &lang::LangFiles)> = lang::LANGUAGES.iter().copied().zip(&ws.langs).collect();
    // Each adapter reads its own writes: TypeScript writes never land in them.
    let lang_domains: Vec<_> = langs.iter().flat_map(|(l, files)| l.domains(files)).collect();
    lap("domains");
    let calls = callers::CallIndex::new(&ws.files);
    lap("calls");
    let links = links::discover(&ws.files, &mut facts, &calls, &protos);
    lap("links");
    writes::collect_writes(&ws.files, &facts, &mut domains, types, &calls);
    defaults::apply(&ws.files, &facts, &mut domains);
    domains.extend(lang_domains);
    lap("writes");
    // A column a schema or model already declares keeps that machine; its raw SQL is not a second one.
    let sql_domains = sql::domains(&ws.files, &facts, &ws.langs, &ws.sql);
    let named: BTreeSet<String> = domains.iter().map(|d| d.name.to_ascii_lowercase()).collect();
    domains.extend(sql_domains.into_iter().filter(|d| !named.contains(&d.name.to_ascii_lowercase())));
    lap("sql");
    shape::attach_shapes(&ws.files, &mut domains);
    lap("shapes");
    domains.extend(explicit::explicit_machines(&ws.files, &facts));
    build::sort_domains(&mut domains);
    let mut graph =
        build::graph(root, ws.files.len() + ws.langs.iter().map(|l| l.sources.len()).sum::<usize>(), facts.recognizers_run.clone(), &domains);
    http::append(&mut graph, &ws.files, &facts, &calls, &ws.npm_dependencies, &ws.packages);
    let flows: Vec<lang::Flow> = langs.iter().map(|(l, files)| l.flow(files, &graph)).collect();
    let routes: Vec<&lang::HttpRoute> = flows.iter().flat_map(|f| &f.routes).collect();
    let declared: BTreeSet<&str> = flows.iter().flat_map(|f| f.nodes.keys()).filter(|id| id.starts_with("endpoint:")).map(String::as_str).collect();
    let mut routes = links::append(&mut graph, &ws.files, &facts, links, &routes, &declared);
    lang::merge(&mut graph, flows);
    // Clients in every language are matched once all routes are in, through
    // the services the configuration declares.
    let services = services::discover(&ws.configs);
    links::split_shared_routes(&mut graph, &mut routes, &services);
    links::link_http_calls(&mut graph, &routes, &services);
    topics::resolve(&mut graph, &services);
    grpc::resolve(&mut graph, &protos, &services);
    services.append(&mut graph, &services::zuul::Gateways::find(ws.langs.iter().flat_map(|l| &l.sources)));
    links::mirrors(&mut graph, &domains);
    lap("graph");
    flow::append(&mut graph, &ws.files, &facts, &domains, &calls, types);
    lap("flow");
    ui::append(&mut graph, &ws.files, &facts, &calls, &domains);
    lap("ui");
    secrets::hide(&mut graph);
    lap("secrets");
    flow::fingerprint(&mut graph, ws.files.iter().chain(ws.langs.iter().flat_map(|l| &l.sources)));
    Ok(graph)
}

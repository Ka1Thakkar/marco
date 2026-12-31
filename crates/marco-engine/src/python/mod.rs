//! The Python adapter: enums and Django `choices` fields as state domains,
//! the fields that hold them, and the writes that move them (`domains.rs`);
//! routes, jobs and calls that lead to those writes (`flow.rs`); HTTP clients
//! (`http.rs`) and message brokers (`messaging.rs`) that link services.

mod domains;
mod flow;
mod grpc;
mod http;
mod langgraph;
mod messaging;
mod shape;

use ast_grep_language::SupportLang;
use tree_sitter::Node;

use marco_graph::Graph;

use crate::lang::{Flow, LangFiles, Language};
use crate::model::Domain;

pub(crate) struct Python;

impl Language for Python {
    fn id(&self) -> &'static str {
        "python"
    }
    fn domain_label(&self) -> &'static str {
        "Python enum"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["py"]
    }
    fn grammar(&self) -> SupportLang {
        SupportLang::Python
    }
    /// Tests, migrations (a snapshot of old models) and installed packages.
    fn skips(&self, rel: &str) -> bool {
        let parts: Vec<&str> = rel.split('/').collect();
        let file = parts.last().copied().unwrap_or("");
        parts[..parts.len().saturating_sub(1)]
            .iter()
            .any(|p| matches!(*p, "test" | "tests" | "testing" | "migrations" | "venv" | ".venv" | "site-packages" | "__pycache__"))
            // Alembic revisions snapshot old models: `alembic/versions`, `revisions/.../versions`.
            || parts.windows(2).any(|w| w[1] == "versions") && parts.iter().any(|p| matches!(*p, "alembic" | "revisions" | "migrations"))
            || file.starts_with("test_")
            || file.ends_with("_test.py")
            || file == "conftest.py"
    }
    fn domains(&self, files: &LangFiles) -> Vec<Domain> {
        let mut found = domains::domains(&files.sources);
        shape::attach(&files.sources, &mut found);
        found.extend(langgraph::machines(&files.sources));
        found
    }
    fn flow(&self, files: &LangFiles, graph: &Graph) -> Flow {
        flow::flow(&files.sources, &files.protos, graph)
    }
    fn is_function(&self, n: Node) -> bool {
        n.kind() == "function_definition"
    }
}

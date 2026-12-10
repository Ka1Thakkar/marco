//! The Go adapter: named types with typed constants as state domains
//! (`type Status string` with `const StatusDone Status = "done"`, or an `iota` run), the
//! struct fields that hold them, and the writes that move them (`domains.rs`).

mod domains;
mod flow;

use ast_grep_language::SupportLang;
use tree_sitter::Node;

use marco_graph::Graph;

use crate::lang::{Flow, LangFiles, Language};
use crate::model::Domain;

pub(crate) struct Go;

impl Language for Go {
    fn id(&self) -> &'static str {
        "go"
    }
    fn domain_label(&self) -> &'static str {
        "Go type"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["go"]
    }
    fn grammar(&self) -> SupportLang {
        SupportLang::Go
    }
    /// `go.mod` files, for the module paths imports start with.
    fn resource(&self, rel: &str) -> bool {
        rel == "go.mod" || rel.ends_with("/go.mod")
    }
    /// Tests, vendored modules and test data.
    fn skips(&self, rel: &str) -> bool {
        let parts: Vec<&str> = rel.split('/').collect();
        let file = parts.last().copied().unwrap_or("");
        parts[..parts.len().saturating_sub(1)].iter().any(|p| matches!(*p, "vendor" | "testdata" | "node_modules")) || file.ends_with("_test.go")
    }
    fn domains(&self, files: &LangFiles) -> Vec<Domain> {
        domains::domains(&files.sources, &files.resources)
    }
    fn flow(&self, files: &LangFiles, graph: &Graph) -> Flow {
        flow::flow(&files.sources, &files.resources, graph)
    }
    fn is_function(&self, n: Node) -> bool {
        matches!(n.kind(), "function_declaration" | "method_declaration")
    }
}

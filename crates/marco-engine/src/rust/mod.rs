//! The Rust adapter: enums as state domains, the struct fields that hold them,
//! and the writes that move them (`domains.rs`). SQL kept in Rust strings and
//! `sqlx::query!` macros is read by the shared `sql` module.

mod domains;

use ast_grep_language::SupportLang;
use tree_sitter::Node;

use crate::lang::{LangFiles, Language};
use crate::model::Domain;

pub(crate) struct Rust;

impl Language for Rust {
    fn id(&self) -> &'static str {
        "rust"
    }
    fn domain_label(&self) -> &'static str {
        "Rust enum"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["rs"]
    }
    fn grammar(&self) -> SupportLang {
        SupportLang::Rust
    }
    /// Build output, tests, benchmarks, examples and build scripts.
    fn skips(&self, rel: &str) -> bool {
        let parts: Vec<&str> = rel.split('/').collect();
        let file = parts.last().copied().unwrap_or("");
        parts[..parts.len().saturating_sub(1)].iter().any(|p| matches!(*p, "target" | "tests" | "benches" | "examples" | "fixtures"))
            || matches!(file, "build.rs" | "tests.rs" | "test.rs")
            || file.ends_with("_test.rs")
            || file.ends_with("_tests.rs")
    }
    fn domains(&self, files: &LangFiles) -> Vec<Domain> {
        domains::domains(&files.sources)
    }
    fn is_function(&self, n: Node) -> bool {
        n.kind() == "function_item"
    }
}

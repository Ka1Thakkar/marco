//! The Zig adapter: enums as state domains (`const State = enum { idle, running }`), the struct
//! fields that hold them, and the writes that move them (`domains.rs`).

mod domains;

use ast_grep_language::SupportLang;
use tree_sitter::Node;

use crate::lang::{LangFiles, Language};
use crate::model::Domain;

pub(crate) struct Zig;

impl Language for Zig {
    fn id(&self) -> &'static str {
        "zig"
    }
    fn domain_label(&self) -> &'static str {
        "Zig enum"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["zig"]
    }
    fn grammar(&self) -> SupportLang {
        SupportLang::Zig
    }
    /// Build caches and output.
    fn skips(&self, rel: &str) -> bool {
        let parts: Vec<&str> = rel.split('/').collect();
        parts[..parts.len().saturating_sub(1)].iter().any(|p| matches!(*p, "zig-cache" | ".zig-cache" | "zig-out"))
    }
    fn domains(&self, files: &LangFiles) -> Vec<Domain> {
        domains::domains(&files.sources)
    }
    fn is_function(&self, n: Node) -> bool {
        n.kind() == "function_declaration"
    }
}

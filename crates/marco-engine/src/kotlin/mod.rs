//! The Kotlin adapter: enum classes and sealed types as state domains with
//! the writes and guards around them (`domains.rs`), and the HTTP routes a
//! Kotlin service declares (Spring and Ktor) with the HTTP calls its clients
//! make (`flow.rs`), so calls between services link whichever language each
//! side is written in.

mod calls;
mod domains;
mod flow;
mod scope;

use ast_grep_language::SupportLang;
use marco_graph::Graph;
use tree_sitter::Node;

use crate::lang::{Flow, LangFiles, Language};
use crate::model::Domain;

pub(crate) struct Kotlin;

impl Language for Kotlin {
    fn id(&self) -> &'static str {
        "kotlin"
    }
    fn domain_label(&self) -> &'static str {
        "Kotlin enum"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["kt"]
    }
    fn grammar(&self) -> SupportLang {
        SupportLang::Kotlin
    }
    /// Tests live under `src/test` and the like; `build/` holds generated output.
    fn skips(&self, rel: &str) -> bool {
        let parts: Vec<&str> = rel.split('/').collect();
        parts.windows(2).any(|w| w[0] == "src" && w[1].to_ascii_lowercase().contains("test"))
            || parts.iter().any(|p| *p == "build" || *p == "target")
            || ["Test.kt", "Tests.kt", "IT.kt"].iter().any(|t| rel.ends_with(t))
    }
    fn domains(&self, files: &LangFiles) -> Vec<Domain> {
        domains::domains(&files.sources)
    }
    fn flow(&self, files: &LangFiles, graph: &Graph) -> Flow {
        flow::flow(&files.sources, graph)
    }
    fn is_function(&self, n: Node) -> bool {
        n.kind() == "function_declaration"
    }
}

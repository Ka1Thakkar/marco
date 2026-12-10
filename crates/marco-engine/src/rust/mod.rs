//! The Rust adapter: enums as state domains, the struct fields that hold them,
//! and the writes that move them (`domains.rs`). SQL kept in Rust strings and
//! `sqlx::query!` macros is read by the shared `sql` module.

mod domains;
mod flow;

use ast_grep_language::SupportLang;
use tree_sitter::Node;

use marco_graph::Graph;

use crate::lang::{Flow, LangFiles, Language};
use crate::model::Domain;
use crate::syntax::{named_children, text, walk};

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
    fn flow(&self, files: &LangFiles, graph: &Graph) -> Flow {
        flow::flow(&files.sources, graph)
    }
    fn is_function(&self, n: Node) -> bool {
        n.kind() == "function_item"
    }
}

/// Is the node inside a `#[cfg(test)]` module or a `#[test]` function?
pub(crate) fn in_test(n: Node, src: &str) -> bool {
    let mut cur = Some(n);
    while let Some(p) = cur {
        if matches!(p.kind(), "mod_item" | "function_item") {
            let mut prev = p.prev_named_sibling();
            while let Some(a) = prev.filter(|a| matches!(a.kind(), "attribute_item" | "line_comment" | "block_comment")) {
                let t = text(a, src);
                if t.contains("cfg(test)") || t.ends_with("test]") {
                    return true;
                }
                prev = a.prev_named_sibling();
            }
        }
        cur = p.parent();
    }
    false
}

/// The name `use path::Name as alias;` gives `alias` where `at` is: the nearest enclosing block,
/// module or file that has such a `use`.
pub(crate) fn alias<'s>(at: Node, src: &'s str, alias: &str) -> Option<&'s str> {
    let mut scope = at.parent();
    while let Some(sc) = scope {
        for u in named_children(sc).into_iter().filter(|c| c.kind() == "use_declaration") {
            let mut found = None;
            walk(u, &mut |n| {
                if found.is_none()
                    && n.kind() == "use_as_clause"
                    && n.child_by_field_name("alias").is_some_and(|a| text(a, src) == alias)
                    && let Some(path) = n.child_by_field_name("path")
                {
                    found = Some(path.child_by_field_name("name").map_or_else(|| text(path, src), |x| text(x, src)));
                }
            });
            if found.is_some() {
                return found;
            }
        }
        scope = sc.parent();
    }
    None
}

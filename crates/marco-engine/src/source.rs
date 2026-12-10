//! Finding and parsing source files.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Result;
use ast_grep_core::AstGrep;
use ast_grep_core::tree_sitter::{LanguageExt, StrDoc};
use ast_grep_language::SupportLang;

pub(crate) struct SourceFile {
    /// Path relative to the workspace root, `/`-separated.
    pub rel: String,
    pub text: String,
    /// The ast-grep language the file is parsed with (TypeScript or Tsx).
    pub lang: SupportLang,
    /// The parse tree. Owned by `grep`; analyses walk it with tree-sitter.
    pub grep: AstGrep<StrDoc<SupportLang>>,
}

impl SourceFile {
    pub fn parse(rel: &str, text: String) -> SourceFile {
        let ext = rel.rsplit('.').next().unwrap_or("");
        // JS and JSX use the TSX grammar: it accepts plain JavaScript and JSX.
        let lang = match ext {
            "ts" | "mts" | "cts" => SupportLang::TypeScript,
            _ => match crate::lang::for_path(rel) {
                Some((_, l)) => l.grammar(),
                None => SupportLang::Tsx,
            },
        };
        let grep = lang.ast_grep(&text);
        SourceFile { rel: rel.to_string(), text, lang, grep }
    }

    pub fn tree_root(&self) -> tree_sitter::Node<'_> {
        self.grep.root().get_inner_node()
    }
}

/// A file kept as text because marco reads it without a TypeScript parse tree
/// (Prisma schemas, Rust sources with Tauri commands).
pub(crate) struct TextFile {
    pub rel: String,
    pub text: String,
}

/// A loaded workspace: source files plus the npm packages its manifests depend on.
pub(crate) struct Workspace {
    pub files: Vec<SourceFile>,
    /// Dependencies from every `package.json` (empty when there is none).
    pub npm_dependencies: BTreeSet<String>,
    pub has_package_json: bool,
    /// Schema files in other languages (`*.prisma`).
    pub schemas: Vec<TextFile>,
    /// Rust files that may declare Tauri commands.
    pub rust: Vec<TextFile>,
    /// SQL scripts: migrations, functions.
    pub sql: Vec<TextFile>,
    /// Sources of the other languages, one list per adapter in `lang::LANGUAGES`.
    pub langs: Vec<crate::lang::LangFiles>,
}

const SOURCE_EXTENSIONS: [&str; 8] = ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"];

pub(crate) fn load(root: &Path) -> Result<Workspace> {
    let mut files = Vec::new();
    let mut npm_dependencies = BTreeSet::new();
    let mut has_package_json = false;
    let mut schemas = Vec::new();
    let mut rust = Vec::new();
    let mut sql = Vec::new();
    let mut langs = crate::lang::files();
    for entry in ignore::WalkBuilder::new(root).build() {
        let entry = entry?;
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
        if path.file_name().and_then(|n| n.to_str()) == Some("package.json") && !rel.contains("node_modules/") {
            has_package_json = true;
            if let Ok(text) = std::fs::read_to_string(path) {
                npm_dependencies.extend(package_dependencies(&text));
            }
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else { continue };
        if ext == "prisma" && !is_excluded(&rel) {
            if let Ok(text) = std::fs::read_to_string(path) {
                schemas.push(TextFile { rel, text });
            }
            continue;
        }
        // Tauri commands are read as text; the Rust adapter also parses the file below.
        if ext == "rs"
            && !is_excluded(&rel)
            && !rel.starts_with("target/")
            && !rel.contains("/target/")
            && let Ok(text) = std::fs::read_to_string(path)
            && text.contains("command")
        {
            rust.push(TextFile { rel: rel.clone(), text });
        }
        // A Java adapter may also keep migrations as resources, so this does not claim the file.
        if ext == "sql"
            && !is_excluded(&rel)
            && let Ok(text) = std::fs::read_to_string(path)
            && text.len() < 2_000_000
        {
            sql.push(TextFile { rel: rel.clone(), text });
        }
        if crate::lang::add(&mut langs, &rel, || (!is_excluded(&rel)).then(|| std::fs::read_to_string(path).ok()).flatten()) {
            continue;
        }
        if !SOURCE_EXTENSIONS.contains(&ext) || is_excluded(&rel) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        if text.len() > 1_000_000 {
            continue; // generated or bundled code
        }
        files.push(SourceFile::parse(&rel, text));
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    schemas.sort_by(|a, b| a.rel.cmp(&b.rel));
    rust.sort_by(|a, b| a.rel.cmp(&b.rel));
    sql.sort_by(|a, b| a.rel.cmp(&b.rel));
    for files in &mut langs {
        files.sources.sort_by(|a, b| a.rel.cmp(&b.rel));
        files.resources.sort_by(|a, b| a.rel.cmp(&b.rel));
    }
    Ok(Workspace { files, npm_dependencies, has_package_json, schemas, rust, sql, langs })
}

fn package_dependencies(text: &str) -> Vec<String> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else { return Vec::new() };
    ["dependencies", "devDependencies", "peerDependencies"]
        .iter()
        .filter_map(|k| json.get(*k).and_then(|v| v.as_object()))
        .flat_map(|deps| deps.keys().cloned())
        .collect()
}

/// Tests, mocks, generated and build output are not the application's behaviour.
pub(crate) fn is_excluded(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.ends_with(".d.ts")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.contains(".min.")
        || lower.contains(".stories.")
        || lower.contains("mock")
        // Seed scripts fill a database for development; they are not the app.
        || lower.split('/').any(|part| part.starts_with("seed") || part.contains("seeder"))
        || [
            "node_modules/",
            "_generated/",
            "dist/",
            "build/",
            "release/",
            "out/",
            "coverage/",
            "tests/",
            "__tests__/",
            "e2e/",
            "integration-tests/",
            ".next/",
            "mocks/",
            "__mocks__/",
            "fixtures/",
        ]
        .iter()
        .any(|d| lower.starts_with(d) || lower.contains(&format!("/{d}")))
}

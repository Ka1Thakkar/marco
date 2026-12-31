//! Finding and parsing source files.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::OnceLock;

use anyhow::Result;
use ast_grep_core::AstGrep;
use ast_grep_core::tree_sitter::{LanguageExt, StrDoc};
use ast_grep_language::SupportLang;
use rayon::prelude::*;

/// Where a node sits: start byte, end byte and kind, to find it again in the tree.
type NodeRange = (usize, usize, u16);

pub(crate) struct SourceFile {
    /// Path relative to the workspace root, `/`-separated.
    pub rel: String,
    pub text: String,
    /// The ast-grep language the file is parsed with (TypeScript or Tsx).
    pub lang: SupportLang,
    /// The parse tree. Owned by `grep`; analyses walk it with tree-sitter.
    pub grep: AstGrep<StrDoc<SupportLang>>,
    /// Variable and function declarations by name, built on first use: see [`SourceFile::declarations`].
    declarations: OnceLock<HashMap<String, Vec<NodeRange>>>,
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
        SourceFile { rel: rel.to_string(), text, lang, grep, declarations: OnceLock::new() }
    }

    pub fn tree_root(&self) -> tree_sitter::Node<'_> {
        self.grep.root().get_inner_node()
    }

    /// The variable declarators and function declarations named `name`, in
    /// source order. The file is walked once; later lookups find each node
    /// again by its range.
    pub fn declarations(&self, name: &str) -> impl Iterator<Item = tree_sitter::Node<'_>> {
        let all = self.declarations.get_or_init(|| {
            let src = self.text.as_str();
            let mut out: HashMap<String, Vec<_>> = HashMap::new();
            crate::syntax::walk(self.tree_root(), &mut |node| {
                if matches!(node.kind(), "variable_declarator" | "function_declaration")
                    && let Some(n) = node.child_by_field_name("name")
                {
                    out.entry(crate::syntax::text(n, src).to_string()).or_default().push((node.start_byte(), node.end_byte(), node.kind_id()));
                }
            });
            out
        });
        all.get(name).into_iter().flatten().filter_map(|&(start, end, kind)| {
            // The smallest node over the range, or an ancestor with the same range.
            let mut node = self.tree_root().descendant_for_byte_range(start, end)?;
            while node.kind_id() != kind || node.start_byte() != start || node.end_byte() != end {
                node = node.parent()?;
            }
            Some(node)
        })
    }

    /// The body of the first function named `name` in this file: a function
    /// declaration, or a variable holding an arrow function or function expression.
    pub fn function_body(&self, name: &str) -> Option<tree_sitter::Node<'_>> {
        self.declarations(name).find_map(|node| match node.kind() {
            "variable_declarator" => node
                .child_by_field_name("value")
                .filter(|v| matches!(v.kind(), "arrow_function" | "function_expression" | "function"))
                .and_then(|v| v.child_by_field_name("body")),
            _ => node.child_by_field_name("body"),
        })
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
    /// The folder of every `package.json` (`apps/web/`, or empty for the root) and the name in it.
    pub packages: Vec<Package>,
    pub has_package_json: bool,
    /// Schema files in other languages (`*.prisma`).
    pub schemas: Vec<TextFile>,
    /// SQL scripts: migrations, functions.
    pub sql: Vec<TextFile>,
    /// `.proto` files, for the gRPC services they declare.
    pub protos: Vec<TextFile>,
    /// Sources of the other languages, one list per adapter in `lang::LANGUAGES`.
    pub langs: Vec<crate::lang::LangFiles>,
    /// Deployment configuration and package manifests (`config::kind`).
    pub configs: Vec<crate::config::ConfigFile>,
}

const SOURCE_EXTENSIONS: [&str; 8] = ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"];

/// What one walked path contributes to the workspace.
enum Loaded {
    Package(Vec<String>, Package),
    Schema(TextFile),
    Sql(TextFile),
    Proto(TextFile),
    Lang((usize, crate::lang::Claim)),
    Source(SourceFile),
    Config(crate::config::ConfigFile),
}

/// Walk `root` in order, then read and parse every file in parallel.
pub(crate) fn load(root: &Path) -> Result<Workspace> {
    let mut paths = Vec::new();
    // Hidden files are skipped, except `.env` files: they set the URLs services call.
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0 || !name.starts_with('.') || (e.file_type().is_some_and(|t| t.is_file()) && crate::config::hidden_wanted(&name))
        })
        .build();
    for entry in walker {
        paths.push(entry?.into_path());
    }
    let loaded: Vec<Vec<Loaded>> = paths.par_iter().map(|path| load_path(root, path)).collect();
    let mut ws = Workspace {
        files: Vec::new(),
        npm_dependencies: BTreeSet::new(),
        packages: Vec::new(),
        has_package_json: false,
        schemas: Vec::new(),
        sql: Vec::new(),
        protos: Vec::new(),
        langs: crate::lang::files(),
        configs: Vec::new(),
    };
    for item in loaded.into_iter().flatten() {
        match item {
            Loaded::Package(deps, package) => {
                ws.packages.push(package);
                ws.has_package_json = true;
                ws.npm_dependencies.extend(deps);
            }
            Loaded::Schema(f) => ws.schemas.push(f),
            Loaded::Sql(f) => ws.sql.push(f),
            Loaded::Proto(f) => ws.protos.push(f),
            Loaded::Lang(c) => crate::lang::keep(&mut ws.langs, c),
            Loaded::Source(f) => ws.files.push(f),
            Loaded::Config(f) => ws.configs.push(f),
        }
    }
    ws.files.sort_by(|a, b| a.rel.cmp(&b.rel));
    ws.schemas.sort_by(|a, b| a.rel.cmp(&b.rel));
    ws.sql.sort_by(|a, b| a.rel.cmp(&b.rel));
    ws.protos.sort_by(|a, b| a.rel.cmp(&b.rel));
    crate::config::drop_copies(&mut ws.configs);
    ws.configs.sort_by(|a, b| a.rel.cmp(&b.rel));
    for files in &mut ws.langs {
        files.sources.sort_by(|a, b| a.rel.cmp(&b.rel));
        files.resources.sort_by(|a, b| a.rel.cmp(&b.rel));
    }
    Ok(ws)
}

fn load_path(root: &Path, path: &Path) -> Vec<Loaded> {
    let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
    let mut out = Vec::new();
    if let Some(kind) = crate::config::kind(&rel) {
        // A manifest marks where a module starts; only a JVM build's text is read, for its libraries.
        let text = if kind == crate::config::Kind::Manifest && !crate::config::jvm_build(&rel) {
            Some(String::new())
        } else {
            std::fs::read_to_string(path).ok().filter(|t| t.len() <= 1_000_000)
        };
        let text = text.filter(|t| kind != crate::config::Kind::Yaml || crate::config::kubernetes(t));
        if let Some(text) = text {
            out.push(Loaded::Config(crate::config::ConfigFile { rel: rel.clone(), text }));
        }
    }
    if path.file_name().and_then(|n| n.to_str()) == Some("package.json") && !rel.contains("node_modules/") {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        out.push(Loaded::Package(package_dependencies(&text), Package::new(&rel, &text)));
        return out;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else { return out };
    if ext == "prisma" && !is_excluded(&rel) {
        out.extend(std::fs::read_to_string(path).map(|text| Loaded::Schema(TextFile { rel, text })));
        return out;
    }
    if ext == "proto" && !is_excluded(&rel) {
        out.extend(std::fs::read_to_string(path).ok().filter(|t| t.len() <= 1_000_000).map(|text| Loaded::Proto(TextFile { rel, text })));
        return out;
    }
    // A Java adapter may also keep migrations as resources, so this does not claim the file.
    if ext == "sql"
        && !is_excluded(&rel)
        && let Ok(text) = std::fs::read_to_string(path)
        && text.len() < 2_000_000
    {
        out.push(Loaded::Sql(TextFile { rel: rel.clone(), text }));
    }
    if let Some(claimed) = crate::lang::claim(&rel, || (!is_excluded(&rel)).then(|| std::fs::read_to_string(path).ok()).flatten()) {
        out.extend(claimed.map(Loaded::Lang));
        return out;
    }
    if !SOURCE_EXTENSIONS.contains(&ext) || is_excluded(&rel) {
        return out;
    }
    // Larger files are generated or bundled code.
    if let Ok(text) = std::fs::read_to_string(path)
        && text.len() <= 1_000_000
    {
        out.push(Loaded::Source(SourceFile::parse(&rel, text)));
    }
    out
}

/// Whether indexing reads `rel`, a `/`-separated path under the root. A change
/// to any other file cannot change the graph. Ignore files are not consulted.
pub fn reads(rel: &str) -> bool {
    if crate::config::kind(rel).is_some() {
        return true;
    }
    if rel == "package.json" || rel.ends_with("/package.json") {
        return !rel.contains("node_modules/");
    }
    let Some((_, ext)) = rel.rsplit_once('.') else { return false };
    if is_excluded(rel) {
        return false;
    }
    if matches!(ext, "prisma" | "sql" | "proto") || SOURCE_EXTENSIONS.contains(&ext) {
        return true;
    }
    match crate::lang::for_path(rel) {
        Some((_, l)) => !l.skips(rel),
        None => crate::lang::LANGUAGES.iter().any(|l| l.resource(rel) && !l.skips(rel)),
    }
}

/// A package of the project.
#[derive(Default)]
pub(crate) struct Package {
    pub folder: String,
    pub name: String,
    /// The files its `package.json` gives for a path in it: (`.` or `./routes`, `./src/routes.ts`).
    exports: Vec<(String, String)>,
}

impl Package {
    pub(crate) fn new(rel: &str, text: &str) -> Self {
        fn files(v: &serde_json::Value, path: &str, out: &mut Vec<(String, String)>) {
            match v {
                serde_json::Value::String(file) => out.push((path.to_string(), file.clone())),
                serde_json::Value::Array(all) => all.iter().for_each(|v| files(v, path, out)),
                // By path, or by condition: `{ "import": .., "types": .. }`.
                serde_json::Value::Object(all) => all.iter().for_each(|(k, v)| files(v, if k.starts_with('.') { k } else { path }, out)),
                _ => {}
            }
        }
        let json: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
        let mut exports = Vec::new();
        match json.get("exports") {
            Some(all) => files(all, ".", &mut exports),
            None => ["main", "module", "types", "typings", "source"].iter().filter_map(|k| json.get(*k)).for_each(|v| files(v, ".", &mut exports)),
        }
        let name = json.get("name").and_then(|n| n.as_str()).unwrap_or_default();
        Package { folder: rel.trim_end_matches("package.json").to_string(), name: name.to_string(), exports }
    }

    /// The files a path in the package stands for, without their endings.
    pub(crate) fn entries(&self, inside: &str) -> Vec<String> {
        let wanted = if inside.is_empty() { ".".to_string() } else { format!("./{inside}") };
        let file = |(path, file): &(String, String)| {
            let file = match path.split_once('*') {
                _ if *path == wanted => file.clone(),
                Some((start, end)) => file.replace('*', wanted.strip_prefix(start)?.strip_suffix(end)?),
                None => return None,
            };
            let file = file.trim_start_matches("./").trim_end_matches('/');
            let stem = [".d.ts", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".mts", ".cjs", ".cts"].iter().find_map(|x| file.strip_suffix(x));
            Some(format!("{}{}", self.folder, stem.unwrap_or(file)))
        };
        let mut all: Vec<String> = self.exports.iter().filter_map(file).collect();
        all.sort();
        all.dedup();
        all
    }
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

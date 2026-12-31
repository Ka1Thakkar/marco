//! Optional compiler-backed attribution. SCIP property references point to the
//! declaration selected by TypeScript, even through imports and type aliases.
//! We join those symbols to holder declaration locations, never to owner names.
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use protobuf::Message;
use tree_sitter::Node;

use crate::model::Holder;
use crate::source::SourceFile;

const INDEXER: &str = "@sourcegraph/scip-typescript@0.4.0";

#[derive(Default)]
pub(crate) struct TypeIndex {
    // file, UTF-8 byte offset -> symbols (unions can have several).
    occurrences: BTreeMap<(String, usize), BTreeSet<String>>,
    definitions: BTreeMap<String, BTreeSet<(String, usize)>>,
}

impl TypeIndex {
    pub(crate) fn parse(bytes: &[u8], files: &[SourceFile]) -> Result<Self> {
        let index = scip::types::Index::parse_from_bytes(bytes).context("invalid SCIP protobuf")?;
        let mut out = Self::default();
        for doc in index.documents {
            let Some(file) = files.iter().find(|f| f.rel == doc.relative_path) else { continue };
            let mut starts = vec![0];
            starts.extend(file.text.match_indices('\n').map(|(i, _)| i + 1));
            for o in doc.occurrences {
                if o.symbol.is_empty() || !matches!(o.range.len(), 3 | 4) {
                    continue;
                }
                let line = usize::try_from(o.range[0])?;
                let col = usize::try_from(o.range[1])?;
                let Some(start) = starts.get(line) else { continue };
                let Some(offset) = offset_in_line(&file.text, *start, col, doc.position_encoding.enum_value_or_default()) else { continue };
                // Local symbol IDs are scoped to their document.
                let symbol = if o.symbol.starts_with("local ") { format!("{}:{}", file.rel, o.symbol) } else { o.symbol };
                out.occurrences.entry((file.rel.clone(), offset)).or_default().insert(symbol.clone());
                if o.symbol_roles & 1 != 0 {
                    out.definitions.entry(symbol).or_default().insert((file.rel.clone(), offset));
                }
            }
        }
        Ok(out)
    }

    /// The property's compiler-selected declaration is stronger evidence than
    /// textual receiver annotations. Conflicting/union targets remain ambiguous.
    pub(crate) fn matches(&self, file: &SourceFile, write: Node, holder: &Holder, files: &[SourceFile]) -> bool {
        let property = match write.kind() {
            "assignment_expression" => write.child_by_field_name("left").and_then(|l| l.child_by_field_name("property")),
            "pair" => write.child_by_field_name("key"),
            _ => None,
        };
        property.is_some_and(|p| self.property_matches(file, p, holder, files))
    }

    /// Whether the compiler resolves this property name to the holder's declaration.
    pub(crate) fn property_matches(&self, file: &SourceFile, property: Node, holder: &Holder, files: &[SourceFile]) -> bool {
        let Some(symbols) = self.occurrences.get(&(file.rel.clone(), property.start_byte())) else { return false };
        let Some(decl_file) = files.iter().find(|f| f.rel == holder.location.file) else { return false };
        // Holder locations use tree-sitter's one-based UTF-8 byte coordinates.
        let Some(offset) = byte_offset(
            &decl_file.text,
            holder.location.line - 1,
            holder.location.column - 1,
            scip::types::PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ) else {
            return false;
        };
        // A property signature starts at its name (possibly preceded by readonly).
        let Some(node) = decl_file.tree_root().descendant_for_byte_range(offset, offset) else { return false };
        let mut declaration = node;
        while !matches!(declaration.kind(), "property_signature" | "pair") {
            let Some(parent) = declaration.parent() else { return false };
            declaration = parent;
        }
        let name = declaration.child_by_field_name("name").or_else(|| declaration.child_by_field_name("key"));
        let Some(name) = name else { return false };
        symbols.iter().any(|s| self.definitions.get(s).is_some_and(|defs| defs.contains(&(decl_file.rel.clone(), name.start_byte()))))
    }
}

fn byte_offset(text: &str, line: usize, column: usize, encoding: scip::types::PositionEncoding) -> Option<usize> {
    if line >= text.split('\n').count() {
        return None;
    }
    let start = text.split_inclusive('\n').take(line).map(str::len).sum::<usize>();
    offset_in_line(text, start, column, encoding)
}

fn offset_in_line(text: &str, start: usize, column: usize, encoding: scip::types::PositionEncoding) -> Option<usize> {
    let content = text.get(start..)?.split('\n').next()?;
    if encoding == scip::types::PositionEncoding::UTF8CodeUnitOffsetFromLineStart {
        return (column <= content.len() && content.is_char_boundary(column)).then_some(start + column);
    }
    // SCIP's unspecified encoding defaults to UTF-16 for scip-typescript 0.4.
    let mut units = 0;
    for (byte, ch) in content.char_indices() {
        if units == column {
            return Some(start + byte);
        }
        units += if encoding == scip::types::PositionEncoding::UTF32CodeUnitOffsetFromLineStart { 1 } else { ch.len_utf16() };
    }
    (units == column).then_some(start + content.len())
}

pub(crate) fn load(root: &Path, files: &[SourceFile]) -> TypeIndex {
    match generate(root, files).and_then(|path| {
        let parsed = TypeIndex::parse(&std::fs::read(&path)?, files);
        if parsed.is_err() {
            let _ = std::fs::remove_file(path);
        }
        parsed
    }) {
        Ok(index) => index,
        Err(error) => {
            eprintln!("TypeScript types unavailable: {error:#}; using syntax attribution.");
            TypeIndex::default()
        }
    }
}

fn run(command: &mut Command) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.stdout(Stdio::null()).stderr(Stdio::null()).spawn().context("starting TypeScript indexer (node and npx required)")?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                bail!("TypeScript indexer exited with {status}");
            }
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(300) {
            #[cfg(unix)]
            let _ = Command::new("kill").args(["-TERM", &format!("-{}", child.id())]).stdout(Stdio::null()).stderr(Stdio::null()).status();
            let _ = child.kill();
            let _ = child.wait();
            bail!("TypeScript indexer timed out after 300s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn generate(root: &Path, files: &[SourceFile]) -> Result<std::path::PathBuf> {
    let root = root.canonicalize()?;
    if !["tsconfig.json", "jsconfig.json", "package.json"].iter().any(|p| root.join(p).is_file()) {
        bail!("no tsconfig.json, jsconfig.json or package.json");
    }
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut hash);
    INDEXER.hash(&mut hash);
    if let Ok(head) = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&root).output() {
        head.stdout.hash(&mut hash);
    }
    // Include dirty sources and project configuration, not just HEAD.
    for file in files {
        file.rel.hash(&mut hash);
        file.text.hash(&mut hash);
    }
    let mut projects = Vec::new();
    let mut entries: Vec<_> = ignore::WalkBuilder::new(&root).build().flatten().collect();
    entries.sort_by(|a, b| a.path().cmp(b.path()));
    for entry in entries {
        if entry.path().extension().is_some_and(|e| e == "json") && !entry.path().components().any(|c| c.as_os_str() == "node_modules") {
            let relative = entry.path().strip_prefix(&root).unwrap_or(entry.path()).to_string_lossy();
            if matches!(entry.path().file_name().and_then(|n| n.to_str()), Some("tsconfig.json" | "jsconfig.json"))
                && !crate::source::is_excluded(&relative)
            {
                projects.push(entry.path().to_path_buf());
            }
            entry.path().hash(&mut hash);
            std::fs::read(entry.path()).unwrap_or_default().hash(&mut hash);
        }
    }
    let cache = std::env::temp_dir().join("marco-scip").join(format!("{:016x}", hash.finish()));
    std::fs::create_dir_all(&cache)?;
    let output = cache.join("index.scip");
    if output.is_file() {
        return Ok(output);
    }
    if projects.is_empty() {
        // Infer only in our cache: scip-typescript's --infer-tsconfig writes to
        // the target repository, which must remain read-only.
        let config = cache.join("tsconfig.json");
        let sources: Vec<_> = files.iter().map(|f| root.join(&f.rel)).collect();
        std::fs::write(
            &config,
            serde_json::to_vec(&serde_json::json!({
                "compilerOptions": {"allowJs": true, "checkJs": true, "noEmit": true, "target": "ESNext", "module": "NodeNext", "moduleResolution": "NodeNext"},
                "files": sources
            }))?,
        )?;
        projects.push(config);
    }
    run(Command::new("node").arg("--version"))?;
    // Never install project dependencies or write an index inside the workspace.
    let temporary = cache.join(format!("index-{}.scip", std::process::id()));
    let result = run(Command::new("npx")
        .args(["--yes", INDEXER, "index", "--no-progress-bar", "--cwd"])
        .arg(&root)
        .arg("--output")
        .arg(&temporary)
        .args(&projects));
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    // Validate before publishing: a failed or truncated index is never cached.
    TypeIndex::parse(&std::fs::read(&temporary)?, files)?;
    std::fs::rename(&temporary, &output)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<SourceFile> {
        vec![
            SourceFile::parse("models.ts", include_str!("../tests/types-fixture/models.ts").into()),
            SourceFile::parse("writes.ts", include_str!("../tests/types-fixture/writes.ts").into()),
        ]
    }

    #[test]
    fn compiler_targets_cross_imports_aliases_properties_and_scopes() {
        let files = fixture();
        let types = TypeIndex::parse(include_bytes!("../tests/types-fixture/index.scip"), &files).unwrap();
        let ws = crate::source::Workspace {
            files,
            npm_dependencies: Default::default(),
            packages: Vec::new(),
            has_package_json: true,
            schemas: Vec::new(),
            sql: Vec::new(),
            protos: Vec::new(),
            langs: Vec::new(),
            configs: Vec::new(),
        };
        let graph = crate::analyze("fixture".into(), ws, &types).unwrap();
        let transitions: Vec<_> = graph.state_machines.iter().flat_map(|m| &m.transitions).collect();
        // Each resolved write is listed once, under its compiler-selected owner.
        for (line, owner) in [(3, "Book"), (4, "Job"), (5, "Book"), (6, "Book"), (13, "Book")] {
            let found: Vec<_> = transitions.iter().filter(|t| t.write.file == "writes.ts" && t.write.line == line).collect();
            assert_eq!(found.len(), 1, "line {line}");
            assert_eq!(found[0].provenance.confidence, marco_graph::Confidence::High);
            assert_eq!(found[0].provenance.reason.as_deref(), Some(format!("TypeScript types this value as {owner}").as_str()));
        }
        let unresolved: Vec<_> = transitions.iter().filter(|t| t.write.file == "writes.ts" && t.write.line == 10).collect();
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].provenance.confidence, marco_graph::Confidence::Medium);
        assert!(!unresolved[0].provenance.reason.as_ref().unwrap().starts_with("TypeScript"));
    }

    #[test]
    fn compiler_union_targets_stay_ambiguous() {
        let files = fixture();
        let mut types = TypeIndex::parse(include_bytes!("../tests/types-fixture/index.scip"), &files).unwrap();
        let job = types.definitions.keys().find(|s| s.ends_with("Job#status.")).unwrap().clone();
        let file = &files[1];
        let offset = file.text.find("b.status").unwrap() + 2;
        types.occurrences.get_mut(&(file.rel.clone(), offset)).unwrap().insert(job);
        let ws = crate::source::Workspace {
            files,
            npm_dependencies: Default::default(),
            packages: Vec::new(),
            has_package_json: true,
            schemas: Vec::new(),
            sql: Vec::new(),
            protos: Vec::new(),
            langs: Vec::new(),
            configs: Vec::new(),
        };
        let graph = crate::analyze("fixture".into(), ws, &types).unwrap();
        let writes: Vec<_> =
            graph.state_machines.iter().flat_map(|m| &m.transitions).filter(|t| t.write.file == "writes.ts" && t.write.line == 3).collect();
        assert_eq!(writes.len(), 2);
        assert!(writes.iter().all(|t| t.provenance.confidence == marco_graph::Confidence::Low));
    }

    #[test]
    fn unavailable_tier_falls_back_without_node() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let index = load(&root, &fixture());
        assert!(index.occurrences.is_empty());
    }

    #[test]
    fn corrupt_index_and_unicode_positions() {
        assert!(TypeIndex::parse(b"not protobuf", &fixture()).is_err());
        use scip::types::PositionEncoding::*;
        assert_eq!(byte_offset("x\n😀.status", 1, 3, UTF16CodeUnitOffsetFromLineStart), Some(7));
        assert_eq!(byte_offset("x\n😀.status", 1, 2, UTF32CodeUnitOffsetFromLineStart), Some(7));
        assert_eq!(byte_offset("😀", 0, 1, UTF16CodeUnitOffsetFromLineStart), None);
    }

    #[test]
    #[ignore = "requires node, npx and network access for scip-typescript"]
    fn real_typescript_indexer() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/types-fixture");
        let files = fixture();
        let path = std::env::temp_dir().join(format!("marco-types-test-{}.scip", std::process::id()));
        run(Command::new("npx").args(["--yes", INDEXER, "index", "--no-progress-bar", "--cwd"]).arg(root).arg("--output").arg(&path)).unwrap();
        let index = TypeIndex::parse(&std::fs::read(&path).unwrap(), &files).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(!index.occurrences.is_empty());
    }
}

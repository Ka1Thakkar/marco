//! Source snippets around a location, for clients that show code next to a
//! diagram. Reads only files inside the workspace root.

use std::path::Path;

use serde::Serialize;

/// Lines of code shown around a location.
const BEFORE: usize = 6;
const AFTER: usize = 14;

#[derive(Debug, Clone, Serialize)]
pub struct Snippet {
    /// Path relative to the root, as asked.
    pub file: String,
    /// Absolute path, for opening the file in an editor.
    pub absolute: String,
    /// The line asked for (1-based).
    pub line: usize,
    /// The first line in `lines` (1-based).
    pub start: usize,
    pub lines: Vec<String>,
}

/// The lines around `line` in `rel`, or `None` when the file is outside `root`
/// (after resolving `..` and symlinks) or can't be read.
pub fn snippet(root: &Path, rel: &str, line: usize) -> Option<Snippet> {
    let root = root.canonicalize().ok()?;
    let path = root.join(rel).canonicalize().ok()?;
    if !path.starts_with(&root) {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    let start = line.saturating_sub(BEFORE).max(1);
    let end = (line + AFTER).min(lines.len());
    let shown = lines.get(start - 1..end).unwrap_or(&[]).iter().map(|l| l.to_string()).collect();
    Some(Snippet { file: rel.to_string(), absolute: path.display().to_string(), line, start, lines: shown })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_inside_the_root() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let s = snippet(root, "src/lib.rs", 3).expect("a file inside the root");
        assert_eq!((s.line, s.start), (3, 1));
        assert!(snippet(root, "../../Cargo.toml", 1).is_none());
        assert!(snippet(root, "/etc/passwd", 1).is_none());
    }
}

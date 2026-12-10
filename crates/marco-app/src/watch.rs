//! Watching the shown folder. When a file the engine reads changes, the page
//! hears `workspace-changed` with the folder and indexes it again, so edits by
//! people or agents show up without pressing anything.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use ignore::gitignore::Gitignore;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tauri::{AppHandle, Emitter};

/// How long the folder must stay quiet before the page hears of a change.
/// Edits come in bursts (an agent writing several files, a save that writes
/// twice); one index should cover the whole burst.
const QUIET: Duration = Duration::from_millis(250);

/// The folder being watched. Dropping the watcher stops it and its thread.
#[derive(Default)]
pub struct Watching(Option<(PathBuf, RecommendedWatcher)>);

impl Watching {
    /// Watch `root` instead of the folder watched before; nothing happens when
    /// it is already watched.
    pub fn set(&mut self, app: AppHandle, root: &Path) -> notify::Result<()> {
        if self.0.as_ref().is_some_and(|(r, _)| r == root) {
            return Ok(());
        }
        self.0 = None;
        self.0 = Some((root.to_path_buf(), watch(app, root)?));
        Ok(())
    }
}

fn watch(app: AppHandle, root: &Path) -> notify::Result<RecommendedWatcher> {
    let (tx, rx) = mpsc::channel();
    let base = root.to_path_buf();
    // Build output and other ignored files never reach the engine; a build
    // writing them must not index the folder over and over.
    let (ignored, _) = Gitignore::new(root.join(".gitignore"));
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(event) = res
            && !event.kind.is_access()
            && event.paths.iter().any(|p| relevant(&base, &ignored, p))
        {
            let _ = tx.send(());
        }
    })?;
    watcher.watch(root, RecursiveMode::Recursive)?;
    let root = root.to_string_lossy().into_owned();
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            loop {
                match rx.recv_timeout(QUIET) {
                    Ok(()) => continue,
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            let _ = app.emit("workspace-changed", &root);
        }
    });
    Ok(watcher)
}

/// Whether a change to `path` can change the graph of `root`.
fn relevant(root: &Path, ignored: &Gitignore, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else { return false };
    let rel = rel.to_string_lossy().replace('\\', "/");
    !rel.split('/').any(|part| part == ".git") && !ignored.matched_path_or_any_parents(path, false).is_ignore() && marco_engine::reads(&rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_the_engine_reads_are_relevant() {
        let root = std::env::temp_dir().join(format!("marco-watch-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(".gitignore"), "generated/\n").unwrap();
        let (ignored, _) = Gitignore::new(root.join(".gitignore"));
        let relevant = |rel: &str| relevant(&root, &ignored, &root.join(rel));
        assert!(relevant("src/orders.ts"));
        assert!(relevant("prisma/schema.prisma"));
        assert!(relevant("package.json"));
        assert!(relevant("server/main.go"));
        assert!(!relevant("README.md"));
        assert!(!relevant("generated/client.ts"), "ignored by .gitignore");
        assert!(!relevant("node_modules/x/index.js"));
        assert!(!relevant(".git/index"));
        assert!(!relevant("src/orders.test.ts"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}

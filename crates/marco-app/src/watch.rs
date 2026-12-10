//! Watching the shown folder. When a file the engine reads changes, the page
//! hears `workspace-changed` with the folder and indexes it again, so edits by
//! people or agents show up without pressing anything.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use ignore::gitignore::Gitignore;
use notify::event::ModifyKind;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tauri::{AppHandle, Emitter, Manager};

/// How long the folder must stay quiet before the page hears of a change.
/// Edits come in bursts (an agent writing several files, a save that writes
/// twice); one index should cover the whole burst.
const QUIET: Duration = Duration::from_millis(250);

/// The folder being watched. Dropping the watcher stops it and its thread.
#[derive(Default)]
pub struct Watching {
    subscriptions: HashMap<String, PathBuf>,
    watchers: HashMap<PathBuf, RecommendedWatcher>,
}

impl Watching {
    pub fn contains(&self, root: &Path) -> bool {
        self.watchers.contains_key(root)
    }
    pub fn remove(&mut self, label: &str) -> Option<PathBuf> {
        let old = self.subscriptions.remove(label);
        self.watchers.retain(|root, _| self.subscriptions.values().any(|r| r == root));
        old.filter(|r| !self.watchers.contains_key(r))
    }
    fn subscribe(
        &mut self,
        label: &str,
        root: &Path,
        create: impl FnOnce() -> notify::Result<RecommendedWatcher>,
    ) -> notify::Result<Option<PathBuf>> {
        if self.subscriptions.get(label).is_some_and(|r| r == root) {
            return Ok(None);
        }
        // Construct first: a failed new subscription keeps the old one intact.
        if !self.watchers.contains_key(root) {
            self.watchers.insert(root.to_path_buf(), create()?);
        }
        let old = self.subscriptions.insert(label.into(), root.to_path_buf());
        self.watchers.retain(|r, _| self.subscriptions.values().any(|s| s == r));
        Ok(old.filter(|r| !self.watchers.contains_key(r)))
    }
    pub fn set(&mut self, app: AppHandle, label: &str, root: &Path) -> notify::Result<()> {
        if let Some(old) = self.subscribe(label, root, || watch(app.clone(), root))? {
            app.state::<crate::windows::Projects>().get(&old).invalidate();
        }
        Ok(())
    }
}

/// Even edits that never pause reach the page this often; the page has its
/// own schedule on top.
const MAX_WAIT: Duration = Duration::from_secs(1);

fn watch(app: AppHandle, root: &Path) -> notify::Result<RecommendedWatcher> {
    let (tx, rx) = mpsc::channel();
    let mut ignores = Ignores::new(root);
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(event) = res else { return };
        if event.kind.is_access() {
            return;
        }
        // A folder removed or renamed takes its files with it.
        let moved = matches!(event.kind, EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)));
        if event.paths.iter().any(|p| ignores.relevant(p, moved)) {
            let _ = tx.send(());
        }
    })?;
    watcher.watch(root, RecursiveMode::Recursive)?;
    let root = root.to_string_lossy().into_owned();
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            let start = Instant::now();
            loop {
                let left = MAX_WAIT.saturating_sub(start.elapsed());
                if left.is_zero() {
                    break;
                }
                match rx.recv_timeout(QUIET.min(left)) {
                    Ok(()) => continue,
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            app.state::<crate::windows::Projects>().get(&PathBuf::from(&root)).invalidate();
            let _ = app.emit("workspace-changed", &root);
        }
    });
    Ok(watcher)
}

/// The `.gitignore` files of a watched folder and its subfolders, read when
/// first needed and again after they change. Build output and other ignored
/// files never reach the engine; a build writing them must not index the
/// folder over and over.
struct Ignores {
    root: PathBuf,
    by_dir: HashMap<PathBuf, Option<Gitignore>>,
}

impl Ignores {
    fn new(root: &Path) -> Self {
        Ignores { root: root.to_path_buf(), by_dir: HashMap::new() }
    }

    /// Whether a change to `path` can change the graph. `moved`: the path was
    /// removed or renamed, and may have been a folder of sources.
    fn relevant(&mut self, path: &Path, moved: bool) -> bool {
        let Ok(rel) = path.strip_prefix(&self.root) else { return false };
        let rel = rel.to_string_lossy().replace('\\', "/");
        if rel.split('/').any(|part| part == ".git") {
            return false;
        }
        if path.file_name().is_some_and(|n| n == ".gitignore")
            && let Some(dir) = path.parent()
        {
            self.by_dir.remove(dir);
        }
        // Gone or renamed, it may have been a folder of sources (`orders.v2` too).
        let folder = moved && !path.is_file();
        (folder || marco_engine::reads(&rel)) && !self.ignored(path, folder)
    }

    /// The deepest `.gitignore` with a rule for `path` decides.
    fn ignored(&mut self, path: &Path, is_dir: bool) -> bool {
        let mut dir = path.parent();
        while let Some(d) = dir.filter(|d| d.starts_with(&self.root)) {
            let gi = self.by_dir.entry(d.to_path_buf()).or_insert_with(|| {
                let file = d.join(".gitignore");
                file.is_file().then(|| Gitignore::new(file).0)
            });
            if let Some(gi) = gi {
                let m = gi.matched_path_or_any_parents(path, is_dir);
                if !m.is_none() {
                    return m.is_ignore();
                }
            }
            dir = d.parent();
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_subscribers_and_another_project_close_in_arbitrary_order() {
        let mut w = Watching::default();
        let create = || notify::recommended_watcher(|_: notify::Result<notify::Event>| {});
        for label in ["original", "middle", "last"] {
            w.subscribe(label, Path::new("/same"), create).unwrap();
        }
        w.subscribe("other", Path::new("/other"), create).unwrap();
        assert_eq!(w.watchers.len(), 2);
        assert!(w.remove("middle").is_none());
        assert!(w.remove("original").is_none());
        assert_eq!(w.watchers.len(), 2);
        assert_eq!(w.remove("last"), Some("/same".into()));
        assert_eq!(w.watchers.len(), 1);
        assert_eq!(w.subscriptions["other"], PathBuf::from("/other"));
        assert_eq!(w.remove("other"), Some("/other".into()));
        assert!(w.watchers.is_empty());
    }

    #[test]
    fn subscriptions_share_watchers_preserve_refresh_and_release_last_owner() {
        let mut w = Watching::default();
        let create = || notify::recommended_watcher(|_: notify::Result<notify::Event>| {});
        w.subscribe("a", Path::new("/a"), create).unwrap();
        w.subscribe("b", Path::new("/a"), || panic!("duplicate watcher")).unwrap();
        w.subscribe("a", Path::new("/a"), || panic!("refresh replaces watcher")).unwrap();
        assert_eq!(w.watchers.len(), 1);
        assert!(w.remove("a").is_none());
        assert_eq!(w.watchers.len(), 1);
        assert!(w.subscribe("b", Path::new("/failed"), || Err(notify::Error::generic("failed"))).is_err());
        assert_eq!(w.subscriptions["b"], PathBuf::from("/a"));
        assert_eq!(w.remove("b"), Some(PathBuf::from("/a")));
        assert!(w.watchers.is_empty());
    }

    #[test]
    fn only_files_the_engine_reads_are_relevant() {
        let root = std::env::temp_dir().join(format!("marco-watch-{}", std::process::id()));
        std::fs::create_dir_all(root.join("web")).unwrap();
        std::fs::write(root.join(".gitignore"), "generated/\n").unwrap();
        std::fs::write(root.join("web/.gitignore"), "out.ts\n").unwrap();
        let mut ignores = Ignores::new(&root);
        let mut relevant = |rel: &str, moved: bool| ignores.relevant(&root.join(rel), moved);
        assert!(relevant("src/orders.ts", false));
        assert!(relevant("prisma/schema.prisma", false));
        assert!(relevant("package.json", false));
        assert!(relevant("server/main.go", false));
        assert!(!relevant("README.md", false));
        assert!(!relevant("generated/client.ts", false), "ignored by .gitignore");
        assert!(!relevant("web/out.ts", false), "ignored by a nested .gitignore");
        assert!(relevant("web/page.ts", false));
        assert!(!relevant("node_modules/x/index.js", false));
        assert!(!relevant(".git/index", false));
        assert!(!relevant("src/orders.test.ts", false));
        assert!(relevant("src/billing", true), "a removed folder may hold sources");
        assert!(relevant("src/orders.v2", true), "folder names may have dots");
        assert!(!relevant("src/billing", false));
        assert!(!relevant("generated", true));
        std::fs::remove_dir_all(&root).unwrap();
    }
}

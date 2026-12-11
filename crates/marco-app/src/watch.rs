//! Watching the shown folder. When a file the engine reads changes, the page
//! hears `workspace-changed` with the folder and indexes it again, so edits by
//! people or agents show up without pressing anything.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use ignore::gitignore::Gitignore;
use notify::event::ModifyKind;
use notify::{Config, ErrorKind, EventKind, PollWatcher, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

/// How long the folder must stay quiet before the page hears of a change.
/// Edits come in bursts (an agent writing several files, a save that writes
/// twice); one index should cover the whole burst.
const QUIET: Duration = Duration::from_millis(250);

/// How often the fallback checks a folder the system will not watch for us.
const POLL: Duration = Duration::from_secs(5);

/// Whether a folder's changes reach the page, as the page hears it in
/// `watch-status` and from the `watch` command.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", content = "message", rename_all = "lowercase")]
pub enum Status {
    /// The watcher is still being set up; on a large folder this takes a while.
    Pending,
    Watching,
    /// The system would not watch the folder, so it is checked on a timer.
    Polling(String),
    /// Neither worked; changes show up only on refresh.
    Off(String),
}

/// One folder's watcher: being built (`handle` empty while `Pending`), running, or failed.
struct Slot {
    ticket: u64,
    status: Status,
    /// Held only to keep the watcher running; dropping it stops it.
    _handle: Option<Box<dyn Send>>,
}

/// A watcher to build away from the main thread and hand back with `finish`.
pub struct Start {
    pub root: PathBuf,
    ticket: u64,
}

/// The folders being watched and the windows that want each. Windows on the
/// same folder share one watcher; dropping a watcher stops it and its thread.
#[derive(Default)]
pub struct Watching {
    subscriptions: HashMap<String, PathBuf>,
    slots: HashMap<PathBuf, Slot>,
    next: u64,
}

impl Watching {
    /// Whether a window still hears about changes to `root`, or soon will.
    pub fn contains(&self, root: &Path) -> bool {
        self.slots.get(root).is_some_and(|s| !matches!(s.status, Status::Off(_)))
    }
    pub fn status(&self, root: &Path) -> Option<Status> {
        self.slots.get(root).map(|s| s.status.clone())
    }
    /// Drops a window's subscription; returns the folder nobody watches any more.
    pub fn remove(&mut self, label: &str) -> Option<PathBuf> {
        let old = self.subscriptions.remove(label);
        self.release();
        old.filter(|r| !self.slots.contains_key(r))
    }
    fn release(&mut self) {
        let subscriptions = &self.subscriptions;
        self.slots.retain(|root, _| subscriptions.values().any(|r| r == root));
    }
    /// Records that `label` shows `root`. Never builds a watcher: it returns
    /// the one to build, for a folder nobody watches yet or whose watcher
    /// failed, plus the folder the window stopped showing if nobody else does.
    fn subscribe(&mut self, label: &str, root: &Path) -> (Option<PathBuf>, Option<Start>) {
        let old = self.subscriptions.insert(label.into(), root.to_path_buf());
        let start = match self.slots.get(root) {
            Some(slot) if !matches!(slot.status, Status::Off(_)) => None,
            _ => {
                self.next += 1;
                let ticket = self.next;
                self.slots.insert(root.to_path_buf(), Slot { ticket, status: Status::Pending, _handle: None });
                Some(Start { root: root.to_path_buf(), ticket })
            }
        };
        self.release();
        (old.filter(|r| !self.slots.contains_key(r)), start)
    }
    /// Installs a built watcher if its folder is still wanted and nothing
    /// newer replaced it. Whether it was installed.
    fn finish(&mut self, start: Start, handle: Option<Box<dyn Send>>, status: Status) -> bool {
        match self.slots.get_mut(&start.root) {
            Some(slot) if slot.ticket == start.ticket => {
                *slot = Slot { ticket: start.ticket, status, _handle: handle };
                true
            }
            _ => false,
        }
    }
    /// Subscribes `label` to `root`, building any new watcher on its own
    /// thread with `build` and handing it to `install`. Returns at once with
    /// the folder's status, so a folder with a million files never holds up
    /// the window or the locks taken here.
    fn set_with(
        &mut self,
        label: &str,
        root: &Path,
        released: impl FnOnce(PathBuf),
        build: impl FnOnce(&Path) -> (Option<Box<dyn Send>>, Status) + Send + 'static,
        install: impl FnOnce(Start, Option<Box<dyn Send>>, Status) + Send + 'static,
    ) -> Status {
        let (old, start) = self.subscribe(label, root);
        if let Some(old) = old {
            released(old);
        }
        if let Some(start) = start {
            std::thread::spawn(move || {
                let (handle, status) = build(&start.root);
                install(start, handle, status);
            });
        }
        self.status(root).unwrap_or(Status::Pending)
    }
    pub fn set(&mut self, app: AppHandle, label: &str, root: &Path) -> Status {
        let (a, b, c) = (app.clone(), app.clone(), app);
        self.set_with(
            label,
            root,
            |old| a.state::<crate::windows::Projects>().get(&old).invalidate(),
            move |root| build(b, root),
            move |start, handle, status| {
                let root = start.root.clone();
                let watching = c.state::<Mutex<Watching>>();
                let installed = watching.lock().unwrap_or_else(|e| e.into_inner()).finish(start, handle, status.clone());
                if installed {
                    let _ = c.emit("watch-status", Report { root: root.to_string_lossy().into_owned(), status });
                }
            },
        )
    }
}

#[derive(Serialize, Clone)]
struct Report {
    root: String,
    #[serde(flatten)]
    status: Status,
}

/// Watches with the system's notifications; where the system refuses (most
/// often Linux running out of inotify watches on a large folder), checks the
/// folder on a timer instead and says so.
fn build(app: AppHandle, root: &Path) -> (Option<Box<dyn Send>>, Status) {
    let why = match watch::<RecommendedWatcher>(app.clone(), root, Config::default()) {
        Ok(w) => return (Some(Box::new(w)), Status::Watching),
        Err(e) if matches!(e.kind, ErrorKind::MaxFilesWatch) => {
            "This folder has more files than the system will watch (raise fs.inotify.max_user_watches to fix)".to_string()
        }
        Err(e) => format!("Could not watch this folder: {e}"),
    };
    match watch::<PollWatcher>(app, root, Config::default().with_poll_interval(POLL)) {
        Ok(w) => (Some(Box::new(w)), Status::Polling(format!("{why}. Checking for changes every {} seconds instead.", POLL.as_secs()))),
        Err(e) => (None, Status::Off(format!("{why}. Live updates are off: {e}"))),
    }
}

/// Even edits that never pause reach the page this often; the page has its
/// own schedule on top.
const MAX_WAIT: Duration = Duration::from_secs(1);

fn watch<W: Watcher>(app: AppHandle, root: &Path, config: Config) -> notify::Result<W> {
    let (tx, rx) = mpsc::channel();
    let mut ignores = Ignores::new(root);
    let mut watcher = W::new(
        move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            if event.kind.is_access() {
                return;
            }
            // A folder removed or renamed takes its files with it.
            let moved = matches!(event.kind, EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)));
            if event.paths.iter().any(|p| ignores.relevant(p, moved)) {
                let _ = tx.send(());
            }
        },
        config,
    )?;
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

    fn ready(w: &mut Watching, label: &str, root: &str) {
        if let (_, Some(start)) = w.subscribe(label, Path::new(root)) {
            assert!(w.finish(start, Some(Box::new(())), Status::Watching));
        }
    }

    #[test]
    fn three_subscribers_and_another_project_close_in_arbitrary_order() {
        let mut w = Watching::default();
        for label in ["original", "middle", "last"] {
            ready(&mut w, label, "/same");
        }
        ready(&mut w, "other", "/other");
        assert_eq!(w.slots.len(), 2);
        assert!(w.remove("middle").is_none());
        assert!(w.remove("original").is_none());
        assert_eq!(w.slots.len(), 2);
        assert_eq!(w.remove("last"), Some("/same".into()));
        assert_eq!(w.slots.len(), 1);
        assert_eq!(w.subscriptions["other"], PathBuf::from("/other"));
        assert_eq!(w.remove("other"), Some("/other".into()));
        assert!(w.slots.is_empty());
    }

    #[test]
    fn subscriptions_share_watchers_preserve_refresh_and_release_last_owner() {
        let mut w = Watching::default();
        ready(&mut w, "a", "/a");
        assert!(w.subscribe("b", Path::new("/a")).1.is_none(), "duplicate watcher");
        assert!(w.subscribe("a", Path::new("/a")).1.is_none(), "refresh replaces watcher");
        assert_eq!(w.slots.len(), 1);
        assert!(w.remove("a").is_none());
        assert_eq!(w.remove("b"), Some(PathBuf::from("/a")));
        assert!(w.slots.is_empty());
    }

    #[test]
    fn a_failed_watcher_is_rebuilt_on_retry_and_a_stale_build_is_dropped() {
        let mut w = Watching::default();
        let (_, first) = w.subscribe("a", Path::new("/a"));
        assert!(w.finish(first.unwrap(), None, Status::Off("no".into())));
        assert!(!w.contains(Path::new("/a")));
        let (_, retry) = w.subscribe("a", Path::new("/a"));
        let retry = retry.expect("retry rebuilds a failed watcher");
        // The window moves away and back while the build runs: that build is stale.
        w.subscribe("a", Path::new("/b"));
        let (_, again) = w.subscribe("a", Path::new("/a"));
        assert!(!w.finish(retry, Some(Box::new(())), Status::Watching));
        assert_eq!(w.status(Path::new("/a")), Some(Status::Pending));
        assert!(w.finish(again.unwrap(), Some(Box::new(())), Status::Polling("slow".into())));
        assert!(w.contains(Path::new("/a")));
        w.remove("a");
        let (_, gone) = w.subscribe("b", Path::new("/c"));
        assert!(!w.finish(Start { root: "/a".into(), ticket: gone.unwrap().ticket }, None, Status::Watching));
    }

    #[test]
    fn subscribing_returns_before_a_slow_watcher_is_ready() {
        let watching = std::sync::Arc::new(Mutex::new(Watching::default()));
        let (release, wait) = mpsc::channel::<()>();
        let (done, finished) = mpsc::channel::<bool>();
        let shared = watching.clone();
        let status = watching.lock().unwrap().set_with(
            "main",
            Path::new("/huge"),
            |_| {},
            move |_| {
                // Stands in for walking a folder with a million files.
                wait.recv().unwrap();
                (Some(Box::new(())), Status::Watching)
            },
            move |start, handle, status| {
                let installed = shared.lock().unwrap().finish(start, handle, status);
                done.send(installed).unwrap();
            },
        );
        assert_eq!(status, Status::Pending);
        // The lock is free while the watcher is built: another window can open.
        assert_eq!(watching.lock().unwrap().status(Path::new("/huge")), Some(Status::Pending));
        release.send(()).unwrap();
        assert!(finished.recv_timeout(Duration::from_secs(5)).unwrap());
        assert_eq!(watching.lock().unwrap().status(Path::new("/huge")), Some(Status::Watching));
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

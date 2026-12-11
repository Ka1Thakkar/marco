//! Watching the shown folder. When a file the engine reads changes, the page
//! hears `workspace-changed` with the folder and indexes it again, so edits by
//! people or agents show up without pressing anything.
//!
//! Only folders the engine would read are watched: ignored trees such as
//! `node_modules` or `target` cost Linux one inotify watch per folder and are
//! what runs a large project out of watches. Where the system still refuses,
//! the same folders are checked on a timer that backs off with the cost of a
//! check and pauses while no window showing the folder is in front.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use ignore::gitignore::Gitignore;
use notify::event::{CreateKind, ModifyKind, RemoveKind};
use notify::{Config, ErrorKind, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

/// How long the folder must stay quiet before the page hears of a change.
/// Edits come in bursts (an agent writing several files, a save that writes
/// twice); one index should cover the whole burst.
const QUIET: Duration = Duration::from_millis(250);

/// Even edits that never pause reach the page this often; the page has its
/// own schedule on top.
const MAX_WAIT: Duration = Duration::from_secs(1);

/// Linux charges a watch per folder, so each folder worth reading is watched
/// on its own. macOS and Windows watch a whole tree with one handle.
const PER_FOLDER: bool = cfg!(target_os = "linux");

/// The bounds on the time between two checks of a polled folder.
const MIN_POLL: Duration = Duration::from_secs(2);
const MAX_POLL: Duration = Duration::from_secs(60);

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
}

/// A finished watcher: what keeps it running, how it went, and for a polled
/// folder the gate that pauses it in the background.
pub struct Built {
    handle: Option<Box<dyn Send>>,
    status: Status,
    gate: Option<Arc<Gate>>,
    /// Files changed while it was built, which no watcher saw.
    edited: bool,
}

impl Built {
    fn new(handle: impl Send + 'static, status: Status) -> Self {
        Built { handle: Some(Box::new(handle)), status, gate: None, edited: false }
    }
}

/// One folder's watcher: being built (`Pending`), running, or failed.
struct Slot {
    ticket: u64,
    /// Bumped on every change of status, so the page keeps the newest report.
    seq: u64,
    status: Status,
    gate: Option<Arc<Gate>>,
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
    /// Builds still running, by folder. A window leaving and coming back to a
    /// folder takes over its build instead of starting a second one.
    building: HashMap<PathBuf, u64>,
    next: u64,
    /// The window in front, if it is one of ours.
    focused: Option<String>,
}

impl Watching {
    /// Whether a window still hears about changes to `root`, or soon will.
    pub fn contains(&self, root: &Path) -> bool {
        self.slots.contains_key(root)
    }
    pub fn report(&self, root: &Path) -> Option<Report> {
        let slot = self.slots.get(root)?;
        Some(Report { root: root.to_string_lossy().into_owned(), seq: slot.seq, status: slot.status.clone() })
    }
    fn bump(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
    /// Drops a window's subscription; returns the folder nobody watches any more.
    pub fn remove(&mut self, label: &str) -> Option<PathBuf> {
        let old = self.subscriptions.remove(label);
        self.release();
        old.filter(|r| !self.slots.contains_key(r))
    }
    /// A window came to the front or left it. Polling runs only for the
    /// folder the front window shows, and checks at once when it returns.
    pub fn focus(&mut self, label: &str, focused: bool) {
        if focused {
            self.focused = Some(label.into());
        } else if self.focused.as_deref() == Some(label) {
            self.focused = None;
        }
        self.gates();
    }
    fn gates(&self) {
        let front = self.focused.as_ref().and_then(|l| self.subscriptions.get(l));
        for (root, slot) in &self.slots {
            if let Some(gate) = &slot.gate {
                gate.set(front == Some(root));
            }
        }
    }
    fn release(&mut self) {
        let subscriptions = &self.subscriptions;
        self.slots.retain(|root, _| subscriptions.values().any(|r| r == root));
    }
    /// Records that `label` shows `root`. Never builds a watcher: it returns
    /// the one to build, for a folder nobody watches yet and none is being
    /// built for, plus the folder the window stopped showing if nobody else does.
    fn subscribe(&mut self, label: &str, root: &Path) -> (Option<PathBuf>, Option<Start>) {
        let old = self.subscriptions.insert(label.into(), root.to_path_buf());
        let mut start = None;
        if !self.slots.contains_key(root) {
            let seq = self.bump();
            let ticket = match self.building.get(root) {
                Some(&running) => running,
                None => {
                    self.building.insert(root.to_path_buf(), seq);
                    start = Some(Start { root: root.to_path_buf(), ticket: seq });
                    seq
                }
            };
            self.slots.insert(root.to_path_buf(), Slot { ticket, seq, status: Status::Pending, gate: None, _handle: None });
        }
        self.release();
        self.gates();
        (old.filter(|r| !self.slots.contains_key(r)), start)
    }
    /// Installs a built watcher if its folder is still wanted and nothing
    /// newer replaced it. Whether it was installed.
    fn finish(&mut self, start: Start, built: Built) -> bool {
        if self.building.get(&start.root) == Some(&start.ticket) {
            self.building.remove(&start.root);
        }
        let seq = self.bump();
        match self.slots.get_mut(&start.root) {
            Some(slot) if slot.ticket == start.ticket => {
                *slot = Slot { ticket: start.ticket, seq, status: built.status, gate: built.gate, _handle: built.handle };
                self.gates();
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
        build: impl FnOnce(&Path) -> Built + Send + 'static,
        install: impl FnOnce(Start, Built) + Send + 'static,
    ) -> Report {
        let (old, start) = self.subscribe(label, root);
        if let Some(old) = old {
            released(old);
        }
        if let Some(start) = start {
            std::thread::spawn(move || {
                let built = build(&start.root);
                install(start, built);
            });
        }
        self.report(root).expect("a subscribed folder has a slot")
    }
    pub fn set(&mut self, app: AppHandle, label: &str, root: &Path) -> Report {
        let (a, b, c) = (app.clone(), app.clone(), app);
        self.set_with(
            label,
            root,
            |old| a.state::<crate::windows::Projects>().get(&old).invalidate(),
            move |root| build(b, root),
            move |start, built| {
                if let Some((report, edited)) = settle(&c.state::<Mutex<Watching>>(), start, built) {
                    if edited {
                        changed(&c, &report.root);
                    }
                    let _ = c.emit("watch-status", report);
                }
            },
        )
    }
}

/// Installs a finished build. If it is still wanted: the report for the
/// page, and whether files changed while it was built, which the page must
/// hear about now since no watcher saw them.
fn settle(watching: &Mutex<Watching>, start: Start, built: Built) -> Option<(Report, bool)> {
    let (root, edited) = (start.root.clone(), built.edited);
    let mut w = watching.lock().unwrap_or_else(|e| e.into_inner());
    if !w.finish(start, built) {
        return None;
    }
    Some((w.report(&root)?, edited))
}

/// What the page hears about a folder's watcher, from the `watch` command and
/// in `watch-status`. The page keeps the report with the highest `seq`: a
/// command's reply can arrive after the event that superseded it.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Report {
    root: String,
    seq: u64,
    #[serde(flatten)]
    status: Status,
}

/// Watches with the system's notifications; where the system refuses (most
/// often Linux out of inotify watches), checks the folder on a timer instead
/// and says so.
fn build(app: AppHandle, root: &Path) -> Built {
    let started = SystemTime::now();
    let why = match native(app.clone(), root) {
        Ok(handle) => {
            let edited = edited_since(&snapshot(root, |_| {}), started);
            return Built { edited, ..Built::new(handle, Status::Watching) };
        }
        Err(e) if matches!(e.kind, ErrorKind::MaxFilesWatch) => {
            "This folder has more folders than the system will watch (raising fs.inotify.max_user_watches fixes it)".to_string()
        }
        Err(e) => format!("Could not watch this folder: {e}"),
    };
    let checked = Instant::now();
    let first = snapshot(root, |_| {});
    let edited = edited_since(&first, started);
    let (handle, gate) = poll(app, root, first, checked.elapsed());
    Built {
        handle: Some(Box::new(handle)),
        status: Status::Polling(format!("{why}. Checking for changes every few seconds instead, and not while marco is in the background.")),
        gate: Some(gate),
        edited,
    }
}

/// Whether any file in `files` changed at or after `started`, give or take
/// the second some filesystems round modification times to.
fn edited_since(files: &Snapshot, started: SystemTime) -> bool {
    let since = started.checked_sub(Duration::from_secs(1)).unwrap_or(started);
    files.values().any(|(_, modified)| modified.is_some_and(|m| m >= since))
}

fn changed(app: &AppHandle, root: &str) {
    app.state::<crate::windows::Projects>().get(&PathBuf::from(root)).invalidate();
    let _ = app.emit("workspace-changed", root);
}

/// Every non-ignored entry under `root` the engine's own walk would visit
/// (it skips hidden and ignored folders), then git's record of commits and
/// branches. `each` gets the path and whether it is a folder.
fn walk(root: &Path, mut each: impl FnMut(&Path, bool)) {
    let entries = ignore::WalkBuilder::new(root).filter_entry(|e| e.file_name() != "node_modules").build();
    for entry in entries.flatten() {
        each(entry.path(), entry.file_type().is_some_and(|t| t.is_dir()));
    }
    let git = root.join(".git");
    if !git.is_dir() {
        return;
    }
    each(&git, true);
    for file in ["HEAD", "index", "packed-refs"] {
        each(&git.join(file), false);
    }
    let mut stack = vec![git.join("refs")];
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        each(&dir, true);
        for e in read.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(e.path());
            } else {
                each(&e.path(), false);
            }
        }
    }
}

/// Git's record of commits and branches: a commit or a checkout changes what
/// Compare offers even when no source file changes.
fn git_state(rel: &str) -> bool {
    matches!(rel, ".git/HEAD" | ".git/index" | ".git/packed-refs") || rel.starts_with(".git/refs/") && !rel.ends_with(".lock")
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    Some(path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/"))
}

/// The folders watched one by one, kept in step with the tree.
struct Folders {
    root: PathBuf,
    watched: BTreeSet<PathBuf>,
}

impl Folders {
    /// Watches folders that appeared and drops the ones that are gone or now
    /// ignored. A folder deleted while this runs is skipped.
    fn reconcile(&mut self, mut add: impl FnMut(&Path) -> notify::Result<()>, mut drop: impl FnMut(&Path)) -> notify::Result<()> {
        let mut want = BTreeSet::new();
        walk(&self.root, |p, dir| {
            if dir {
                want.insert(p.to_path_buf());
            }
        });
        for gone in self.watched.difference(&want) {
            drop(gone);
        }
        self.watched.retain(|p| want.contains(p));
        for dir in want {
            if self.watched.contains(&dir) {
                continue;
            }
            match add(&dir) {
                Ok(()) => {
                    self.watched.insert(dir);
                }
                Err(e) if matches!(e.kind, ErrorKind::PathNotFound) || !dir.exists() => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// Whether an event can change which folders should be watched: a folder
/// made, removed or renamed, or a `.gitignore` edited.
fn restructures(event: &Event) -> bool {
    matches!(event.kind, EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder) | EventKind::Modify(ModifyKind::Name(_)))
        || event.paths.iter().any(|p| p.file_name().is_some_and(|n| n == ".gitignore"))
}

/// The system's watcher and, on Linux, the folders it watches one by one.
struct Native {
    watcher: RecommendedWatcher,
    folders: Option<Folders>,
}

impl Native {
    fn reconcile(&mut self) -> notify::Result<()> {
        let Some(folders) = &mut self.folders else { return Ok(()) };
        let watcher = std::cell::RefCell::new(&mut self.watcher);
        folders.reconcile(
            |dir| watcher.borrow_mut().watch(dir, RecursiveMode::NonRecursive),
            |dir| {
                let _ = watcher.borrow_mut().unwatch(dir);
            },
        )
    }
}

fn native(app: AppHandle, root: &Path) -> notify::Result<Arc<Mutex<Native>>> {
    let (tx, rx) = mpsc::channel::<bool>();
    let mut ignores = Ignores::new(root);
    let watcher = RecommendedWatcher::new(
        move |res: notify::Result<Event>| {
            let Ok(event) = res else { return };
            if event.kind.is_access() {
                return;
            }
            // A folder removed or renamed takes its files with it.
            let moved = matches!(event.kind, EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)));
            let relevant = event.paths.iter().any(|p| ignores.relevant(p, moved));
            let restructure = PER_FOLDER
                && restructures(&event)
                && event.paths.iter().any(|p| p.file_name().is_some_and(|n| n != "node_modules") && !ignores.ignored(p, true));
            if relevant || restructure {
                let _ = tx.send(restructure);
            }
        },
        Config::default(),
    )?;
    let mut native = Native { watcher, folders: None };
    if PER_FOLDER {
        native.folders = Some(Folders { root: root.to_path_buf(), watched: BTreeSet::new() });
        native.reconcile()?;
    } else {
        native.watcher.watch(root, RecursiveMode::Recursive)?;
    }
    let native = Arc::new(Mutex::new(native));
    let weak: Weak<Mutex<Native>> = Arc::downgrade(&native);
    let root = root.to_string_lossy().into_owned();
    std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            let mut restructure = first;
            let start = Instant::now();
            loop {
                let left = MAX_WAIT.saturating_sub(start.elapsed());
                if left.is_zero() {
                    break;
                }
                match rx.recv_timeout(QUIET.min(left)) {
                    Ok(r) => restructure |= r,
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            if restructure {
                let Some(native) = weak.upgrade() else { return };
                if let Err(e) = native.lock().unwrap_or_else(|e| e.into_inner()).reconcile() {
                    eprintln!("Could not watch new folders in {root}: {e}");
                }
            }
            changed(&app, &root);
        }
    });
    Ok(native)
}

/// Size and modification time of each file a change to which matters.
type Snapshot = BTreeMap<PathBuf, (u64, Option<SystemTime>)>;

/// Reads the state of every file worth polling. `visit` sees each entry the
/// walk reaches; ignored folders are never entered.
fn snapshot(root: &Path, mut visit: impl FnMut(&Path)) -> Snapshot {
    let mut files = Snapshot::new();
    walk(root, |path, dir| {
        visit(path);
        if dir {
            return;
        }
        let Some(rel) = relative(root, path) else { return };
        let wanted = git_state(&rel) || path.file_name().is_some_and(|n| n == ".gitignore") || marco_engine::reads(&rel);
        if wanted && let Ok(meta) = std::fs::metadata(path) {
            files.insert(path.to_path_buf(), (meta.len(), meta.modified().ok()));
        }
    });
    files
}

/// The wait before the next check: ten times what the last one cost, within
/// [`MIN_POLL`, `MAX_POLL`], so a huge folder is not walked back to back.
fn interval(cost: Duration) -> Duration {
    (cost * 10).clamp(MIN_POLL, MAX_POLL)
}

/// Lets a poller run while a window showing its folder is in front, and
/// wakes it at once when one comes back.
#[derive(Default)]
pub struct Gate {
    state: Mutex<GateState>,
    wake: Condvar,
}

#[derive(Default)]
struct GateState {
    active: bool,
    kick: bool,
    stopped: bool,
}

impl Gate {
    pub fn set(&self, active: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if active && !s.active {
            s.kick = true;
        }
        s.active = active;
        self.wake.notify_all();
    }
    fn stop(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
        self.wake.notify_all();
    }
    /// Waits `wait`, and on past it for as long as the folder is in the
    /// background. True to check now, false to stop.
    fn next(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if s.stopped {
                return false;
            }
            if s.kick {
                s.kick = false;
                return true;
            }
            let now = Instant::now();
            if s.active && now >= deadline {
                return true;
            }
            s = if s.active {
                self.wake.wait_timeout(s, deadline - now).unwrap_or_else(|e| e.into_inner()).0
            } else {
                self.wake.wait(s).unwrap_or_else(|e| e.into_inner())
            };
        }
    }
}

/// Checks until stopped: `check` walks the folder and returns what it cost.
fn run(gate: &Gate, mut cost: Duration, wait: impl Fn(Duration) -> Duration, mut check: impl FnMut() -> Duration) {
    while gate.next(wait(cost)) {
        cost = check();
    }
}

/// Stops its poller when dropped.
struct Polling(Arc<Gate>);

impl Drop for Polling {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// Polls `root` on its own thread from the `first` snapshot, which took
/// `cost`, reporting changes like the native watcher.
fn poll(app: AppHandle, root: &Path, first: Snapshot, cost: Duration) -> (Polling, Arc<Gate>) {
    let gate = Arc::new(Gate::default());
    let (g, root) = (gate.clone(), root.to_path_buf());
    std::thread::spawn(move || {
        let mut last = first;
        let name = root.to_string_lossy().into_owned();
        run(&g, cost, interval, || {
            let started = Instant::now();
            let now = snapshot(&root, |_| {});
            if now != last {
                last = now;
                changed(&app, &name);
            }
            started.elapsed()
        });
    });
    (Polling(gate.clone()), gate)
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
            return git_state(&rel);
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

    impl Watching {
        fn status(&self, root: &Path) -> Option<Status> {
            self.slots.get(root).map(|s| s.status.clone())
        }
    }

    fn built(status: Status) -> Built {
        Built::new((), status)
    }

    fn ready(w: &mut Watching, label: &str, root: &str) {
        if let (_, Some(start)) = w.subscribe(label, Path::new(root)) {
            assert!(w.finish(start, built(Status::Watching)));
        }
    }

    /// A folder with sources, an ignored `node_modules`, `target` and build
    /// output, and a git repository on `main`.
    fn project(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("marco-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["src/orders", "node_modules/left-pad/lib", "target/debug/deps", "web/dist", ".git/refs/heads"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("web/.gitignore"), "dist/\n").unwrap();
        std::fs::write(root.join("src/orders/orders.ts"), "export const a = 1;\n").unwrap();
        std::fs::write(root.join("node_modules/left-pad/lib/index.js"), "x").unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(root.join(".git/refs/heads/main"), "1111\n").unwrap();
        root
    }

    /// Reconciles `f`, returning the folders it started and stopped watching.
    fn diff(f: &mut Folders) -> (BTreeSet<PathBuf>, BTreeSet<PathBuf>) {
        let (mut added, mut dropped) = (BTreeSet::new(), BTreeSet::new());
        f.reconcile(
            |d| {
                added.insert(d.to_path_buf());
                Ok(())
            },
            |d| {
                dropped.insert(d.to_path_buf());
            },
        )
        .unwrap();
        (added, dropped)
    }

    fn folders(root: &Path) -> (Folders, BTreeSet<PathBuf>) {
        let mut f = Folders { root: root.to_path_buf(), watched: BTreeSet::new() };
        let (added, _) = diff(&mut f);
        (f, added)
    }

    fn rel(root: &Path, set: &BTreeSet<PathBuf>) -> BTreeSet<String> {
        set.iter().map(|p| relative(root, p).unwrap()).collect()
    }

    #[test]
    fn ignored_folders_get_no_watches() {
        let root = project("ignored");
        let (_, added) = folders(&root);
        let watched = rel(&root, &added);
        for dir in ["", "src", "src/orders", "web", ".git", ".git/refs", ".git/refs/heads"] {
            assert!(watched.contains(dir), "{dir:?} in {watched:?}");
        }
        assert!(watched.iter().all(|d| !d.starts_with("node_modules") && !d.starts_with("target") && d != "web/dist"), "{watched:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_folder_created_after_setup_is_watched_and_a_removed_one_dropped() {
        let root = project("created");
        let (mut f, _) = folders(&root);
        std::fs::create_dir_all(root.join("src/billing/api")).unwrap();
        std::fs::remove_dir_all(root.join("src/orders")).unwrap();
        let made = Event::new(EventKind::Create(CreateKind::Folder)).add_path(root.join("src/billing"));
        assert!(restructures(&made));
        assert!(!restructures(&Event::new(EventKind::Create(CreateKind::File)).add_path(root.join("src/a.ts"))));
        let (added, dropped) = diff(&mut f);
        assert_eq!(rel(&root, &added), ["src/billing", "src/billing/api"].map(String::from).into());
        assert_eq!(rel(&root, &dropped), ["src/orders"].map(String::from).into());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_gitignore_change_updates_the_watched_folders() {
        let root = project("gitignore");
        let (mut f, _) = folders(&root);
        std::fs::write(root.join(".gitignore"), "web/\n").unwrap();
        assert!(restructures(&Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join(".gitignore"))));
        let (added, dropped) = diff(&mut f);
        assert_eq!(rel(&root, &dropped), ["web"].map(String::from).into());
        assert!(rel(&root, &added).contains("target/debug/deps"), "{added:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Real inotify, as CI runs it on Linux: ignored trees raise no events,
    /// and a folder made after setup is watched once reconciled.
    #[cfg(target_os = "linux")]
    #[test]
    fn inotify_watches_only_folders_worth_reading() {
        let root = project("inotify");
        let (tx, rx) = mpsc::channel();
        let watcher = RecommendedWatcher::new(
            move |r: notify::Result<Event>| {
                for p in r.map(|e| e.paths).unwrap_or_default() {
                    let _ = tx.send(p);
                }
            },
            Config::default(),
        )
        .unwrap();
        let mut native = Native { watcher, folders: Some(Folders { root: root.clone(), watched: BTreeSet::new() }) };
        native.reconcile().unwrap();
        std::fs::write(root.join("node_modules/left-pad/lib/index.js"), "y").unwrap();
        std::fs::write(root.join("target/debug/deps/a.rs"), "y").unwrap();
        std::fs::create_dir_all(root.join("src/billing")).unwrap();
        native.reconcile().unwrap();
        std::fs::write(root.join("src/billing/b.ts"), "y").unwrap();
        let mut seen = Vec::new();
        while let Ok(p) = rx.recv_timeout(Duration::from_millis(500)) {
            seen.push(relative(&root, &p).unwrap());
        }
        assert!(seen.iter().any(|p| p == "src/billing/b.ts"), "{seen:?}");
        assert!(seen.iter().all(|p| !p.starts_with("node_modules/") && !p.starts_with("target/")), "{seen:?}");
        drop(native);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_poller_sees_an_edit_a_commit_and_a_branch_switch() {
        let root = project("poll");
        let mut last = snapshot(&root, |_| {});
        let mut step = |what: &str, change: &dyn Fn()| {
            change();
            let now = snapshot(&root, |_| {});
            assert_ne!(now, last, "{what}");
            last = now;
        };
        step("an edit", &|| std::fs::write(root.join("src/orders/orders.ts"), "export const a = 22;\n").unwrap());
        step("a commit", &|| std::fs::write(root.join(".git/refs/heads/main"), "22222\n").unwrap());
        step("a new branch", &|| std::fs::write(root.join(".git/refs/heads/feature"), "3333\n").unwrap());
        step("a checkout", &|| std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/feature\n").unwrap());
        step("the index", &|| std::fs::write(root.join(".git/index"), "DIRC").unwrap());
        // Files the engine never reads, and ignored ones, change nothing.
        std::fs::write(root.join("README.md"), "hi").unwrap();
        std::fs::write(root.join("target/debug/deps/out.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("node_modules/left-pad/lib/index.js"), "changed").unwrap();
        assert_eq!(snapshot(&root, |_| {}), last);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_poller_never_walks_ignored_folders() {
        let root = project("huge");
        for i in 0..200 {
            let dir = root.join(format!("node_modules/pkg{i}/lib"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("index.js"), "x").unwrap();
            let out = root.join(format!("target/debug/build/crate{i}"));
            std::fs::create_dir_all(&out).unwrap();
            std::fs::write(out.join("lib.rs"), "x").unwrap();
        }
        let mut visited = Vec::new();
        let files = snapshot(&root, |p| visited.push(relative(&root, p).unwrap()));
        let entered = visited.iter().filter(|p| p.starts_with("node_modules") || p.starts_with("target") || p.starts_with("web/dist"));
        assert_eq!(entered.count(), 0, "{visited:?}");
        assert!(files.contains_key(&root.join("src/orders/orders.ts")));
        assert!(visited.len() < 30, "{} entries visited", visited.len());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_poll_interval_backs_off_with_walk_cost() {
        assert_eq!(interval(Duration::from_millis(5)), MIN_POLL);
        assert_eq!(interval(Duration::from_millis(400)), Duration::from_secs(4));
        assert_eq!(interval(Duration::from_secs(3)), Duration::from_secs(30));
        assert_eq!(interval(Duration::from_secs(20)), MAX_POLL);
    }

    #[test]
    fn polling_pauses_in_the_background_and_checks_at_once_on_focus() {
        let gate = Arc::new(Gate::default());
        let (tx, checks) = mpsc::channel();
        let g = gate.clone();
        // Short waits: a paused poller must still not check.
        let fast = std::thread::spawn(move || {
            run(
                &g,
                Duration::ZERO,
                |_| Duration::from_millis(5),
                || {
                    tx.send(()).unwrap();
                    Duration::ZERO
                },
            )
        });
        assert!(checks.recv_timeout(Duration::from_millis(150)).is_err(), "checked while in the background");
        gate.set(true);
        assert!(checks.recv_timeout(Duration::from_secs(2)).is_ok());
        gate.stop();
        fast.join().unwrap();

        // Long waits: coming back to the front checks without waiting them out.
        let gate = Arc::new(Gate::default());
        gate.set(true);
        let (tx, checks) = mpsc::channel();
        let g = gate.clone();
        let slow = std::thread::spawn(move || {
            run(
                &g,
                Duration::ZERO,
                |_| Duration::from_secs(60),
                || {
                    tx.send(()).unwrap();
                    Duration::ZERO
                },
            )
        });
        gate.set(false);
        gate.set(true);
        assert!(checks.recv_timeout(Duration::from_secs(2)).is_ok(), "no check on focus");
        assert!(checks.recv_timeout(Duration::from_millis(100)).is_err(), "kept checking");
        drop(Polling(gate));
        slow.join().unwrap();
    }

    #[test]
    fn only_the_folder_the_front_window_shows_is_polled() {
        let mut w = Watching::default();
        let gates: Vec<_> = (0..2).map(|_| Arc::new(Gate::default())).collect();
        for (label, root, gate) in [("main", "/a", &gates[0]), ("project-1", "/b", &gates[1])] {
            let (_, start) = w.subscribe(label, Path::new(root));
            let polled = Built { gate: Some(gate.clone()), ..built(Status::Polling("slow".into())) };
            assert!(w.finish(start.unwrap(), polled));
        }
        let active = |g: &Gate| g.state.lock().unwrap().active;
        assert!(!active(&gates[0]) && !active(&gates[1]));
        w.focus("main", true);
        assert!(active(&gates[0]) && !active(&gates[1]));
        w.focus("main", false);
        w.focus("project-1", true);
        assert!(!active(&gates[0]) && active(&gates[1]));
        // The front window switches to the other folder.
        w.subscribe("project-1", Path::new("/a"));
        assert!(active(&gates[0]));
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
    fn a_stale_build_is_dropped() {
        let mut w = Watching::default();
        let (_, first) = w.subscribe("a", Path::new("/a"));
        w.subscribe("a", Path::new("/b"));
        assert!(!w.finish(first.unwrap(), built(Status::Watching)), "nobody shows /a any more");
        let (_, again) = w.subscribe("a", Path::new("/a"));
        assert!(again.is_some(), "the old build is gone, so a new one starts");
    }

    #[test]
    fn coming_back_to_a_folder_takes_over_its_running_build() {
        let mut w = Watching::default();
        let (_, first) = w.subscribe("a", Path::new("/a"));
        w.subscribe("a", Path::new("/b"));
        let (_, again) = w.subscribe("a", Path::new("/a"));
        assert!(again.is_none(), "A -> B -> A must not build /a twice");
        assert_eq!(w.status(Path::new("/a")), Some(Status::Pending));
        assert!(w.finish(first.unwrap(), built(Status::Watching)));
        assert_eq!(w.status(Path::new("/a")), Some(Status::Watching));
    }

    #[test]
    fn reports_on_a_folder_are_ordered() {
        let mut w = Watching::default();
        let (_, start) = w.subscribe("a", Path::new("/a"));
        let pending = w.report(Path::new("/a")).unwrap();
        w.finish(start.unwrap(), built(Status::Watching));
        let ready = w.report(Path::new("/a")).unwrap();
        assert!(ready.seq > pending.seq, "{pending:?} then {ready:?}");
        let json = serde_json::to_value(&ready).unwrap();
        assert_eq!(json, serde_json::json!({"root": "/a", "seq": ready.seq, "state": "watching"}));
    }

    #[test]
    fn edits_made_while_a_watcher_was_built_reach_the_page_once_it_is_ready() {
        let root = project("catch-up");
        let started = SystemTime::now();
        assert!(!edited_since(&snapshot(&root, |_| {}), started + Duration::from_secs(5)));
        std::fs::write(root.join("src/orders/orders.ts"), "export const a = 3;\n").unwrap();
        assert!(edited_since(&snapshot(&root, |_| {}), started));

        let watching = Mutex::new(Watching::default());
        let (_, start) = watching.lock().unwrap().subscribe("a", &root);
        let edited = Built { edited: true, ..built(Status::Watching) };
        let (report, catch_up) = settle(&watching, start.unwrap(), edited).unwrap();
        assert!(catch_up);
        assert_eq!(report.status, Status::Watching);
        // A build nobody wants any more reports nothing.
        let (_, stale) = watching.lock().unwrap().subscribe("b", Path::new("/elsewhere"));
        watching.lock().unwrap().remove("b");
        assert!(settle(&watching, stale.unwrap(), Built { edited: true, ..built(Status::Watching) }).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn subscribing_returns_before_a_slow_watcher_is_ready() {
        let watching = Arc::new(Mutex::new(Watching::default()));
        let (release, wait) = mpsc::channel::<()>();
        let (done, finished) = mpsc::channel::<bool>();
        let shared = watching.clone();
        let report = watching.lock().unwrap().set_with(
            "main",
            Path::new("/huge"),
            |_| {},
            move |_| {
                // Stands in for walking a folder with a million files.
                wait.recv().unwrap();
                built(Status::Watching)
            },
            move |start, built| {
                let installed = shared.lock().unwrap().finish(start, built);
                done.send(installed).unwrap();
            },
        );
        assert_eq!(report.status, Status::Pending);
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
        assert!(!relevant(".git/objects/ab/cdef", false));
        assert!(!relevant(".git/index.lock", false));
        assert!(relevant(".git/index", false), "a commit or checkout rewrites the index");
        assert!(relevant(".git/HEAD", false), "a branch switch");
        assert!(relevant(".git/refs/heads/main", false), "a commit");
        assert!(!relevant("src/orders.test.ts", false));
        assert!(relevant("src/billing", true), "a removed folder may hold sources");
        assert!(relevant("src/orders.v2", true), "folder names may have dots");
        assert!(!relevant("src/billing", false));
        assert!(!relevant("generated", true));
        std::fs::remove_dir_all(&root).unwrap();
    }
}

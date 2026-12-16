//! Watching the shown folder. When a file the engine reads changes, the page
//! hears `workspace-changed` with the folder and indexes it again, so edits by
//! people or agents show up without pressing anything.
//!
//! Only folders the engine would read are watched: ignored trees such as
//! `node_modules` or `target` cost Linux one inotify watch per folder and are
//! what runs a large project out of watches. Where the system still refuses,
//! the same folders are checked on a timer that backs off with the cost of a
//! check, slows down while marco is not the front app, and stops while every
//! window showing the folder is minimized or hidden.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use ignore::gitignore::Gitignore;
use notify::event::{CreateKind, ModifyKind};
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

/// Polling slows by this much while no window showing the folder is in front.
const BACKGROUND_SLOWDOWN: u32 = 3;

/// Modification times are this coarse on FAT and some network drives.
const MTIME_SLACK: Duration = Duration::from_secs(2);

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
    /// Setting up failed; changes show up on refresh, and Retry tries again.
    Off(String),
}

/// A finished watcher: what keeps it running, how it went, and for a polled
/// folder the gate that paces it.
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
    fn off(why: String) -> Self {
        Built { handle: None, status: Status::Off(why), gate: None, edited: false }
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

/// How hard a polled folder is checked, from the windows showing it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pace {
    /// Every window showing it is minimized or hidden.
    #[default]
    Paused,
    /// Visible, but marco is not in front.
    Slow,
    Fast,
}

/// What a window looks like to the user. Unknown counts as visible: a window
/// manager that never says otherwise must not stop updates.
#[derive(Clone, Copy)]
struct Seen {
    focused: bool,
    visible: bool,
}

impl Default for Seen {
    fn default() -> Self {
        Seen { focused: false, visible: true }
    }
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
    seen: HashMap<String, Seen>,
}

impl Watching {
    /// Whether a window still hears about changes to `root`, or soon will.
    pub fn contains(&self, root: &Path) -> bool {
        self.slots.get(root).is_some_and(|s| !matches!(s.status, Status::Off(_)))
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
        self.seen.remove(label);
        self.release();
        self.gates();
        old.filter(|r| !self.slots.contains_key(r))
    }
    /// A window gained or lost focus, or was minimized, hidden or shown.
    /// `None` leaves that part as it was.
    pub fn seen(&mut self, label: &str, focused: Option<bool>, visible: Option<bool>) {
        let seen = self.seen.entry(label.into()).or_default();
        if let Some(focused) = focused {
            seen.focused = focused;
        }
        if let Some(visible) = visible {
            seen.visible = visible;
        }
        self.gates();
    }
    fn pace(&self, root: &Path) -> Pace {
        let pace = |label: &String| match self.seen.get(label).copied().unwrap_or_default() {
            Seen { visible: false, .. } => Pace::Paused,
            Seen { focused: true, .. } => Pace::Fast,
            _ => Pace::Slow,
        };
        self.subscriptions.iter().filter(|(_, r)| *r == root).map(|(l, _)| pace(l)).max().unwrap_or_default()
    }
    fn gates(&self) {
        for (root, slot) in &self.slots {
            if let Some(gate) = &slot.gate {
                gate.set(self.pace(root));
            }
        }
    }
    fn release(&mut self) {
        let subscriptions = &self.subscriptions;
        self.slots.retain(|root, _| subscriptions.values().any(|r| r == root));
    }
    /// Records that `label` shows `root`. Never builds a watcher: it returns
    /// the one to build, for a folder nobody watches yet, or whose watcher
    /// failed, and none is being built for; plus the folder the window
    /// stopped showing if nobody else does.
    fn subscribe(&mut self, label: &str, root: &Path) -> (Option<PathBuf>, Option<Start>) {
        let old = self.subscriptions.insert(label.into(), root.to_path_buf());
        let mut start = None;
        let wanted = match self.slots.get(root) {
            None => true,
            Some(slot) => matches!(slot.status, Status::Off(_)) && !self.building.contains_key(root),
        };
        if wanted {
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
        // A watcher that lost its folder while it was built has already put a
        // poller in its place; the finished build must not cover it up.
        if self.slots.get(&start.root).is_some_and(|s| s.ticket == start.ticket && !matches!(s.status, Status::Pending)) {
            return false;
        }
        self.replace(&start.root, start.ticket, built)
    }
    /// Puts `built` in place of the watcher `ticket` made for `root`, if it is
    /// still there. A running watcher that ran out of system watches is
    /// replaced by a poller this way.
    fn replace(&mut self, root: &Path, ticket: u64, built: Built) -> bool {
        let seq = self.bump();
        match self.slots.get_mut(root) {
            Some(slot) if slot.ticket == ticket => {
                *slot = Slot { ticket, seq, status: built.status, gate: built.gate, _handle: built.handle };
                self.gates();
                true
            }
            _ => false,
        }
    }
    /// Subscribes `label` to `root`, building any new watcher on its own
    /// thread with `build` and handing it to `install`. Returns at once with
    /// the folder's status, so a folder with a million files never holds up
    /// the window or the locks taken here. A build that panics is installed
    /// as `Off`, so the folder is not left waiting on it.
    fn set_with(
        &mut self,
        label: &str,
        root: &Path,
        released: impl FnOnce(PathBuf),
        build: impl FnOnce(&Start) -> Built + Send + 'static,
        install: impl FnOnce(Start, Built) + Send + 'static,
    ) -> Report {
        let (old, start) = self.subscribe(label, root);
        if let Some(old) = old {
            released(old);
        }
        if let Some(start) = start {
            std::thread::spawn(move || {
                let built = catch_unwind(AssertUnwindSafe(|| build(&start))).unwrap_or_else(|_| Built::off("Live updates could not start".into()));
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
            move |start| build(b, start),
            move |start, built| {
                settle(
                    &c.state::<Mutex<Watching>>(),
                    start,
                    built,
                    |root| changed(&c, root),
                    |report| {
                        let _ = c.emit("watch-status", report);
                    },
                );
            },
        )
    }
}

/// Installs a finished build. If it is still wanted, the page hears its
/// status, and hears of a change if files changed while it was built, since
/// no watcher saw them. Whether it was installed.
fn settle(watching: &Mutex<Watching>, start: Start, built: Built, changed: impl FnOnce(&str), status: impl FnOnce(Report)) -> bool {
    let (root, edited) = (start.root.clone(), built.edited);
    let report = {
        let mut w = watching.lock().unwrap_or_else(|e| e.into_inner());
        if !w.finish(start, built) {
            return false;
        }
        w.report(&root)
    };
    let Some(report) = report else { return false };
    if edited {
        changed(&report.root);
    }
    status(report);
    true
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
/// and says so. A watcher that runs out of watches later, as folders are
/// added, or whose folder is moved or deleted, is swapped for the timer the
/// same way.
fn build(app: AppHandle, start: &Start) -> Built {
    let (root, ticket) = (start.root.clone(), start.ticket);
    let started = SystemTime::now();
    let name = root.to_string_lossy().into_owned();
    let (a, b) = (app.clone(), app.clone());
    let on_change = move || changed(&a, &name);
    let r = root.clone();
    let on_lost = move |e: notify::Error| {
        let built = fallback(b.clone(), &r, SystemTime::now(), why(&e));
        let report = {
            let state = b.state::<Mutex<Watching>>();
            let mut w = state.lock().unwrap_or_else(|e| e.into_inner());
            w.replace(&r, ticket, built).then(|| w.report(&r)).flatten()
        };
        if let Some(report) = report {
            changed(&b, &report.root);
            let _ = b.emit("watch-status", report);
        }
    };
    match native(&root, on_change, on_lost) {
        Ok(handle) => Built { edited: snapshot(&root, |_| {}).edited_since(started), ..Built::new(handle, Status::Watching) },
        Err(e) => fallback(app, &root, started, why(&e)),
    }
}

fn why(e: &notify::Error) -> String {
    if matches!(e.kind, ErrorKind::MaxFilesWatch) {
        "This folder has more folders than the system will watch (raising fs.inotify.max_user_watches fixes it)".into()
    } else {
        format!("Could not watch this folder: {e}")
    }
}

/// Checks `root` on a timer, noting whether anything changed since `started`.
fn fallback(app: AppHandle, root: &Path, started: SystemTime, why: String) -> Built {
    let checked = Instant::now();
    let first = snapshot(root, |_| {});
    let edited = first.edited_since(started);
    let name = root.to_string_lossy().into_owned();
    let (handle, gate) = poll(root, first, checked.elapsed(), move || changed(&app, &name));
    Built {
        handle: Some(Box::new(handle)),
        status: Status::Polling(format!(
            "{why}. Checking for changes every few seconds instead, less often while marco is in the background, \
             and not while its windows are minimized."
        )),
        gate: Some(gate),
        edited,
    }
}

fn changed(app: &AppHandle, root: &str) {
    app.state::<crate::windows::Projects>().get(&PathBuf::from(root)).invalidate();
    let _ = app.emit("workspace-changed", root);
}

/// Every non-ignored entry under `root` the engine's own walk would visit
/// (it skips hidden and ignored folders), then git's record of commits and
/// branches and its exclude file. `each` gets the path and whether it is a
/// folder.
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
    let info = git.join("info");
    if info.is_dir() {
        each(&info, true);
        each(&info.join("exclude"), false);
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

/// Files that change what the walk skips.
fn ignore_file(root: &Path, path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == ".gitignore" || n == ".ignore") || relative(root, path).is_some_and(|r| r == ".git/info/exclude")
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    Some(path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/"))
}

/// The folders watched one by one, kept in step with the tree.
struct Folders {
    root: PathBuf,
    watched: BTreeSet<PathBuf>,
}

/// A walk can miss a folder made while it ran; walking again until nothing
/// is new catches it, within reason.
const PASSES: usize = 4;

impl Folders {
    /// Watches folders that appeared and drops the ones that are gone or now
    /// ignored. How many it added or dropped. A folder deleted or unreadable
    /// meanwhile is skipped; running out of system watches stops it, and so
    /// does a root that was moved, deleted or can't be watched.
    fn reconcile(&mut self, mut add: impl FnMut(&Path) -> notify::Result<()>, mut drop: impl FnMut(&Path)) -> notify::Result<usize> {
        let mut moved = 0;
        for _ in 0..PASSES {
            if !self.root.is_dir() {
                let lost = std::io::Error::new(std::io::ErrorKind::NotFound, "the folder was moved or deleted");
                return Err(notify::Error::io(lost));
            }
            let mut want = BTreeSet::new();
            walk(&self.root, |p, dir| {
                if dir {
                    want.insert(p.to_path_buf());
                }
            });
            let mut pass = 0;
            for gone in self.watched.difference(&want) {
                drop(gone);
                pass += 1;
            }
            self.watched.retain(|p| want.contains(p));
            for dir in want {
                if self.watched.contains(&dir) {
                    continue;
                }
                match add(&dir) {
                    Ok(()) => {
                        self.watched.insert(dir);
                        pass += 1;
                    }
                    Err(e) if matches!(e.kind, ErrorKind::MaxFilesWatch) || dir == self.root => return Err(e),
                    // Gone, or not ours to read: nothing to watch there.
                    Err(_) => {}
                }
            }
            moved += pass;
            if pass == 0 {
                break;
            }
        }
        Ok(moved)
    }
    /// Drops the watches on folders under a path removed or renamed away,
    /// with `drop`: a deleted folder's watch is already gone, but a renamed
    /// one still holds a system watch. A folder made again at the same path
    /// is watched anew. Whether any were dropped.
    fn forget(&mut self, gone: &[PathBuf], mut drop: impl FnMut(&Path)) -> bool {
        let mut stale = Vec::new();
        for g in gone {
            // Paths sort by component, so a folder and everything under it
            // are one run of the set: a branch switch that deletes thousands
            // of files costs a lookup each, not a pass over every watch.
            let under = self.watched.range::<Path, _>((Bound::Included(g.as_path()), Bound::Unbounded));
            stale.extend(under.take_while(|w| w.starts_with(g)).cloned());
        }
        let mut forgot = false;
        for w in stale {
            if self.watched.remove(&w) {
                drop(&w);
                forgot = true;
            }
        }
        forgot
    }
}

/// What a burst of events asks of the debounce thread.
#[derive(Default)]
struct Batch {
    /// A file the engine reads changed.
    relevant: bool,
    /// A folder was made or renamed into place.
    made: bool,
    /// Paths removed or renamed away; their watches are gone.
    gone: Vec<PathBuf>,
    /// An ignore file changed, so the walk does too.
    ignores: bool,
    /// The system lost events and everything must be looked at again.
    rescan: bool,
}

impl Batch {
    fn merge(&mut self, other: Batch) {
        self.relevant |= other.relevant;
        self.made |= other.made;
        self.gone.extend(other.gone);
        self.ignores |= other.ignores;
        self.rescan |= other.rescan;
    }
    fn any(&self) -> bool {
        self.relevant || self.made || !self.gone.is_empty() || self.ignores || self.rescan
    }
}

/// Reads one event, on notify's thread: nothing here may wait on a lock.
fn classify(root: &Path, ignores: &mut Ignores, event: &Event, per_folder: bool) -> Batch {
    if event.need_rescan() {
        return Batch { rescan: true, ..Batch::default() };
    }
    if event.kind.is_access() {
        return Batch::default();
    }
    // A folder removed or renamed takes its files with it.
    let moved = matches!(event.kind, EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)));
    let mut batch = Batch {
        relevant: event.paths.iter().any(|p| ignores.relevant(p, moved)),
        ignores: event.paths.iter().any(|p| ignore_file(root, p)),
        ..Batch::default()
    };
    if !per_folder {
        return batch;
    }
    // Only a folder the walk would enter needs a watch; a new hidden or
    // ignored folder, or a file saved by renaming, needs nothing.
    let worth = |p: &Path, ignores: &mut Ignores| {
        let hidden = p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.') || n == "node_modules");
        !hidden && p.is_dir() && !ignores.ignored(p, true)
    };
    let created =
        matches!(event.kind, EventKind::Create(CreateKind::Folder | CreateKind::Any)) || matches!(event.kind, EventKind::Modify(ModifyKind::Name(_)));
    batch.made = created && event.paths.iter().any(|p| worth(p, ignores));
    if moved {
        batch.gone = event.paths.clone();
    }
    batch
}

/// The system's watcher and, on Linux, the folders it watches one by one.
struct Native {
    watcher: RecommendedWatcher,
    folders: Option<Folders>,
}

impl Native {
    fn reconcile(&mut self) -> notify::Result<usize> {
        let Some(folders) = &mut self.folders else { return Ok(0) };
        let watcher = std::cell::RefCell::new(&mut self.watcher);
        folders.reconcile(
            |dir| watcher.borrow_mut().watch(dir, RecursiveMode::NonRecursive),
            |dir| {
                let _ = watcher.borrow_mut().unwatch(dir);
            },
        )
    }
    /// Brings the watched folders in step after `batch`. Whether the folders
    /// changed in a way the engine may see.
    fn update(&mut self, batch: &Batch) -> notify::Result<bool> {
        let Some(folders) = &mut self.folders else { return Ok(false) };
        // Lost events could hide anything: start every watch again.
        let everything = [folders.root.clone()];
        let gone = if batch.rescan { &everything[..] } else { &batch.gone };
        let watcher = &mut self.watcher;
        let forgot = folders.forget(gone, |dir| {
            let _ = watcher.unwatch(dir);
        });
        if !(forgot || batch.rescan || batch.made || batch.ignores) {
            return Ok(false);
        }
        Ok(self.reconcile()? > 0)
    }
}

/// Watches `root` with the system's notifications. `on_change` runs after
/// each burst of changes worth an index; `on_lost` once, if the system runs
/// out of watches as folders are added or the root itself is moved, deleted
/// or can't be watched, after which this watcher stops.
fn native(
    root: &Path,
    on_change: impl Fn() + Send + 'static,
    on_lost: impl FnOnce(notify::Error) + Send + 'static,
) -> notify::Result<Arc<Mutex<Native>>> {
    let (tx, rx) = mpsc::channel::<Batch>();
    let mut ignores = Ignores::new(root);
    let r = root.to_path_buf();
    let watcher = RecommendedWatcher::new(
        move |res: notify::Result<Event>| {
            let Ok(event) = res else { return };
            let batch = classify(&r, &mut ignores, &event, PER_FOLDER);
            if batch.any() {
                let _ = tx.send(batch);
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
    let name = root.display().to_string();
    std::thread::spawn(move || {
        while let Ok(mut batch) = rx.recv() {
            let start = Instant::now();
            loop {
                let left = MAX_WAIT.saturating_sub(start.elapsed());
                if left.is_zero() {
                    break;
                }
                match rx.recv_timeout(QUIET.min(left)) {
                    Ok(more) => batch.merge(more),
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            let mut reindex = batch.relevant || batch.ignores || batch.rescan;
            if PER_FOLDER {
                let Some(native) = weak.upgrade() else { return };
                let updated = native.lock().unwrap_or_else(|e| e.into_inner()).update(&batch);
                match updated {
                    Ok(moved) => reindex |= moved,
                    // Only running out of watches or losing the root fails a
                    // reconcile; either way, polling takes over.
                    Err(e) => {
                        eprintln!("Live updates for {name} fall back to polling: {e}");
                        drop(native);
                        on_lost(e);
                        return;
                    }
                }
            }
            if reindex {
                on_change();
            }
        }
    });
    Ok(native)
}

/// A file worth polling: its size and modification time, and for git's tiny
/// ref files their contents, since a commit can keep both the same on a
/// filesystem with coarse times.
#[derive(Clone, Debug, PartialEq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    contents: Option<Vec<u8>>,
}

/// The state of every file worth polling, and the newest modification time
/// seen on them or their folders: a delete or rename shows only on the folder.
#[derive(Debug, Default)]
struct Snapshot {
    files: BTreeMap<PathBuf, Stamp>,
    newest: Option<SystemTime>,
}

impl Snapshot {
    /// Whether anything changed at or after `started`, give or take the
    /// coarsest modification times.
    fn edited_since(&self, started: SystemTime) -> bool {
        let since = started.checked_sub(MTIME_SLACK).unwrap_or(started);
        self.newest.is_some_and(|m| m >= since)
    }
}

/// Reads the state of every file worth polling. `visit` sees each entry the
/// walk reaches; ignored folders are never entered.
fn snapshot(root: &Path, mut visit: impl FnMut(&Path)) -> Snapshot {
    let mut s = Snapshot::default();
    walk(root, |path, dir| {
        visit(path);
        let Some(rel) = relative(root, path) else { return };
        let git = git_state(&rel);
        let wanted = dir || git || ignore_file(root, path) || marco_engine::reads(&rel);
        let Some(meta) = wanted.then(|| std::fs::metadata(path).ok()).flatten() else { return };
        let modified = meta.modified().ok();
        s.newest = s.newest.max(modified);
        if !dir {
            let contents = (git && rel != ".git/index").then(|| std::fs::read(path).ok()).flatten();
            s.files.insert(path.to_path_buf(), Stamp { len: meta.len(), modified, contents });
        }
    });
    s
}

/// The wait before the next check: ten times what the last one cost, within
/// [`MIN_POLL`, `MAX_POLL`], so a huge folder is not walked back to back.
fn interval(cost: Duration) -> Duration {
    (cost * 10).clamp(MIN_POLL, MAX_POLL)
}

/// Paces a poller by the windows showing its folder, and wakes it at once
/// when one comes to the front or back into view.
#[derive(Default)]
pub struct Gate {
    state: Mutex<GateState>,
    wake: Condvar,
}

#[derive(Default)]
struct GateState {
    pace: Pace,
    kick: bool,
    stopped: bool,
}

impl Gate {
    pub fn set(&self, pace: Pace) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if pace > s.pace {
            s.kick = true;
        }
        s.pace = pace;
        self.wake.notify_all();
    }
    fn stop(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
        self.wake.notify_all();
    }
    /// Waits `wait`, or longer in the background, and on for as long as the
    /// folder is out of sight. True to check now, false to stop.
    fn next(&self, wait: Duration) -> bool {
        let started = Instant::now();
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if s.stopped {
                return false;
            }
            if s.kick {
                s.kick = false;
                return true;
            }
            s = match paced(s.pace, wait) {
                None => self.wake.wait(s).unwrap_or_else(|e| e.into_inner()),
                Some(wait) => {
                    let left = wait.saturating_sub(started.elapsed());
                    if left.is_zero() {
                        return true;
                    }
                    self.wake.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0
                }
            };
        }
    }
}

/// How long to wait at `pace` when the cost of a walk asks for `wait`; none
/// at all while out of sight.
fn paced(pace: Pace, wait: Duration) -> Option<Duration> {
    match pace {
        Pace::Paused => None,
        Pace::Slow => Some((wait * BACKGROUND_SLOWDOWN).min(MAX_POLL.max(wait))),
        Pace::Fast => Some(wait),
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
/// `cost`, calling `on_change` like the native watcher does.
fn poll(root: &Path, first: Snapshot, cost: Duration, on_change: impl Fn() + Send + 'static) -> (Polling, Arc<Gate>) {
    let gate = Arc::new(Gate::default());
    let (g, root) = (gate.clone(), root.to_path_buf());
    std::thread::spawn(move || {
        let mut last = first.files;
        run(&g, cost, interval, || {
            let started = Instant::now();
            let now = snapshot(&root, |_| {}).files;
            if now != last {
                last = now;
                on_change();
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
        let mut ignores = Ignores::new(&root);
        let made = Event::new(EventKind::Create(CreateKind::Folder)).add_path(root.join("src/billing"));
        assert!(classify(&root, &mut ignores, &made, true).made);
        let file = Event::new(EventKind::Create(CreateKind::File)).add_path(root.join("src/a.ts"));
        assert!(!classify(&root, &mut ignores, &file, true).made);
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
        let edit = Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join(".gitignore"));
        assert!(classify(&root, &mut Ignores::new(&root), &edit, true).ignores);
        let (added, dropped) = diff(&mut f);
        assert_eq!(rel(&root, &dropped), ["web"].map(String::from).into());
        assert!(rel(&root, &added).contains("target/debug/deps"), "{added:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The real watcher on `root`: each burst it would index on arrives on the receiver.
    #[cfg(target_os = "linux")]
    fn live(root: &Path) -> (Arc<Mutex<Native>>, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let n = native(
            root,
            move || {
                let _ = tx.send(());
            },
            |e| panic!("out of watches: {e}"),
        )
        .unwrap();
        (n, rx)
    }

    /// Waits until the watcher has gone quiet.
    #[cfg(target_os = "linux")]
    fn quiet(rx: &mpsc::Receiver<()>) {
        while rx.recv_timeout(Duration::from_millis(1500)).is_ok() {}
    }

    /// Whether writing `file` reaches the page, through the real events,
    /// debounce and reconcile.
    #[cfg(target_os = "linux")]
    fn heard(rx: &mpsc::Receiver<()>, file: &Path) -> bool {
        quiet(rx);
        std::fs::write(file, "export const b = 1;\n").unwrap();
        rx.recv_timeout(Duration::from_secs(3)).is_ok()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn inotify_watches_only_folders_worth_reading() {
        let root = project("inotify");
        let (native, rx) = live(&root);
        quiet(&rx);
        std::fs::write(root.join("node_modules/left-pad/lib/index.js"), "y").unwrap();
        std::fs::write(root.join("target/debug/deps/a.rs"), "y").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(1500)).is_err(), "ignored folders are not watched");
        std::fs::create_dir_all(root.join(".cache/x")).unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(1500)).is_err(), "a hidden folder is not indexed");
        std::fs::create_dir_all(root.join("src/billing/api")).unwrap();
        assert!(heard(&rx, &root.join("src/billing/api/b.ts")), "a new folder is watched");
        drop(native);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_replaced_at_the_same_path_is_watched_again() {
        let root = project("replaced");
        let (native, rx) = live(&root);
        quiet(&rx);
        // Before the debounce runs, as a branch switch or a code generator does it.
        std::fs::remove_dir_all(root.join("src/orders")).unwrap();
        std::fs::create_dir_all(root.join("src/orders/api")).unwrap();
        assert!(heard(&rx, &root.join("src/orders/api/a.ts")));
        assert!(heard(&rx, &root.join("src/orders/b.ts")));
        std::fs::rename(root.join("src"), root.join("src-old")).unwrap();
        assert!(heard(&rx, &root.join("src-old/orders/c.ts")), "watched under its new name");
        std::fs::rename(root.join("src-old"), root.join("src")).unwrap();
        assert!(heard(&rx, &root.join("src/orders/api/d.ts")), "and again once back");
        drop(native);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn losing_events_rewatches_every_folder() {
        let root = project("rescan");
        let watcher = RecommendedWatcher::new(|_: notify::Result<Event>| {}, Config::default()).unwrap();
        let mut native = Native { watcher, folders: Some(Folders { root: root.clone(), watched: BTreeSet::new() }) };
        native.reconcile().unwrap();
        let count = native.folders.as_ref().unwrap().watched.len();
        assert!(native.update(&Batch { rescan: true, ..Batch::default() }).unwrap());
        assert_eq!(native.folders.as_ref().unwrap().watched.len(), count);
        assert!(!native.update(&Batch { relevant: true, ..Batch::default() }).unwrap(), "an edit leaves the folders alone");
        drop(native);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_folder_the_system_stopped_watching_is_watched_again() {
        let root = project("forget");
        let (mut f, _) = folders(&root);
        assert!(!f.forget(&[root.join("src/orders/orders.ts")], |_| panic!("a file had no watch")));
        let mut unwatched = BTreeSet::new();
        assert!(f.forget(&[root.join("src")], |d| {
            unwatched.insert(d.to_path_buf());
        }));
        assert_eq!(rel(&root, &unwatched), ["src", "src/orders"].map(String::from).into(), "a renamed folder's watch is released");
        let (added, dropped) = diff(&mut f);
        assert_eq!(rel(&root, &added), ["src", "src/orders"].map(String::from).into());
        assert!(dropped.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn forgetting_a_folder_drops_only_what_is_under_it() {
        let names = ["/r", "/r/src", "/r/src/a", "/r/src/a/b", "/r/src-old", "/r/src.d", "/r/srcs", "/r/web"];
        let mut f = Folders { root: "/r".into(), watched: names.iter().map(PathBuf::from).collect() };
        // A branch switch: thousands of files gone, most of them never watched.
        let mut gone: Vec<PathBuf> = (0..20_000).map(|i| PathBuf::from(format!("/r/web/f{i}.ts"))).collect();
        gone.push("/r/src".into());
        let mut dropped = Vec::new();
        assert!(f.forget(&gone, |d| dropped.push(d.to_path_buf())));
        assert_eq!(dropped, ["/r/src", "/r/src/a", "/r/src/a/b"].map(PathBuf::from));
        assert_eq!(f.watched, ["/r", "/r/src-old", "/r/src.d", "/r/srcs", "/r/web"].iter().map(PathBuf::from).collect());
    }

    #[test]
    fn a_root_that_is_gone_or_cannot_be_watched_stops_the_reconcile() {
        let root = project("lost");
        let mut f = Folders { root: root.clone(), watched: BTreeSet::new() };
        let refused = f.reconcile(|d| if d == root { Err(notify::Error::io(std::io::ErrorKind::PermissionDenied.into())) } else { Ok(()) }, |_| {});
        assert!(refused.is_err(), "an unwatched root is not reported as watched");
        let (mut f, _) = folders(&root);
        std::fs::remove_dir_all(&root).unwrap();
        assert!(f.reconcile(|_| Ok(()), |_| {}).is_err(), "a root moved away is no longer watched");
    }

    #[test]
    fn a_poller_put_in_while_the_watcher_was_built_is_kept() {
        let mut w = Watching::default();
        let (_, start) = w.subscribe("a", Path::new("/a"));
        let start = start.unwrap();
        // The system ran out of watches before the build finished.
        assert!(w.replace(Path::new("/a"), start.ticket, built(Status::Polling("full".into()))));
        assert!(!w.finish(start, built(Status::Watching)), "the dead watcher is not installed");
        assert_eq!(w.status(Path::new("/a")), Some(Status::Polling("full".into())));
        assert!(w.building.is_empty());
    }

    /// Moving the project folder while it is open.
    #[cfg(target_os = "linux")]
    #[test]
    fn moving_the_root_hands_over_to_polling() {
        let root = project("moved");
        let away = root.with_extension("away");
        let _ = std::fs::remove_dir_all(&away);
        let (tx, lost) = mpsc::channel();
        let native = native(&root, || {}, move |e| tx.send(e.to_string()).unwrap()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::rename(&root, &away).unwrap();
        let why = lost.recv_timeout(Duration::from_secs(5)).expect("the watcher noticed its folder left");
        assert!(why.contains("moved or deleted"), "{why}");
        drop(native);
        std::fs::remove_dir_all(&away).unwrap();
    }

    #[test]
    fn a_folder_made_while_the_walk_runs_is_watched() {
        let root = project("race");
        let mut f = Folders { root: root.clone(), watched: BTreeSet::new() };
        let late = root.join("src/late");
        f.reconcile(
            |d| {
                if d == root.join("src") {
                    std::fs::create_dir_all(&late).unwrap();
                }
                Ok(())
            },
            |_| {},
        )
        .unwrap();
        assert!(f.watched.contains(&late));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_unreadable_folder_is_skipped_and_running_out_of_watches_stops() {
        let root = project("errors");
        let mut f = Folders { root: root.clone(), watched: BTreeSet::new() };
        let denied = root.join("src");
        f.reconcile(|d| if d == denied { Err(notify::Error::io(std::io::ErrorKind::PermissionDenied.into())) } else { Ok(()) }, |_| {}).unwrap();
        assert!(!f.watched.contains(&denied));
        assert!(f.watched.contains(&root.join("src/orders")), "folders after it are still watched");
        let mut f = Folders { root: root.clone(), watched: BTreeSet::new() };
        let full = f.reconcile(|_| Err(notify::Error::new(ErrorKind::MaxFilesWatch)), |_| {});
        assert!(matches!(full, Err(e) if matches!(e.kind, ErrorKind::MaxFilesWatch)));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_folder_changes_and_ignore_files_rewalk() {
        let root = project("classify");
        let mut ignores = Ignores::new(&root);
        let mut read = |kind: EventKind, paths: &[&str]| {
            let event = paths.iter().fold(Event::new(kind), |e, p| e.add_path(root.join(p)));
            classify(&root, &mut ignores, &event, true)
        };
        std::fs::create_dir_all(root.join("src/billing")).unwrap();
        assert!(read(EventKind::Create(CreateKind::Folder), &["src/billing"]).made);
        std::fs::create_dir_all(root.join(".cache")).unwrap();
        let hidden = read(EventKind::Create(CreateKind::Folder), &[".cache"]);
        assert!(!hidden.made && !hidden.relevant, "a hidden folder is neither watched nor indexed");
        // An editor saving by renaming a temporary file over the original.
        let save = read(EventKind::Modify(ModifyKind::Name(notify::event::RenameMode::Both)), &["src/orders/.orders.ts.swp", "src/orders/orders.ts"]);
        assert!(!save.made && save.relevant);
        let (mut f, _) = folders(&root);
        assert!(!f.forget(&save.gone, |_| {}), "a file rename drops no watch");
        for file in [".gitignore", "web/.ignore", ".git/info/exclude"] {
            assert!(read(EventKind::Modify(ModifyKind::Any), &[file]).ignores, "{file}");
        }
        let lost = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert!(classify(&root, &mut Ignores::new(&root), &lost, true).rescan);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Sets the modification time of a file or folder. Windows needs write-attribute
    /// access for this, and a folder opens only with backup semantics.
    fn set_mtime(p: &Path, t: SystemTime) {
        let mut open = std::fs::OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            open.access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        #[cfg(not(windows))]
        open.read(true);
        open.open(p).unwrap().set_modified(t).unwrap();
    }

    /// Sets every modification time under `root` an hour back.
    fn age(root: &Path) {
        let past = SystemTime::now() - Duration::from_secs(3600);
        let mut stack = vec![root.to_path_buf()];
        while let Some(p) = stack.pop() {
            if p.is_dir() {
                stack.extend(std::fs::read_dir(&p).unwrap().flatten().map(|e| e.path()));
            }
            set_mtime(&p, past);
        }
    }

    #[test]
    fn the_catch_up_and_the_poller_see_deletes_and_renames() {
        let root = project("deletes");
        std::fs::write(root.join("src/orders/old.ts"), "x").unwrap();
        age(&root);
        let started = SystemTime::now();
        let before = snapshot(&root, |_| {});
        assert!(!before.edited_since(started));
        std::fs::remove_file(root.join("src/orders/old.ts")).unwrap();
        let after = snapshot(&root, |_| {});
        assert!(after.edited_since(started), "a delete shows on its folder");
        assert_ne!(after.files, before.files);
        age(&root);
        std::fs::rename(root.join("src/orders/orders.ts"), root.join("src/orders/renamed.ts")).unwrap();
        let renamed = snapshot(&root, |_| {});
        assert!(renamed.edited_since(started), "a rename keeps the file's time but not its folder's");
        assert_ne!(renamed.files, after.files);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_commit_that_keeps_the_ref_size_and_time_is_still_seen() {
        let root = project("coarse");
        let main = root.join(".git/refs/heads/main");
        let when = std::fs::metadata(&main).unwrap().modified().unwrap();
        let before = snapshot(&root, |_| {}).files;
        std::fs::write(&main, "2222\n").unwrap();
        set_mtime(&main, when);
        assert_ne!(snapshot(&root, |_| {}).files, before);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_poller_sees_an_edit_a_commit_and_a_branch_switch() {
        let root = project("poll");
        let mut last = snapshot(&root, |_| {}).files;
        let mut step = |what: &str, change: &dyn Fn()| {
            change();
            let now = snapshot(&root, |_| {}).files;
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
        assert_eq!(snapshot(&root, |_| {}).files, last);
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
        assert!(files.files.contains_key(&root.join("src/orders/orders.ts")));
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
    fn polling_slows_in_the_background_pauses_out_of_sight_and_checks_at_once_on_focus() {
        // Out of sight, even short waits never check; coming into view checks at once.
        let gate = Arc::new(Gate::default());
        let (tx, checks) = mpsc::channel();
        let g = gate.clone();
        let paused = std::thread::spawn(move || {
            run(
                &g,
                Duration::ZERO,
                |_| Duration::from_millis(5),
                || {
                    let _ = tx.send(());
                    Duration::ZERO
                },
            )
        });
        assert!(checks.recv_timeout(Duration::from_millis(150)).is_err(), "checked while out of sight");
        gate.set(Pace::Slow);
        assert!(checks.recv_timeout(Duration::from_secs(2)).is_ok());
        gate.stop();
        paused.join().unwrap();

        // With long waits, coming to the front checks without waiting them out.
        let gate = Arc::new(Gate::default());
        gate.set(Pace::Fast);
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
        assert!(checks.recv_timeout(Duration::from_secs(2)).is_ok(), "the first look");
        assert!(checks.recv_timeout(Duration::from_millis(100)).is_err(), "then the wait");
        gate.set(Pace::Slow);
        assert!(checks.recv_timeout(Duration::from_millis(100)).is_err(), "losing focus does not check");
        gate.set(Pace::Fast);
        assert!(checks.recv_timeout(Duration::from_secs(2)).is_ok(), "regaining it does, at once");
        assert!(checks.recv_timeout(Duration::from_millis(100)).is_err());
        drop(Polling(gate));
        slow.join().unwrap();
    }

    #[test]
    fn background_polling_is_slower_within_the_cap() {
        let s = Duration::from_secs;
        assert_eq!(paced(Pace::Fast, s(4)), Some(s(4)));
        assert_eq!(paced(Pace::Slow, s(4)), Some(s(12)));
        assert_eq!(paced(Pace::Slow, s(30)), Some(MAX_POLL));
        assert_eq!(paced(Pace::Slow, MAX_POLL), Some(MAX_POLL));
        assert_eq!(paced(Pace::Paused, s(4)), None);
    }

    #[test]
    fn a_folder_is_polled_by_what_its_windows_show() {
        let mut w = Watching::default();
        let gate = Arc::new(Gate::default());
        let (_, start) = w.subscribe("main", Path::new("/a"));
        w.subscribe("project-1", Path::new("/a"));
        w.subscribe("project-2", Path::new("/b"));
        assert!(w.finish(start.unwrap(), Built { gate: Some(gate.clone()), ..built(Status::Polling("slow".into())) }));
        let pace = || gate.state.lock().unwrap().pace;
        assert_eq!(pace(), Pace::Slow, "a window nobody has described counts as visible");
        w.seen("main", Some(true), Some(true));
        assert_eq!(pace(), Pace::Fast);
        w.seen("main", Some(false), None);
        w.seen("project-2", Some(true), Some(true));
        assert_eq!(pace(), Pace::Slow, "beside another app or window, still polled");
        w.seen("main", None, Some(false));
        assert_eq!(pace(), Pace::Slow, "one window on it is still in view");
        w.seen("project-1", None, Some(false));
        assert_eq!(pace(), Pace::Paused);
        w.seen("project-1", Some(true), Some(true));
        assert_eq!(pace(), Pace::Fast);
        w.remove("project-1");
        assert_eq!(pace(), Pace::Paused, "the window left is minimized");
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
        age(&root);
        let started = SystemTime::now();
        assert!(!snapshot(&root, |_| {}).edited_since(started));
        std::fs::write(root.join("src/orders/orders.ts"), "export const a = 3;\n").unwrap();
        let edited = snapshot(&root, |_| {}).edited_since(started);
        assert!(edited);

        let watching = Mutex::new(Watching::default());
        let (_, start) = watching.lock().unwrap().subscribe("a", &root);
        let (mut changes, mut reports) = (Vec::new(), Vec::new());
        let first = Built { edited, ..built(Status::Watching) };
        assert!(settle(&watching, start.unwrap(), first, |r| changes.push(r.to_string()), |r| reports.push(r)));
        assert_eq!(changes, [root.to_string_lossy()], "one index for the missed edit");
        assert_eq!(reports.len(), 1, "one status");
        assert_eq!(reports[0].status, Status::Watching);

        // Nothing edited: the status alone. Nobody waiting: nothing at all.
        let (_, start) = watching.lock().unwrap().subscribe("b", Path::new("/quiet"));
        let (mut changes, mut reports) = (Vec::new(), Vec::new());
        assert!(settle(&watching, start.unwrap(), built(Status::Watching), |r| changes.push(r.to_string()), |r| reports.push(r)));
        assert!(changes.is_empty() && reports.len() == 1);
        let (_, stale) = watching.lock().unwrap().subscribe("c", Path::new("/elsewhere"));
        watching.lock().unwrap().remove("c");
        let edited = Built { edited: true, ..built(Status::Watching) };
        assert!(!settle(&watching, stale.unwrap(), edited, |_| panic!("indexed"), |_| panic!("reported")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_build_that_panics_can_be_retried() {
        let watching = Arc::new(Mutex::new(Watching::default()));
        let (done, finished) = mpsc::channel();
        let shared = watching.clone();
        watching.lock().unwrap().set_with(
            "main",
            Path::new("/a"),
            |_| {},
            |_| panic!("the walk failed"),
            move |start, built| done.send(shared.lock().unwrap().finish(start, built)).unwrap(),
        );
        assert!(finished.recv_timeout(Duration::from_secs(5)).unwrap());
        let mut w = watching.lock().unwrap();
        assert!(matches!(w.status(Path::new("/a")), Some(Status::Off(_))));
        assert!(!w.contains(Path::new("/a")));
        assert!(w.subscribe("main", Path::new("/a")).1.is_some(), "Retry builds again");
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

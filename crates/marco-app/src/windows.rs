//! Window identity owns navigation; canonical project identity owns analysis.
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

/// A window the user closes leaves the saved session only if no other window closes within
/// this long: closing every window at once (the taskbar's "Close all windows", logging off)
/// is quitting, and should reopen them all.
pub const GRACE: Duration = Duration::from_secs(2);

/// What to do with the session file after a window is destroyed.
#[derive(Debug, PartialEq)]
pub enum Save {
    /// Nothing changed: the window stays in the saved session.
    Keep,
    /// The window leaves the session once [`GRACE`] passes; call [`Windows::expire`] then.
    Later,
}

#[derive(Default)]
pub struct Window {
    pub root: Option<PathBuf>,
    pub request: u64,
}
#[derive(Default)]
pub struct Windows {
    pub windows: BTreeMap<String, Window>,
    pub closed: Vec<Option<PathBuf>>,
    pub next: u64,
    pub exiting: bool,
    /// Windows the user asked to close, until they are destroyed.
    closing: BTreeSet<String>,
    /// Destroyed windows still in the saved session: torn down by the app quitting (Dock Quit,
    /// logout, Windows Exit), or the last window, whose close is quitting.
    kept: BTreeMap<String, Option<PathBuf>>,
    /// Windows the user closed, still saved until [`GRACE`] passes.
    leaving: BTreeMap<String, (Option<PathBuf>, Instant)>,
}
impl Windows {
    pub fn begin(&mut self, label: &str, root: PathBuf) -> Result<u64, String> {
        let w = self.windows.get_mut(label).ok_or("window is closed")?;
        w.request += 1;
        let _ = root;
        Ok(w.request)
    }
    pub fn commit(&mut self, label: &str, request: u64, root: PathBuf) -> bool {
        if !self.current(label, request) {
            return false;
        }
        self.windows.get_mut(label).unwrap().root = Some(root);
        true
    }
    pub fn current(&self, label: &str, request: u64) -> bool {
        self.windows.get(label).is_some_and(|w| w.request == request)
    }
    pub fn close(&mut self, label: &str) {
        if let Some(w) = self.windows.remove(label) {
            self.closed.push(w.root);
        }
    }

    /// The user asked to close a window (its close button, Cmd/Ctrl+W). Only such a close can
    /// take a window out of the saved session; one torn down by quitting cannot.
    pub fn close_requested(&mut self, label: &str) {
        if !self.exiting {
            self.closing.insert(label.into());
        }
    }

    /// A window is gone. Every other change was written through when it happened, so a quit by
    /// any route (one that never reaches [`Windows::exiting`] included) finds the session on disk.
    pub fn destroyed(&mut self, label: &str, now: Instant) -> Save {
        let root = self.windows.get(label).map(|w| w.root.clone());
        self.close(label);
        let Some(root) = root else { return Save::Keep };
        let asked = self.closing.remove(label);
        if self.exiting || !asked || self.windows.is_empty() {
            self.kept.insert(label.into(), root);
            return Save::Keep;
        }
        self.leaving.insert(label.into(), (root, now));
        Save::Later
    }

    /// Let go of windows closed at least [`GRACE`] ago, unless another closed since: a burst of
    /// closes is quitting. Whether the session changed.
    pub fn expire(&mut self, now: Instant) -> bool {
        if self.exiting || self.leaving.is_empty() || self.leaving.values().any(|(_, at)| now.duration_since(*at) < GRACE) {
            return false;
        }
        self.leaving.clear();
        // A deliberate close went through: the app is not quitting, so windows
        // torn down without a close earlier are gone for good.
        self.kept.clear();
        true
    }

    /// A new window opened, so the app is not quitting: windows torn down
    /// without a close earlier are gone for good.
    pub fn opened(&mut self) {
        if !self.exiting {
            self.kept.clear();
        }
    }

    /// The windows to reopen: live ones, ones torn down by quitting, and ones closed too
    /// recently to tell a single close from quitting. In the order they were opened.
    pub fn session(&self) -> Vec<Option<PathBuf>> {
        let mut all: BTreeMap<(u64, &str), Option<PathBuf>> = BTreeMap::new();
        let order = |label: &str| label.strip_prefix("project-").and_then(|n| n.parse().ok()).unwrap_or(0);
        for (label, w) in &self.windows {
            all.insert((order(label), label), w.root.clone());
        }
        for (label, root) in self.kept.iter().chain(self.leaving.iter().map(|(l, (r, _))| (l, r))) {
            all.insert((order(label), label), root.clone());
        }
        all.into_values().collect()
    }
}
#[derive(Default)]
struct Entry {
    running: bool,
    generation: u64,
    result: Option<Result<Value, String>>,
    completion: u64,
}
#[derive(Default)]
pub struct Project {
    state: Mutex<Entry>,
    ready: Condvar,
}
impl Project {
    pub fn invalidate(&self) {
        let mut s = self.state.lock().unwrap();
        s.generation += 1;
        s.result = None;
    }
    pub fn ready(&self) -> bool {
        self.state.lock().unwrap().result.as_ref().is_some_and(Result::is_ok)
    }
    pub fn index(&self, force: bool, build: impl Fn() -> Result<Value, String>) -> Result<Value, String> {
        let mut force = force;
        loop {
            let mut s = self.state.lock().unwrap();
            if s.running {
                let completion = s.completion;
                while s.running && s.completion == completion {
                    s = self.ready.wait(s).unwrap();
                }
                if s.completion != completion
                    && let Some(result) = &s.result
                {
                    return result.clone();
                }
                // A joined run already satisfies a manual refresh too.
                force = false;
            }
            if !force && let Some(Ok(result)) = &s.result {
                return Ok(result.clone());
            }
            let generation = s.generation;
            s.running = true;
            drop(s);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&build)).unwrap_or_else(|_| Err("Indexer panicked; retry".into()));
            let mut s = self.state.lock().unwrap();
            s.running = false;
            let changed = s.generation != generation;
            if !changed {
                s.result = Some(result.clone());
                s.completion += 1;
            }
            self.ready.notify_all();
            if !changed {
                return result;
            }
            // Edits during a run need a fresh generation for every subscriber.
            force = false;
        }
    }
}
#[derive(Default)]
pub struct Projects(pub Mutex<BTreeMap<PathBuf, Arc<Project>>>);
impl Projects {
    pub fn roots(&self) -> Vec<PathBuf> {
        self.0.lock().unwrap().iter().filter(|(_, p)| p.ready()).map(|(r, _)| r.clone()).collect()
    }
    pub fn prune(&self, active: &[PathBuf]) {
        let mut projects = self.0.lock().unwrap();
        while projects.len() > 8 {
            let victim = projects.iter().find(|(r, p)| !active.contains(r) && Arc::strong_count(p) == 1).map(|(r, _)| r.clone());
            if let Some(root) = victim {
                projects.remove(&root);
            } else {
                break;
            }
        }
    }
    pub fn get(&self, root: &Path) -> Arc<Project> {
        self.0.lock().unwrap().entry(root.to_path_buf()).or_default().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three() -> Windows {
        let mut s = Windows::default();
        for (label, root) in [("main", "/a"), ("project-1", "/b"), ("project-2", "/c")] {
            s.windows.insert(label.into(), Window { root: Some(root.into()), request: 0 });
        }
        s
    }
    fn roots(s: &Windows) -> Vec<Option<PathBuf>> {
        s.session()
    }

    #[test]
    fn windows_destroyed_after_the_exit_begins_stay_in_the_session() {
        let mut s = three();
        let now = Instant::now();
        s.exiting = true;
        s.close_requested("main");
        for label in ["main", "project-1", "project-2"] {
            assert_eq!(s.destroyed(label, now), Save::Keep);
        }
        assert_eq!(roots(&s), [Some("/a".into()), Some("/b".into()), Some("/c".into())]);
    }

    #[test]
    fn windows_torn_down_without_a_close_request_stay_in_the_session() {
        // Dock Quit, logout and Windows Exit destroy windows before the app hears it is exiting.
        let mut s = three();
        let now = Instant::now();
        assert_eq!(s.destroyed("project-1", now), Save::Keep);
        assert_eq!(s.destroyed("main", now), Save::Keep);
        assert!(!s.expire(now + GRACE * 2));
        assert_eq!(roots(&s).len(), 3);
    }

    #[test]
    fn a_window_torn_down_while_the_app_keeps_running_is_not_restored_forever() {
        let mut s = three();
        let now = Instant::now();
        assert_eq!(s.destroyed("project-1", now), Save::Keep);
        s.windows.insert("project-3".into(), Window { root: Some("/d".into()), request: 0 });
        s.opened();
        assert_eq!(roots(&s), [Some("/a".into()), Some("/c".into()), Some("/d".into())]);

        let mut s = three();
        assert_eq!(s.destroyed("project-1", now), Save::Keep);
        s.close_requested("project-2");
        assert_eq!(s.destroyed("project-2", now), Save::Later);
        assert!(s.expire(now + GRACE));
        assert_eq!(roots(&s), [Some("/a".into())]);
    }

    #[test]
    fn a_user_closing_one_window_removes_only_that_entry() {
        let mut s = three();
        let now = Instant::now();
        s.close_requested("project-1");
        assert_eq!(s.destroyed("project-1", now), Save::Later);
        assert_eq!(roots(&s).len(), 3, "kept until the grace passes");
        assert!(!s.expire(now + GRACE / 2));
        assert!(s.expire(now + GRACE));
        assert_eq!(roots(&s), [Some("/a".into()), Some("/c".into())]);
        assert_eq!(s.closed, [Some("/b".into())], "still reopenable");
    }

    #[test]
    fn closing_every_window_at_once_is_quitting() {
        let mut s = three();
        let now = Instant::now();
        for label in ["main", "project-1", "project-2"] {
            s.close_requested(label);
        }
        assert_eq!(s.destroyed("main", now), Save::Later);
        assert_eq!(s.destroyed("project-1", now + GRACE / 2), Save::Later);
        assert_eq!(s.destroyed("project-2", now + GRACE / 2), Save::Keep, "the last window's close is quitting");
        assert!(!s.expire(now + GRACE), "a close within the grace holds the whole burst");
        assert_eq!(roots(&s).len(), 3);
        s.exiting = true;
        assert!(!s.expire(now + GRACE * 4));
        assert_eq!(roots(&s).len(), 3);
    }
    #[test]
    fn failed_opens_retry_without_force_and_are_not_listed_as_ready() {
        let project = Project::default();
        assert!(project.index(false, || Err("temporary".into())).is_err());
        assert!(!project.ready());
        assert_eq!(project.index(false, || Ok(serde_json::json!("recovered"))).unwrap(), serde_json::json!("recovered"));
        let projects = Projects::default();
        let failed = projects.get(Path::new("/failed"));
        assert!(failed.index(false, || Err("temporary".into())).is_err());
        assert!(projects.roots().is_empty());
    }
    #[test]
    fn closed_window_cannot_commit_a_late_switch() {
        let state = Arc::new(Mutex::new(Windows::default()));
        state.lock().unwrap().windows.insert("closing".into(), Window::default());
        let request = state.lock().unwrap().begin("closing", "/new".into()).unwrap();
        state.lock().unwrap().close("closing");
        let s = state.clone();
        assert!(!std::thread::spawn(move || s.lock().unwrap().commit("closing", request, "/new".into())).join().unwrap());
    }

    #[test]
    fn edits_during_index_rebuild_before_returning_to_subscribers() {
        let project = Project::default();
        let builds = std::sync::atomic::AtomicUsize::new(0);
        let result = project
            .index(false, || {
                let n = builds.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if n == 1 {
                    project.invalidate();
                }
                Ok(serde_json::json!(n))
            })
            .unwrap();
        assert_eq!(result, serde_json::json!(2));
        assert_eq!(project.index(false, || panic!("cache missing")).unwrap(), result);
    }

    #[test]
    fn three_concurrent_subscribers_share_one_build() {
        let project = Arc::new(Project::default());
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let threads = (0..3)
            .map(|_| {
                let (project, barrier, builds) = (project.clone(), barrier.clone(), builds.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    project.index(false, || {
                        builds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Ok(serde_json::json!("shared"))
                    })
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        for t in threads {
            assert_eq!(t.join().unwrap().unwrap(), serde_json::json!("shared"));
        }
        assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn many_windows_switch_out_of_order_and_close_in_any_order() {
        let mut s = Windows::default();
        for label in ["original", "middle", "third", "fourth"] {
            s.windows.insert(label.into(), Window::default());
        }
        for (label, root) in [("original", "/same"), ("middle", "/same"), ("third", "/other"), ("fourth", "/same")] {
            let r = s.begin(label, root.into()).unwrap();
            assert!(s.commit(label, r, root.into()));
        }
        let old = s.begin("middle", "/late".into()).unwrap();
        let new = s.begin("middle", "/new".into()).unwrap();
        assert!(s.commit("middle", new, "/new".into()));
        assert!(!s.commit("middle", old, "/late".into()));
        assert_eq!(s.windows["third"].root, Some("/other".into()));
        for label in ["middle", "original", "third", "fourth"] {
            s.close(label);
        }
        assert!(s.windows.is_empty());
        assert_eq!(s.closed.len(), 4);
        assert_eq!(s.closed[0], Some("/new".into()));
    }

    #[test]
    fn windows_switch_and_close_independently() {
        let mut s = Windows::default();
        s.windows.insert("a".into(), Window::default());
        s.windows.insert("b".into(), Window::default());
        let a = s.begin("a", "/a".into()).unwrap();
        assert!(s.commit("a", a, "/a".into()));
        let b = s.begin("b", "/b".into()).unwrap();
        assert!(s.current("a", a));
        let c = s.begin("a", "/c".into()).unwrap();
        assert_eq!(s.windows["a"].root, Some(PathBuf::from("/a")), "pending switches preserve shown root");
        assert!(s.commit("a", c, "/c".into()));
        assert!(!s.current("a", a));
        assert!(s.current("b", b));
        s.close("a");
        assert!(!s.current("a", a));
        assert_eq!(s.closed, vec![Some(PathBuf::from("/c"))]);
    }
    #[test]
    fn simultaneous_indexes_share_result_and_retry_errors() {
        let project = Arc::new(Project::default());
        let (started, wait) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let p = project.clone();
        let first = std::thread::spawn(move || {
            p.index(true, || {
                started.send(()).unwrap();
                released.recv().unwrap();
                Ok(serde_json::json!(1))
            })
        });
        wait.recv().unwrap();
        let p = project.clone();
        let second = std::thread::spawn(move || p.index(false, || panic!("duplicate index")));
        release.send(()).unwrap();
        assert_eq!(first.join().unwrap().unwrap(), serde_json::json!(1));
        assert_eq!(second.join().unwrap().unwrap(), serde_json::json!(1));
        project.invalidate();
        assert!(project.index(false, || Err("failed".into())).is_err());
        assert_eq!(project.index(true, || Ok(serde_json::json!(2))).unwrap(), serde_json::json!(2));
    }
}

//! Window identity owns navigation; canonical project identity owns analysis.
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
};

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

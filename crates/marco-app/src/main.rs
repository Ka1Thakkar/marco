//! marco desktop app: one window over one workspace. The engine is linked in
//! directly; the page in `ui/` talks to it through the commands below.
//!
//! `marco-app [FOLDER]` opens FOLDER; without it the folder opened last is
//! reopened, and failing that the page asks for one.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod git;
mod watch;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use marco_graph::Graph;
use serde_json::{Value, json};
use tauri::{Manager, State};

/// Files larger than this are not sent to the page.
const MAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024;
/// The error of an indexing run overtaken by a later request; the page ignores it.
const SUPERSEDED: &str = "superseded by a later folder";
/// Folders indexed this session whose datasets are kept, so switching back is instant.
const MAX_OPEN: usize = 8;

#[derive(Default)]
struct Workspace {
    root: Option<PathBuf>,
    /// Datasets indexed this session, the most recently shown first.
    open: Vec<(PathBuf, Value)>,
    /// Counts requests to show a folder; an indexing run that finishes after a
    /// later request keeps its dataset but does not take over the window.
    request: u64,
}

impl Workspace {
    fn dataset(&self) -> Option<&Value> {
        let root = self.root.as_ref()?;
        self.open.iter().find(|(r, _)| r == root).map(|(_, d)| d)
    }

    /// Show `root` again if it was indexed this session, moving it first.
    fn raise(&mut self, root: &Path) -> Option<Value> {
        let i = self.open.iter().position(|(r, _)| r == root)?;
        let entry = self.open.remove(i);
        let d = entry.1.clone();
        self.open.insert(0, entry);
        self.root = Some(root.to_path_buf());
        Some(d)
    }

    /// Keep a dataset indexed for a request that was overtaken, behind the shown
    /// one; a folder already kept has a dataset at least as new, so it stays.
    fn keep(&mut self, root: PathBuf, d: Value) {
        if self.open.iter().any(|(r, _)| *r == root) {
            return;
        }
        self.open.insert(self.open.len().min(1), (root, d));
        self.open.truncate(MAX_OPEN);
    }

    /// Show `root`, keeping its dataset first among the open ones.
    fn show(&mut self, root: PathBuf, d: Value) {
        self.open.retain(|(r, _)| *r != root);
        self.open.insert(0, (root.clone(), d));
        self.open.truncate(MAX_OPEN);
        self.root = Some(root);
    }
}

type Shared = Mutex<Workspace>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Index a folder into what the page shows: the graph, each machine tagged with
/// its app name, and the text of every file the graph points at.
fn dataset(root: &Path, name: &str) -> Result<Value, String> {
    let start = std::time::Instant::now();
    let graph: Graph = marco_engine::index(root).map_err(|e| format!("{e:#}"))?;
    eprintln!(
        "Indexed {} in {:.1}s: {} files, {} state machines.",
        root.display(),
        start.elapsed().as_secs_f64(),
        graph.workspace.files,
        graph.state_machines.len()
    );
    let mut v = serde_json::to_value(&graph).map_err(err)?;
    if let Some(machines) = v["stateMachines"].as_array_mut() {
        for m in machines {
            m["app"] = json!(name);
        }
    }
    let mut files = std::collections::BTreeSet::new();
    collect_files(&v, &mut files);
    let root = root.canonicalize().map_err(err)?;
    let mut sources = BTreeMap::new();
    for rel in files {
        let Ok(path) = root.join(&rel).canonicalize() else { continue };
        if !path.starts_with(&root) || std::fs::metadata(&path).map(|m| m.len() > MAX_SOURCE_BYTES).unwrap_or(true) {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(&path) {
            sources.insert(rel, text);
        }
    }
    v["sources"] = json!(sources);
    v["workspace"]["name"] = json!(name);
    Ok(v)
}

/// Every `file` named by a location (an object with `file` and `line`).
fn collect_files(v: &Value, out: &mut std::collections::BTreeSet<String>) {
    match v {
        Value::Object(o) => {
            if let (Some(Value::String(f)), Some(Value::Number(_))) = (o.get("file"), o.get("line")) {
                out.insert(f.clone());
            }
            o.values().for_each(|x| collect_files(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| collect_files(x, out)),
        _ => {}
    }
}

fn folder_name(root: &Path) -> String {
    root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string())
}

/// The open workspace's dataset, indexing it first if needed; `None` when no
/// folder is open yet.
#[tauri::command]
async fn workspace(ws: State<'_, Shared>) -> Result<Option<Value>, String> {
    let root = {
        let w = ws.lock().map_err(err)?;
        if let Some(d) = w.dataset() {
            return Ok(Some(d.clone()));
        }
        match &w.root {
            Some(r) => r.clone(),
            None => return Ok(None),
        }
    };
    open_root(root, ws).await.map(Some)
}

/// Watch the folder the page shows; edits to it emit `workspace-changed`. A
/// folder that cannot be watched is still shown, only without live updates.
#[tauri::command]
fn watch(path: String, app: tauri::AppHandle, watching: State<'_, Mutex<watch::Watching>>) -> Result<(), String> {
    watching.lock().map_err(err)?.set(app, Path::new(&path)).map_err(err)
}

/// Open a folder, indexing it unless it was indexed this session; `reindex`
/// indexes it again regardless.
#[tauri::command]
async fn open_workspace(path: String, reindex: Option<bool>, ws: State<'_, Shared>) -> Result<Value, String> {
    let root = PathBuf::from(path);
    if !reindex.unwrap_or(false) {
        let root = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
        let raised = {
            let mut w = ws.lock().map_err(err)?;
            w.request += 1;
            w.raise(&root)
        };
        if let Some(d) = raised {
            remember(&root);
            return Ok(d);
        }
    }
    open_root(root, ws).await
}

async fn open_root(root: PathBuf, ws: State<'_, Shared>) -> Result<Value, String> {
    let root = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
    let request = {
        let mut w = ws.lock().map_err(err)?;
        w.request += 1;
        w.request
    };
    let r = root.clone();
    let d = tauri::async_runtime::spawn_blocking(move || dataset(&r, &folder_name(&r))).await.map_err(err)??;
    let mut w = ws.lock().map_err(err)?;
    if w.request != request {
        w.keep(root, d);
        return Err(SUPERSEDED.into());
    }
    w.show(root.clone(), d.clone());
    drop(w);
    remember(&root);
    Ok(d)
}

/// Note the folder in the config file's recent projects; a failure only loses the note.
fn remember(root: &Path) {
    if let Some(p) = config::path()
        && let Err(e) = config::opened_project(&p, &root.to_string_lossy())
    {
        eprintln!("Could not note the recent project: {e}");
    }
}

/// The folders indexed this session (switching to them is instant) and the
/// ones opened before, most recent first; `current` is the one shown.
#[tauri::command]
fn projects(ws: State<'_, Shared>) -> Result<Value, String> {
    let w = ws.lock().map_err(err)?;
    let entry = |path: &Path| json!({ "name": folder_name(path), "path": path.to_string_lossy() });
    let open: Vec<Value> = w.open.iter().map(|(r, _)| entry(r)).collect();
    let recent: Vec<Value> = config::path()
        .map(|p| config::load_projects(&p).recent)
        .unwrap_or_default()
        .iter()
        .map(PathBuf::from)
        .filter(|r| !w.open.iter().any(|(o, _)| o == r))
        .map(|r| {
            let mut e = entry(&r);
            e["exists"] = json!(r.is_dir());
            e
        })
        .collect();
    Ok(json!({ "current": w.root.as_ref().map(|r| r.to_string_lossy()), "open": open, "recent": recent }))
}

/// Remove a folder from the recent projects, and drop its dataset unless it is shown.
#[tauri::command]
fn forget_project(path: String, ws: State<'_, Shared>) -> Result<(), String> {
    let mut w = ws.lock().map_err(err)?;
    let root = PathBuf::from(&path);
    if w.root.as_ref() != Some(&root) {
        w.open.retain(|(r, _)| *r != root);
    }
    drop(w);
    let p = config::path().ok_or("no config folder: set MARCO_CONFIG_FILE")?;
    config::forget_project(&p, &path)
}

fn root_of(ws: &State<'_, Shared>) -> Result<PathBuf, String> {
    ws.lock().map_err(err)?.root.clone().ok_or_else(|| "no folder is open".into())
}

/// Branches and recent commits to compare, or `null` outside a git repository.
#[tauri::command]
async fn refs(ws: State<'_, Shared>) -> Result<Option<git::Refs>, String> {
    let root = root_of(&ws)?;
    tauri::async_runtime::spawn_blocking(move || git::refs(&root)).await.map_err(err)
}

/// Index two refs for Compare. `WORKTREE` is the folder as it is on disk; any
/// other ref is a branch or commit, extracted with `git archive` and indexed by
/// this same build, so only the code differs between the two sides.
#[tauri::command]
async fn compare(base: String, head: String, ws: State<'_, Shared>) -> Result<Value, String> {
    let root = root_of(&ws)?;
    let name = folder_name(&root);
    tauri::async_runtime::spawn_blocking(move || {
        let side = |r: &str| -> Result<(Value, Value), String> {
            if r == git::WORKTREE {
                return Ok((json!("self"), json!({ "kind": "worktree", "name": "Working tree", "detail": "the folder on disk" })));
            }
            let (dir, info) = git::extract(&root, r)?;
            Ok((dataset(&dir, &name)?, json!({ "kind": info.kind, "name": info.name, "detail": info.detail })))
        };
        let (b, base_ref) = side(&base)?;
        let (h, head_ref) = side(&head)?;
        if b == "self" {
            return Err("the base must be a branch or a commit".into());
        }
        Ok(json!({ "base": b, "head": h, "baseRef": base_ref, "headRef": head_ref }))
    })
    .await
    .map_err(err)?
}

/// Shortcut overrides from the config file (only the changed ones).
#[tauri::command]
fn shortcuts() -> serde_json::Map<String, Value> {
    config::path().map(|p| config::load_shortcuts(&p)).unwrap_or_default()
}

/// Save shortcut overrides; an empty object restores every default.
#[tauri::command]
fn save_shortcuts(overrides: Value) -> Result<(), String> {
    let path = config::path().ok_or("no config folder: set MARCO_CONFIG_FILE")?;
    config::save_shortcuts(&path, &overrides)
}

/// On macOS the toolbar leaves room for the window buttons, except in full
/// screen, where macOS hides them. The window reports full screen reliably
/// only from here: the page's own resize events arrive before it changes.
fn window_buttons(window: tauri::Window) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let full = window.is_fullscreen().unwrap_or(false);
    if let Some(page) = window.app_handle().get_webview_window(window.label()) {
        let _ = page.eval(format!("document.documentElement.classList.toggle('mac-window', {})", !full));
    }
}

fn main() {
    let root = std::env::args_os().nth(1).map(PathBuf::from).or_else(|| {
        let last = config::load_projects(&config::path()?).last?;
        Some(PathBuf::from(last)).filter(|p| p.is_dir())
    });
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(Mutex::new(Workspace { root, ..Default::default() }))
        .manage(Mutex::new(watch::Watching::default()))
        .invoke_handler(tauri::generate_handler![
            workspace,
            open_workspace,
            watch,
            projects,
            forget_project,
            refs,
            compare,
            shortcuts,
            save_shortcuts
        ])
        .on_page_load(|webview, _| window_buttons(webview.window()))
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Resized(_) = event {
                window_buttons(window.clone());
            }
        })
        .run(tauri::generate_context!())
        .expect("marco failed to start");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dataset_carries_sources_and_app_names() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../marco-engine/tests/fixtures/convex-books");
        let d = dataset(&root, "books").unwrap();
        let machines = d["stateMachines"].as_array().unwrap();
        assert!(!machines.is_empty());
        assert!(machines.iter().all(|m| m["app"] == "books"));
        let sources = d["sources"].as_object().unwrap();
        assert!(sources.keys().any(|k| k.ends_with("schema.ts")));
        assert_eq!(d["workspace"]["name"], "books");
    }

    #[test]
    fn showing_a_folder_puts_it_first_and_caps_the_open_ones() {
        let mut w = Workspace::default();
        for i in 0..MAX_OPEN + 2 {
            w.show(PathBuf::from(format!("/p/{i}")), json!(i));
        }
        assert_eq!(w.open.len(), MAX_OPEN);
        w.show(PathBuf::from("/p/5"), json!("again"));
        assert_eq!(w.open[0].0, PathBuf::from("/p/5"));
        assert_eq!(w.open.len(), MAX_OPEN);
        assert_eq!(w.dataset(), Some(&json!("again")));
        assert_eq!(w.raise(Path::new("/p/7")), Some(json!(7)));
        assert_eq!((w.open[0].0.clone(), w.root.clone()), (PathBuf::from("/p/7"), Some(PathBuf::from("/p/7"))));
        assert_eq!(w.raise(Path::new("/p/none")), None);
        w.keep(PathBuf::from("/p/late"), json!("late"));
        assert_eq!((w.open[1].0.clone(), w.root.clone()), (PathBuf::from("/p/late"), Some(PathBuf::from("/p/7"))));
        w.keep(PathBuf::from("/p/7"), json!("stale"));
        assert_eq!((&w.open[0].0, &w.open[0].1), (&PathBuf::from("/p/7"), &json!(7)), "a newer dataset stays first");
    }
}

//! marco desktop app: one window over one workspace. The engine is linked in
//! directly; the page in `ui/` talks to it through the commands below.
//!
//! `marco-app [FOLDER]` opens FOLDER; without it the page asks for one.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Mutex;

use marco_engine::snippet::Snippet;
use marco_graph::Graph;
use tauri::State;

#[derive(Default)]
struct Workspace {
    root: Option<PathBuf>,
    graph: Option<Graph>,
}

type Shared = Mutex<Workspace>;

fn index(root: PathBuf) -> Result<Graph, String> {
    marco_engine::index(&root).map_err(|e| format!("{e:#}"))
}

/// The open workspace's graph, indexing it first if needed; `None` when no
/// folder is open yet.
#[tauri::command]
async fn graph(ws: State<'_, Shared>) -> Result<Option<Graph>, String> {
    let root = {
        let w = ws.lock().map_err(|e| e.to_string())?;
        if let Some(g) = &w.graph {
            return Ok(Some(g.clone()));
        }
        match &w.root {
            Some(r) => r.clone(),
            None => return Ok(None),
        }
    };
    open_root(root, ws).await.map(Some)
}

/// Open a folder and index it.
#[tauri::command]
async fn open_workspace(path: String, ws: State<'_, Shared>) -> Result<Graph, String> {
    open_root(PathBuf::from(path), ws).await
}

async fn open_root(root: PathBuf, ws: State<'_, Shared>) -> Result<Graph, String> {
    let root = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
    let r = root.clone();
    let start = std::time::Instant::now();
    let g = tauri::async_runtime::spawn_blocking(move || index(r)).await.map_err(|e| e.to_string())??;
    eprintln!("Indexed {} in {:.1}s: {} files, {} state machines.", root.display(), start.elapsed().as_secs_f64(), g.workspace.files, g.state_machines.len());
    let mut w = ws.lock().map_err(|e| e.to_string())?;
    w.root = Some(root);
    w.graph = Some(g.clone());
    Ok(g)
}

/// Lines around a location in the open workspace.
#[tauri::command]
fn source(file: String, line: usize, ws: State<'_, Shared>) -> Result<Snippet, String> {
    let w = ws.lock().map_err(|e| e.to_string())?;
    let root = w.root.as_ref().ok_or("no folder is open")?;
    marco_engine::snippet::snippet(root, &file, line).ok_or_else(|| format!("{file} is not in the open folder"))
}

fn main() {
    let root = std::env::args_os().nth(1).map(PathBuf::from);
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(Mutex::new(Workspace { root, graph: None }))
        .invoke_handler(tauri::generate_handler![graph, open_workspace, source])
        .run(tauri::generate_context!())
        .expect("marco failed to start");
}

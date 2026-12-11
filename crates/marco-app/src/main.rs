//! marco desktop app: independent project windows with shared analysis. The engine is linked in
//! directly; the page in `ui/` talks to it through the commands below.
//!
//! `marco-app [FOLDER]` opens FOLDER; without it the folder opened last is
//! reopened, and failing that the page asks for one.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod git;
mod watch;
mod windows;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use marco_graph::Graph;
use serde_json::{Value, json};
use tauri::{Emitter, Manager, State};

/// Files larger than this are not sent to the page.
const MAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024;
/// The error of an indexing run overtaken by a later request; the page ignores it.
const SUPERSEDED: &str = "superseded by a later folder";
type Shared = Mutex<windows::Windows>;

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
    v["indexedAt"] = json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(err)?.as_millis() as u64);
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

#[tauri::command]
async fn workspace(window: tauri::Window, ws: State<'_, Shared>, projects: State<'_, windows::Projects>) -> Result<Option<Value>, String> {
    let root = ws.lock().map_err(err)?.windows.get(window.label()).and_then(|w| w.root.clone());
    match root {
        Some(root) => open_root(root, false, window, ws, projects).await.map(Some),
        None => Ok(None),
    }
}

/// Async so it runs off the main thread; the watcher itself is built on its
/// own thread and reported in `watch-status`.
#[tauri::command]
async fn watch(
    path: String,
    window: tauri::Window,
    ws: State<'_, Shared>,
    watching: State<'_, Mutex<watch::Watching>>,
) -> Result<watch::Report, String> {
    let root = PathBuf::from(path).canonicalize().map_err(err)?;
    let state = ws.lock().map_err(err)?;
    if state.windows.get(window.label()).and_then(|w| w.root.as_ref()) != Some(&root) {
        return Err(SUPERSEDED.into());
    }
    Ok(watching.lock().map_err(err)?.set(window.app_handle().clone(), window.label(), &root))
}

#[tauri::command]
async fn open_workspace(
    path: String,
    reindex: Option<bool>,
    window: tauri::Window,
    ws: State<'_, Shared>,
    projects: State<'_, windows::Projects>,
) -> Result<Value, String> {
    open_root(PathBuf::from(path), reindex.unwrap_or(false), window, ws, projects).await
}

async fn open_root(
    root: PathBuf,
    force: bool,
    window: tauri::Window,
    ws: State<'_, Shared>,
    projects: State<'_, windows::Projects>,
) -> Result<Value, String> {
    let root = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
    if !root.is_dir() {
        return Err("Choose a project folder".into());
    }
    let request = ws.lock().map_err(err)?.begin(window.label(), root.clone())?;
    let project = projects.get(&root);
    let r = root.clone();
    let d = tauri::async_runtime::spawn_blocking(move || project.index(force, || dataset(&r, &folder_name(&r)))).await.map_err(err)??;
    // All navigation/subscription changes use Shared -> Watching. Closing uses
    // the same order, so a completed index cannot resubscribe a dead window.
    let active = {
        let mut state = ws.lock().map_err(err)?;
        let watching = window.state::<Mutex<watch::Watching>>();
        let mut watching = watching.lock().map_err(err)?;
        if !state.commit(window.label(), request, root.clone()) {
            if !watching.contains(&root) {
                projects.get(&root).invalidate();
            }
            return Err(SUPERSEDED.into());
        }
        watching.set(window.app_handle().clone(), window.label(), &root);
        state.windows.values().filter_map(|w| w.root.clone()).collect::<Vec<_>>()
    };
    window.set_title(&format!("{} — marco — {}", folder_name(&root), root.display())).map_err(err)?;
    projects.prune(&active);
    remember(&root);
    let _ = window.app_handle().emit("projects-changed", ());
    persist_session(window.app_handle());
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
fn projects(window: tauri::Window, ws: State<'_, Shared>, datasets: State<'_, windows::Projects>) -> Result<Value, String> {
    let root = ws.lock().map_err(err)?.windows.get(window.label()).and_then(|w| w.root.clone());
    let roots = datasets.roots();
    let open: Vec<Value> = roots.iter().map(|r| json!({"name":folder_name(r),"path":r})).collect();
    let recent: Vec<Value> = config::path()
        .map(|p| config::load_projects(&p).recent)
        .unwrap_or_default()
        .iter()
        .filter(|r| !roots.contains(&PathBuf::from(r)))
        .map(|r| json!({"name":folder_name(Path::new(r)),"path":r,"exists":Path::new(r).is_dir()}))
        .collect();
    Ok(json!({"current":root,"open":open,"recent":recent}))
}

#[tauri::command]
fn forget_project(path: String, app: tauri::AppHandle) -> Result<(), String> {
    let p = config::path().ok_or("no config folder")?;
    config::forget_project(&p, &path)?;
    app.emit("projects-changed", ()).map_err(err)
}

fn root_of(ws: &State<'_, Shared>, label: &str) -> Result<PathBuf, String> {
    ws.lock().map_err(err)?.windows.get(label).and_then(|w| w.root.clone()).ok_or_else(|| "no folder is open".into())
}

/// Branches and recent commits to compare, or `null` outside a git repository.
#[tauri::command]
async fn refs(window: tauri::Window, ws: State<'_, Shared>) -> Result<Option<git::Refs>, String> {
    let root = root_of(&ws, window.label())?;
    tauri::async_runtime::spawn_blocking(move || git::refs(&root)).await.map_err(err)
}

/// Index two refs for Compare. `WORKTREE` is the folder as it is on disk; any
/// other ref is a branch or commit, extracted with `git archive` and indexed by
/// this same build, so only the code differs between the two sides.
#[tauri::command]
async fn compare(base: String, head: String, window: tauri::Window, ws: State<'_, Shared>) -> Result<Value, String> {
    let root = root_of(&ws, window.label())?;
    let name = folder_name(&root);
    tauri::async_runtime::spawn_blocking(move || {
        let side = |r: &str| -> Result<(Value, Value), String> {
            if r == git::WORKTREE {
                return Ok((json!("self"), json!({ "kind": "worktree", "name": "Working tree", "detail": "the folder on disk" })));
            }
            let (dir, info) = git::extract(&root, r)?;
            Ok((dataset(&dir, &name)?, json!({ "kind": info.kind, "name": info.name, "detail": info.detail, "commit": dir.file_name().map(|s| s.to_string_lossy().to_string()) })))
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

/// Held from reading the session to writing it, so writes land in the order
/// their sessions were read and an older one never overwrites a newer. Taken
/// before `Shared`, never while holding it.
static SESSION_WRITE: Mutex<()> = Mutex::new(());

/// Write the window session through to the config file. It is written on every window open,
/// close and project switch, so no quit route has to save it at the last moment: Dock Quit,
/// logout, Windows Exit and a SIGTERM all find it already on disk. The file is replaced by a
/// rename, so an interrupted write leaves the previous session.
fn persist_session(app: &tauri::AppHandle) {
    let _order = SESSION_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    // Copied out, so the window handlers never wait on the disk.
    let roots = app.state::<Shared>().lock().unwrap_or_else(|e| e.into_inner()).session();
    if roots.is_empty() {
        return;
    }
    if let Some(p) = config::path()
        && let Err(e) = config::save_session(&p, None, &roots)
    {
        eprintln!("Could not save session: {e}");
    }
}

fn create_window(app: &tauri::AppHandle, root: Option<PathBuf>) -> Result<(), String> {
    let state = app.state::<Shared>();
    let label = {
        let mut s = state.lock().map_err(err)?;
        s.next += 1;
        let label = format!("project-{}", s.next);
        s.windows.insert(label.clone(), windows::Window { root, ..Default::default() });
        s.opened();
        label
    };
    let builder = tauri::WebviewWindowBuilder::new(app, &label, tauri::WebviewUrl::App("index.html".into()))
        .title("marco — Open project")
        .inner_size(1280.0, 820.0)
        .min_inner_size(720.0, 480.0);
    #[cfg(target_os = "macos")]
    let builder =
        builder.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true).traffic_light_position(tauri::LogicalPosition::new(14.0, 21.0));
    if let Err(e) = builder.build() {
        state.lock().map_err(err)?.windows.remove(&label);
        return Err(err(e));
    }
    persist_session(app);
    Ok(())
}
#[tauri::command]
async fn new_window(path: Option<String>, app: tauri::AppHandle) -> Result<(), String> {
    let root = path.map(|p| PathBuf::from(p).canonicalize().map_err(err)).transpose()?;
    if root.as_ref().is_some_and(|r| !r.is_dir()) {
        return Err("Choose a project folder".into());
    }
    tauri::async_runtime::spawn_blocking(move || create_window(&app, root)).await.map_err(err)?
}
#[tauri::command]
async fn reopen_window(app: tauri::AppHandle) -> Result<(), String> {
    let root = app.state::<Shared>().lock().map_err(err)?.closed.pop().ok_or("No closed window to reopen")?;
    let saved = root.clone();
    let handle = app.clone();
    if let Err(e) = tauri::async_runtime::spawn_blocking(move || create_window(&handle, saved)).await.map_err(err)? {
        app.state::<Shared>().lock().map_err(err)?.closed.push(root);
        return Err(e);
    }
    Ok(())
}
#[tauri::command]
fn restoration(enabled: Option<bool>, app: tauri::AppHandle) -> Result<bool, String> {
    let p = config::path().ok_or("no config folder")?;
    if let Some(enabled) = enabled {
        let _order = SESSION_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let roots = app.state::<Shared>().lock().map_err(err)?.session();
        config::save_session(&p, Some(enabled), &roots)?;
    }
    Ok(config::load_session(&p).0)
}
#[tauri::command]
async fn source_links(base: Option<String>, head: Option<String>, window: tauri::Window, ws: State<'_, Shared>) -> Result<Value, String> {
    let root = root_of(&ws, window.label())?;
    tauri::async_runtime::spawn_blocking(move || {
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_owned())
        };
        let remote = run(&["remote", "get-url", "origin"]).unwrap_or_default();
        let repository = remote
            .strip_prefix("git@github.com:")
            .or_else(|| remote.strip_prefix("https://github.com/"))
            .filter(|r| !r.contains(['@', '?', '#', '\n', '\r']))
            .map(|r| format!("https://github.com/{}", r.trim_end_matches(".git")));
        let resolve = |reference: Option<String>| -> Option<String> {
            let reference = reference.unwrap_or_else(|| "WORKTREE".into());
            if reference == "WORKTREE" {
                return None;
            }
            let reference = if reference == "WORKTREE" { "HEAD" } else { &reference };
            run(&["rev-parse", "--verify", "--end-of-options", &format!("{reference}^{{commit}}")])
        };
        json!({"repository":repository,"baseCommit":resolve(base),"headCommit":resolve(head)})
    })
    .await
    .map_err(err)
}
fn startup_roots(explicit: Option<PathBuf>, session: (bool, Vec<Option<PathBuf>>), last: Option<PathBuf>) -> Vec<Option<PathBuf>> {
    if let Some(root) = explicit {
        vec![Some(root)]
    } else if session.0 && !session.1.is_empty() {
        session.1
    } else {
        vec![last.filter(|p| p.is_dir())]
    }
}
/// The app is quitting: windows torn down from here on stay in the session.
fn prepare_exit(app: &tauri::AppHandle) {
    app.state::<Shared>().lock().unwrap_or_else(|e| e.into_inner()).exiting = true;
    persist_session(app);
}

/// Every Quit or Exit item, on every platform: macOS "Quit marco", Windows "&Exit", and
/// Linux "Quit". They all go through `quit-app`.
fn is_quit(text: &str) -> bool {
    let t = text.replace('&', "");
    t.starts_with("Quit") || t.starts_with("Exit")
}
/// Tells the watchers whether `window` is in front and whether it can be seen. Wayland
/// does not say reliably whether a window is minimized, so there it counts as visible
/// and is polled slowly rather than not at all.
fn seen(window: &tauri::Window, focused: Option<bool>) {
    let wayland = cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some();
    let minimized = !wayland && window.is_minimized().unwrap_or(false);
    let visible = window.is_visible().unwrap_or(true) && !minimized;
    let watching = window.app_handle().state::<Mutex<watch::Watching>>();
    watching.lock().unwrap_or_else(|e| e.into_inner()).seen(window.label(), focused, Some(visible));
}

fn main() {
    let session = config::path().map(|p| config::load_session(&p)).unwrap_or_default();
    let explicit = std::env::args_os().nth(1).map(PathBuf::from);
    let last = config::path().and_then(|p| config::load_projects(&p).last).map(PathBuf::from);
    let roots = startup_roots(explicit, session, last);
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(Shared::default())
        .manage(windows::Projects::default())
        .manage(Mutex::new(watch::Watching::default()))
        .setup(move |app| {
            // Register the configured main window before its page requests data.
            app.state::<Shared>().lock().unwrap().windows.insert("main".into(), windows::Window { root: roots[0].clone(), ..Default::default() });
            let handle = app.handle().clone();
            let restored = roots.iter().skip(1).cloned().collect::<Vec<_>>();
            tauri::async_runtime::spawn_blocking(move || {
                for root in restored {
                    if let Err(e) = create_window(&handle, root) {
                        eprintln!("Could not restore window: {e}");
                    }
                }
            });
            use tauri::menu::SubmenuBuilder;
            let new_item = tauri::menu::MenuItem::with_id(app, "new-window", "New Window", true, Some("CmdOrCtrl+N"))?;
            let reopen_item = tauri::menu::MenuItem::with_id(app, "reopen-window", "Reopen Closed Window", true, Some("CmdOrCtrl+Shift+N"))?;
            let menu = tauri::menu::Menu::default(app.handle())?;
            let file = menu
                .items()?
                .into_iter()
                .filter_map(|i| i.as_submenu().cloned())
                .find(|s| s.text().ok().as_deref() == Some(if cfg!(target_os = "linux") { "Window" } else { "File" }));
            if let Some(file) = file {
                file.append_items(&[&new_item, &reopen_item])?;
            } else {
                menu.append(&SubmenuBuilder::new(app, "File").items(&[&new_item, &reopen_item]).build()?)?;
            }
            // Mark the quit before native Quit/Exit can tear down windows.
            for submenu in menu.items()?.into_iter().filter_map(|i| i.as_submenu().cloned()) {
                for item in submenu.items()? {
                    if let Some(predefined) = item.as_predefined_menuitem()
                        && is_quit(&predefined.text()?)
                    {
                        submenu.remove(&item)?;
                        submenu.append(&tauri::menu::MenuItem::with_id(app, "quit-app", "Quit marco", true, Some("CmdOrCtrl+Q"))?)?;
                    }
                }
            }
            app.set_menu(menu)?;
            Ok(())
        })
        .on_menu_event(|app, event| {
            if event.id().as_ref() == "quit-app" {
                prepare_exit(app);
                app.exit(0);
                return;
            }
            let id = event.id().as_ref().to_owned();
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let result = match id.as_str() {
                    "new-window" => new_window(None, app).await,
                    "reopen-window" => reopen_window(app).await,
                    _ => Ok(()),
                };
                if let Err(e) = result {
                    eprintln!("Window action failed: {e}");
                }
            });
        })
        .invoke_handler(tauri::generate_handler![
            workspace,
            open_workspace,
            watch,
            projects,
            forget_project,
            refs,
            compare,
            shortcuts,
            save_shortcuts,
            new_window,
            reopen_window,
            restoration,
            source_links
        ])
        .on_page_load(|webview, _| window_buttons(webview.window()))
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Resized(_) = event {
                window_buttons(window.clone());
            }
            // Polling, where the system will not watch a folder, paces itself by what the user can see.
            if let tauri::WindowEvent::Focused(focused) = event {
                seen(window, Some(*focused));
            }
            if let tauri::WindowEvent::Resized(_) = event {
                seen(window, None);
            }
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                window.app_handle().state::<Shared>().lock().unwrap_or_else(|e| e.into_inner()).close_requested(window.label());
            }
            if let tauri::WindowEvent::Destroyed = event {
                let app = window.app_handle();
                let save = {
                    let shared = app.state::<Shared>();
                    let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
                    let save = state.destroyed(window.label(), std::time::Instant::now());
                    if let Some(root) = app.state::<Mutex<watch::Watching>>().lock().unwrap_or_else(|e| e.into_inner()).remove(window.label()) {
                        app.state::<windows::Projects>().get(&root).invalidate();
                    }
                    save
                };
                // A single close leaves the session once the grace passes with no other close.
                if save == windows::Save::Later {
                    let app = app.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(windows::GRACE);
                        let changed = app.state::<Shared>().lock().unwrap_or_else(|e| e.into_inner()).expire(std::time::Instant::now());
                        if changed {
                            persist_session(&app);
                        }
                    });
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("marco failed to start")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { .. } = event {
                prepare_exit(app);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_preserves_last_project_without_affecting_explicit_picker_windows() {
        let valid = std::env::temp_dir();
        assert_eq!(startup_roots(None, (false, vec![Some("/ignored".into())]), Some(valid.clone())), vec![Some(valid.clone())]);
        assert_eq!(startup_roots(None, (true, vec![]), Some(valid.clone())), vec![Some(valid)]);
        let session = vec![Some("/a".into()), None, Some("/a".into()), Some("/b".into())];
        assert_eq!(startup_roots(None, (true, session.clone()), None), session);
        assert_eq!(startup_roots(Some("/explicit".into()), (true, session), None), vec![Some("/explicit".into())]);
        assert_eq!(startup_roots(None, (false, vec![]), Some("/missing-marco-folder".into())), vec![None]);
    }

    #[test]
    fn every_platform_quit_item_is_routed_through_quit_app() {
        for text in ["Quit marco", "Quit", "&Exit", "Exit"] {
            assert!(is_quit(text), "{text}");
        }
        for text in ["Close Window", "New Window", "Reopen Closed Window", "Hide marco"] {
            assert!(!is_quit(text), "{text}");
        }
    }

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
}

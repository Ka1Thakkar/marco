//! The user's config file, `config.json`:
//!
//! ```json
//! {
//!   "version": 1,
//!   "shortcuts": { "panes.left": "Mod+Alt+1", "walk.play": null },
//!   "projects": { "recent": ["/code/app", "/code/lib"], "last": "/code/app" }
//! }
//! ```
//!
//! Only changed shortcuts are stored; `null` removes an action's shortcut. The
//! page owns the list of actions and validates chords; this side keeps the file
//! well formed, bounded, and leaves other sections alone. `projects` lists the
//! folders opened most recently first, and the one to reopen at launch.
//!
//! Location: `$MARCO_CONFIG_FILE`, else `$XDG_CONFIG_HOME/marco/config.json`,
//! else `~/.config/marco/config.json` (`%APPDATA%\marco\config.json` on Windows).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde_json::{Map, Value, json};

/// Config files larger than this are ignored.
const MAX_BYTES: u64 = 64 * 1024;
const MAX_SHORTCUTS: usize = 200;
/// Recent projects kept in the file.
pub const MAX_RECENT: usize = 30;

pub fn path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("MARCO_CONFIG_FILE").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.map(|b| b.join("marco").join("config.json"))
}

/// The whole file as an object; empty when it is missing, too big, or not JSON.
fn read(path: &Path) -> Map<String, Value> {
    let ok = std::fs::metadata(path).map(|m| m.is_file() && m.len() <= MAX_BYTES).unwrap_or(false);
    if !ok {
        return Map::new();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| match v {
            Value::Object(o) => Some(o),
            _ => None,
        })
        .unwrap_or_default()
}

/// A chord is short, printable text such as `Mod+Shift+K`.
fn chord_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 40 && s.chars().all(|c| c.is_ascii_graphic())
}

fn id_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// Keep only well-formed overrides: `id -> chord | null`.
fn clean(v: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    if let Value::Object(o) = v {
        for (k, x) in o.iter().take(MAX_SHORTCUTS) {
            match x {
                Value::Null if id_ok(k) => {
                    out.insert(k.clone(), Value::Null);
                }
                Value::String(s) if id_ok(k) && chord_ok(s) => {
                    out.insert(k.clone(), json!(s));
                }
                _ => {}
            }
        }
    }
    out
}

/// Held across each read-modify-write, so saving shortcuts while a folder is
/// noted as opened keeps both changes.
static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Recent project folders, most recent first, and the one opened last.
#[derive(Debug, Default, PartialEq)]
pub struct Projects {
    pub recent: Vec<String>,
    pub last: Option<String>,
}

fn path_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 4096 && !s.contains('\0')
}

pub fn load_projects(path: &Path) -> Projects {
    let file = read(path);
    let Some(Value::Object(p)) = file.get("projects") else { return Projects::default() };
    let mut recent: Vec<String> = Vec::new();
    for x in p.get("recent").and_then(Value::as_array).into_iter().flatten() {
        if let Some(s) = x.as_str().filter(|s| path_ok(s))
            && !recent.iter().any(|r| r == s)
            && recent.len() < MAX_RECENT
        {
            recent.push(s.to_string());
        }
    }
    let last = p.get("last").and_then(Value::as_str).filter(|s| path_ok(s)).map(str::to_string);
    Projects { recent, last }
}

fn save_projects(path: &Path, p: &Projects) -> Result<(), String> {
    let mut file = read(path);
    file.insert("version".into(), json!(1));
    file.insert("projects".into(), json!({ "recent": p.recent, "last": p.last }));
    write(path, file)
}

/// Note a folder as opened: first in the recent list, and the one to reopen.
pub fn opened_project(path: &Path, folder: &str) -> Result<(), String> {
    let _held = lock();
    let mut p = load_projects(path);
    p.recent.retain(|r| r != folder);
    p.recent.insert(0, folder.to_string());
    p.recent.truncate(MAX_RECENT);
    p.last = Some(folder.to_string());
    save_projects(path, &p)
}

/// Remove a folder from the recent list; it is no longer reopened at launch either.
pub fn forget_project(path: &Path, folder: &str) -> Result<(), String> {
    let _held = lock();
    let mut p = load_projects(path);
    p.recent.retain(|r| r != folder);
    if p.last.as_deref() == Some(folder) {
        p.last = None;
    }
    save_projects(path, &p)
}

pub fn load_shortcuts(path: &Path) -> Map<String, Value> {
    read(path).get("shortcuts").map(clean).unwrap_or_default()
}

/// Replace the shortcuts section, keeping the rest of the file. Written to a
/// sibling and renamed so a crash never leaves half a file.
pub fn save_shortcuts(path: &Path, overrides: &Value) -> Result<(), String> {
    let _held = lock();
    let Value::Object(given) = overrides else { return Err("shortcuts must be an object".into()) };
    let kept = clean(overrides);
    if kept.len() != given.len().min(MAX_SHORTCUTS) || given.len() > MAX_SHORTCUTS {
        return Err("a shortcut is not valid".into());
    }
    let mut file = read(path);
    file.insert("version".into(), json!(1));
    if kept.is_empty() {
        file.remove("shortcuts");
    } else {
        file.insert("shortcuts".into(), Value::Object(kept));
    }
    write(path, file)
}

/// Write the file through a sibling renamed into place, so a crash never leaves half a file.
fn write(path: &Path, file: Map<String, Value>) -> Result<(), String> {
    replace(path, file, || Ok(()))
}

/// `write`, with `before_rename` run once the new file is on disk and before
/// it replaces the old one, the moment a crash or power cut would hurt most.
fn replace(path: &Path, file: Map<String, Value>, before_rename: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("json.partial");
    let text = serde_json::to_string_pretty(&Value::Object(file)).map_err(|e| e.to_string())? + "\n";
    let on = |e: std::io::Error| format!("{}: {e}", tmp.display());
    let mut f = std::fs::File::create(&tmp).map_err(on)?;
    f.write_all(text.as_bytes()).map_err(on)?;
    // On disk before the rename, so a power cut cannot leave an empty file in its place.
    f.sync_all().map_err(on)?;
    drop(f);
    before_rename()?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
    // And the rename itself, recorded in the folder.
    #[cfg(unix)]
    if let Some(dir) = path.parent()
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Session roots retain duplicates and empty picker windows.
pub fn load_session(path: &Path) -> (bool, Vec<Option<PathBuf>>) {
    let f = read(path);
    let enabled = f.get("restoreWindows").and_then(Value::as_bool).unwrap_or(false);
    let roots = f
        .get("windows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| if v.is_null() { Some(None) } else { v.as_str().filter(|s| path_ok(s)).map(|s| Some(PathBuf::from(s))) })
        .collect();
    (enabled, roots)
}
pub fn save_session(path: &Path, enabled: Option<bool>, roots: &[Option<PathBuf>]) -> Result<(), String> {
    let _held = lock();
    let mut f = read(path);
    if let Some(enabled) = enabled {
        f.insert("restoreWindows".into(), json!(enabled));
    }
    f.insert("windows".into(), json!(roots));
    write(path, f)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marco-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("config.json")
    }

    #[test]
    fn a_write_cut_off_before_the_rename_leaves_the_saved_session_intact() {
        let p = temp("interrupted");
        let a = Some(std::env::temp_dir());
        save_session(&p, Some(true), &[a.clone(), None]).unwrap();
        let mut next = read(&p);
        next.insert("windows".into(), json!([]));
        let cut = replace(&p, next, || Err("power cut".into()));
        assert_eq!(cut, Err("power cut".into()));
        assert!(p.with_extension("json.partial").exists(), "the new file was written");
        assert_eq!(load_session(&p), (true, vec![a.clone(), None]), "and never replaced the old one");
        save_session(&p, None, std::slice::from_ref(&a)).unwrap();
        assert_eq!(load_session(&p), (true, vec![a]));
        assert!(!p.with_extension("json.partial").exists());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn concurrent_recents_and_session_updates_keep_all_sections() {
        let p = temp("concurrent");
        std::thread::scope(|scope| {
            for i in 0..12 {
                let p = &p;
                scope.spawn(move || opened_project(p, &format!("/p/{i}")).unwrap());
            }
            let p = &p;
            scope.spawn(move || save_session(p, Some(true), &[Some("/a".into()), None, Some("/a".into()), Some("/b".into())]).unwrap());
        });
        assert_eq!(load_projects(&p).recent.len(), 12);
        assert_eq!(load_session(&p), (true, vec![Some("/a".into()), None, Some("/a".into()), Some("/b".into())]));
        save_shortcuts(&p, &json!({"walk.play":"K"})).unwrap();
        assert!(load_session(&p).0);
    }

    #[test]
    fn saves_only_shortcuts_and_keeps_other_sections() {
        let p = temp("keep");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, r#"{"version":1,"other":{"a":1}}"#).unwrap();
        save_shortcuts(&p, &json!({ "panes.left": "Mod+Alt+1", "walk.play": null })).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["other"]["a"], 1);
        let s = load_shortcuts(&p);
        assert_eq!(s["panes.left"], "Mod+Alt+1");
        assert!(s["walk.play"].is_null());
        // Restoring every default removes the section.
        save_shortcuts(&p, &json!({})).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert!(v.get("shortcuts").is_none());
    }

    #[test]
    fn projects_are_recent_first_deduplicated_and_kept_beside_shortcuts() {
        let p = temp("projects");
        save_shortcuts(&p, &json!({ "panes.left": "Mod+Alt+1" })).unwrap();
        opened_project(&p, "/code/a").unwrap();
        opened_project(&p, "/code/b").unwrap();
        opened_project(&p, "/code/a").unwrap();
        assert_eq!(load_projects(&p), Projects { recent: vec!["/code/a".into(), "/code/b".into()], last: Some("/code/a".into()) });
        assert_eq!(load_shortcuts(&p)["panes.left"], "Mod+Alt+1", "other sections are kept");
        forget_project(&p, "/code/a").unwrap();
        assert_eq!(load_projects(&p), Projects { recent: vec!["/code/b".into()], last: None });
        for i in 0..MAX_RECENT + 5 {
            opened_project(&p, &format!("/code/{i}")).unwrap();
        }
        assert_eq!(load_projects(&p).recent.len(), MAX_RECENT);
        std::fs::write(&p, r#"{"projects":{"recent":["/x",5,"","/x"],"last":7}}"#).unwrap();
        assert_eq!(load_projects(&p), Projects { recent: vec!["/x".into()], last: None });
    }

    #[test]
    fn rejects_bad_input_and_ignores_bad_files() {
        let p = temp("bad");
        assert!(save_shortcuts(&p, &json!({ "panes.left": "a b" })).is_err());
        assert!(save_shortcuts(&p, &json!({ "bad id!": "K" })).is_err());
        assert!(save_shortcuts(&p, &json!(["K"])).is_err());
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "not json").unwrap();
        assert!(load_shortcuts(&p).is_empty());
        std::fs::write(&p, r#"{"shortcuts":{"ok":"K","bad":5}}"#).unwrap();
        let s = load_shortcuts(&p);
        assert_eq!(s.len(), 1);
        assert_eq!(s["ok"], "K");
    }
}

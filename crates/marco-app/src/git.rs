//! Git refs for Compare: list branches and commits, and extract one into a
//! cache folder so it can be indexed. Uses the `git` on PATH.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;

/// The folder as it is on disk, uncommitted changes included.
pub const WORKTREE: &str = "WORKTREE";

#[derive(Debug, Serialize)]
pub struct Ref {
    pub kind: &'static str,
    /// What to pass back to `compare`.
    pub id: String,
    pub name: String,
    pub detail: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Refs {
    pub branches: Vec<Ref>,
    pub remotes: Vec<Ref>,
    pub commits: Vec<Ref>,
    /// The branch checked out, if any.
    pub current: Option<String>,
    /// What Compare starts from: the default branch when another branch is
    /// checked out, otherwise `HEAD` (so the working tree's changes show).
    pub default_base: String,
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(root).args(args).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines().filter(|l| !l.is_empty()).map(|l| l.splitn(3, '\t').collect::<Vec<_>>()).filter(|r| r.len() == 3)
}

pub fn refs(root: &Path) -> Option<Refs> {
    git(root, &["rev-parse", "--is-inside-work-tree"]).filter(|s| s == "true")?;
    let branches: Vec<Ref> = git(
        root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--count=300",
            "--format=%(refname:short)\t%(objectname:short)\t%(committerdate:short) %(subject)",
            "refs/heads",
        ],
    )
    .map(|t| rows(&t).map(|r| Ref { kind: "branch", id: r[0].into(), name: r[0].into(), detail: r[2].into() }).collect())
    .unwrap_or_default();
    // Remote branches, minus `origin/HEAD` and ones that match a local branch.
    let remotes: Vec<Ref> = git(
        root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--count=300",
            "--format=%(refname:short)\t%(objectname:short)\t%(committerdate:short) %(subject)",
            "refs/remotes",
        ],
    )
    .map(|t| {
        rows(&t)
            .filter(|r| !r[0].ends_with("/HEAD") && r[0].contains('/'))
            .filter(|r| !branches.iter().any(|b| r[0].split_once('/').is_some_and(|(_, n)| n == b.name)))
            .map(|r| Ref { kind: "branch", id: r[0].into(), name: r[0].into(), detail: r[2].into() })
            .collect()
    })
    .unwrap_or_default();
    let commits: Vec<Ref> = git(root, &["log", "-200", "--format=%h\t%h\t%cs %s"])
        .map(|t| rows(&t).map(|r| Ref { kind: "commit", id: r[0].into(), name: r[0].into(), detail: r[2].into() }).collect())
        .unwrap_or_default();
    let current = git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let default = git(root, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
        .and_then(|r| r.strip_prefix("origin/").map(str::to_string))
        .or_else(|| ["main", "master"].iter().find(|b| branches.iter().any(|x| x.name == **b)).map(|b| b.to_string()));
    let default_base = match (&default, &current) {
        (Some(d), Some(c)) if d != c => d.clone(),
        _ => "HEAD".into(),
    };
    Some(Refs { branches, remotes, commits, current, default_base })
}

pub struct RefInfo {
    pub kind: &'static str,
    pub name: String,
    pub detail: String,
}

/// Extract `rev` (a branch, `HEAD` or a commit) into a cache folder named by
/// its commit, and describe it. Extracted commits are reused.
pub fn extract(root: &Path, rev: &str) -> Result<(PathBuf, RefInfo), String> {
    if rev.is_empty() || rev.starts_with('-') {
        return Err(format!("{rev:?} is not a ref"));
    }
    let sha = git(root, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")])
        .ok_or_else(|| format!("{rev} is not a branch or commit here"))?;
    let detail = git(root, &["log", "-1", "--format=%cs %s", &sha]).unwrap_or_default();
    let is_branch = git(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{rev}")]).is_some();
    let info = RefInfo {
        kind: if is_branch { "branch" } else { "commit" },
        name: if is_branch { rev.to_string() } else { sha[..sha.len().min(9)].to_string() },
        detail,
    };

    let cache = std::env::temp_dir().join("marco-refs");
    let dest = cache.join(&sha);
    if !dest.is_dir() {
        let partial = cache.join(format!("{sha}.partial"));
        let _ = std::fs::remove_dir_all(&partial);
        std::fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
        let mut archive = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["archive", "--format=tar", &sha])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let tar = Command::new("tar")
            .arg("-x")
            .arg("-C")
            .arg(&partial)
            .stdin(archive.stdout.take().ok_or("git archive gave no output")?)
            .status()
            .map_err(|e| e.to_string())?;
        let ok = archive.wait().map(|s| s.success()).unwrap_or(false) && tar.success();
        if !ok {
            let _ = std::fs::remove_dir_all(&partial);
            return Err(format!("could not extract {rev}"));
        }
        std::fs::rename(&partial, &dest).map_err(|e| e.to_string())?;
    }
    Ok((dest, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
    }

    #[test]
    fn lists_refs_in_a_repository() {
        let r = refs(&repo()).expect("the marco checkout is a git repository");
        assert!(!r.commits.is_empty());
        assert!(!r.default_base.is_empty());
        assert!(refs(&std::env::temp_dir()).is_none() || std::env::temp_dir().join(".git").exists());
    }

    #[test]
    fn extracts_a_commit_and_rejects_options() {
        let (dir, info) = extract(&repo(), "HEAD").unwrap();
        assert!(dir.join("Cargo.toml").is_file());
        assert_eq!(info.kind, "commit");
        assert!(extract(&repo(), "--output=/tmp/x").is_err());
        assert!(extract(&repo(), "no-such-ref-here").is_err());
    }
}

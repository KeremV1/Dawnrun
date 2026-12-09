//! Version snapshots of a job's working folder.
//!
//! Every working folder gets a private git repository whose git dir is `<cwd>/.dawnrun/snapshots`
//! and whose work tree is `<cwd>`. The user's own `.git` is never read or written. A snapshot is
//! taken before a job starts and after it ends, so a later revision that overwrites files can be
//! compared with, exported from, or rolled back to an earlier version.
//!
//! Requires the `git` CLI; without it every operation degrades gracefully (`take` returns `None`).
//! Callers must not call [`restore`] on the folder of a running job (the engine owns it then).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;

/// Why a snapshot was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Before,
    After,
    BeforeRestore,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Before => "before",
            Kind::After => "after",
            Kind::BeforeRestore => "before-restore",
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Snap {
    pub commit: String,
    /// Previous snapshot of the folder (any job), empty for the first one. Use it as `from` in [`changes`].
    pub parent: String,
    pub job_id: String,
    /// `before`, `after` or `before-restore`.
    pub kind: String,
    /// Local time, `YYYY-MM-DD HH:MM:SS`.
    pub at: String,
    pub title: String,
    /// Files changed versus the previous snapshot.
    pub files: u32,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Change {
    /// `A` added, `M` modified, `D` deleted, `R` renamed (path is the new name).
    pub status: String,
    pub path: String,
}

const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const NO_GIT: &str = "git is not installed";
const EXCLUDES: &str = ".dawnrun/\n.dawnrun-worktrees/\n.git/\nnode_modules/\ntarget/\ndist/\nbuild/\n.next/\n__pycache__/\n*.log\n";

fn git_dir(cwd: &Path) -> PathBuf {
    let dir = cwd.join(".dawnrun").join("snapshots");
    // before 0.4 the repository was `.dawnrun/surumler`
    let legacy = cwd.join(".dawnrun").join("surumler");
    if legacy.is_dir() && !dir.exists() {
        let _ = std::fs::rename(&legacy, &dir);
    }
    dir
}

fn base(cwd: &Path) -> Command {
    let mut c = Command::new("git");
    let mut gd = OsString::from("--git-dir=");
    gd.push(git_dir(cwd));
    let mut wt = OsString::from("--work-tree=");
    wt.push(cwd);
    c.args(["-c", "core.quotepath=false", "-c", "gc.autoDetach=false"]).arg(gd).arg(wt).current_dir(cwd);
    c.stdin(Stdio::null()).env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_INDEX_FILE");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

/// Runs git against the snapshot repo and returns stdout. `index` redirects to a temporary index file.
fn git(cwd: &Path, args: &[&str], index: Option<&Path>) -> Result<Vec<u8>, String> {
    let mut c = base(cwd);
    c.args(args);
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    }
    let out = c.output().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { NO_GIT.to_string() } else { e.to_string() })?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!("git {}: {}", args.first().copied().unwrap_or(""), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn git_text(cwd: &Path, args: &[&str], index: Option<&Path>) -> Result<String, String> {
    git(cwd, args, index).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Creates the private repository on first use.
fn ensure_repo(cwd: &Path) -> Result<(), String> {
    let gd = git_dir(cwd);
    if gd.join("HEAD").is_file() {
        return Ok(());
    }
    std::fs::create_dir_all(&gd).map_err(|e| e.to_string())?;
    git(cwd, &["init", "-q"], None)?;
    for (k, v) in [
        ("user.name", "Dawnrun"),
        ("user.email", "dawnrun@localhost"),
        ("core.autocrlf", "false"),
        ("core.longpaths", "true"),
        ("core.safecrlf", "false"),
        ("commit.gpgsign", "false"),
    ] {
        git(cwd, &["config", k, v], None)?;
    }
    let info = gd.join("info");
    std::fs::create_dir_all(&info).map_err(|e| e.to_string())?;
    std::fs::write(info.join("exclude"), EXCLUDES).map_err(|e| e.to_string())?;
    Ok(())
}

/// Takes a snapshot of the folder. `Ok(None)` when git is missing or the folder does not exist.
pub fn take(cwd: &Path, job_id: &str, kind: Kind, title: &str) -> Result<Option<Snap>, String> {
    if !cwd.is_dir() {
        return Ok(None);
    }
    match ensure_repo(cwd) {
        Err(e) if e == NO_GIT => return Ok(None),
        r => r?,
    }
    git(cwd, &["add", "-A"], None)?;
    let title = title.replace(['\r', '\n'], " ");
    let msg = format!("{}: {}\n\nDawnrun-Job: {}\nDawnrun-Kind: {}\n", kind.as_str(), title.trim(), job_id, kind.as_str());
    git(cwd, &["commit", "-q", "--allow-empty", "--no-verify", "-m", &msg], None)?;
    Ok(log(cwd, &["-1"]).into_iter().next())
}

/// Snapshots of the folder, newest first; optionally only those of one job.
pub fn list(cwd: &Path, job_id: Option<&str>) -> Vec<Snap> {
    log(cwd, &[]).into_iter().filter(|s| job_id.is_none_or(|j| s.job_id == j)).collect()
}

fn log(cwd: &Path, extra: &[&str]) -> Vec<Snap> {
    if !git_dir(cwd).join("HEAD").is_file() {
        return vec![];
    }
    let mut args = vec!["log", "--name-only", "--format=%x1e%H%x1f%P%x1f%ct%x1f%B%x1f"];
    args.extend_from_slice(extra);
    let Ok(text) = git_text(cwd, &args, None) else { return vec![] };
    let mut out = vec![];
    for rec in text.split('\u{1e}').filter(|r| !r.trim().is_empty()) {
        let f: Vec<&str> = rec.split('\u{1f}').collect();
        if f.len() < 5 {
            continue;
        }
        let body = f[3];
        let subject = body.lines().next().unwrap_or("");
        let title = subject.split_once(": ").map(|(_, t)| t).unwrap_or(subject).to_string();
        let trailer = |key: &str| body.lines().find_map(|l| l.strip_prefix(key)).map(|v| v.trim().to_string()).unwrap_or_default();
        let at = f[2]
            .trim()
            .parse::<i64>()
            .ok()
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default();
        out.push(Snap {
            commit: f[0].trim().to_string(),
            parent: f[1].split_whitespace().next().unwrap_or("").to_string(),
            job_id: trailer("Dawnrun-Job: "),
            kind: trailer("Dawnrun-Kind: "),
            at,
            title,
            files: f[4].lines().filter(|l| !l.trim().is_empty()).count() as u32,
        });
    }
    out
}

/// Parses `git diff --name-status -z` output.
fn parse_status(raw: &str) -> Vec<Change> {
    let mut it = raw.split('\0').filter(|s| !s.is_empty());
    let mut out = vec![];
    while let Some(st) = it.next() {
        let letter = st.chars().next().unwrap_or('M');
        if letter == 'R' || letter == 'C' {
            let _old = it.next();
            if let Some(new) = it.next() {
                out.push(Change { status: "R".into(), path: new.into() });
            }
        } else if let Some(p) = it.next() {
            out.push(Change { status: letter.to_string(), path: p.into() });
        }
    }
    out
}

/// A temporary index file inside the snapshot repo, removed on drop.
struct TempIndex(PathBuf);

impl TempIndex {
    fn new(cwd: &Path) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        TempIndex(git_dir(cwd).join(format!("tmp-index-{}-{n}", std::process::id())))
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Files that differ between snapshot `from` (empty = nothing) and `to`; `to == "work"` means the
/// folder as it is now.
pub fn changes(cwd: &Path, from: &str, to: &str) -> Vec<Change> {
    let from = if from.is_empty() { EMPTY_TREE } else { from };
    let tmp;
    let to_ref: String = if to == "work" {
        tmp = TempIndex::new(cwd);
        // Start from the real index so unchanged files are not re-hashed, then pick up the folder.
        let _ = std::fs::copy(git_dir(cwd).join("index"), &tmp.0);
        if git(cwd, &["add", "-A"], Some(&tmp.0)).is_err() {
            return vec![];
        }
        match git_text(cwd, &["write-tree"], Some(&tmp.0)) {
            Ok(t) => t.trim().to_string(),
            Err(_) => return vec![],
        }
    } else {
        to.to_string()
    };
    git_text(cwd, &["diff", "--name-status", "-M", "-z", from, &to_ref, "--"], None).map(|t| parse_status(&t)).unwrap_or_default()
}

/// Writes the files of a snapshot into a NEW folder `dest` (fails if it exists).
pub fn export(cwd: &Path, commit: &str, dest: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    let tmp = TempIndex::new(cwd);
    let run = || -> Result<(), String> {
        git(cwd, &["read-tree", commit], Some(&tmp.0))?;
        let prefix = format!("--prefix={}/", dest.to_string_lossy().trim_end_matches(['/', '\\']));
        git(cwd, &["checkout-index", "-a", "-f", &prefix], Some(&tmp.0))?;
        Ok(())
    };
    match run() {
        Ok(()) => Ok(dest.to_path_buf()),
        Err(e) => {
            let _ = std::fs::remove_dir_all(dest);
            Err(e)
        }
    }
}

/// Makes the folder match snapshot `commit`. First takes a `BeforeRestore` snapshot so this can be
/// undone, then restores the snapshot's files and removes files that are tracked now but absent
/// from it. Excluded paths (`node_modules`, `.git`, ...) are never touched.
/// The caller must make sure no job is running in this folder.
pub fn restore(cwd: &Path, job_id: &str, commit: &str) -> Result<(), String> {
    git(cwd, &["cat-file", "-e", &format!("{commit}^{{commit}}")], None).map_err(|_| crate::i18n::t("snapshot.not_found"))?;
    if take(cwd, job_id, Kind::BeforeRestore, &crate::i18n::t("snapshot.before_restore"))?.is_none() {
        return Err(crate::i18n::t("snapshot.no_git"));
    }
    // Paths in the current state (now HEAD) that the target snapshot does not have.
    let extra = git_text(cwd, &["diff", "--name-status", "--no-renames", "-z", commit, "HEAD", "--"], None)?;
    for ch in parse_status(&extra).into_iter().filter(|c| c.status == "A") {
        let rel = Path::new(&ch.path);
        if rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
            continue;
        }
        let file = cwd.join(rel);
        if std::fs::remove_file(&file).is_ok() {
            let mut dir = file.parent();
            while let Some(d) = dir {
                if d == cwd || std::fs::remove_dir(d).is_err() {
                    break;
                }
                dir = d.parent();
            }
        }
    }
    let tmp = TempIndex::new(cwd);
    git(cwd, &["read-tree", commit], Some(&tmp.0))?;
    git(cwd, &["checkout-index", "-a", "-f"], Some(&tmp.0))?;
    Ok(())
}

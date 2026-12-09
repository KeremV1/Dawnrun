//! Finding agents beyond the usual places: package-manager folders (npm, Scoop, winget, Homebrew, nvm...),
//! `Program Files` and friends on every fixed drive, and a bounded scan of the folders programs usually
//! get installed into. Plus the small cache that remembers what was found.
//!
//! Two tiers: [`known_dirs`] is a short list of folders checked directly (cheap, part of every lookup);
//! [`wide_scan`] walks folders and runs only when everything else found nothing, with a depth limit and a
//! time budget. Every location is a function of [`Roots`], so tests use temp folders.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::locate::{split_version, Located, Roots, Source};
use crate::queue::Agent;

/// Time the wide scan may take.
pub const SCAN_BUDGET: Duration = Duration::from_secs(2);

/// Folder names the scan never enters (lower case).
const SKIP: &[&str] = &["node_modules", ".git", "$recycle.bin", "system volume information", "windows", ".cache", "target", "cache"];

/// Common top-level folder names on a drive where people put programs.
const DRIVE_FOLDERS: &[&str] = &["Programs", "Tools", "Apps", "Software", "Dev", "bin"];

fn first_file(dir: &Path, names: &[String]) -> Option<PathBuf> {
    names.iter().map(|n| dir.join(n)).find(|p| p.is_file())
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    // an unreadable folder (WindowsApps without rights, a missing drive) is simply empty
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect();
    v.sort();
    v
}

/// Version folders (`v20.11.1`, `20.1.0`) of `dir`, newest first.
fn versions_newest_first(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<(Vec<u64>, PathBuf)> = subdirs(dir)
        .into_iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_string_lossy().to_string();
            let (nums, _) = split_version(name.strip_prefix('v').unwrap_or(&name), "")?;
            Some((nums, p))
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().map(|(_, p)| p).collect()
}

/// `prefix=` from `~/.npmrc` (the folder npm installs global programs into).
fn npmrc_prefix(roots: &Roots) -> Option<PathBuf> {
    let text = std::fs::read_to_string(roots.home.join(".npmrc")).ok()?;
    text.lines().find_map(|l| {
        let v = l.trim().strip_prefix("prefix")?.trim_start().strip_prefix('=')?.trim().trim_matches('"');
        let v = v.strip_prefix("~/").map_or_else(|| PathBuf::from(v), |rest| roots.home.join(rest));
        (!v.as_os_str().is_empty()).then_some(v)
    })
}

/// Folders checked directly for the program (not their children), most likely first.
pub fn known_dirs(roots: &Roots) -> Vec<PathBuf> {
    let mut d: Vec<PathBuf> = Vec::new();
    let home = &roots.home;
    let local = roots.local_app_data.clone().unwrap_or_else(|| home.join("AppData").join("Local"));
    // npm's global folder: on Windows the prefix itself, elsewhere its bin
    let npm_bin = |p: PathBuf| if roots.os == "windows" { p } else { p.join("bin") };
    if let Some(p) = &roots.npm_prefix_env {
        d.push(npm_bin(p.clone()));
    }
    if let Some(p) = npmrc_prefix(roots) {
        d.push(npm_bin(p));
    }
    d.push(home.join(".local").join("bin"));
    d.push(home.join(".bun").join("bin"));
    d.push(home.join(".volta").join("bin"));
    if roots.os == "windows" {
        if let Some(a) = &roots.app_data {
            d.push(a.join("npm"));
        }
        d.push(home.join("scoop").join("shims"));
        if let Some(s) = &roots.scoop {
            d.push(s.join("shims"));
        }
        d.extend(roots.drives.iter().map(|x| x.join("scoop").join("shims")));
        d.push(local.join("Microsoft").join("WinGet").join("Links"));
        d.push(local.join("Microsoft").join("WindowsApps"));
        d.push(local.join("agy").join("bin"));
    } else {
        d.push(home.join(".npm-global").join("bin"));
        d.push(home.join(".npm-packages").join("bin"));
        d.push(roots.fs_root.join("opt").join("homebrew").join("bin"));
        d.push(roots.fs_root.join("usr").join("local").join("bin"));
        d.push(roots.fs_root.join("home").join("linuxbrew").join(".linuxbrew").join("bin"));
        for v in versions_newest_first(&home.join(".nvm").join("versions").join("node")) {
            d.push(v.join("bin"));
        }
        for base in [home.join(".local/share/fnm"), home.join(".fnm"), home.join("Library/Application Support/fnm")] {
            for v in versions_newest_first(&base.join("node-versions")) {
                d.push(v.join("installation").join("bin"));
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    d.retain(|p| seen.insert(p.clone()));
    d
}

/// The first of `names` found directly in a known folder.
pub fn find_known(roots: &Roots, names: &[String]) -> Option<PathBuf> {
    known_dirs(roots).iter().find_map(|d| first_file(d, names))
}

/// Windows Store packages: `<drive>\Program Files\WindowsApps\OpenAI.Codex_*\[app\resources\]codex.exe`.
/// The folder often cannot be listed (access denied); then there is simply nothing to find here.
fn windows_apps(roots: &Roots, names: &[String]) -> Option<PathBuf> {
    for drive in &roots.drives {
        let apps = drive.join("Program Files").join("WindowsApps");
        let mut pkgs: Vec<PathBuf> = subdirs(&apps).into_iter().filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("OpenAI.Codex_"))).collect();
        pkgs.reverse(); // newest-looking name first
        for p in pkgs {
            for dir in [p.join("app").join("resources"), p.join("app"), p] {
                if let Some(f) = first_file(&dir, names) {
                    return Some(f);
                }
            }
        }
    }
    None
}

/// Breadth-first: looks for `names` in `root` and down to `depth` levels below it.
fn scan(root: &Path, depth: usize, names: &[String], deadline: Instant) -> Option<PathBuf> {
    let mut level = vec![root.to_path_buf()];
    for d in 0..=depth {
        let mut next = Vec::new();
        for dir in &level {
            if Instant::now() >= deadline {
                return None;
            }
            if let Some(f) = first_file(dir, names) {
                return Some(f);
            }
            if d < depth {
                next.extend(subdirs(dir).into_iter().filter(|p| !p.file_name().is_some_and(|n| SKIP.contains(&n.to_string_lossy().to_lowercase().as_str()))));
            }
        }
        level = next;
    }
    None
}

/// (folder, depth) pairs the wide scan walks, most likely first.
fn scan_roots(roots: &Roots) -> Vec<(PathBuf, usize)> {
    let mut r: Vec<(PathBuf, usize)> = Vec::new();
    let home = &roots.home;
    if roots.os == "windows" {
        let local = roots.local_app_data.clone().unwrap_or_else(|| home.join("AppData").join("Local"));
        r.push((local.join("Microsoft").join("WinGet").join("Packages"), 2));
        r.push((local.join("Programs"), 3));
        r.push((home.join("scoop").join("apps"), 3));
        if let Some(s) = &roots.scoop {
            r.push((s.join("apps"), 3));
        }
        for drive in &roots.drives {
            r.push((drive.join("scoop").join("apps"), 3));
            r.push((drive.join("Program Files"), 3));
            r.push((drive.join("Program Files (x86)"), 3));
            for f in DRIVE_FOLDERS {
                r.push((drive.join(f), 2));
            }
        }
    } else {
        r.push((roots.fs_root.join("opt"), 2));
        r.push((home.join(".local").join("share"), 2));
        r.push((home.join("Applications"), 3));
    }
    let mut seen = std::collections::HashSet::new();
    r.retain(|(p, _)| seen.insert(p.clone()));
    r
}

/// How long a scan that found nothing is trusted: an agent that is not installed must not cost a scan on
/// every quota refresh and job start.
pub const MISS_TTL: Duration = Duration::from_secs(10 * 60);

/// Programs the wide scan failed to find, and when.
#[derive(Default)]
pub struct Misses(Mutex<Vec<(Vec<String>, Instant)>>);

impl Misses {
    pub const fn new() -> Misses {
        Misses(Mutex::new(Vec::new()))
    }

    pub fn forget(&self) {
        if let Ok(mut m) = self.0.lock() {
            m.clear();
        }
    }

    /// The wide scan, skipped while an earlier scan for the same names found nothing less than `ttl` ago.
    pub fn scan(&self, roots: &Roots, names: &[String], budget: Duration, ttl: Duration) -> Option<PathBuf> {
        if self.0.lock().is_ok_and(|m| m.iter().any(|(n, at)| n == names && at.elapsed() < ttl)) {
            return None;
        }
        let found = wide_scan(roots, names, budget);
        if let Ok(mut m) = self.0.lock() {
            m.retain(|(n, _)| n != names);
            if found.is_none() {
                m.push((names.to_vec(), Instant::now()));
            }
        }
        found
    }
}

/// The process-wide memory of failed scans.
static MISSES: Misses = Misses::new();

/// Forgets every failed scan (the user asked to check again, or an agent was just installed).
pub fn forget_misses() {
    MISSES.forget();
}

/// [`Misses::scan`] with the process-wide memory.
pub fn wide_scan_remembering_misses(roots: &Roots, names: &[String], budget: Duration, ttl: Duration) -> Option<PathBuf> {
    MISSES.scan(roots, names, budget, ttl)
}

/// The slow tier: Store packages, then the bounded walk. Gives up after `budget`.
pub fn wide_scan(roots: &Roots, names: &[String], budget: Duration) -> Option<PathBuf> {
    let deadline = Instant::now() + budget;
    if roots.os == "windows" {
        if let Some(p) = windows_apps(roots, names) {
            return Some(p);
        }
    }
    scan_roots(roots).into_iter().find_map(|(root, depth)| scan(&root, depth, names, deadline))
}

/// Fixed drives of this computer (`C:\`, `D:\`...). Network, removable and optical drives are left out:
/// asking them can block.
#[cfg(windows)]
pub fn fixed_drives() -> Vec<PathBuf> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_FIXED: u32 = 3;
    // SAFETY: plain Win32 queries; the buffer is a NUL-terminated wide string that lives through the call
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = (b'A' + i) as char;
            let wide: Vec<u16> = format!("{letter}:\\").encode_utf16().chain(std::iter::once(0)).collect();
            (unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_FIXED).then(|| PathBuf::from(format!("{letter}:\\")))
        })
        .collect()
}

#[cfg(not(windows))]
pub fn fixed_drives() -> Vec<PathBuf> {
    Vec::new()
}

// ---------------------------------------------------------------- the cache

#[derive(Serialize, Deserialize)]
struct Entry {
    path: String,
    /// `Source::key` of the find.
    source: String,
    /// The editor's name when the source is an editor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    editor: Option<String>,
}

type Cache = BTreeMap<String, Entry>;

/// One writer at a time inside this process (the three agents are looked up side by side).
static WRITE: Mutex<()> = Mutex::new(());

fn read(file: &Path) -> Cache {
    std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// The remembered program of `agent`, when it still exists.
pub fn cache_get(file: &Path, agent: Agent) -> Option<Located> {
    let e = read(file).remove(agent.key())?;
    let path = PathBuf::from(&e.path);
    if !path.is_file() {
        return None;
    }
    let source = match e.source.as_str() {
        "path" => Source::Path,
        "desktop" => Source::DesktopApp,
        "editor" => Source::Editor(e.editor.unwrap_or_default()),
        _ => Source::Installer,
    };
    Some(Located { path, source })
}

/// Forgets the remembered program of `agent` (after an install or update: the next lookup finds it again,
/// wherever it now is).
pub fn cache_forget(file: &Path, agent: Agent) {
    let _guard = WRITE.lock();
    let mut cache = read(file);
    if cache.remove(agent.key()).is_none() {
        return;
    }
    if let Ok(text) = serde_json::to_string_pretty(&cache) {
        let tmp = file.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, file).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Remembers a find (rewrites the file only when something changed). Failures are ignored: the cache is
/// an optimisation.
pub fn cache_put(file: &Path, agent: Agent, found: &Located) {
    let _guard = WRITE.lock();
    let mut cache = read(file);
    let entry = Entry {
        path: found.path.to_string_lossy().to_string(),
        source: found.source.key().to_string(),
        editor: match &found.source {
            Source::Editor(e) => Some(e.clone()),
            _ => None,
        },
    };
    if cache.get(agent.key()).is_some_and(|old| old.path == entry.path && old.source == entry.source && old.editor == entry.editor) {
        return;
    }
    cache.insert(agent.key().to_string(), entry);
    let Ok(text) = serde_json::to_string_pretty(&cache) else { return };
    let tmp = file.with_extension("json.tmp");
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, file).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

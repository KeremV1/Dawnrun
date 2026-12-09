//! Finding the agent programs on this computer.
//!
//! Order: the path the user set in Settings (and nothing else when it is set) -> the remembered find (when
//! it still exists) -> PATH -> the agent's own install locations -> the desktop app -> the extension of a
//! VS Code family editor (newest version wins) -> package-manager and common program folders on every
//! fixed drive -> a bounded scan (see `discover`). Antigravity's desktop app and editor do not carry `agy`:
//! only PATH, its installer's folder and the folders after them count.
//!
//! The layout of every system is a pure function of [`Roots`] (os, arch, home, app-data folder), so the
//! tests check the Windows, macOS and Linux layouts with temp folders on any host.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::discover;
use crate::defaults::Settings;
use crate::queue::Agent;

/// Where an agent program was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The path set by hand in Settings.
    Custom,
    /// A folder on PATH (npm, Homebrew, the user's shell setup).
    Path,
    /// The agent's own installer location (`~/.local/bin`, `~/.claude/local`, `%LOCALAPPDATA%\agy\bin`).
    Installer,
    /// The agent's desktop app (Codex app, Claude desktop app).
    DesktopApp,
    /// An editor extension: "VS Code", "VS Code Insiders", "Cursor", "Windsurf" or "VSCodium".
    Editor(String),
}

impl Source {
    /// The name the window gets: custom | path | installer | desktop | editor.
    pub fn key(&self) -> &'static str {
        match self {
            Source::Custom => "custom",
            Source::Path => "path",
            Source::Installer => "installer",
            Source::DesktopApp => "desktop",
            Source::Editor(_) => "editor",
        }
    }
}

/// A found agent program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Located {
    pub path: PathBuf,
    #[serde(skip)]
    pub source: Source,
}

/// The folders discovery looks in. Real runs use [`Roots::real`]; tests point them at temp folders.
#[derive(Clone, Debug)]
pub struct Roots {
    pub home: PathBuf,
    /// Windows `%APPDATA%`; macOS and Linux derive theirs from `home`.
    pub app_data: Option<PathBuf>,
    /// `std::env::consts::OS` / `ARCH` values ("windows" | "macos" | "linux", "x86_64" | "aarch64").
    pub os: &'static str,
    pub arch: &'static str,
    /// Windows `%LOCALAPPDATA%` (falls back to `home\AppData\Local`).
    pub local_app_data: Option<PathBuf>,
    /// Windows fixed drives (`C:\`, `D:\`...); empty elsewhere.
    pub drives: Vec<PathBuf>,
    /// Windows `%SCOOP%`.
    pub scoop: Option<PathBuf>,
    /// `NPM_CONFIG_PREFIX`.
    pub npm_prefix_env: Option<PathBuf>,
    /// The file system root for absolute system folders (`/opt`, `/usr/local`); `/` for real runs.
    pub fs_root: PathBuf,
}

impl Roots {
    pub fn real() -> Option<Roots> {
        Some(Roots {
            home: super::home()?,
            app_data: std::env::var_os("APPDATA").map(PathBuf::from),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            drives: discover::fixed_drives(),
            scoop: std::env::var_os("SCOOP").map(PathBuf::from),
            npm_prefix_env: std::env::var_os("NPM_CONFIG_PREFIX").map(PathBuf::from),
            fs_root: PathBuf::from("/"),
        })
    }

    /// Roots with only the basics set (tests fill in what they need).
    pub fn basic(home: PathBuf, app_data: Option<PathBuf>, os: &'static str, arch: &'static str) -> Roots {
        Roots { home, app_data, os, arch, local_app_data: None, drives: Vec::new(), scoop: None, npm_prefix_env: None, fs_root: PathBuf::from("/nonexistent-root") }
    }

    fn exe(&self, name: &str) -> String {
        if self.os == "windows" { format!("{name}.exe") } else { name.to_string() }
    }

    /// The editors' extension folders, in preference order.
    fn editors(&self) -> Vec<(&'static str, PathBuf)> {
        [(".vscode", "VS Code"), (".vscode-insiders", "VS Code Insiders"), (".cursor", "Cursor"), (".windsurf", "Windsurf"), (".vscode-oss", "VSCodium")]
            .into_iter()
            .map(|(dir, label)| (label, self.home.join(dir).join("extensions")))
            .collect()
    }

    /// Where the Claude desktop app keeps the Claude Code versions it downloads.
    fn claude_desktop_dir(&self) -> Option<PathBuf> {
        let base = match self.os {
            "windows" => self.app_data.clone()?.join("Claude"),
            "macos" => self.home.join("Library").join("Application Support").join("Claude"),
            _ => self.home.join(".config").join("Claude"),
        };
        Some(base.join("claude-code"))
    }

    /// The platform suffix of an extension folder name: `win32-x64`, `darwin-arm64`, `linux-x64`.
    fn extension_platform(&self) -> String {
        let os = match self.os {
            "windows" => "win32",
            "macos" => "darwin",
            _ => "linux",
        };
        format!("{os}-{}", if self.arch == "aarch64" { "arm64" } else { "x64" })
    }
}

/// `openai.chatgpt-26.1120.50957-win32-x64` with prefix `openai.chatgpt-` -> ([26, 1120, 50957], "win32-x64").
pub(super) fn split_version(name: &str, prefix: &str) -> Option<(Vec<u64>, String)> {
    let rest = name.strip_prefix(prefix)?;
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
    let nums: Vec<u64> = rest[..end].split('.').filter(|s| !s.is_empty()).map(|s| s.parse().ok()).collect::<Option<_>>()?;
    if nums.is_empty() {
        return None;
    }
    Some((nums, rest[end..].trim_start_matches('-').to_string()))
}

/// 2 = built for this system, 1 = no platform in the name, 0 = another platform.
fn platform_rank(suffix: &str, roots: &Roots) -> u8 {
    if suffix == roots.extension_platform() {
        2
    } else if suffix.is_empty() {
        1
    } else {
        0
    }
}

type Rank = (u8, Vec<u64>);

/// The best (platform, then numerically newest version) folder `<prefix><version>[-platform]` in `dir`
/// whose binary exists.
fn best_in(dir: &Path, prefix: &str, bin_in: &dyn Fn(&Path) -> PathBuf, roots: &Roots) -> Option<(Rank, PathBuf)> {
    let mut best: Option<(Rank, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some((version, suffix)) = split_version(&name, prefix) else { continue };
        let bin = bin_in(&entry.path());
        if !bin.is_file() {
            continue;
        }
        let key = (platform_rank(&suffix, roots), version);
        if best.as_ref().is_none_or(|(k, _)| key > *k) {
            best = Some((key, bin));
        }
    }
    best
}

/// The newest extension binary over all editors. Ties go to the editor listed first.
fn editor_extension(roots: &Roots, prefix: &str, bin_in: &dyn Fn(&Path) -> PathBuf) -> Option<Located> {
    let mut best: Option<(Rank, PathBuf, &str)> = None;
    for (label, dir) in roots.editors() {
        if let Some((key, bin)) = best_in(&dir, prefix, bin_in, roots) {
            if best.as_ref().is_none_or(|(k, _, _)| key > *k) {
                best = Some((key, bin, label));
            }
        }
    }
    best.map(|(_, path, label)| Located { path, source: Source::Editor(label.to_string()) })
}

/// `<claude-code dir>/<version>/claude(.exe)`, newest version.
fn claude_desktop(roots: &Roots) -> Option<Located> {
    let dir = roots.claude_desktop_dir()?;
    let name = roots.exe("claude");
    let mut best: Option<(Vec<u64>, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let Some((version, _)) = split_version(&entry.file_name().to_string_lossy(), "") else { continue };
        let bin = entry.path().join(&name);
        if bin.is_file() && best.as_ref().is_none_or(|(v, _)| version > *v) {
            best = Some((version, bin));
        }
    }
    best.map(|(_, path)| Located { path, source: Source::DesktopApp })
}

fn on_path(path_var: Option<&OsStr>, names: &[&str]) -> Option<PathBuf> {
    std::env::split_paths(path_var?).find_map(|dir| names.iter().map(|n| dir.join(n)).find(|p| p.is_file()))
}

/// The Codex desktop app: the Windows Store package or the macOS bundle. `probe_system` = false in tests
/// (no PowerShell, no `/Applications`).
fn codex_desktop(roots: &Roots, probe_system: bool) -> Option<Located> {
    #[cfg(windows)]
    if probe_system && roots.os == "windows" {
        use std::os::windows::process::CommandExt;
        if let Ok(out) = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "(Get-AppxPackage -Name OpenAI.Codex | Sort-Object Version -Descending | Select-Object -First 1).InstallLocation"])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output()
        {
            let loc = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let p = Path::new(&loc).join("app").join("resources").join("codex.exe");
            if !loc.is_empty() && p.is_file() {
                return Some(Located { path: p, source: Source::DesktopApp });
            }
        }
    }
    if roots.os == "macos" {
        let mut bundles = vec![roots.home.join("Applications").join("Codex.app")];
        if probe_system {
            bundles.insert(0, PathBuf::from("/Applications/Codex.app"));
        }
        for b in bundles {
            for p in [b.join("Contents").join("Resources").join("codex"), b.join("Contents").join("MacOS").join("codex")] {
                if p.is_file() {
                    return Some(Located { path: p, source: Source::DesktopApp });
                }
            }
        }
    }
    None
}

/// The program file names of an agent on this system, in preference order.
fn names_of(agent: Agent, roots: &Roots) -> Vec<String> {
    let mut names = vec![roots.exe(match agent {
        Agent::Codex => "codex",
        Agent::Claude => "claude",
        Agent::Antigravity => "agy",
    })];
    if agent == Agent::Claude && roots.os == "windows" {
        names.push("claude.cmd".into());
    }
    names
}

/// The quick checks over the given roots: PATH, installer, desktop app, editor extension, package-manager
/// folders. Nothing here walks folders.
pub fn locate_auto_in(agent: Agent, roots: &Roots, path_var: Option<&OsStr>, probe_system: bool) -> Option<Located> {
    locate_classic(agent, roots, path_var, probe_system).or_else(|| {
        let path = discover::find_known(roots, &names_of(agent, roots))?;
        Some(Located { path, source: Source::Installer })
    })
}

/// Everything automatic: remembered find, quick checks, then the bounded wide scan (skipped while a scan
/// that found nothing is younger than `miss_ttl`). A new find is remembered in `cache`.
pub fn resolve_in(agent: Agent, roots: &Roots, path_var: Option<&OsStr>, probe_system: bool, cache: Option<&Path>, budget: std::time::Duration, miss_ttl: std::time::Duration) -> Option<Located> {
    if let Some(l) = cache.and_then(|c| discover::cache_get(c, agent)) {
        return Some(l);
    }
    let found = locate_auto_in(agent, roots, path_var, probe_system).or_else(|| {
        let path = discover::wide_scan_remembering_misses(roots, &names_of(agent, roots), budget, miss_ttl)?;
        Some(Located { path, source: Source::Installer })
    })?;
    if let Some(c) = cache {
        discover::cache_put(c, agent, &found);
    }
    Some(found)
}

fn locate_classic(agent: Agent, roots: &Roots, path_var: Option<&OsStr>, probe_system: bool) -> Option<Located> {
    match agent {
        Agent::Codex => {
            let exe = roots.exe("codex");
            if let Some(path) = on_path(path_var, &[exe.as_str()]) {
                return Some(Located { path, source: Source::Path });
            }
            if let Some(l) = codex_desktop(roots, probe_system) {
                return Some(l);
            }
            let bin = super::vscode_bin_dir(roots.os, roots.arch);
            editor_extension(roots, "openai.chatgpt-", &|d| d.join("bin").join(&bin).join(&exe))
        }
        Agent::Antigravity => {
            let exe = roots.exe("agy");
            if let Some(path) = on_path(path_var, &[exe.as_str()]) {
                return Some(Located { path, source: Source::Path });
            }
            // the official installer: %LOCALAPPDATA%\agy\bin on Windows, ~/.local/bin elsewhere
            let install = if roots.os == "windows" {
                roots.home.join("AppData").join("Local").join("agy").join("bin").join(&exe)
            } else {
                roots.home.join(".local").join("bin").join(&exe)
            };
            install.is_file().then_some(Located { path: install, source: Source::Installer })
        }
        Agent::Claude => {
            let exe = roots.exe("claude");
            let mut names = vec![exe.clone()];
            if roots.os == "windows" {
                names.push("claude.cmd".into());
            }
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            if let Some(path) = on_path(path_var, &names) {
                return Some(Located { path, source: Source::Path });
            }
            let installs = [roots.home.join(".local").join("bin").join(&exe), roots.home.join(".claude").join("local").join(&exe)];
            if let Some(path) = installs.into_iter().find(|p| p.is_file()) {
                return Some(Located { path, source: Source::Installer });
            }
            if let Some(l) = claude_desktop(roots) {
                return Some(l);
            }
            editor_extension(roots, "anthropic.claude-code-", &|d| d.join("resources").join("native-binary").join(&exe))
        }
    }
}

/// The path set by hand in Settings for this agent ("" = automatic).
pub fn custom_path(agent: Agent, settings: &Settings) -> &str {
    settings.agents.get(agent).path.trim()
}

/// True when the user set a path and it is not a file. Nothing else is used then.
pub fn custom_path_invalid(agent: Agent, settings: &Settings) -> bool {
    let p = custom_path(agent, settings);
    !p.is_empty() && !Path::new(p).is_file()
}

/// Finds the agent: the path from Settings when set (and nothing else), else automatic discovery
/// without a remembered find.
pub fn locate(agent: Agent, settings: &Settings) -> Option<Located> {
    locate_cached(agent, settings, None)
}

/// Like [`locate`], with the remembered finds in `cache` (a file under the queue's `Logs/.data/`).
/// May take a couple of seconds the first time nothing is found: call it off the UI thread.
pub fn locate_cached(agent: Agent, settings: &Settings, cache: Option<&Path>) -> Option<Located> {
    let custom = custom_path(agent, settings);
    if !custom.is_empty() {
        let path = PathBuf::from(custom);
        return path.is_file().then_some(Located { path, source: Source::Custom });
    }
    locate_auto_cached(agent, cache)
}

/// Automatic discovery only (ignores Settings and the cache).
pub fn locate_auto(agent: Agent) -> Option<Located> {
    locate_auto_cached(agent, None)
}

fn locate_auto_cached(agent: Agent, cache: Option<&Path>) -> Option<Located> {
    let roots = Roots::real()?;
    resolve_in(agent, &roots, std::env::var_os("PATH").as_deref(), true, cache, discover::SCAN_BUDGET, discover::MISS_TTL)
}

/// The program path for an agent named "codex" | "claude" | "antigravity", honouring the Settings of queue `qp`.
/// An unknown name means Codex.
pub fn find_for(name: &str, qp: &crate::paths::QueuePaths) -> Option<PathBuf> {
    let agent = Agent::parse(name).unwrap_or(Agent::Codex);
    locate_cached(agent, &Settings::load(qp), Some(&qp.agent_paths)).map(|l| l.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(t: &Path, os: &'static str) -> Roots {
        Roots::basic(t.join("home"), Some(t.join("appdata")), os, "x86_64")
    }

    fn touch(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }

    #[test]
    fn versions_compare_numerically() {
        let (a, sa) = split_version("openai.chatgpt-26.1120.50957-win32-x64", "openai.chatgpt-").unwrap();
        assert_eq!(a, vec![26, 1120, 50957]);
        assert_eq!(sa, "win32-x64");
        let (b, _) = split_version("openai.chatgpt-26.999.1-win32-x64", "openai.chatgpt-").unwrap();
        assert!(a > b); // lexicographically "26.999" would win
        assert!(split_version("other.ext-1.0.0", "openai.chatgpt-").is_none());
    }

    #[test]
    fn newest_codex_extension_across_editors_wins() {
        let t = tempfile::tempdir().unwrap();
        let r = roots(t.path(), "windows");
        let bin = |ed: &str, ver: &str| r.home.join(ed).join("extensions").join(format!("openai.chatgpt-{ver}-win32-x64")).join("bin").join("windows-x86_64").join("codex.exe");
        touch(&bin(".vscode", "26.9.1"));
        touch(&bin(".cursor", "26.1120.50957"));
        touch(&bin(".vscode", "26.1120.2")); // older than the Cursor one, newer than 26.9.1
        let got = locate_auto_in(Agent::Codex, &r, None, false).unwrap();
        assert_eq!(got.source, Source::Editor("Cursor".into()));
        assert!(got.path.ends_with("codex.exe") && got.path.to_string_lossy().contains("26.1120.50957"));
    }

    #[test]
    fn every_editor_root_is_searched_with_the_right_label() {
        let t = tempfile::tempdir().unwrap();
        for (dir, label) in [(".vscode", "VS Code"), (".vscode-insiders", "VS Code Insiders"), (".cursor", "Cursor"), (".windsurf", "Windsurf"), (".vscode-oss", "VSCodium")] {
            let tmp = t.path().join(label.replace(' ', "_"));
            let r = roots(&tmp, "linux");
            touch(&r.home.join(dir).join("extensions/anthropic.claude-code-2.1.1-linux-x64/resources/native-binary/claude"));
            touch(&r.home.join(dir).join("extensions/openai.chatgpt-26.1.1-linux-x64/bin/linux-x86_64/codex"));
            assert_eq!(locate_auto_in(Agent::Claude, &r, None, false).unwrap().source, Source::Editor(label.into()));
            assert_eq!(locate_auto_in(Agent::Codex, &r, None, false).unwrap().source, Source::Editor(label.into()));
        }
    }

    #[test]
    fn claude_extension_prefers_this_platform_and_ties_go_to_first_editor() {
        let t = tempfile::tempdir().unwrap();
        let r = roots(t.path(), "linux");
        let ext = |ed: &str, folder: &str| r.home.join(ed).join("extensions").join(folder).join("resources").join("native-binary").join("claude");
        touch(&ext(".vscode", "anthropic.claude-code-2.1.400-darwin-arm64"));
        touch(&ext(".vscode", "anthropic.claude-code-2.1.332-linux-x64"));
        touch(&ext(".windsurf", "anthropic.claude-code-2.1.332-linux-x64"));
        let got = locate_auto_in(Agent::Claude, &r, None, false).unwrap();
        assert_eq!(got.source, Source::Editor("VS Code".into()));
        assert!(got.path.to_string_lossy().contains("2.1.332-linux-x64"));
    }

    #[test]
    fn exe_naming_per_os() {
        let t = tempfile::tempdir().unwrap();
        let w = roots(&t.path().join("w"), "windows");
        touch(&w.home.join(".local/bin/claude.exe"));
        let got = locate_auto_in(Agent::Claude, &w, None, false).unwrap();
        assert!(got.path.ends_with("claude.exe") && got.source == Source::Installer);
        let l = roots(&t.path().join("l"), "linux");
        touch(&l.home.join(".claude/local/claude"));
        let got = locate_auto_in(Agent::Claude, &l, None, false).unwrap();
        assert!(got.path.ends_with("claude") && got.source == Source::Installer);
        // a Windows-named binary is not a candidate on Linux
        let l2 = roots(&t.path().join("l2"), "linux");
        touch(&l2.home.join(".local/bin/claude.exe"));
        assert!(locate_auto_in(Agent::Claude, &l2, None, false).is_none());
    }

    #[test]
    fn order_path_then_installer_then_desktop_then_editor() {
        let t = tempfile::tempdir().unwrap();
        let r = roots(t.path(), "macos");
        touch(&r.home.join(".vscode/extensions/anthropic.claude-code-2.0.1-darwin-x64/resources/native-binary/claude"));
        assert_eq!(locate_auto_in(Agent::Claude, &r, None, false).unwrap().source, Source::Editor("VS Code".into()));
        touch(&r.home.join("Library/Application Support/Claude/claude-code/2.1.9/claude"));
        touch(&r.home.join("Library/Application Support/Claude/claude-code/2.1.10/claude"));
        let got = locate_auto_in(Agent::Claude, &r, None, false).unwrap();
        assert_eq!(got.source, Source::DesktopApp);
        assert!(got.path.to_string_lossy().contains("2.1.10"));
        touch(&r.home.join(".local/bin/claude"));
        assert_eq!(locate_auto_in(Agent::Claude, &r, None, false).unwrap().source, Source::Installer);
        let bindir = t.path().join("bin");
        touch(&bindir.join("claude"));
        let path_var = std::env::join_paths([&bindir]).unwrap();
        assert_eq!(locate_auto_in(Agent::Claude, &r, Some(&path_var), false).unwrap().source, Source::Path);
    }

    #[test]
    fn desktop_app_locations_on_each_os() {
        let t = tempfile::tempdir().unwrap();
        let w = roots(&t.path().join("w"), "windows");
        touch(&w.app_data.clone().unwrap().join("Claude/claude-code/2.1.5/claude.exe"));
        assert_eq!(locate_auto_in(Agent::Claude, &w, None, false).unwrap().source, Source::DesktopApp);
        let l = roots(&t.path().join("l"), "linux");
        touch(&l.home.join(".config/Claude/claude-code/2.1.5/claude"));
        assert_eq!(locate_auto_in(Agent::Claude, &l, None, false).unwrap().source, Source::DesktopApp);
        let m = roots(&t.path().join("m"), "macos");
        touch(&m.home.join("Applications/Codex.app/Contents/Resources/codex"));
        assert_eq!(locate_auto_in(Agent::Codex, &m, None, false).unwrap().source, Source::DesktopApp);
    }

    #[test]
    fn custom_path_is_exclusive() {
        let t = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        assert!(!custom_path_invalid(Agent::Codex, &s));
        s.agents.codex.path = t.path().join("missing").to_string_lossy().to_string();
        assert!(custom_path_invalid(Agent::Codex, &s));
        assert!(locate(Agent::Codex, &s).is_none());
        let real = t.path().join("codex-x");
        touch(&real);
        s.agents.codex.path = format!("  {}  ", real.display());
        let got = locate(Agent::Codex, &s).unwrap();
        assert_eq!(got.source, Source::Custom);
        assert!(!custom_path_invalid(Agent::Codex, &s));
    }

    // ---- package-manager folders, other drives, the wide scan, the cache

    fn win(t: &Path) -> Roots {
        let mut r = roots(t, "windows");
        r.local_app_data = Some(t.join("local"));
        r.drives = vec![t.join("C"), t.join("D")];
        r
    }

    fn found(agent: Agent, r: &Roots) -> Located {
        locate_auto_in(agent, r, None, false).unwrap_or_else(|| panic!("{agent:?} not found"))
    }

    #[test]
    fn windows_package_manager_folders() {
        let t = tempfile::tempdir().unwrap();
        let cases: [(Agent, &str); 7] = [
            (Agent::Claude, "appdata/npm/claude.cmd"),
            (Agent::Codex, "home/scoop/shims/codex.exe"),
            (Agent::Codex, "D/scoop/shims/codex.exe"),
            (Agent::Claude, "local/Microsoft/WinGet/Links/claude.exe"),
            (Agent::Codex, "local/Microsoft/WindowsApps/codex.exe"),
            (Agent::Antigravity, "local/agy/bin/agy.exe"),
            (Agent::Codex, "home/.local/bin/codex.exe"),
        ];
        for (n, (agent, rel)) in cases.into_iter().enumerate() {
            let tmp = t.path().join(n.to_string());
            let r = win(&tmp);
            assert!(locate_auto_in(agent, &r, None, false).is_none());
            touch(&tmp.join(rel));
            let got = found(agent, &r);
            assert!(got.path.ends_with(Path::new(rel).file_name().unwrap()), "{rel}");
            assert_eq!(got.source, Source::Installer);
        }
    }

    #[test]
    fn npm_prefix_from_env_and_npmrc() {
        let t = tempfile::tempdir().unwrap();
        let mut r = win(&t.path().join("a"));
        r.npm_prefix_env = Some(t.path().join("a/custom-npm"));
        touch(&t.path().join("a/custom-npm/claude.cmd"));
        assert!(found(Agent::Claude, &r).path.starts_with(t.path().join("a/custom-npm")));
        let r = win(&t.path().join("b"));
        std::fs::create_dir_all(&r.home).unwrap();
        std::fs::write(r.home.join(".npmrc"), format!("registry=x\nprefix={}\n", t.path().join("b/npmglobal").display())).unwrap();
        touch(&t.path().join("b/npmglobal/codex.exe"));
        assert!(found(Agent::Codex, &r).path.starts_with(t.path().join("b/npmglobal")));
    }

    #[test]
    fn unix_package_manager_folders_and_newest_node_version() {
        let t = tempfile::tempdir().unwrap();
        for rel in [".npm-global/bin", ".bun/bin", ".volta/bin", "opt/homebrew/bin", "usr/local/bin"] {
            let tmp = t.path().join(rel.replace('/', "_"));
            let mut r = roots(&tmp, "macos");
            r.fs_root = tmp.join("fs");
            let base = if rel.starts_with('.') { r.home.clone() } else { r.fs_root.clone() };
            touch(&base.join(rel).join("claude"));
            assert!(found(Agent::Claude, &r).path.starts_with(base.join(rel)), "{rel}");
        }
        let r = roots(&t.path().join("nvm"), "linux");
        for v in ["v18.9.0", "v20.11.1", "v20.2.0"] {
            touch(&r.home.join(".nvm/versions/node").join(v).join("bin/codex"));
        }
        assert!(found(Agent::Codex, &r).path.to_string_lossy().contains("v20.11.1"));
        let r = roots(&t.path().join("fnm"), "linux");
        touch(&r.home.join(".local/share/fnm/node-versions/v22.1.0/installation/bin/agy"));
        assert_eq!(found(Agent::Antigravity, &r).source, Source::Installer);
    }

    const BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

    fn wide(agent: Agent, r: &Roots) -> Option<PathBuf> {
        discover::wide_scan(r, &names_of(agent, r), BUDGET)
    }

    #[test]
    fn wide_scan_finds_programs_on_every_drive() {
        let t = tempfile::tempdir().unwrap();
        let cases: [(Agent, &str); 6] = [
            (Agent::Claude, "D/Program Files/Anthropic/Claude/claude.exe"),
            (Agent::Codex, "C/Program Files (x86)/OpenAI/bin/codex.exe"),
            (Agent::Codex, "local/Programs/Codex/resources/codex.exe"),
            (Agent::Antigravity, "D/Tools/agy/agy.exe"),
            (Agent::Claude, "D/Programs/claude.exe"),
            (Agent::Claude, "local/Microsoft/WinGet/Packages/Anthropic.Claude_x/claude.exe"),
        ];
        for (n, (agent, rel)) in cases.into_iter().enumerate() {
            let tmp = t.path().join(n.to_string());
            let r = win(&tmp);
            assert!(locate_auto_in(agent, &r, None, false).is_none());
            assert!(wide(agent, &r).is_none());
            touch(&tmp.join(rel));
            assert_eq!(wide(agent, &r).unwrap(), tmp.join(rel));
            // the full lookup reaches it too
            assert_eq!(resolve_in(agent, &r, None, false, None, BUDGET, std::time::Duration::ZERO).unwrap().path, tmp.join(rel));
        }
    }

    #[test]
    fn wide_scan_store_package_and_unreadable_windows_apps() {
        let t = tempfile::tempdir().unwrap();
        let r = win(&t.path().join("a"));
        // WindowsApps that does not exist (or cannot be listed) is not an error
        assert!(wide(Agent::Codex, &r).is_none());
        let r = win(&t.path().join("b"));
        touch(&r.drives[0].join("Program Files/WindowsApps/OpenAI.Codex_26.1.0.0_x64__abc/app/resources/codex.exe"));
        touch(&r.drives[0].join("Program Files/WindowsApps/Other.App_1.0_x64__abc/app/resources/codex.exe"));
        let got = wide(Agent::Codex, &r).unwrap();
        assert!(got.to_string_lossy().contains("OpenAI.Codex_26.1.0.0"));
    }

    #[test]
    fn wide_scan_is_bounded() {
        let t = tempfile::tempdir().unwrap();
        let r = win(t.path());
        // too deep, and inside node_modules: neither counts
        touch(&r.drives[1].join("Tools/a/b/c/d/claude.exe"));
        touch(&r.drives[1].join("Tools/node_modules/claude.exe"));
        touch(&r.drives[0].join("Program Files/Vendor/node_modules/claude.exe"));
        assert!(wide(Agent::Claude, &r).is_none());
        // a spent budget stops the walk before anything is read
        touch(&r.drives[1].join("Tools/claude.exe"));
        assert!(discover::wide_scan(&r, &names_of(Agent::Claude, &r), std::time::Duration::ZERO).is_none());
        assert!(wide(Agent::Claude, &r).is_some());
    }

    #[test]
    fn unix_wide_scan_opt() {
        let t = tempfile::tempdir().unwrap();
        let mut r = roots(t.path(), "linux");
        r.fs_root = t.path().join("fs");
        touch(&r.fs_root.join("opt/tool/codex"));
        assert!(wide(Agent::Codex, &r).is_some());
    }

    #[test]
    fn cache_hit_miss_and_stale() {
        let t = tempfile::tempdir().unwrap();
        let r = win(t.path());
        let cache = t.path().join("data/agent-paths.json");
        // miss: nothing known, nothing remembered
        assert!(resolve_in(Agent::Claude, &r, None, false, Some(&cache), BUDGET, std::time::Duration::ZERO).is_none());
        assert!(!cache.exists());
        // found by the wide scan -> remembered
        let exe = r.drives[1].join("Tools/claude.exe");
        touch(&exe);
        assert_eq!(resolve_in(Agent::Claude, &r, None, false, Some(&cache), BUDGET, std::time::Duration::ZERO).unwrap().path, exe);
        assert!(cache.is_file());
        // hit: used first, even though a quick location now has one too
        touch(&r.home.join(".local/bin/claude.exe"));
        assert_eq!(resolve_in(Agent::Claude, &r, None, false, Some(&cache), BUDGET, std::time::Duration::ZERO).unwrap().path, exe);
        assert_eq!(discover::cache_get(&cache, Agent::Claude).unwrap().path, exe);
        assert!(discover::cache_get(&cache, Agent::Codex).is_none());
        // stale: the file is gone -> looked up again and the cache is replaced
        std::fs::remove_file(&exe).unwrap();
        assert!(discover::cache_get(&cache, Agent::Claude).is_none());
        let got = resolve_in(Agent::Claude, &r, None, false, Some(&cache), BUDGET, std::time::Duration::ZERO).unwrap();
        assert_eq!(got.path, r.home.join(".local/bin/claude.exe"));
        assert_eq!(discover::cache_get(&cache, Agent::Claude).unwrap().path, got.path);
        // a broken cache file is ignored
        std::fs::write(&cache, "{not json").unwrap();
        assert!(resolve_in(Agent::Claude, &r, None, false, Some(&cache), BUDGET, std::time::Duration::ZERO).is_some());
    }

    #[test]
    fn cache_keeps_the_editor_label_and_agents_apart() {
        let t = tempfile::tempdir().unwrap();
        let r = roots(t.path(), "linux");
        let cache = t.path().join("c.json");
        touch(&r.home.join(".cursor/extensions/anthropic.claude-code-2.1.1-linux-x64/resources/native-binary/claude"));
        touch(&r.home.join(".local/bin/agy"));
        let a = resolve_in(Agent::Claude, &r, None, false, Some(&cache), BUDGET, std::time::Duration::ZERO).unwrap();
        resolve_in(Agent::Antigravity, &r, None, false, Some(&cache), BUDGET, std::time::Duration::ZERO).unwrap();
        assert_eq!(a.source, Source::Editor("Cursor".into()));
        assert_eq!(discover::cache_get(&cache, Agent::Claude).unwrap().source, Source::Editor("Cursor".into()));
        assert_eq!(discover::cache_get(&cache, Agent::Antigravity).unwrap().path, r.home.join(".local/bin/agy"));
    }

    #[test]
    fn manual_path_beats_the_cache() {
        let t = tempfile::tempdir().unwrap();
        let cache = t.path().join("c.json");
        let remembered = t.path().join("remembered-codex");
        let manual = t.path().join("manual-codex");
        touch(&remembered);
        touch(&manual);
        discover::cache_put(&cache, Agent::Codex, &Located { path: remembered.clone(), source: Source::Path });
        let mut s = Settings::default();
        s.agents.codex.path = manual.to_string_lossy().to_string();
        let got = locate_cached(Agent::Codex, &s, Some(&cache)).unwrap();
        assert_eq!((got.path, got.source), (manual, Source::Custom));
        // a wrong manual path is not rescued by the cache
        s.agents.codex.path = t.path().join("missing").to_string_lossy().to_string();
        assert!(locate_cached(Agent::Codex, &s, Some(&cache)).is_none());
    }

    #[test]
    fn a_failed_scan_is_remembered_until_forgotten() {
        let t = tempfile::tempdir().unwrap();
        let r = win(t.path());
        let names = vec!["miss-probe.exe".to_string()];
        let long = std::time::Duration::from_secs(600);
        // its own memory: other tests clear the process-wide one at any time
        let misses = discover::Misses::new();
        assert!(misses.scan(&r, &names, BUDGET, long).is_none());
        let exe = t.path().join("D/Tools/probe/miss-probe.exe");
        touch(&exe);
        // still within the time a miss is trusted: no new scan
        assert!(misses.scan(&r, &names, BUDGET, long).is_none());
        misses.forget();
        assert_eq!(misses.scan(&r, &names, BUDGET, long), Some(exe));
    }
}

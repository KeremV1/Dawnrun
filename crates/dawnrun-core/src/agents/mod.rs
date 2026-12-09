//! Agent runners: one job = one conversation with an AI coding agent.
//!
//! Shared contract for all agents:
//! - [`RunSpec`] describes the job, [`run`]-style functions in `codex` / `claude` / `antigravity` execute it **blocking**
//!   (the queue engine calls them on their own threads) and return a [`RunResult`].
//! - While running, a [`LiveStatus`] JSON file is rewritten atomically (at most every 2 s + on changes);
//!   the window reads it to show the job's current activity.
//! - If `stop_file` appears, the turn is interrupted and the result is [`Exit::Stopped`].
//! - Live usage limits seen during the run are written to `limits_file` as [`Limits`].
//! - Tests swap the real program for a fake one through [`Launcher`] (`node tests/fake-*.mjs`).

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod discover;
pub mod install;
pub mod locate;
pub mod status;

pub use locate::{custom_path_invalid, find_for, locate, locate_auto, locate_cached, Located, Source};
pub use status::{agent_status, AgentStatus};

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Result codes — identical to the Node runners' exit codes.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Exit {
    /// 0: the turn completed.
    Done,
    /// 1: failed turn, engine error, crash.
    Failed,
    /// 2: bad arguments (unreadable prompt, cannot create cwd, program missing).
    BadArgs,
    /// 3: resuming the previous conversation failed; the runner retries with a fresh one.
    ResumeFailed,
    /// 4: stopped through the stop file.
    Stopped,
    /// 5: usage / rate limit reached.
    QuotaLimit,
}

impl Exit {
    pub fn code(self) -> i32 {
        match self {
            Exit::Done => 0,
            Exit::Failed => 1,
            Exit::BadArgs => 2,
            Exit::ResumeFailed => 3,
            Exit::Stopped => 4,
            Exit::QuotaLimit => 5,
        }
    }
}

/// How to start the agent program. Real runs: `Launcher::exe(codex.exe)`.
/// Tests: `Launcher { program: "node", pre_args: ["tests/fake-app-server.mjs"] }` — for Codex the
/// runner appends `app-server`; for Claude it appends the CLI arguments.
#[derive(Clone, Debug)]
pub struct Launcher {
    pub program: PathBuf,
    pub pre_args: Vec<String>,
    /// Extra environment variables for the child (tests: FAKE_RECORD …).
    pub env: Vec<(String, String)>,
}

impl Launcher {
    pub fn exe(program: impl Into<PathBuf>) -> Self {
        Launcher { program: program.into(), pre_args: vec![], env: vec![] }
    }
}

#[derive(Clone, Debug)]
pub struct RunSpec {
    pub launcher: Launcher,
    /// Working folder; created when missing.
    pub cwd: PathBuf,
    /// None = the agent's default model.
    pub model: Option<String>,
    /// None = the model's default effort.
    pub effort: Option<String>,
    /// Full prompt text (header + job text, or the resume text).
    pub prompt: String,
    /// Conversation title (Codex shows it in its conversation list).
    pub title: Option<String>,
    /// Resume this conversation (Codex thread id / Claude session id / Antigravity conversation id) instead of starting a new one.
    pub thread: Option<String>,
    /// Interrupt when this file exists.
    pub stop_file: Option<PathBuf>,
    /// Raw event log (JSON lines), appended.
    pub log_file: PathBuf,
    /// Live status JSON, rewritten atomically.
    pub status_file: PathBuf,
    /// Live usage limits JSON (rewritten whenever the agent reports them).
    pub limits_file: Option<PathBuf>,
    /// Image attachments (Codex: `localImage` inputs; Claude and Antigravity: listed by path in the prompt by the caller).
    pub images: Vec<PathBuf>,
    /// An MCP server (stdio) the agent gets for this run: Dawnrun's own, for team jobs.
    pub mcp: Option<McpServer>,
}

/// A stdio MCP server handed to the agent. Its tool calls are approved without asking and may run
/// for hours (a teammate doing a whole task), so every agent gets a long tool timeout.
#[derive(Clone, Debug, PartialEq)]
pub struct McpServer {
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
}

/// Tool calls may take this long (a delegated task runs to completion).
pub const MCP_TOOL_TIMEOUT_SECS: u64 = 12 * 3600;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub exit: Exit,
    /// Conversation id to resume later (when one was created / resumed).
    pub thread: Option<String>,
    /// Last agent message, or "❌ …" on failure.
    pub last_message: String,
    pub why: String,
    /// When a usage limit hit: unix seconds of the reset, if known.
    pub resets_at: Option<i64>,
}

/// Live status file (same field names as the Node runners).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LiveStatus {
    pub pid: u32,
    pub thread_id: Option<String>,
    pub turn_id: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cwd: String,
    /// ISO 8601
    pub started_at: String,
    /// "$ npm test", "✎ src/a.rs (+2)", "thinking…", first 120 chars of a message …
    pub activity: Option<String>,
    pub activity_at: Option<String>,
    /// "starting" | "running" | "finished"
    pub state: String,
    pub exit: Option<i32>,
    pub why: Option<String>,
    pub resets_at: Option<i64>,
}

/// Usage limits (the JSON shape of `quota-codex.json` / `quota-claude.json` / `quota-antigravity-*.json`):
/// `{"primaryUsed":7,"primaryResetsAt":1795891200,"weeklyUsed":67,"weeklyResetsAt":1795950000,"source":"run","at":"…"}`
/// (percent used 0–100, unix seconds).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub primary_used: f64,
    pub primary_resets_at: Option<i64>,
    pub weekly_used: Option<f64>,
    pub weekly_resets_at: Option<i64>,
    /// Length of the first window in minutes (Codex reports it; e.g. 300 = 5 hours). None = not reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_window_mins: Option<i64>,
    /// Length of the long window in minutes (e.g. 10080 = a week). None = not reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_window_mins: Option<i64>,
    /// "probe" | "run" | "live" | "statusline"
    pub source: String,
    /// ISO 8601 time of the reading
    pub at: String,
}

/// Write JSON atomically (temp file + rename), UTF-8 without BOM.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(serde_json::to_string_pretty(value).map_err(std::io::Error::other)?.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// ISO 8601 UTC timestamp.
pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Shorten text for activity lines: first line, at most `max` chars.
/// Whether an agent's final message says it was blocked: a line of it starts with "❌ BLOCKED" (any case; agents
/// do not always put it first). A message that only starts with "❌" ("❌ No blockers, all tests pass") is not a
/// block.
pub fn says_blocked(message: &str) -> bool {
    message.lines().any(|l| l.trim_start().strip_prefix('❌').is_some_and(|rest| rest.trim_start().to_lowercase().starts_with("blocked")))
}

/// Whether a message reports a usage limit: an agent can finish "successfully" and only say in its answer that a
/// tool hit a quota (Antigravity's image generation does, with HTTP 429 RESOURCE_EXHAUSTED).
pub fn mentions_quota(message: &str) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)RESOURCE_EXHAUSTED|exhausted your capacity|429|usage limit|rate.?limit|quota (is |was )?(exhausted|reached|exceeded)").unwrap()
    });
    RE.is_match(message)
}

pub fn short(text: &str, max: usize) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if line.chars().count() <= max {
        line.to_string()
    } else {
        let mut s: String = line.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Automatic discovery of codex (Settings are not consulted; see [`locate`] and [`find_for`]).
pub fn find_codex() -> Option<PathBuf> {
    locate_auto(crate::queue::Agent::Codex).map(|l| l.path)
}

/// The VS Code extension's binary folder for this system: `windows-x86_64`, `macos-aarch64`, `linux-x86_64`, …
fn vscode_bin_dir(os: &str, arch: &str) -> String {
    let os = if os == "windows" { "windows" } else if os == "macos" { "macos" } else { "linux" };
    let arch = if arch == "aarch64" { "aarch64" } else { "x86_64" };
    format!("{os}-{arch}")
}

/// macOS and Linux: an app started from the desktop (Finder, a launcher) does not get the PATH of the user's
/// shell, so `claude`, `codex`, `agy`, `git` and `node` would not be found, by Dawnrun or by the agents it starts.
/// Takes the login shell's PATH and the usual install folders. Call once at start, before any thread.
pub fn fix_path() {
    #[cfg(unix)]
    {
        let home = home().unwrap_or_default();
        let mut parts: Vec<PathBuf> = Vec::new();
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        if let Ok(out) = std::process::Command::new(&shell).args(["-lc", "printf %s \"$PATH\""]).stdin(std::process::Stdio::null()).output() {
            parts.extend(std::env::split_paths(&String::from_utf8_lossy(&out.stdout).trim().to_string()));
        }
        if let Some(cur) = std::env::var_os("PATH") {
            parts.extend(std::env::split_paths(&cur));
        }
        for d in [".local/bin", ".npm-global/bin", ".bun/bin", ".claude/local", ".cargo/bin"] {
            parts.push(home.join(d));
        }
        for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
            parts.push(PathBuf::from(d));
        }
        let mut seen = std::collections::HashSet::new();
        parts.retain(|p| !p.as_os_str().is_empty() && seen.insert(p.clone()));
        if let Ok(joined) = std::env::join_paths(parts) {
            std::env::set_var("PATH", joined);
        }
    }
}

/// Automatic discovery of claude (Settings are not consulted; see [`locate`] and [`find_for`]).
pub fn find_claude() -> Option<PathBuf> {
    locate_auto(crate::queue::Agent::Claude).map(|l| l.path)
}

/// Automatic discovery of agy, the Antigravity CLI (Settings are not consulted; see [`locate`] and [`find_for`]).
pub fn find_antigravity() -> Option<PathBuf> {
    locate_auto(crate::queue::Agent::Antigravity).map(|l| l.path)
}

/// Hide the child's console window on Windows.
pub(crate) fn no_window(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

#[cfg(test)]
mod platform_tests {
    use super::vscode_bin_dir;

    #[test]
    fn vscode_bin_dir_per_system() {
        assert_eq!(vscode_bin_dir("windows", "x86_64"), "windows-x86_64");
        assert_eq!(vscode_bin_dir("macos", "aarch64"), "macos-aarch64");
        assert_eq!(vscode_bin_dir("macos", "x86_64"), "macos-x86_64");
        assert_eq!(vscode_bin_dir("linux", "aarch64"), "linux-aarch64");
        assert_eq!(vscode_bin_dir("linux", "x86_64"), "linux-x86_64");
    }
}

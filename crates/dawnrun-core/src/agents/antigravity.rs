//! Antigravity CLI runner (`agy`, stream-json in and out), its usage / model readers and a one-shot [`ask`].
//!
//! The prompt goes in on stdin as one stream-json `user` line, then stdin is closed: that ends the session
//! after one turn. Events come back as NDJSON (`init`, `step_update`, `result`). Images in [`RunSpec::images`]
//! are listed by path in the prompt by the caller; here only their folders are made readable (`--add-dir`).
//! Team jobs get Dawnrun's MCP server through a `.agents/mcp_config.json` in a Dawnrun-owned folder, because
//! `agy` has no per-run MCP flag. Quota is not reported live: it is read for free with `agy usage --json`.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::claude::{command, kill_tree, spawn_readers, Msg};
use super::{now_iso, write_json_atomic, Exit, Launcher, Limits, LiveStatus, RunResult, RunSpec, MCP_TOOL_TIMEOUT_SECS};

const STATUS_EVERY: Duration = Duration::from_secs(2);
const STOP_POLL: Duration = Duration::from_secs(2);
const HELPER_TIMEOUT: Duration = Duration::from_secs(20);

/// Which quota pool a model draws from (`agy usage` has one set of windows per pool).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Pool {
    Gemini,
    ThirdParty,
}

/// `claude-*` and `gpt-*` models use the third-party pool; everything else (and agy's default) is Gemini.
pub fn pool_of(model: Option<&str>) -> Pool {
    match model.map(str::to_ascii_lowercase) {
        Some(m) if m.starts_with("claude-") || m.starts_with("gpt-") => Pool::ThirdParty,
        _ => Pool::Gemini,
    }
}

/// The limits of both pools, as far as `agy usage` reported them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pools {
    pub gemini: Option<Limits>,
    pub third_party: Option<Limits>,
}

impl Pools {
    pub fn get(&self, p: Pool) -> Option<&Limits> {
        match p {
            Pool::Gemini => self.gemini.as_ref(),
            Pool::ThirdParty => self.third_party.as_ref(),
        }
    }
}

/// A reset time as unix seconds; None when unparsable or the 1970 placeholder ("nothing used / no window").
fn reset_unix(v: Option<&Value>) -> Option<i64> {
    let t = chrono::DateTime::parse_from_rfc3339(v?.as_str()?).ok()?.timestamp();
    (t > 86_400).then_some(t)
}

/// `agy usage --json` output → [`Pools`] (None when there are no buckets at all).
pub fn parse_usage(v: &Value) -> Option<Pools> {
    let groups = v.pointer("/command/data/groups")?.as_array()?;
    // per pool: (5h bucket, weekly bucket); the first bucket of a kind wins
    let mut found: HashMap<Pool, (Option<&Value>, Option<&Value>)> = HashMap::new();
    for g in groups {
        let name = g.get("name").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
        for b in g.get("buckets").and_then(Value::as_array).into_iter().flatten() {
            let id = b.get("id").and_then(Value::as_str).unwrap_or("");
            let pool = if id.starts_with("3p-") {
                Pool::ThirdParty
            } else if id.starts_with("gemini-") || name.contains("gemini") {
                Pool::Gemini
            } else {
                Pool::ThirdParty
            };
            let slot = found.entry(pool).or_default();
            match b.get("window").and_then(Value::as_str) {
                Some("5h") => slot.0 = slot.0.or(Some(b)),
                Some("weekly") => slot.1 = slot.1.or(Some(b)),
                _ => {}
            }
        }
    }
    let used = |b: &Value| b.get("remaining_fraction").and_then(Value::as_f64).map(|r| (((1.0 - r) * 1000.0).round() / 10.0).clamp(0.0, 100.0));
    let limits = |p: Pool| {
        let (five, week) = found.get(&p).copied()?;
        if five.is_none() && week.is_none() {
            return None;
        }
        Some(Limits {
            primary_used: five.and_then(used).unwrap_or(0.0),
            primary_resets_at: five.and_then(|b| reset_unix(b.get("reset_time"))),
            weekly_used: week.and_then(used),
            weekly_resets_at: week.and_then(|b| reset_unix(b.get("reset_time"))),
            primary_window_mins: Some(300),
            weekly_window_mins: Some(10080),
            source: "live".into(),
            at: now_iso(),
        })
    };
    let pools = Pools { gemini: limits(Pool::Gemini), third_party: limits(Pool::ThirdParty) };
    (pools.gemini.is_some() || pools.third_party.is_some()).then_some(pools)
}

/// `agy models` stdout → `(slug, display name)`. Lines without a TAB (the "Fetching…" line) are skipped.
pub fn parse_models(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (slug, name) = l.split_once('\t')?;
            let (slug, name) = (slug.trim(), name.trim());
            (!slug.is_empty()).then(|| (slug.to_string(), name.to_string()))
        })
        .collect()
}

/// Run a free `agy` subcommand: returns (stdout, stderr, exit code). Never hangs: output is read on threads and
/// the process tree is killed past `timeout`. None when it could not start or timed out.
fn capture(launcher: &Launcher, args: &[&str], timeout: Duration) -> Option<(String, String, Option<i32>)> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let mut cmd = command(launcher, &args);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let rx = spawn_readers(&mut child);
    let deadline = Instant::now() + timeout;
    let (mut eofs, mut out, mut err) = (0, Vec::<String>::new(), String::new());
    let mut timed_out = false;
    while eofs < 2 {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            timed_out = true;
            break;
        }
        match rx.recv_timeout(left) {
            Ok(Msg::Line(l)) => out.push(l),
            Ok(Msg::Err(s)) => err.push_str(&s),
            Ok(Msg::Eof) => eofs += 1,
            Err(RecvTimeoutError::Timeout) => {
                timed_out = true;
                break;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let mut code = None;
    let grace = Instant::now();
    while !timed_out && grace.elapsed() < Duration::from_secs(2) {
        if let Ok(Some(s)) = child.try_wait() {
            code = s.code();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    kill_tree(&mut child);
    let _ = child.wait();
    (!timed_out).then(|| (out.join("\n"), err, code))
}

/// The pools' limits from `agy usage --json` (free, no tokens). None when it fails or is unreadable.
pub fn read_usage(launcher: &Launcher) -> Option<Pools> {
    let (out, _, code) = capture(launcher, &["usage", "--json"], HELPER_TIMEOUT)?;
    if code != Some(0) {
        return None;
    }
    let v: Value = serde_json::from_str(&out).ok().or_else(|| serde_json::from_str(&out[out.find('{')?..]).ok())?;
    if v.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        return None;
    }
    parse_usage(&v)
}

/// The plan name in agy's status line data (`plan_tier`, e.g. "Google AI Pro"). None when missing or empty.
pub fn parse_plan(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}').trim()).ok()?;
    v.get("plan_tier").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// How long [`read_plan`] waits for agy's status line.
const PLAN_WAIT: Duration = Duration::from_secs(10);

/// The user's Antigravity plan ("Free", "Google AI Pro", "Google AI Ultra"…), read for free.
///
/// agy names the plan nowhere in headless mode; its documented status line gets it (`plan_tier`). So agy is
/// started unmodified in its interactive screen, hidden and given no input (no model turn, no quota), with a
/// session-only `--settings` that adds a status line command writing the line's JSON to a file in a
/// Dawnrun-owned folder; the plan is read from that file and agy is stopped. Windows gives agy a hidden console;
/// macOS and Linux give it a pseudo terminal through `script`. None when it cannot be read.
pub fn read_plan(launcher: &Launcher) -> Option<String> {
    let dir = std::env::temp_dir().join("dawnrun-agy-plan");
    std::fs::create_dir_all(&dir).ok()?;
    let out = dir.join("statusline.json");
    let _ = std::fs::remove_file(&out);
    // relative to agy's working folder: no path to quote inside the command
    let capture = if cfg!(windows) { "more > statusline.json" } else { "cat > statusline.json" };
    let settings = json!({
        "statusLine": {"type": "command", "command": capture},
        "trustedWorkspaces": [dir.to_string_lossy()],
    });
    let settings_file = dir.join("settings.json");
    std::fs::write(&settings_file, settings.to_string()).ok()?;
    read_plan_in(launcher, &dir, &settings_file, &out)
}

#[cfg(windows)]
fn read_plan_in(launcher: &Launcher, dir: &Path, settings_file: &Path, out: &Path) -> Option<String> {
    // agy's screen needs a real console: PowerShell starts it in a hidden one, waits for the file, stops it.
    const SCRIPT: &str = r#"$ErrorActionPreference='Stop'
$out = $env:DAWNRUN_AGY_OUT
$p = Start-Process -FilePath $env:DAWNRUN_AGY -ArgumentList (@($env:DAWNRUN_AGY_PRE -split "`n" | Where-Object { $_ }) + @('--settings', ('"' + $env:DAWNRUN_AGY_SETTINGS + '"'))) -WorkingDirectory $env:DAWNRUN_AGY_DIR -WindowStyle Hidden -PassThru
try {
  for ($i = 0; $i -lt 40; $i++) {
    Start-Sleep -Milliseconds 250
    if ((Test-Path $out) -and ((Get-Content $out -Raw -ErrorAction SilentlyContinue) -match '"plan_tier"')) { break }
  }
} finally { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }"#;
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", SCRIPT])
        .env("DAWNRUN_AGY", &launcher.program)
        .env("DAWNRUN_AGY_PRE", launcher.pre_args.join("\n"))
        .env("DAWNRUN_AGY_DIR", dir)
        .env("DAWNRUN_AGY_SETTINGS", settings_file)
        .env("DAWNRUN_AGY_OUT", out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (k, v) in &launcher.env {
        cmd.env(k, v);
    }
    super::no_window(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + PLAN_WAIT + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    kill_tree(&mut child);
    let _ = child.wait();
    parse_plan(&std::fs::read_to_string(out).ok()?)
}

#[cfg(not(windows))]
fn read_plan_in(launcher: &Launcher, dir: &Path, settings_file: &Path, out: &Path) -> Option<String> {
    // `script` gives agy the terminal its screen needs (BSD and util-linux take different arguments)
    let mut argv: Vec<String> = vec![launcher.program.to_string_lossy().into_owned()];
    argv.extend(launcher.pre_args.iter().cloned());
    argv.extend(["--settings".to_string(), settings_file.to_string_lossy().into_owned()]);
    let mut cmd = std::process::Command::new("script");
    if cfg!(target_os = "macos") {
        cmd.args(["-q", "/dev/null"]).args(&argv);
    } else {
        let quoted: Vec<String> = argv.iter().map(|a| format!("'{}'", a.replace('\'', "'\\''"))).collect();
        cmd.args(["-q", "-e", "-c", &quoted.join(" "), "/dev/null"]);
    }
    cmd.current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    for (k, v) in &launcher.env {
        cmd.env(k, v);
    }
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + PLAN_WAIT;
    let mut plan = None;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
        if let Some(p) = std::fs::read_to_string(out).ok().and_then(|t| parse_plan(&t)) {
            plan = Some(p);
            break;
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
    }
    kill_tree(&mut child);
    let _ = child.wait();
    plan.or_else(|| parse_plan(&std::fs::read_to_string(out).ok()?))
}

/// The models `agy models` lists, as `(slug, display name)`. None when it fails or lists nothing.
pub fn list_models(launcher: &Launcher) -> Option<Vec<(String, String)>> {
    let (out, _, code) = capture(launcher, &["models"], HELPER_TIMEOUT)?;
    let models = parse_models(&out);
    (code == Some(0) && !models.is_empty()).then_some(models)
}

/// The one stream-json line that carries a prompt (UTF-8, no BOM, text escaped by serde_json).
fn user_line(prompt: &str) -> String {
    let text = prompt.trim_start_matches('\u{feff}');
    format!("{}\n", json!({"event": "user", "message": {"content": [{"type": "text", "text": text}]}}))
}

fn base_args() -> Vec<String> {
    ["--input-format", "stream-json", "--output-format", "stream-json"].map(String::from).to_vec()
}

/// One question, one answer. The request goes in as a stream-json prompt (system text first). Returns the
/// `result` response, or why it failed. Kills the process after `timeout`.
pub fn ask(launcher: &Launcher, model: Option<&str>, system: &str, request: &str, timeout: Duration) -> Result<String, String> {
    let mut args = base_args();
    if let Some(m) = model {
        args.extend(["--model".into(), m.into()]);
    }
    let dir = std::env::temp_dir().join("dawnrun-agy-ask");
    let _ = std::fs::create_dir_all(&dir);
    let mut cmd = command(launcher, &args);
    cmd.current_dir(&dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("agy did not start: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(user_line(&format!("{system}\n\n{request}")).as_bytes());
    }
    let rx = spawn_readers(&mut child);
    let deadline = Instant::now() + timeout;
    let (mut eofs, mut result, mut stderr) = (0, None::<Value>, String::new());
    while result.is_none() && eofs < 2 {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok(Msg::Line(line)) => {
                if let Ok(m) = serde_json::from_str::<Value>(&line) {
                    if m.get("event").and_then(Value::as_str) == Some("result") {
                        result = m.get("result").cloned();
                    }
                }
            }
            Ok(Msg::Err(s)) => stderr.push_str(&s),
            Ok(Msg::Eof) => eofs += 1,
            Err(_) => break,
        }
    }
    kill_tree(&mut child);
    let _ = child.wait();
    let Some(r) = result else {
        let s = stderr.trim();
        return Err(if s.is_empty() { "no answer from agy".into() } else { s.chars().take(300).collect() });
    };
    let field = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let text = field("response");
    if r.get("status").and_then(Value::as_str) != Some("SUCCESS") || text.is_empty() {
        let e = field("error");
        return Err(if !e.is_empty() {
            e
        } else if text.is_empty() {
            "empty answer from agy".into()
        } else {
            text
        });
    }
    Ok(text)
}

/// Activity line for one tool step (parameter key names are not documented; several spellings are tried).
fn describe_tool(name: &str, params: Option<&Value>) -> String {
    let p = |keys: &[&str]| keys.iter().find_map(|k| params.and_then(|p| p.get(*k)).and_then(Value::as_str).filter(|s| !s.is_empty())).map(str::to_string);
    match name {
        "run_command" => format!("$ {}", p(&["CommandLine", "Command", "command", "cmd"]).unwrap_or_else(|| "…".into())),
        "write_to_file" | "replace_file_content" | "multi_replace_file_content" | "sed_file" | "notebook_edit" => {
            format!("✎ {}", p(&["TargetFile", "AbsolutePath", "Path", "path", "file_path", "FilePath"]).unwrap_or_else(|| "…".into()))
        }
        "grep_search" | "find_by_name" | "search_web" => {
            format!("🔎 {}", p(&["Query", "query", "Pattern", "pattern", "SearchPath"]).unwrap_or_default()).trim().to_string()
        }
        "generate_image" => format!("🖼 {}", p(&["Prompt", "prompt", "ImageName", "Description"]).unwrap_or_default()).trim().to_string(),
        "call_mcp_tool" => match (p(&["ServerName"]), p(&["ToolName"])) {
            (Some(s), Some(t)) => format!("{s}/{t}"),
            _ => name.to_string(),
        },
        "" => "tool".into(),
        _ => name.to_string(),
    }
}

struct State<'a> {
    spec: &'a RunSpec,
    log: Option<File>,
    status: LiveStatus,
    last_status_write: Option<Instant>,
    dirty: bool,
    conversation: Option<String>,
    /// agent_response text per step index, in order of first appearance
    steps: Vec<(i64, String)>,
    last_text: String,
    result_event: Option<Value>,
    stderr_text: String,
}

impl State<'_> {
    fn log_raw(&mut self, line: &str) {
        if let Some(f) = self.log.as_mut() {
            let _ = f.write_all(line.as_bytes());
            let _ = f.write_all(b"\n");
        }
    }

    fn note(&mut self, mut o: Value) {
        o["t"] = json!(now_iso());
        let line = o.to_string();
        self.log_raw(&line);
    }

    fn write_status_now(&mut self) {
        self.dirty = false;
        self.last_status_write = Some(Instant::now());
        if let Err(e) = write_json_atomic(&self.spec.status_file, &self.status) {
            let file = self.spec.status_file.display().to_string();
            self.note(json!({"dawnrun": "write-failed", "file": file, "error": e.to_string()}));
        }
    }

    /// Throttled: at most once per 2 s, a trailing write is guaranteed by `tick`.
    fn write_status(&mut self) {
        if self.last_status_write.is_none_or(|t| t.elapsed() >= STATUS_EVERY) {
            self.write_status_now();
        } else {
            self.dirty = true;
        }
    }

    fn tick(&mut self) {
        if self.dirty && self.last_status_write.is_none_or(|t| t.elapsed() >= STATUS_EVERY) {
            self.write_status_now();
        }
    }

    fn set_activity(&mut self, s: &str) {
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if s.is_empty() {
            return;
        }
        self.status.activity = Some(if s.chars().count() > 120 {
            let mut t: String = s.chars().take(119).collect();
            t.push('…');
            t
        } else {
            s
        });
        self.status.activity_at = Some(now_iso());
        self.write_status();
    }

    fn set_conversation(&mut self, v: Option<&Value>) {
        if let Some(id) = v.and_then(Value::as_str).filter(|s| !s.is_empty()) {
            if self.conversation.is_none() {
                self.conversation = Some(id.to_string());
            }
        }
    }

    fn on_event(&mut self, m: &Value, line: &str) {
        self.log_raw(line);
        match m.get("event").and_then(Value::as_str).unwrap_or("") {
            "init" => {
                self.set_conversation(m.get("conversation_id"));
                self.status.thread_id = self.conversation.clone();
                self.status.state = "running".into();
                self.write_status_now();
            }
            "step_update" => {
                let Some(su) = m.get("step_update") else { return };
                self.set_conversation(su.get("conversation_id"));
                match su.get("step_type").and_then(Value::as_str).unwrap_or("") {
                    "agent_response" => {
                        let idx = su.get("step_index").and_then(Value::as_i64).unwrap_or(-1);
                        let delta = su.get("text_delta").and_then(Value::as_str).unwrap_or("");
                        let pos = match self.steps.iter().position(|(i, _)| *i == idx) {
                            Some(p) => p,
                            None => {
                                self.steps.push((idx, String::new()));
                                self.steps.len() - 1
                            }
                        };
                        self.steps[pos].1.push_str(delta);
                        let text = self.steps[pos].1.clone();
                        self.set_activity(&text);
                    }
                    "tool" => {
                        let info = su.get("tool_info");
                        let name = su
                            .get("tool_name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .or_else(|| info.and_then(|i| i.get("name")).and_then(Value::as_str))
                            .unwrap_or("");
                        let d = describe_tool(name, info.and_then(|i| i.get("parameters")));
                        self.set_activity(&d);
                    }
                    _ => {}
                }
            }
            "result" => {
                if let Some(r) = m.get("result") {
                    self.set_conversation(r.get("conversation_id"));
                    self.result_event = Some(r.clone());
                }
            }
            _ => {}
        }
    }

    /// The last non-empty agent_response text.
    fn last_agent_text(&self) -> String {
        self.steps.iter().rev().map(|(_, t)| t.trim()).find(|t| !t.is_empty()).unwrap_or("").to_string()
    }

    fn finish(&mut self, exit: Exit, why: &str, resets_at: Option<i64>) -> RunResult {
        if self.last_text.is_empty() && exit != Exit::Done {
            self.last_text = format!("❌ {why}");
        }
        let thread = self.conversation.clone().or_else(|| self.spec.thread.clone());
        self.status.thread_id = thread.clone();
        self.status.state = "finished".into();
        self.status.exit = Some(exit.code());
        self.status.why = Some(why.to_string());
        self.status.activity_at = Some(now_iso());
        self.status.resets_at = resets_at;
        self.write_status_now();
        self.note(json!({"dawnrun": "exit", "code": exit.code(), "why": why}));
        RunResult { exit, thread, last_message: self.last_text.clone(), why: why.to_string(), resets_at }
    }

    /// The decision after agy exited by itself (not stopped).
    fn on_exit(&mut self, code: Option<i32>) -> RunResult {
        let r = self.result_event.clone();
        let rs = |k: &str| r.as_ref().and_then(|r| r.get(k)).and_then(Value::as_str).unwrap_or("").trim().to_string();
        let (status, error, response) = (rs("status"), rs("error"), rs("response"));
        self.last_text = self.last_agent_text();

        if r.is_some() && status == "SUCCESS" {
            if !response.is_empty() {
                self.last_text = response;
            }
            return self.finish(Exit::Done, "result success", None);
        }
        let stderr = self.stderr_text.trim().to_string();
        let text = [error.as_str(), stderr.as_str(), response.as_str()].join("\n");
        let fail_text = [error, stderr, response, self.last_text.clone()].into_iter().find(|s| !s.is_empty()).unwrap_or_default();

        if self.spec.thread.is_some() && Regex::new(r#"(?i)conversation ".*" not found"#).unwrap().is_match(&text) {
            self.last_text = format!("❌ resume failed: {fail_text}");
            let short: String = fail_text.chars().take(300).collect();
            return self.finish(Exit::ResumeFailed, &format!("resume failed: {short}"), None);
        }
        if Regex::new(r"(?i)RESOURCE_EXHAUSTED|quota|\b429\b|exhausted your capacity|rate.?limit|usage limit").unwrap().is_match(&text) {
            self.last_text = format!("❌ {}", if fail_text.is_empty() { "usage limit reached" } else { &fail_text });
            return self.finish(Exit::QuotaLimit, "usage limit", None);
        }
        let why = if r.is_some() {
            format!("result {}", if status.is_empty() { "without status" } else { &status })
        } else {
            format!("agy exited ({}) without a result", code.map_or("signal".to_string(), |c| c.to_string()))
        };
        self.last_text = format!("❌ {}", if fail_text.is_empty() { why.clone() } else { fail_text });
        self.finish(Exit::Failed, &why, None)
    }
}

fn bad_args(why: String) -> RunResult {
    RunResult { exit: Exit::BadArgs, thread: None, last_message: format!("❌ {why}"), why, resets_at: None }
}

fn stop_exists(spec: &RunSpec) -> bool {
    spec.stop_file.as_ref().is_some_and(|p| p.exists())
}

/// The extra folders agy may read: image folders outside the working folder, deduplicated.
fn image_dirs(spec: &RunSpec, cwd: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for img in &spec.images {
        let Some(parent) = img.parent().filter(|p| !p.as_os_str().is_empty()) else { continue };
        let parent = std::path::absolute(parent).unwrap_or_else(|_| parent.to_path_buf());
        if !parent.starts_with(cwd) && !dirs.contains(&parent) {
            dirs.push(parent);
        }
    }
    dirs
}

/// Run one prompt as one Antigravity conversation turn. Blocking. Afterwards (unless nothing started, or the
/// run was stopped: a stop must not wait for a usage read) the model's pool usage is written to `limits_file`.
pub fn run(spec: &RunSpec) -> RunResult {
    let mut started = false;
    let r = run_inner(spec, &mut started);
    if started && r.exit != Exit::Stopped {
        write_pool_limits(spec);
    }
    r
}

/// After a run: `agy usage` for the model's pool → `limits_file` (best effort, failures noted in the log).
fn write_pool_limits(spec: &RunSpec) {
    let Some(path) = &spec.limits_file else { return };
    let outcome = match read_usage(&spec.launcher).and_then(|p| p.get(pool_of(spec.model.as_deref())).cloned()) {
        None => Err("usage not available".to_string()),
        Some(l) => write_json_atomic(path, &l).map_err(|e| e.to_string()),
    };
    if let Err(e) = outcome {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&spec.log_file) {
            let note = json!({"dawnrun": "limits-failed", "file": path.display().to_string(), "error": e, "t": now_iso()});
            let _ = writeln!(f, "{note}");
        }
    }
}

fn run_inner(spec: &RunSpec, started: &mut bool) -> RunResult {
    if let Err(e) = std::fs::create_dir_all(&spec.cwd) {
        return bad_args(format!("cannot create cwd: {e}"));
    }
    if let Some(dir) = spec.log_file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let log = OpenOptions::new().create(true).append(true).open(&spec.log_file).ok();
    let cwd = std::path::absolute(&spec.cwd).unwrap_or_else(|_| spec.cwd.clone());
    let mut st = State {
        spec,
        log,
        status: LiveStatus {
            pid: std::process::id(),
            title: spec.title.clone(),
            model: spec.model.clone(),
            effort: spec.effort.clone(),
            cwd: cwd.display().to_string(),
            started_at: now_iso(),
            activity: Some("starting…".into()),
            activity_at: Some(now_iso()),
            state: "starting".into(),
            ..Default::default()
        },
        last_status_write: None,
        dirty: false,
        conversation: None,
        steps: Vec::new(),
        last_text: String::new(),
        result_event: None,
        stderr_text: String::new(),
    };
    st.write_status_now();

    if stop_exists(spec) {
        return st.finish(Exit::Stopped, "stop requested before start", None);
    }

    let mut args = base_args();
    if let Some(m) = &spec.model {
        args.extend(["--model".into(), m.clone()]);
    }
    if let Some(t) = &spec.thread {
        args.extend(["--conversation".into(), t.clone()]);
    }
    let mut dirs = image_dirs(spec, &cwd);
    // Team jobs: Dawnrun's MCP server through a config in a Dawnrun-owned folder (never in the job's folder).
    let mut settings: Option<Value> = None;
    if let Some(s) = &spec.mcp {
        let dir = spec.status_file.with_extension("agy");
        let cfg = json!({"mcpServers": {s.name.as_str(): {"command": s.command.to_string_lossy(), "args": s.args, "timeoutSeconds": MCP_TOOL_TIMEOUT_SECS}}});
        if let Err(e) = write_json_atomic(&dir.join(".agents").join("mcp_config.json"), &cfg) {
            st.last_text = format!("❌ cannot write the MCP config: {e}");
            return st.finish(Exit::BadArgs, "mcp config", None);
        }
        dirs.push(std::path::absolute(&dir).unwrap_or(dir));
        settings = Some(json!({"permissions": {"allow": [format!("mcp({}/*)", s.name)]}}));
    }
    for d in &dirs {
        args.extend(["--add-dir".into(), d.to_string_lossy().into_owned()]);
    }
    if let Some(s) = settings {
        args.extend(["--settings".into(), s.to_string()]);
    }
    st.note(json!({"dawnrun": "spawn", "agent": "antigravity", "args": args}));

    let mut cmd = command(&spec.launcher, &args);
    cmd.current_dir(&spec.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child: Child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let why = format!("agy failed to start: {e}");
            if e.kind() == std::io::ErrorKind::NotFound {
                st.last_text = format!("❌ {why}");
                return st.finish(Exit::BadArgs, &why, None);
            }
            return st.finish(Exit::Failed, &why, None);
        }
    };
    *started = true;
    if let Some(mut stdin) = child.stdin.take() {
        let line = user_line(&spec.prompt);
        // dropping stdin afterwards ends the session after this one turn
        std::thread::spawn(move || {
            let _ = stdin.write_all(line.as_bytes());
        });
    }
    let rx = spawn_readers(&mut child);
    st.status.state = "running".into();
    st.write_status_now();

    let mut eofs = 0;
    let mut exited: Option<(Option<i32>, Instant)> = None;
    let mut last_stop_check = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Msg::Line(line)) => {
                if let Ok(m) = serde_json::from_str::<Value>(&line) {
                    st.on_event(&m, &line);
                }
            }
            Ok(Msg::Err(s)) => {
                st.stderr_text.push_str(&s);
                let n = st.stderr_text.chars().count();
                if n > 4000 {
                    st.stderr_text = st.stderr_text.chars().skip(n - 4000).collect();
                }
                let cut: String = s.chars().take(2000).collect();
                st.note(json!({"stderr": cut}));
            }
            Ok(Msg::Eof) => eofs += 1,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => eofs = 2,
        }
        st.tick();

        if spec.stop_file.is_some() && last_stop_check.elapsed() >= STOP_POLL {
            last_stop_check = Instant::now();
            if stop_exists(spec) {
                st.note(json!({"dawnrun": "stop-requested"}));
                st.set_activity("stopping…");
                kill_tree(&mut child);
                let _ = child.wait();
                st.last_text = st.last_agent_text();
                return st.finish(Exit::Stopped, "stopped via stop file", None);
            }
        }

        if exited.is_none() {
            if let Ok(Some(s)) = child.try_wait() {
                exited = Some((s.code(), Instant::now()));
            }
        }
        // Done once both pipes closed; or shortly after the child exited when a grandchild keeps a pipe open.
        if eofs >= 2 || exited.is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(1)) {
            break;
        }
    }
    // Pipes closed: give the child a moment to report its exit code, then kill whatever is left.
    let grace = Instant::now();
    while exited.is_none() && grace.elapsed() < Duration::from_secs(2) {
        match child.try_wait() {
            Ok(Some(s)) => exited = Some((s.code(), Instant::now())),
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    kill_tree(&mut child);
    let _ = child.wait();
    st.on_exit(exited.and_then(|(c, _)| c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_comes_from_the_status_line_data() {
        assert_eq!(parse_plan(r#"{"product":"antigravity","plan_tier":"Google AI Pro","agent_state":"idle"}"#).as_deref(), Some("Google AI Pro"));
        assert_eq!(parse_plan("\u{feff}{\"plan_tier\": \" Free \"}\r\n").as_deref(), Some("Free"));
        assert_eq!(parse_plan(r#"{"plan_tier":""}"#), None);
        assert_eq!(parse_plan(r#"{"product":"antigravity"}"#), None);
        assert_eq!(parse_plan("not json"), None);
    }

    fn usage_json() -> Value {
        json!({"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
                {"id":"gemini-weekly","window":"weekly","remaining_fraction":1,"reset_time":"2026-12-13T16:25:13Z"},
                {"id":"gemini-5h","window":"5h","remaining_fraction":0.75,"reset_time":"2026-12-06T21:00:00Z"}]},
            {"name":"Claude and GPT models","buckets":[
                {"id":"3p-weekly","window":"weekly","remaining_fraction":0.2114,"reset_time":"2026-12-11T19:28:50Z"},
                {"id":"3p-5h","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}})
    }

    #[test]
    fn usage_parses_both_pools() {
        let p = parse_usage(&usage_json()).unwrap();
        let g = p.get(Pool::Gemini).unwrap();
        assert_eq!(g.primary_used, 25.0);
        assert_eq!(g.primary_resets_at, Some(chrono::DateTime::parse_from_rfc3339("2026-12-06T21:00:00Z").unwrap().timestamp()));
        assert_eq!(g.weekly_used, Some(0.0));
        assert_eq!((g.primary_window_mins, g.weekly_window_mins), (Some(300), Some(10080)));
        assert_eq!(g.source, "live");
        let t = p.get(Pool::ThirdParty).unwrap();
        assert_eq!(t.primary_used, 0.0);
        assert_eq!(t.primary_resets_at, None, "1970 reset = none");
        assert_eq!(t.weekly_used, Some(78.9));
        assert!(t.weekly_resets_at.is_some());
    }

    #[test]
    fn usage_pool_falls_back_to_group_name_and_rejects_empty() {
        let v = json!({"command":{"data":{"groups":[{"name":"Gemini stuff","buckets":[{"id":"x-5h","window":"5h","remaining_fraction":0.5,"reset_time":"bad"}]}]}}});
        let p = parse_usage(&v).unwrap();
        assert_eq!(p.gemini.as_ref().unwrap().primary_used, 50.0);
        assert_eq!(p.gemini.unwrap().primary_resets_at, None, "unparsable reset = none");
        assert!(p.third_party.is_none());
        assert!(parse_usage(&json!({"command":{"data":{"groups":[]}}})).is_none());
        assert!(parse_usage(&json!({})).is_none());
    }

    #[test]
    fn pool_of_models() {
        assert_eq!(pool_of(None), Pool::Gemini);
        assert_eq!(pool_of(Some("gemini-4-neon-high")), Pool::Gemini);
        assert_eq!(pool_of(Some("claude-opus-5-5-high")), Pool::ThirdParty);
        assert_eq!(pool_of(Some("GPT-6")), Pool::ThirdParty);
    }

    #[test]
    fn models_skip_lines_without_tab() {
        let m = parse_models("Fetching available models...\ngemini-4-neon-high\tGemini 4 Neon (High)\n\nclaude-opus-5-5-low\tClaude Opus 5.5 (Low)\n");
        assert_eq!(
            m,
            vec![
                ("gemini-4-neon-high".to_string(), "Gemini 4 Neon (High)".to_string()),
                ("claude-opus-5-5-low".to_string(), "Claude Opus 5.5 (Low)".to_string())
            ]
        );
    }

    #[test]
    fn tool_activity_lines() {
        let d = |n: &str, p: Value| describe_tool(n, Some(&p));
        assert_eq!(d("run_command", json!({"CommandLine":"npm test"})), "$ npm test");
        assert_eq!(d("write_to_file", json!({"TargetFile":"src/a.rs"})), "✎ src/a.rs");
        assert_eq!(d("grep_search", json!({"Query":"foo"})), "🔎 foo");
        assert_eq!(d("call_mcp_tool", json!({"ServerName":"dawnrun","ToolName":"delegate"})), "dawnrun/delegate");
        assert_eq!(d("view_file", json!({})), "view_file");
    }

    #[test]
    fn user_line_strips_bom_and_escapes() {
        let l = user_line("\u{feff}say \"hi\"\nnow");
        assert!(l.ends_with('\n') && !l.contains('\u{feff}'));
        let v: Value = serde_json::from_str(&l).unwrap();
        assert_eq!(v["message"]["content"][0]["text"], "say \"hi\"\nnow");
    }
}

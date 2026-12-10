//! Claude Code runner (`claude -p`, stream-json) and its usage-limit readers.
//!
//! The prompt goes in on stdin, the output is read as stream-json lines. Images in [`RunSpec::images`] are
//! **not** passed as flags: the caller lists them by path in the prompt, so the field is ignored here.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Value};

use super::{no_window, now_iso, write_json_atomic, Exit, Launcher, Limits, LiveStatus, RunResult, RunSpec};

const STATUS_EVERY: Duration = Duration::from_secs(2);
const STOP_POLL: Duration = Duration::from_secs(2);

pub(super) enum Msg {
    Line(String),
    Err(String),
    Eof,
}

/// Kill the child and everything it started. Windows: `taskkill /T /F`; unix: the child's process group.
pub(super) fn kill_tree(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let pid = child.id().to_string();
    #[cfg(windows)]
    {
        let mut c = Command::new("taskkill");
        c.args(["/PID", &pid, "/T", "/F"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        no_window(&mut c);
        let _ = c.status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

pub(super) fn command(launcher: &Launcher, args: &[String]) -> Command {
    let mut cmd = Command::new(&launcher.program);
    cmd.args(&launcher.pre_args).args(args);
    for (k, v) in &launcher.env {
        cmd.env(k, v);
    }
    no_window(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

fn pct(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).map(|x| (x * 1000.0).round() / 10.0)
}

fn as_unix(v: Option<&Value>) -> Option<i64> {
    v.and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
}

/// `rate_limit_info.unifiedWindows` → [`Limits`] (None when there are no windows).
fn limits_from(info: &Value, source: &str) -> Option<Limits> {
    let w = info.get("unifiedWindows").filter(|w| !w.is_null())?;
    let five = w.get("five_hour");
    let week = w.get("seven_day");
    Some(Limits {
        // The Node version writes null when the window is missing; the shared type is non-optional here.
        primary_used: pct(five.and_then(|f| f.get("utilization"))).unwrap_or(0.0),
        primary_resets_at: as_unix(five.and_then(|f| f.get("resetsAt"))),
        weekly_used: pct(week.and_then(|f| f.get("utilization"))),
        weekly_resets_at: as_unix(week.and_then(|f| f.get("resetsAt"))),
        primary_window_mins: None,
        weekly_window_mins: None,
        source: source.to_string(),
        at: now_iso(),
    })
}

/// Claude Code status line stdin → [`Limits`] (`source: "statusline"`).
///
/// `rate_limits.{five_hour,seven_day}.{used_percentage 0–100, resets_at unix s}`. The block is present only
/// for subscribers and after the first model reply of a session; Claude Code drops a window once it has
/// reset. None when there is no window at all, so an empty reading never overwrites a real one.
pub fn limits_from_statusline(input: &Value) -> Option<Limits> {
    let rl = input.get("rate_limits").filter(|v| v.is_object())?;
    let win = |k: &str| rl.get(k).filter(|w| w.is_object());
    let used = |w: Option<&Value>| w.and_then(|w| w.get("used_percentage")).and_then(Value::as_f64);
    let (five, week) = (win("five_hour"), win("seven_day"));
    if used(five).is_none() && used(week).is_none() {
        return None;
    }
    Some(Limits {
        // A dropped five-hour window has just reset: nothing used.
        primary_used: used(five).unwrap_or(0.0),
        primary_resets_at: as_unix(five.and_then(|f| f.get("resets_at"))),
        weekly_used: used(week),
        weekly_resets_at: as_unix(week.and_then(|f| f.get("resets_at"))),
        primary_window_mins: None,
        weekly_window_mins: None,
        source: "statusline".into(),
        at: now_iso(),
    })
}

/// The short line Claude Code shows: `Opus 5.5 · Dawnrun · 5 sa %77 · hafta %59` (left, not used).
pub fn statusline_text(input: &Value, limits: Option<&Limits>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(m) = input.pointer("/model/display_name").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        parts.push(m.to_string());
    }
    let dir = input
        .pointer("/workspace/current_dir")
        .or_else(|| input.get("cwd"))
        .and_then(Value::as_str)
        .and_then(|d| d.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
        .filter(|s| !s.is_empty());
    if let Some(d) = dir {
        parts.push(d.to_string());
    }
    if let Some(l) = limits {
        // Used, as Claude Code itself shows it.
        let used = |u: f64| u.clamp(0.0, 100.0).round() as i64;
        parts.push(crate::i18n::tf("statusline.five_hour", &[("n", &used(l.primary_used).to_string())]));
        if let Some(w) = l.weekly_used {
            parts.push(crate::i18n::tf("statusline.weekly", &[("n", &used(w).to_string())]));
        }
    }
    parts.join(" · ")
}

pub(super) fn spawn_readers(child: &mut Child) -> mpsc::Receiver<Msg> {
    let (tx, rx) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(out);
            let mut buf = Vec::new();
            while matches!(r.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
                let line = String::from_utf8_lossy(&buf).trim().to_string();
                buf.clear();
                if !line.is_empty() && tx.send(Msg::Line(line)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Msg::Eof);
        });
    }
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(err);
            let mut buf = Vec::new();
            while matches!(r.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
                let s = String::from_utf8_lossy(&buf).to_string();
                buf.clear();
                if tx.send(Msg::Err(s)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Msg::Eof);
        });
    }
    rx
}

fn describe_block(b: &Value) -> Option<String> {
    let s = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    match b.get("type").and_then(Value::as_str)? {
        "thinking" | "redacted_thinking" => Some("thinking…".into()),
        "text" => s(b.get("text")),
        "tool_use" => {
            let input = b.get("input").cloned().unwrap_or(Value::Null);
            let i = |k: &str| s(input.get(k)).filter(|x| !x.is_empty());
            let name = s(b.get("name")).unwrap_or_default();
            Some(match name.as_str() {
                "Bash" | "PowerShell" => match i("command") {
                    Some(c) => format!("$ {c}"),
                    None => "$ …".into(),
                },
                "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
                    format!("✎ {}", i("file_path").or_else(|| i("notebook_path")).unwrap_or_else(|| "…".into()))
                }
                "Grep" | "Glob" => format!("🔎 {}", i("pattern").or_else(|| i("query")).unwrap_or_default()).trim().to_string(),
                "WebSearch" => format!("🔎 {}", i("query").unwrap_or_default()).trim().to_string(),
                "" => "tool".into(),
                _ => name,
            })
        }
        _ => None,
    }
}

struct State<'a> {
    spec: &'a RunSpec,
    log: Option<File>,
    status: LiveStatus,
    last_status_write: Option<Instant>,
    dirty: bool,
    session_id: Option<String>,
    last_text: String,
    saw_init: bool,
    result_event: Option<Value>,
    rejected: Option<Value>,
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

    fn write_limits(&mut self, info: &Value) {
        let Some(path) = &self.spec.limits_file else { return };
        let Some(l) = limits_from(info, "run") else { return };
        if let Err(e) = write_json_atomic(path, &l) {
            let file = path.display().to_string();
            self.note(json!({"dawnrun": "write-failed", "file": file, "error": e.to_string()}));
        }
    }

    fn on_event(&mut self, m: &Value, line: &str) {
        let ty = m.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "stream_event" {
            return;
        }
        if ty == "system" && m.get("subtype").and_then(Value::as_str).is_some_and(|s| s.starts_with("hook_")) {
            return;
        }
        self.log_raw(line);
        match ty {
            "system" => {
                if m.get("subtype").and_then(Value::as_str) == Some("init") {
                    self.saw_init = true;
                    if let Some(id) = m.get("session_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        self.session_id = Some(id.to_string());
                        self.status.thread_id = Some(id.to_string());
                    }
                    self.status.state = "running".into();
                    self.write_status_now();
                }
            }
            "assistant" => {
                let blocks = m.pointer("/message/content").and_then(Value::as_array).cloned().unwrap_or_default();
                for b in &blocks {
                    if b.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(t) = b.get("text").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                            self.last_text = t.to_string();
                        }
                    }
                    if let Some(d) = describe_block(b) {
                        self.set_activity(&d);
                    }
                }
            }
            "rate_limit_event" => {
                if let Some(info) = m.get("rate_limit_info") {
                    if info.get("status").and_then(Value::as_str) == Some("rejected") {
                        self.rejected = Some(info.clone());
                    }
                    self.write_limits(info);
                }
            }
            "result" => {
                self.result_event = Some(m.clone());
                if self.session_id.is_none() {
                    if let Some(id) = m.get("session_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        self.session_id = Some(id.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    fn finish(&mut self, exit: Exit, why: &str, resets_at: Option<i64>) -> RunResult {
        if self.last_text.is_empty() && exit != Exit::Done {
            self.last_text = format!("❌ {why}");
        }
        let thread = self.session_id.clone().or_else(|| self.spec.thread.clone());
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

    /// The decision after claude exited by itself (not stopped).
    fn on_exit(&mut self, code: Option<i32>) -> RunResult {
        let r = self.result_event.clone();
        let rs = |k: &str| r.as_ref().and_then(|r| r.get(k)).and_then(Value::as_str).map(str::to_string);
        let errs = r
            .as_ref()
            .and_then(|r| r.get("errors"))
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|e| e.as_str().map(str::to_string).unwrap_or_else(|| e.to_string())).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        let result_text = rs("result").unwrap_or_default();
        let subtype = rs("subtype").unwrap_or_default();
        let is_error = r.as_ref().and_then(|r| r.get("is_error")).and_then(Value::as_bool).unwrap_or(false);
        let text = [result_text.as_str(), errs.as_str(), self.stderr_text.as_str()].join("\n");

        if r.is_some() && subtype == "success" && !is_error {
            if !result_text.is_empty() {
                self.last_text = result_text;
            }
            return self.finish(Exit::Done, "result success", None);
        }
        let fail_text = [
            if is_error { result_text } else { String::new() },
            errs,
            self.stderr_text.trim().to_string(),
            self.last_text.clone(),
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();

        if self.spec.thread.is_some() && !self.saw_init && Regex::new(r"(?i)no conversation found").unwrap().is_match(&text) {
            self.last_text = format!("❌ resume failed: {fail_text}");
            let short: String = fail_text.chars().take(300).collect();
            return self.finish(Exit::ResumeFailed, &format!("resume failed: {short}"), None);
        }
        let limited = self.rejected.is_some() || Regex::new(r"(?i)hit your .*limit|usage limit|rate limit").unwrap().is_match(&text);
        if limited {
            self.last_text = format!("❌ {}", if fail_text.is_empty() { "usage limit reached" } else { &fail_text });
            let resets = as_unix(self.rejected.as_ref().and_then(|r| r.get("resetsAt"))).filter(|&t| t != 0);
            return self.finish(Exit::QuotaLimit, "usage limit", resets);
        }
        let why = if r.is_some() { format!("result {subtype}") } else { format!("claude exited ({}) without a result", code.map_or("signal".to_string(), |c| c.to_string())) };
        self.last_text = format!("❌ {}", if fail_text.is_empty() { subtype_or(&why, &subtype, r.is_some()) } else { fail_text });
        self.finish(Exit::Failed, &why, None)
    }
}

fn subtype_or(why: &str, subtype: &str, has_result: bool) -> String {
    if has_result {
        subtype.to_string()
    } else {
        why.to_string()
    }
}

fn bad_args(why: String) -> RunResult {
    RunResult { exit: Exit::BadArgs, thread: None, last_message: format!("❌ {why}"), why, resets_at: None }
}

fn stop_exists(spec: &RunSpec) -> bool {
    spec.stop_file.as_ref().is_some_and(|p| p.exists())
}

/// Run one prompt as one Claude Code session. Blocking.
pub fn run(spec: &RunSpec) -> RunResult {
    let mut r = run_once(spec);
    for wait in LOGIN_RETRY_SECS {
        // right after a long pause a run can fail with "Not logged in" although the login is fine (seen with two
        // runs started in the same second): ask the CLI, which costs nothing, and try again
        if r.exit != Exit::Failed || !says_signed_out(&r.last_message) || super::status::claude_is_signed_in(&spec.launcher) != Some(true) {
            break;
        }
        let until = Instant::now() + Duration::from_secs(wait);
        while Instant::now() < until && !stop_exists(spec) {
            std::thread::sleep(Duration::from_millis(100));
        }
        r = run_once(spec);
    }
    r
}

/// Pauses before another try when a run reports a missing login that `claude auth status` denies.
const LOGIN_RETRY_SECS: [u64; 2] = [2, 15];

fn says_signed_out(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("not logged in") || m.contains("please run /login")
}

fn run_once(spec: &RunSpec) -> RunResult {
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
        session_id: None,
        last_text: String::new(),
        saw_init: false,
        result_event: None,
        rejected: None,
        stderr_text: String::new(),
    };
    st.write_status_now();

    if stop_exists(spec) {
        return st.finish(Exit::Stopped, "stop requested before start", None);
    }

    let mut args: Vec<String> = ["-p", "--input-format", "text", "--output-format", "stream-json", "--verbose"].map(String::from).to_vec();
    if let Some(m) = &spec.model {
        args.extend(["--model".into(), m.clone()]);
    }
    if let Some(e) = &spec.effort {
        args.extend(["--effort".into(), e.clone()]);
    }
    args.extend(["--permission-mode", "auto", "--permission-prompts", "none"].map(String::from));
    if let Some(t) = &spec.thread {
        args.extend(["--resume".into(), t.clone()]);
    }
    // Team jobs: Dawnrun's MCP server, its tools allowed up front (nobody is there to approve them).
    if let Some(s) = &spec.mcp {
        let cfg = json!({"mcpServers": {s.name.as_str(): {"type": "stdio", "command": s.command.to_string_lossy(), "args": s.args}}});
        let file = spec.status_file.with_extension("mcp.json");
        if let Err(e) = write_json_atomic(&file, &cfg) {
            st.last_text = format!("❌ cannot write the MCP config: {e}");
            return st.finish(Exit::BadArgs, "mcp config", None);
        }
        args.extend(["--mcp-config".into(), file.to_string_lossy().into_owned(), "--allowedTools".into(), format!("mcp__{}", s.name)]);
    }
    st.note(json!({"dawnrun": "spawn", "args": args}));

    let mut cmd = command(&spec.launcher, &args);
    if spec.mcp.is_some() {
        cmd.env("MCP_TOOL_TIMEOUT", (super::MCP_TOOL_TIMEOUT_SECS * 1000).to_string());
    }
    cmd.current_dir(&spec.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let why = format!("claude failed to start: {e}");
            if e.kind() == std::io::ErrorKind::NotFound {
                st.last_text = format!("❌ {why}");
                let r = st.finish(Exit::BadArgs, &why, None);
                return r;
            }
            return st.finish(Exit::Failed, &why, None);
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        let prompt = spec.prompt.trim_start_matches('\u{feff}').to_string();
        std::thread::spawn(move || {
            let _ = stdin.write_all(prompt.as_bytes());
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

/// One question, one answer: no tools, no session kept, a short system prompt instead of Claude Code's.
/// The request goes in through stdin. Returns the `result` text, or why it failed.
pub fn ask(launcher: &Launcher, model: &str, effort: Option<&str>, system: &str, request: &str, timeout: Duration) -> Result<String, String> {
    let mut args: Vec<String> = [
        "-p", "--input-format", "text", "--output-format", "stream-json", "--verbose", "--model", model,
        "--max-turns", "1", "--tools", "", "--system-prompt", system,
        "--no-session-persistence", "--disable-slash-commands", "--strict-mcp-config",
    ]
    .map(String::from)
    .to_vec();
    if let Some(e) = effort {
        args.extend(["--effort".into(), e.into()]);
    }
    let mut cmd = command(launcher, &args);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("claude did not start: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write as _;
        let _ = stdin.write_all(request.as_bytes());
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
                    if m.get("type").and_then(Value::as_str) == Some("result") {
                        result = Some(m);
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
        return Err(if s.is_empty() { "no answer from claude".into() } else { s.chars().take(300).collect() });
    };
    let text = r.get("result").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let failed = r.get("is_error").and_then(Value::as_bool).unwrap_or(false) || r.get("subtype").and_then(Value::as_str) != Some("success");
    if failed || text.is_empty() {
        return Err(if text.is_empty() { "empty answer from claude".into() } else { text });
    }
    Ok(text)
}

/// The plan's limits from Claude Code's own `/usage` command, sent as a stream-json message. It is a local
/// command: no model turn, no tokens. The assistant message carries `usage_report.rate_limits.limits[]`
/// (`group` "session" = the 5-hour window, the "weekly" row of kind "weekly_all" = all models; `percent` used,
/// `resets_at` RFC 3339). None when the CLI has no `/usage` or reports no limits (then [`probe_limits`]).
pub fn read_usage(launcher: &Launcher) -> Option<Limits> {
    // haiku and one turn: if an old CLI ever sent "/usage" to the model, it costs no more than the probe
    let args: Vec<String> = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--model", "haiku", "--max-turns", "1", "--no-session-persistence", "--strict-mcp-config"]
        .map(String::from)
        .to_vec();
    let mut cmd = command(launcher, &args);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let msg = json!({"type": "user", "message": {"role": "user", "content": "/usage"}});
        let _ = writeln!(stdin, "{msg}");
    } // dropping stdin ends the input
    let rx = spawn_readers(&mut child);
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut eofs = 0;
    let mut found = None;
    while found.is_none() && eofs < 2 {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok(Msg::Line(line)) => {
                let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
                match m.get("type").and_then(Value::as_str) {
                    // no /usage in this CLI: stop before the message could reach a model
                    Some("system") if m.get("subtype").and_then(Value::as_str) == Some("init") => {
                        let has = m.get("slash_commands").and_then(Value::as_array).is_none_or(|a| a.iter().any(|c| c == "usage"));
                        if !has {
                            break;
                        }
                    }
                    Some("assistant") => {
                        let report = m.get("usage_report").or_else(|| m.get("message").and_then(|x| x.get("usage_report")));
                        found = report.and_then(limits_from_usage);
                    }
                    Some("result") => break,
                    _ => {}
                }
            }
            Ok(Msg::Err(_)) => {}
            Ok(Msg::Eof) => eofs += 1,
            Err(_) => break,
        }
    }
    kill_tree(&mut child);
    let _ = child.wait();
    found
}

fn limits_from_usage(report: &Value) -> Option<Limits> {
    let rows = report.get("rate_limits")?.get("limits")?.as_array()?;
    let field = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).map(str::to_string);
    let session = rows.iter().find(|r| field(r, "group").as_deref() == Some("session"));
    let weekly_rows: Vec<&Value> = rows.iter().filter(|r| field(r, "group").as_deref() == Some("weekly")).collect();
    let weekly = weekly_rows.iter().copied().find(|r| field(r, "kind").as_deref() == Some("weekly_all")).or_else(|| weekly_rows.first().copied());
    if session.is_none() && weekly.is_none() {
        return None;
    }
    let pct = |r: Option<&Value>| r.and_then(|r| r.get("percent")).and_then(Value::as_f64);
    let reset = |r: Option<&Value>| {
        r.and_then(|r| r.get("resets_at")).and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp())
    };
    Some(Limits {
        primary_used: pct(session).unwrap_or(0.0),
        primary_resets_at: reset(session),
        weekly_used: pct(weekly),
        weekly_resets_at: reset(weekly),
        primary_window_mins: None,
        weekly_window_mins: None,
        source: "usage".into(),
        at: now_iso(),
    })
}

/// The plan's limits for free (`/usage`), or with the tiny haiku probe when that is not available.
pub fn read_limits(launcher: &Launcher) -> Option<Limits> {
    read_usage(launcher).or_else(|| probe_limits(launcher))
}

/// One tiny haiku probe (`claude -p "."`), killed at the first `rate_limit_event` with `unifiedWindows`.
/// None when no data arrived (failure, exit without event, or the 60 s timeout).
pub fn probe_limits(launcher: &Launcher) -> Option<Limits> {
    let args: Vec<String> = ["-p", ".", "--model", "haiku", "--output-format", "stream-json", "--verbose", "--max-turns", "1", "--no-session-persistence", "--disable-slash-commands", "--strict-mcp-config"]
        .map(String::from)
        .to_vec();
    let mut cmd = command(launcher, &args);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let rx = spawn_readers(&mut child);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut eofs = 0;
    let mut found = None;
    while found.is_none() && eofs < 2 {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok(Msg::Line(line)) => {
                if let Ok(m) = serde_json::from_str::<Value>(&line) {
                    if m.get("type").and_then(Value::as_str) == Some("rate_limit_event") {
                        found = m.get("rate_limit_info").and_then(|i| limits_from(i, "probe"));
                    }
                }
            }
            Ok(Msg::Err(_)) => {}
            Ok(Msg::Eof) => eofs += 1,
            Err(_) => break,
        }
    }
    kill_tree(&mut child);
    let _ = child.wait();
    found
}

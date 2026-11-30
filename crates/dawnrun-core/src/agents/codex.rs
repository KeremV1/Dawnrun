//! Codex runner: one job = one turn through `codex app-server` (newline-delimited JSON-RPC).
//! Also reads the account's rate limits ([`read_limits`]).
//!
//! Threading model: a reader thread per pipe (stdout lines -> channel, stderr -> log); the caller's
//! thread owns everything else and pumps the channel, so there is no shared mutable state besides the log.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Value};

use super::{no_window, now_iso, write_json_atomic, Exit, Launcher, Limits, LiveStatus, RunResult, RunSpec};

const STATUS_THROTTLE: Duration = Duration::from_secs(2);
const STOP_POLL: Duration = Duration::from_secs(2);
const PUMP_SLICE: Duration = Duration::from_millis(100);

enum Event {
    Line(String),
    Eof,
}

fn limit_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)usage.?limit|rate.?limit|quota|429|UsageLimitExceeded").expect("static regex"))
}

fn spawn_server(launcher: &Launcher, stderr: Stdio) -> std::io::Result<Child> {
    let mut cmd = Command::new(&launcher.program);
    cmd.args(&launcher.pre_args).arg("app-server");
    for (k, v) in &launcher.env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(stderr);
    no_window(&mut cmd);
    cmd.spawn()
}

fn spawn_stdout_reader(stdout: ChildStdout, tx: Sender<Event>) {
    thread::spawn(move || {
        let mut r = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let s = String::from_utf8_lossy(&buf);
                    let s = s.trim_end_matches(['\n', '\r']).to_string();
                    if tx.send(Event::Line(s)).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = tx.send(Event::Eof);
    });
}

fn note(log: &Mutex<File>, mut o: Value) {
    o["t"] = Value::String(now_iso());
    if let Ok(mut f) = log.lock() {
        let _ = writeln!(f, "{o}");
    }
}

/// Map a `rateLimitsByLimitId.codex` / `rateLimits` holder (result of `account/rateLimits/read` or the
/// params of an `account/rateLimits/updated` notification) to [`Limits`].
fn limits_from(v: &Value, source: &str) -> Option<Limits> {
    let rl = v.pointer("/rateLimitsByLimitId/codex").filter(|x| !x.is_null()).or_else(|| v.get("rateLimits"))?;
    let primary = rl.get("primary").filter(|x| x.is_object())?;
    let secondary = rl.get("secondary").filter(|x| x.is_object());
    let mins = |w: &Value| w.get("windowDurationMins").and_then(Value::as_i64);
    let mut l = Limits {
        primary_used: primary.get("usedPercent")?.as_f64()?,
        primary_resets_at: primary.get("resetsAt").and_then(Value::as_i64),
        weekly_used: secondary.and_then(|s| s.get("usedPercent")).and_then(Value::as_f64),
        weekly_resets_at: secondary.and_then(|s| s.get("resetsAt")).and_then(Value::as_i64),
        primary_window_mins: mins(primary),
        weekly_window_mins: secondary.and_then(mins),
        source: source.to_string(),
        at: now_iso(),
    };
    // Some plans (Free, at times) get a single long window (a week or a month) instead of 5 hours + a week.
    // It then also counts as the long window, so the weekly stop applies to it.
    if secondary.is_none() && l.primary_window_mins.is_some_and(|m| m >= 24 * 60) {
        l.weekly_used = Some(l.primary_used);
        l.weekly_resets_at = l.primary_resets_at;
        l.weekly_window_mins = l.primary_window_mins;
    }
    Some(l)
}

fn describe_item(item: &Value) -> Option<String> {
    let s = |k: &str| item.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
    let tool_or_name = || s("tool").or_else(|| s("name"));
    match item.get("type").and_then(Value::as_str) {
        Some("commandExecution") => {
            let c = match item.get("command") {
                Some(Value::Array(a)) => a.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect::<Vec<_>>().join(" "),
                Some(Value::String(c)) => c.clone(),
                _ => String::new(),
            };
            Some(if c.is_empty() { "$ …".to_string() } else { format!("$ {c}") })
        }
        Some("fileChange") => {
            let ch = item.get("changes").and_then(Value::as_array).cloned().unwrap_or_default();
            if ch.is_empty() {
                return Some("✎ …".into());
            }
            let p = ch[0].get("path").and_then(Value::as_str).unwrap_or("?");
            Some(if ch.len() > 1 { format!("✎ {p} (+{})", ch.len() - 1) } else { format!("✎ {p}") })
        }
        Some("agentMessage") => {
            let t = item.get("text").and_then(Value::as_str).unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
            (!t.is_empty()).then_some(t)
        }
        Some("reasoning") => Some("thinking…".into()),
        Some("webSearch") => {
            let q = s("query").or_else(|| item.pointer("/action/query").and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
            Some(format!("🔎 {q}").trim().to_string())
        }
        Some(t @ ("mcpToolCall" | "dynamicToolCall" | "toolCall" | "collabAgentToolCall")) => tool_or_name().or_else(|| Some(t.to_string())),
        _ => tool_or_name(),
    }
}

struct Gone;

/// `config` overrides that give the thread the run's MCP server (`mcp_servers.<name>`).
fn mcp_config(spec: &RunSpec) -> Option<Value> {
    let s = spec.mcp.as_ref()?;
    Some(json!({"mcp_servers": {s.name.as_str(): {
        "command": s.command.to_string_lossy(),
        "args": s.args,
        "startup_timeout_sec": 30,
        "tool_timeout_sec": super::MCP_TOOL_TIMEOUT_SECS,
    }}}))
}

struct Runner<'a> {
    spec: &'a RunSpec,
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Event>,
    log: Arc<Mutex<File>>,
    status: LiveStatus,
    last_status_write: Option<Instant>,
    status_dirty: bool,
    next_id: i64,
    responses: HashMap<i64, Value>,
    thread_id: Option<String>,
    turn_id: Option<String>,
    last_text: String,
    errors: Vec<Value>,
    turn_done: Option<Value>,
    eof: bool,
    turn_started: bool,
    stop_sent: bool,
    next_stop_check: Instant,
    interrupt_id: Option<i64>,
    last_limits: Option<Limits>,
}

impl Runner<'_> {
    fn send(&mut self, o: Value) {
        if let Some(s) = self.stdin.as_mut() {
            if writeln!(s, "{o}").and_then(|_| s.flush()).is_err() {
                self.stdin = None; // the exit is reported through EOF
            }
        }
    }

    fn write_status_now(&mut self) {
        self.status_dirty = false;
        self.last_status_write = Some(Instant::now());
        if let Err(e) = write_json_atomic(&self.spec.status_file, &self.status) {
            note(&self.log, json!({"dawnrun": "status-write-failed", "error": e.to_string()}));
        }
    }

    /// Throttled: at most once per 2 s; a trailing write is guaranteed by `tick`.
    fn write_status(&mut self) {
        if self.last_status_write.is_none_or(|t| t.elapsed() >= STATUS_THROTTLE) {
            self.write_status_now();
        } else {
            self.status_dirty = true;
        }
    }

    fn set_activity(&mut self, s: Option<String>) {
        let Some(s) = s.filter(|s| !s.is_empty()) else { return };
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

    fn stop_exists(&self) -> bool {
        self.spec.stop_file.as_ref().is_some_and(|p| p.exists())
    }

    fn tick(&mut self) {
        if self.status_dirty && self.last_status_write.is_none_or(|t| t.elapsed() >= STATUS_THROTTLE) {
            self.write_status_now();
        }
        if self.turn_started && !self.stop_sent && Instant::now() >= self.next_stop_check {
            self.next_stop_check = Instant::now() + STOP_POLL;
            self.check_stop();
        }
    }

    fn check_stop(&mut self) {
        if self.stop_sent || self.turn_id.is_none() || !self.stop_exists() {
            return;
        }
        self.stop_sent = true;
        note(&self.log, json!({"dawnrun": "stop-requested"}));
        self.set_activity(Some("stopping…".into()));
        self.next_id += 1;
        let id = self.next_id;
        self.interrupt_id = Some(id);
        let (thread_id, turn_id) = (self.thread_id.clone(), self.turn_id.clone());
        self.send(json!({"id": id, "method": "turn/interrupt", "params": {"threadId": thread_id, "turnId": turn_id}}));
    }

    /// Handle at most one event (waiting up to `slice`).
    fn pump(&mut self, slice: Duration) {
        match self.rx.recv_timeout(slice) {
            Ok(Event::Line(l)) => self.handle_line(&l),
            Ok(Event::Eof) | Err(RecvTimeoutError::Disconnected) => self.eof = true,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, Gone> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"id": id, "method": method, "params": params}));
        loop {
            if let Some(r) = self.responses.remove(&id) {
                return Ok(r);
            }
            if self.eof {
                return Err(Gone);
            }
            self.pump(PUMP_SLICE);
            self.tick();
        }
    }

    fn handle_line(&mut self, line: &str) {
        let Ok(m) = serde_json::from_str::<Value>(line) else { return };
        let id = m.get("id").filter(|v| !v.is_null()).cloned();
        let method = m.get("method").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        match (id, method) {
            (Some(id), None) => {
                if let Some(n) = id.as_i64() {
                    if Some(n) == self.interrupt_id {
                        if let Some(e) = m.get("error") {
                            note(&self.log, json!({"dawnrun": "interrupt-failed", "error": e}));
                        }
                    } else {
                        self.responses.insert(n, m);
                    }
                }
            }
            (Some(id), Some(method)) => self.answer_server_request(id, &method, m.get("params")),
            (None, Some(method)) => self.notification(&m, line, &method),
            (None, None) => {}
        }
    }

    /// Requests that reach us despite auto_review: never block the night; decline and let the agent continue.
    fn answer_server_request(&mut self, id: Value, method: &str, params: Option<&Value>) {
        note(&self.log, json!({"request": method}));
        // Dawnrun's own MCP server (team jobs): its tool calls are what the job is for.
        let ours = self.spec.mcp.as_ref().is_some_and(|s| {
            params.and_then(|p| p.get("serverName")).and_then(Value::as_str) == Some(s.name.as_str())
        });
        let result = match method {
            "mcpServer/elicitation/request" if ours => Some(json!({"action": "accept", "content": {}})),
            "mcpServer/elicitation/request" => Some(json!({"action": "decline"})),
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => Some(json!({"decision": "decline"})),
            "execCommandApproval" | "applyPatchApproval" => Some(json!({"decision": "denied"})),
            "item/tool/requestUserInput" => Some(json!({"answers": {}})),
            _ => None,
        };
        match result {
            Some(r) => self.send(json!({"id": id, "result": r})),
            None => self.send(json!({"id": id, "error": {"code": -32601, "message": "Dawnrun: unattended, request not supported"}})),
        }
    }

    fn notification(&mut self, m: &Value, line: &str, method: &str) {
        if method.to_lowercase().contains("delta") {
            return; // streaming fragments
        }
        let null = Value::Null;
        let p = m.get("params").unwrap_or(&null);
        let tid = p.get("threadId").and_then(Value::as_str).or_else(|| p.pointer("/thread/id").and_then(Value::as_str));
        if let (Some(tid), Some(mine)) = (tid, self.thread_id.as_deref()) {
            if tid != mine {
                return; // only this thread
            }
        }
        if let Ok(mut f) = self.log.lock() {
            let _ = writeln!(f, "{line}");
        }
        if method.to_lowercase().contains("ratelimits") {
            self.on_rate_limits(p);
            return;
        }
        match method {
            "turn/started" => {
                if let (Some(id), None) = (p.pointer("/turn/id").and_then(Value::as_str), &self.turn_id) {
                    self.turn_id = Some(id.to_string());
                    self.status.turn_id = self.turn_id.clone();
                }
                self.status.state = "running".into();
                self.write_status();
            }
            "item/started" => {
                let a = p.get("item").and_then(describe_item);
                self.set_activity(a);
            }
            "item/completed" => {
                if let Some(item) = p.get("item") {
                    if item.get("type").and_then(Value::as_str) == Some("agentMessage") {
                        if let Some(t) = item.get("text").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                            self.last_text = t.to_string();
                        }
                    }
                }
                let a = p.get("item").and_then(describe_item);
                self.set_activity(a);
            }
            "error" => self.errors.push(p.clone()),
            "turn/completed" => {
                let tid = p.pointer("/turn/id").and_then(Value::as_str);
                let same = self.turn_id.is_none() || tid.is_none() || tid == self.turn_id.as_deref();
                if same && self.turn_done.is_none() {
                    self.turn_done = Some(p.get("turn").cloned().unwrap_or_else(|| json!({})));
                }
            }
            _ => {}
        }
    }

    fn on_rate_limits(&mut self, p: &Value) {
        if let Some(l) = limits_from(p, "run") {
            if let Some(path) = &self.spec.limits_file {
                let _ = write_json_atomic(path, &l);
            }
            self.last_limits = Some(l);
        }
    }

    fn finish(mut self, exit: Exit, why: String) -> RunResult {
        if self.last_text.is_empty() && exit != Exit::Done {
            self.last_text = format!("❌ {why}");
        }
        let resets_at = (exit == Exit::QuotaLimit).then(|| self.last_limits.as_ref().and_then(|l| if l.weekly_used.is_some_and(|w| w >= 100.0) { l.weekly_resets_at } else { l.primary_resets_at })).flatten();
        self.status.thread_id = self.thread_id.clone();
        self.status.turn_id = self.turn_id.clone();
        self.status.state = "finished".into();
        self.status.exit = Some(exit.code());
        self.status.why = Some(why.clone());
        self.status.activity_at = Some(now_iso());
        self.status.resets_at = resets_at;
        self.write_status_now();
        note(&self.log, json!({"dawnrun": "exit", "code": exit.code(), "why": &why}));
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
        RunResult { exit, thread: self.thread_id.clone(), last_message: std::mem::take(&mut self.last_text), why, resets_at }
    }

    /// The app-server went away while we were waiting for it.
    fn finish_gone(mut self) -> RunResult {
        let mut code = None;
        for _ in 0..20 {
            if let Ok(Some(st)) = self.child.try_wait() {
                code = Some(st.code().map_or("null".to_string(), |c| c.to_string()));
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let why = format!("app-server exited ({})", code.unwrap_or_else(|| "null".into()));
        self.finish(Exit::Failed, why)
    }
}

fn bad_args(spec: &RunSpec, msg: String) -> RunResult {
    RunResult { exit: Exit::BadArgs, thread: spec.thread.clone(), last_message: format!("❌ {msg}"), why: msg, resets_at: None }
}

/// Run one Codex turn, blocking. See the module docs for the status / stop / limits side channels.
pub fn run(spec: &RunSpec) -> RunResult {
    if let Err(e) = std::fs::create_dir_all(&spec.cwd) {
        return bad_args(spec, format!("cannot create cwd: {e}"));
    }
    if let Some(dir) = spec.log_file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let log = match std::fs::OpenOptions::new().create(true).append(true).open(&spec.log_file) {
        Ok(f) => Arc::new(Mutex::new(f)),
        Err(e) => return bad_args(spec, format!("cannot open log: {e}")),
    };
    let prompt = spec.prompt.strip_prefix('\u{feff}').unwrap_or(&spec.prompt).to_string();
    let cwd_abs = std::path::absolute(&spec.cwd).unwrap_or_else(|_| spec.cwd.clone());

    let status = LiveStatus {
        pid: std::process::id(),
        thread_id: None,
        turn_id: None,
        title: spec.title.clone().filter(|t| !t.is_empty()),
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        cwd: cwd_abs.to_string_lossy().into_owned(),
        started_at: now_iso(),
        activity: Some("starting…".into()),
        activity_at: Some(now_iso()),
        state: "starting".into(),
        exit: None,
        why: None,
        resets_at: None,
    };
    if let Err(e) = write_json_atomic(&spec.status_file, &status) {
        note(&log, json!({"dawnrun": "status-write-failed", "error": e.to_string()}));
    }

    let mut child = match spawn_server(&spec.launcher, Stdio::piped()) {
        Ok(c) => c,
        Err(e) => {
            let kind = if e.kind() == std::io::ErrorKind::NotFound { Exit::BadArgs } else { Exit::Failed };
            let why = format!("app-server failed to start: {e}");
            let mut st = status;
            st.state = "finished".into();
            st.exit = Some(kind.code());
            st.why = Some(why.clone());
            let _ = write_json_atomic(&spec.status_file, &st);
            note(&log, json!({"dawnrun": "exit", "code": kind.code(), "why": &why}));
            return RunResult { exit: kind, thread: None, last_message: format!("❌ {why}"), why, resets_at: None };
        }
    };
    let (tx, rx) = mpsc::channel();
    let stdin = child.stdin.take();
    if let Some(out) = child.stdout.take() {
        spawn_stdout_reader(out, tx);
    }
    if let Some(err) = child.stderr.take() {
        let log = Arc::clone(&log);
        thread::spawn(move || {
            for line in BufReader::new(err).split(b'\n').map_while(Result::ok) {
                let s = String::from_utf8_lossy(&line);
                let s = s.trim_end();
                if !s.is_empty() {
                    note(&log, json!({"stderr": s.chars().take(2000).collect::<String>()}));
                }
            }
        });
    }

    let mut r = Runner {
        spec,
        child,
        stdin,
        rx,
        log,
        status,
        last_status_write: Some(Instant::now()),
        status_dirty: false,
        next_id: 0,
        responses: HashMap::new(),
        thread_id: None,
        turn_id: None,
        last_text: String::new(),
        errors: Vec::new(),
        turn_done: None,
        eof: false,
        turn_started: false,
        stop_sent: false,
        next_stop_check: Instant::now(),
        interrupt_id: None,
        last_limits: None,
    };
    match drive(&mut r, &prompt) {
        Ok(()) => {
            let turn = r.turn_done.take().unwrap_or(Value::Null);
            finish_turn(r, &turn)
        }
        Err(Flow::Done(exit, why)) => r.finish(exit, why),
        Err(Flow::Gone) => r.finish_gone(),
    }
}

enum Flow {
    Done(Exit, String),
    Gone,
}

impl From<Gone> for Flow {
    fn from(_: Gone) -> Self {
        Flow::Gone
    }
}

/// Everything up to the moment the turn has completed (`Ok`) or the run ended early (`Err`).
fn drive(r: &mut Runner, prompt: &str) -> Result<(), Flow> {
    let spec = r.spec;
    let init = r.call("initialize", json!({"clientInfo": {"name": "dawnrun", "title": "Dawnrun", "version": "1.0"}}))?;
    if let Some(e) = init.get("error") {
        return Err(Flow::Done(Exit::Failed, format!("initialize: {e}")));
    }
    r.send(json!({"method": "initialized"}));

    let cwd = spec.cwd.to_string_lossy().into_owned();
    if let Some(t) = &spec.thread {
        let mut params = json!({"threadId": t});
        if let Some(cfg) = mcp_config(spec) {
            params["config"] = cfg;
        }
        let resp = r.call("thread/resume", params)?;
        let Some(id) = resp.pointer("/result/thread/id").and_then(Value::as_str).map(str::to_string) else {
            let detail = resp.get("error").or_else(|| resp.get("result")).cloned().unwrap_or(Value::Null);
            return Err(Flow::Done(Exit::ResumeFailed, format!("thread/resume: {detail}")));
        };
        note(&r.log, json!({"dawnrun": "thread-resumed", "threadId": &id, "path": resp.pointer("/result/thread/path")}));
        r.thread_id = Some(id);
    } else {
        let mut params = json!({
            "cwd": cwd,
            "approvalPolicy": "on-request",
            "approvalsReviewer": "auto_review",
            "sandbox": "workspace-write",
            "config": {"sandbox_workspace_write": {"network_access": true}},
        });
        if let Some(Value::Object(cfg)) = mcp_config(spec) {
            params["config"].as_object_mut().expect("config object").extend(cfg);
        }
        if let Some(m) = &spec.model {
            params["model"] = json!(m);
        }
        let resp = r.call("thread/start", params)?;
        let Some(id) = resp.pointer("/result/thread/id").and_then(Value::as_str).map(str::to_string) else {
            let detail = resp.get("error").or_else(|| resp.get("result")).cloned().unwrap_or(Value::Null);
            return Err(Flow::Done(Exit::Failed, format!("thread/start: {detail}")));
        };
        note(&r.log, json!({"dawnrun": "thread", "threadId": &id, "path": resp.pointer("/result/thread/path")}));
        r.thread_id = Some(id.clone());
        if let Some(title) = spec.title.as_ref().filter(|t| !t.is_empty()) {
            r.call("thread/name/set", json!({"threadId": id, "name": title}))?;
        }
    }
    r.status.thread_id = r.thread_id.clone();
    r.write_status_now();

    if r.stop_exists() {
        return Err(Flow::Done(Exit::Stopped, "stop requested before turn start".into()));
    }

    let mut input = vec![json!({"type": "text", "text": prompt})];
    input.extend(spec.images.iter().map(|p| json!({"type": "localImage", "path": p.to_string_lossy()})));
    let mut turn = json!({
        "threadId": r.thread_id,
        "sandboxPolicy": {"type": "workspaceWrite", "networkAccess": true, "writableRoots": [cwd]},
        "input": input,
    });
    if let Some(e) = &spec.effort {
        turn["effort"] = json!(e);
    }
    if spec.thread.is_some() {
        if let Some(m) = &spec.model {
            turn["model"] = json!(m);
        }
    }
    let u = r.call("turn/start", turn)?;
    if let Some(e) = u.get("error") {
        let why = format!("turn/start: {e}");
        let exit = if limit_regex().is_match(&why) { Exit::QuotaLimit } else { Exit::Failed };
        return Err(Flow::Done(exit, why));
    }
    if let Some(id) = u.pointer("/result/turn/id").and_then(Value::as_str) {
        r.turn_id = Some(id.to_string());
    }
    r.status.turn_id = r.turn_id.clone();
    r.status.state = "running".into();
    r.write_status_now();

    r.turn_started = true;
    r.next_stop_check = Instant::now();
    r.tick(); // immediate stop check, then every 2 s

    loop {
        if r.turn_done.is_some() {
            return Ok(());
        }
        if r.eof {
            return Err(Flow::Gone);
        }
        r.pump(PUMP_SLICE);
        r.tick();
    }
}

fn finish_turn(mut r: Runner, turn: &Value) -> RunResult {
    let st = turn.get("status").and_then(Value::as_str);
    let st_text = st.unwrap_or("undefined");
    if st == Some("completed") {
        return r.finish(Exit::Done, "turn completed".into());
    }
    if r.stop_sent {
        return r.finish(Exit::Stopped, format!("turn {st_text} (stop requested)"));
    }
    let turn_error = turn.get("error").filter(|e| !e.is_null()).cloned();
    let blob = json!({"error": turn_error, "errors": r.errors}).to_string();
    let limited = limit_regex().is_match(&blob);
    let msg = |v: Option<&Value>| v.and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let err_text = msg(turn_error.as_ref().and_then(|e| e.get("message")))
        .or_else(|| msg(r.errors.last().and_then(|e| e.pointer("/error/message"))))
        .or_else(|| msg(r.errors.last().and_then(|e| e.get("message"))));
    if r.last_text.is_empty() || turn_error.is_some() || !r.errors.is_empty() {
        let detail = err_text.unwrap_or_else(|| turn_error.clone().unwrap_or_else(|| st.map_or(Value::Null, Value::from)).to_string());
        r.last_text = format!("❌ DURDU: {detail}");
    }
    let why = format!("turn {st_text}{}", if limited { " (usage limit)" } else { "" });
    r.finish(if limited { Exit::QuotaLimit } else { Exit::Failed }, why)
}

/// One question, one answer through an ephemeral thread (not kept in Codex's conversation list):
/// read-only sandbox, no approvals. Returns the last agent message, or why it failed.
pub fn ask(launcher: &Launcher, model: &str, effort: Option<&str>, cwd: &std::path::Path, request: &str, timeout: Duration) -> Result<String, String> {
    let mut child = spawn_server(launcher, Stdio::null()).map_err(|e| format!("codex did not start: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let (tx, rx) = mpsc::channel();
    spawn_stdout_reader(child.stdout.take().ok_or("no stdout")?, tx);
    let mut send = |o: Value| writeln!(stdin, "{o}").and_then(|_| stdin.flush()).map_err(|e| e.to_string());
    let result = (|| -> Result<String, String> {
        send(json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "dawnrun", "title": "Dawnrun", "version": "1.0"}}}))?;
        let deadline = Instant::now() + timeout;
        let mut text = String::new();
        loop {
            let left = deadline.checked_duration_since(Instant::now()).ok_or("codex took too long")?;
            let line = match rx.recv_timeout(left) {
                Ok(Event::Line(l)) => l,
                Ok(Event::Eof) => return Err("codex closed".into()),
                Err(_) => return Err("codex took too long".into()),
            };
            let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(e) = m.get("error").filter(|_| m.get("method").is_none()) {
                return Err(e.get("message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| e.to_string()));
            }
            match (m.get("id").and_then(Value::as_i64), m.get("method").and_then(Value::as_str)) {
                (Some(1), None) => {
                    send(json!({"method": "initialized"}))?;
                    let mut p = json!({"cwd": cwd.to_string_lossy(), "ephemeral": true, "approvalPolicy": "never", "sandbox": "read-only", "model": model});
                    if model.is_empty() {
                        p.as_object_mut().map(|o| o.remove("model"));
                    }
                    send(json!({"id": 2, "method": "thread/start", "params": p}))?;
                }
                (Some(2), None) => {
                    let tid = m.pointer("/result/thread/id").and_then(Value::as_str).ok_or("thread/start gave no thread")?;
                    let mut t = json!({"threadId": tid, "input": [{"type": "text", "text": request}]});
                    if let Some(e) = effort {
                        t["effort"] = json!(e);
                    }
                    send(json!({"id": 3, "method": "turn/start", "params": t}))?;
                }
                (_, Some("item/completed")) => {
                    let item = m.pointer("/params/item");
                    if item.and_then(|i| i.get("type")).and_then(Value::as_str) == Some("agentMessage") {
                        if let Some(t) = item.and_then(|i| i.get("text")).and_then(Value::as_str).filter(|t| !t.is_empty()) {
                            text = t.to_string();
                        }
                    }
                }
                (_, Some("turn/completed")) => {
                    let st = m.pointer("/params/turn/status").and_then(Value::as_str).unwrap_or("");
                    if st == "completed" && !text.trim().is_empty() {
                        return Ok(text.trim().to_string());
                    }
                    let err = m.pointer("/params/turn/error/message").and_then(Value::as_str).unwrap_or(st);
                    return Err(format!("codex turn {err}"));
                }
                _ => {}
            }
        }
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Fallback when [`read_limits`] fails: one tiny turn (".") on a small model, low effort, in an ephemeral
/// thread (not kept in Codex's conversation list, read-only sandbox). The turn's `account/rateLimits/updated`
/// notification carries the limits; the server is stopped as soon as it arrives. Costs a few tokens.
pub fn probe_limits(launcher: &Launcher, model: &str, cwd: &std::path::Path) -> Option<Limits> {
    let mut child = spawn_server(launcher, Stdio::null()).ok()?;
    let mut stdin = child.stdin.take()?;
    let (tx, rx) = mpsc::channel();
    spawn_stdout_reader(child.stdout.take()?, tx);
    let mut send = |o: Value| writeln!(stdin, "{o}").and_then(|_| stdin.flush());
    let result = (|| {
        send(json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "dawnrun", "title": "Dawnrun", "version": "1.0"}}})).ok()?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            let Event::Line(line) = rx.recv_timeout(left).ok()? else { return None };
            let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
            match (m.get("id").and_then(Value::as_i64), m.get("method").and_then(Value::as_str)) {
                (Some(1), None) => {
                    send(json!({"method": "initialized"})).ok()?;
                    let p = json!({"cwd": cwd.to_string_lossy(), "ephemeral": true, "approvalPolicy": "never", "sandbox": "read-only", "model": model});
                    send(json!({"id": 2, "method": "thread/start", "params": p})).ok()?;
                }
                (Some(2), None) => {
                    let tid = m.pointer("/result/thread/id").and_then(Value::as_str)?;
                    send(json!({"id": 3, "method": "turn/start", "params": {"threadId": tid, "effort": "low", "input": [{"type": "text", "text": "."}]}})).ok()?;
                }
                (_, Some("account/rateLimits/updated")) => return limits_from(m.get("params")?, "probe"),
                (_, Some("turn/completed")) => return None,
                _ => {}
            }
        }
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Read the account's current rate limits live from `app-server` (no conversation, no tokens).
/// 15 s timeout, `None` on any failure.
pub fn read_limits(launcher: &Launcher) -> Option<Limits> {
    let mut child = spawn_server(launcher, Stdio::null()).ok()?;
    let mut stdin = child.stdin.take()?;
    let (tx, rx) = mpsc::channel();
    spawn_stdout_reader(child.stdout.take()?, tx);
    let mut send = |o: Value| writeln!(stdin, "{o}").and_then(|_| stdin.flush());
    let result = (|| {
        send(json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "dawnrun", "title": "Dawnrun", "version": "0.2"}}})).ok()?;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            let Event::Line(line) = rx.recv_timeout(left).ok()? else { return None };
            let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
            match m.get("id").and_then(Value::as_i64) {
                Some(1) if m.get("method").is_none() => {
                    send(json!({"method": "initialized"})).ok()?;
                    send(json!({"id": 2, "method": "account/rateLimits/read"})).ok()?;
                }
                Some(2) if m.get("method").is_none() => return limits_from(m.get("result")?, "live"),
                _ => {}
            }
        }
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn five_hour_and_weekly_windows_keep_their_lengths() {
        let v = json!({ "rateLimits": {
            "primary": { "usedPercent": 30.0, "resetsAt": 100, "windowDurationMins": 300 },
            "secondary": { "usedPercent": 60.0, "resetsAt": 200, "windowDurationMins": 10080 } } });
        let l = limits_from(&v, "live").unwrap();
        assert_eq!((l.primary_used, l.weekly_used), (30.0, Some(60.0)));
        assert_eq!((l.primary_window_mins, l.weekly_window_mins), (Some(300), Some(10080)));
    }

    #[test]
    fn a_single_long_window_also_counts_as_the_weekly_one() {
        let v = json!({ "rateLimits": { "primary": { "usedPercent": 12.0, "resetsAt": 500, "windowDurationMins": 43200 }, "secondary": null } });
        let l = limits_from(&v, "live").unwrap();
        assert_eq!((l.weekly_used, l.weekly_resets_at, l.weekly_window_mins), (Some(12.0), Some(500), Some(43200)));
    }

    #[test]
    fn a_single_short_window_leaves_weekly_empty() {
        let v = json!({ "rateLimits": { "primary": { "usedPercent": 5.0, "windowDurationMins": 300 } } });
        let l = limits_from(&v, "live").unwrap();
        assert_eq!((l.weekly_used, l.weekly_window_mins), (None, None));
    }
}

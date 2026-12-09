//! Teams: a job's agent leads, teammates (roles) do parts of the work.
//!
//! A job with `team.roles` gets Dawnrun's own MCP server (`dawnrun-app --mcp --dir <queue> --job <id>`)
//! with two tools: `team()` lists the roles, `delegate(role, task, files?)` runs that role's agent
//! (Codex, Claude or Antigravity, its own model and effort) in the job's working folder until it finishes and
//! returns its final message. So any agent can lead teammates of any agent.
//!
//! The server is a separate process: it reports teammate starts and ends as JSON lines in
//! `.data/team-events.jsonl`, which the engine moves onto the board in the teammate's colour.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agents::{self, Exit, Launcher, Limits, RunResult, RunSpec};
use crate::i18n::tf;
use crate::paths::QueuePaths;
use crate::queue::{Agent, Lane};

/// Name the MCP server is registered under (tools show up as `mcp__dawnrun__delegate` in Claude).
pub const SERVER_NAME: &str = "dawnrun";

/// The first line of a lead's final message when it hands the job over because its own quota runs low.
pub const HANDOFF_MARK: &str = "⇄ HANDOFF";

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Team {
    pub roles: Vec<Role>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Role {
    /// "Tasarım", "Testler", … (what the lead sees and picks by).
    pub name: String,
    /// "codex" | "claude" | "antigravity"
    pub agent: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl Role {
    /// The role's agent; an unknown name means Codex.
    fn agent(&self) -> Agent {
        Agent::parse(&self.agent).unwrap_or(Agent::Codex)
    }
    fn agent_name(&self) -> &'static str {
        self.agent().name()
    }
    /// The quota lane the role runs on (for Antigravity: the pool of its model).
    fn lane(&self) -> Lane {
        Lane::of(self.agent(), self.model.as_deref())
    }
    fn summary(&self) -> String {
        let mut s = self.agent_name().to_string();
        if let Some(m) = self.model.as_deref().filter(|m| !m.is_empty()) {
            s.push_str(&format!(" · {m}"));
        }
        if let Some(e) = self.effort.as_deref().filter(|e| !e.is_empty()) {
            s.push_str(&format!(" · {e}"));
        }
        s
    }
}

impl Team {
    /// Roles with a name, trimmed; the rest is ignored.
    pub fn usable(&self) -> Vec<&Role> {
        self.roles.iter().filter(|r| !r.name.trim().is_empty()).collect()
    }

    fn find(&self, name: &str) -> Option<&Role> {
        let n = name.trim();
        self.usable().into_iter().find(|r| r.name.trim().eq_ignore_ascii_case(n))
    }
}

// ---------------------------------------------------------------- prompts

/// Added to the lead's prompt (after the unattended-mode header) for team jobs.
pub fn lead_text(team: &Team) -> String {
    let mut s = String::from(
        "DAWNRUN TEAM: you lead this job and have teammates. Give them work with the `delegate` tool of the \
`dawnrun` MCP server (arguments: role, task, optional files). A call runs that teammate in the same working \
folder until it finishes and returns its final message.\nTeam:\n",
    );
    for r in team.usable() {
        s.push_str(&format!("- {} ({})\n", r.name.trim(), r.summary()));
    }
    s.push_str(
        "How to work with them:\n\
- Give each teammate the kind of work its role name says; do the rest yourself.\n\
- Work in parallel waves: start independent tasks with `delegate` and `background: true` (each call returns a \
task id at once and the teammate works in the background), then call `wait` once to collect all results. A plain \
`delegate` call blocks until that teammate is done, so use it only for a single task. Teammates share the folder: \
give parallel tasks separate files or areas.\n\
- Teammates do not see this conversation: write self-contained tasks (goal, files, constraints, how to check).\n\
- Check what they did before you build on it. Calling the same role again continues its earlier conversation.\n\
- If a teammate has no quota left, the tool says so: do that part yourself.\n\
- Size tasks so one run can finish them: image generation at most 6-8 images per task (split a long series \
over several roles or calls), and give the heaviest work to the strongest models.\n\
- A teammate that answers \"❌ BLOCKED\" after very little work usually gave up, not ran out of time: send the \
same task again in smaller pieces, or to another role, before doing it yourself.\n\
- Tell visual roles what must vary as well as what must match, so a series does not turn into copies of one \
picture.\n\
- Dawnrun may ask you to hand this job over to another lead when your own quota runs low (a note starting with \
\"⚠️ DAWNRUN\" at the end of a tool result): follow it exactly.\n\n",
    );
    s
}

fn teammate_prompt(role: &Role, lead: &str, task: &str, files: &[PathBuf]) -> String {
    let mut s = format!(
        "DAWNRUN TEAMMATE (role: {}). The team lead ({lead}) gave you the task below. Nobody is watching: do not ask \
questions, make reasonable assumptions. There is no time limit: finish the whole task, however long it takes; \
never stop early saying time ran out. Work in the current working folder and do only this task. End with a short \
summary for the lead: what you did, which files changed, anything the lead must know. If something truly blocks \
you, start your final message with \"❌ BLOCKED:\" and the reason.\n\nTASK:\n{}\n",
        role.name.trim(),
        task.trim()
    );
    if !files.is_empty() {
        s.push_str("\nFiles for this task (read them from these paths):\n");
        for f in files {
            s.push_str(&format!("- {}\n", f.display()));
        }
    }
    s
}

// ---------------------------------------------------------------- templates

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Template {
    pub name: String,
    pub roles: Vec<Role>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
struct TemplateFile {
    templates: Vec<Template>,
}

fn templates_file(qp: &QueuePaths) -> PathBuf {
    qp.data.join("teams.json")
}

pub fn templates(qp: &QueuePaths) -> Vec<Template> {
    std::fs::read_to_string(templates_file(qp))
        .ok()
        .and_then(|t| serde_json::from_str::<TemplateFile>(t.trim_start_matches('\u{feff}')).ok())
        .map(|f| f.templates)
        .unwrap_or_default()
}

/// Saves (or replaces, by name, ignoring case) a team template.
pub fn save_template(qp: &QueuePaths, name: &str, roles: Vec<Role>) -> std::io::Result<Vec<Template>> {
    let name = name.trim();
    if name.is_empty() {
        return Err(std::io::Error::other("empty template name"));
    }
    let mut list = templates(qp);
    let t = Template { name: name.to_string(), roles };
    match list.iter_mut().find(|x| x.name.eq_ignore_ascii_case(name)) {
        Some(x) => *x = t,
        None => list.push(t),
    }
    agents::write_json_atomic(&templates_file(qp), &TemplateFile { templates: list.clone() })?;
    Ok(list)
}

pub fn delete_template(qp: &QueuePaths, name: &str) -> std::io::Result<Vec<Template>> {
    let mut list = templates(qp);
    list.retain(|x| !x.name.eq_ignore_ascii_case(name.trim()));
    agents::write_json_atomic(&templates_file(qp), &TemplateFile { templates: list.clone() })?;
    Ok(list)
}

// ---------------------------------------------------------------- events (server → engine → board)

pub fn events_file(qp: &QueuePaths) -> PathBuf {
    qp.data.join("team-events.jsonl")
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TeamEvent {
    /// "codex" | "claude"
    pub agent: String,
    pub text: String,
}

pub(crate) fn push_event(qp: &QueuePaths, agent: &str, text: String) {
    // One write per line: parallel teammates (threads here, other jobs' servers elsewhere) append at the same
    // time, and `writeln!` would split a line into several writes that can interleave.
    let mut line = serde_json::to_string(&TeamEvent { agent: agent.to_string(), text }).unwrap_or_default();
    line.push('\n');
    static EVENTS: Mutex<()> = Mutex::new(());
    let _g = EVENTS.lock();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(events_file(qp)) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Events appended since byte `pos`; returns them and the new position (complete lines only).
pub fn read_events(qp: &QueuePaths, pos: u64) -> (Vec<TeamEvent>, u64) {
    let Ok(bytes) = std::fs::read(events_file(qp)) else { return (vec![], 0) };
    let start = (pos as usize).min(bytes.len());
    let tail = &bytes[start..];
    let Some(end) = tail.iter().rposition(|b| *b == b'\n') else { return (vec![], start as u64) };
    let events = String::from_utf8_lossy(&tail[..end])
        .lines()
        .filter_map(|l| serde_json::from_str(l.trim()).ok())
        .collect();
    (events, (start + end + 1) as u64)
}

// ---------------------------------------------------------------- MCP server

/// Picks the program for an agent ("codex" | "claude" | "antigravity").
pub type LauncherFor = Box<dyn Fn(&str) -> Option<Launcher> + Send + Sync>;

/// Everything the server needs about the job it serves.
pub struct Context {
    pub qp: QueuePaths,
    pub job_id: String,
    pub job_title: String,
    /// "Claude · opus · high" — how teammates hear about their lead.
    pub lead: String,
    pub cwd: PathBuf,
    pub team: Team,
    /// The program for an agent ("codex" | "claude" | "antigravity"); tests swap in the fake agents.
    pub launcher: LauncherFor,
    /// The queue engine runs the teammates (this server only files requests and reads results).
    /// False = they run inside this process.
    pub engine: bool,
    /// "codex" | "claude" | "antigravity": the agent that leads this job (its own quota is watched).
    pub lead_agent: String,
}

impl Context {
    /// Builds the context of job `id` from the queue (the `--mcp` entry point).
    pub fn from_queue(qp: QueuePaths, id: &str) -> Result<Context, String> {
        let m = crate::manifest::read(&qp);
        let it = m.items.iter().find(|i| i.id == id).ok_or_else(|| format!("job {id} is not in the queue"))?;
        let agent = Agent::of(it);
        let lead_agent = agent.key().to_string();
        let lead = [Some(agent.name().to_string()), it.model.clone(), it.effort.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        Ok(Context {
            cwd: crate::manifest::work_dir(&qp, it),
            job_id: it.id.clone(),
            job_title: it.title.clone(),
            lead,
            team: it.team.clone().unwrap_or_default(),
            launcher: {
                let qp = qp.clone();
                Box::new(move |a: &str| agents::find_for(a, &qp).map(Launcher::exe))
            },
            lead_agent,
            engine: crate::queue::engine_running(&qp),
            qp,
        })
    }
}

/// Serves MCP over newline-delimited JSON-RPC until `input` ends. Tool calls run on their own threads
/// (a lead may delegate to several teammates at once); replies share `output`.
pub fn serve(ctx: Arc<Context>, input: impl BufRead, output: Arc<Mutex<dyn Write + Send>>) {
    let send = {
        let output = output.clone();
        move |v: Value| {
            if let Ok(mut o) = output.lock() {
                let _ = writeln!(o, "{v}");
                let _ = o.flush();
            }
        }
    };
    let bg = Arc::new(Background::default());
    let mut workers = Vec::new();
    for line in input.lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else { continue };
        let Some(id) = msg.get("id").filter(|v| !v.is_null()).cloned() else { continue }; // notifications
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => {
                let version = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2025-06-18");
                send(json!({"jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": SERVER_NAME, "title": "Dawnrun team", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "Dawnrun team tools: `team` lists your teammates; `delegate` gives one of them a task (with `background: true` it returns at once and the teammate works in parallel); `wait` collects background results.",
                }}));
            }
            "ping" => send(json!({"jsonrpc": "2.0", "id": id, "result": {}})),
            "tools/list" => send(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools(&ctx.team)}})),
            "tools/call" => {
                let (ctx, bg, send) = (ctx.clone(), bg.clone(), send.clone());
                let reply = move || {
                    let (mut text, is_error) = call_tool(&ctx, &bg, &params);
                    if let Some(w) = lead_warning(&ctx) {
                        text.push_str(&w);
                    }
                    send(json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}], "isError": is_error}}));
                };
                // A background `delegate` only registers the task and returns: do it here, in arrival order, so a
                // `wait` sent right after it always sees the task. Calls that block run on their own threads.
                if is_background_delegate(&msg) {
                    reply();
                } else {
                    workers.push(std::thread::spawn(reply));
                }
            }
            _ => send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("method not found: {method}")}})),
        }
    }
    for w in workers {
        let _ = w.join();
    }
    // Background teammates the lead never waited for still finish (their agents are not left orphaned).
    let handles = std::mem::take(&mut *bg.handles.lock().unwrap_or_else(|e| e.into_inner()));
    for h in handles {
        let _ = h.join();
    }
}

/// Teammates started with `delegate(background: true)`; `wait` collects them.
#[derive(Default)]
struct Background {
    tasks: Mutex<BTreeMap<String, BgTask>>,
    next: Mutex<u32>,
    done: std::sync::Condvar,
    handles: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

struct BgTask {
    role: String,
    result: Option<(String, bool)>,
    collected: bool,
}

fn start_background(ctx: &Arc<Context>, bg: &Arc<Background>, args: &Value) -> (String, bool) {
    let role_name = args.get("role").and_then(Value::as_str).unwrap_or("");
    let Some(role) = ctx.team.find(role_name) else { return delegate(ctx, args) }; // the usual error text
    let role = role.name.trim().to_string();
    let id = {
        let mut n = bg.next.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
        format!("t{n}")
    };
    bg.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), BgTask { role: role.clone(), result: None, collected: false });
    let (ctx2, bg2, args2, id2) = (ctx.clone(), bg.clone(), args.clone(), id.clone());
    let h = std::thread::spawn(move || {
        let r = delegate(&ctx2, &args2);
        if let Some(t) = bg2.tasks.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&id2) {
            t.result = Some(r);
        }
        bg2.done.notify_all();
    });
    bg.handles.lock().unwrap_or_else(|e| e.into_inner()).push(h);
    (
        format!("Started: {role} is working on it in the background as task {id}. Start other independent tasks the same way, then call `wait` to collect the results."),
        false,
    )
}

fn wait_background(bg: &Background, args: &Value) -> (String, bool) {
    let mut tasks = bg.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let asked: Vec<String> = args
        .get("tasks")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| tasks.iter().filter(|(_, t)| !t.collected).map(|(k, _)| k.clone()).collect());
    let unknown: Vec<&String> = asked.iter().filter(|k| !tasks.contains_key(*k)).collect();
    if !unknown.is_empty() {
        return (format!("Unknown task ids: {}.", unknown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")), true);
    }
    if asked.is_empty() {
        return ("No background tasks to wait for.".into(), false);
    }
    while asked.iter().any(|k| tasks.get(k).is_some_and(|t| t.result.is_none())) {
        tasks = bg.done.wait(tasks).unwrap_or_else(|e| e.into_inner());
    }
    let mut out = String::new();
    for k in &asked {
        if let Some(t) = tasks.get_mut(k) {
            t.collected = true;
            let (text, err) = t.result.clone().unwrap_or_default();
            out.push_str(&format!("## {k} · {}{}
{}

", t.role, if err { " (failed)" } else { "" }, text.trim()));
        }
    }
    (out.trim_end().to_string(), false)
}

fn tools(team: &Team) -> Value {
    let names: Vec<&str> = team.usable().iter().map(|r| r.name.trim()).collect();
    let roles = team.usable().iter().map(|r| format!("{} ({})", r.name.trim(), r.summary())).collect::<Vec<_>>().join(", ");
    json!([
        {
            "name": "delegate",
            "description": format!("Give a teammate a self-contained task. It works in the same folder until done and its final message is returned. Teammates: {roles}."),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "role": {"type": "string", "enum": names, "description": "Teammate role"},
                    "task": {"type": "string", "description": "The whole task: goal, files, constraints, how to check. The teammate does not see your conversation."},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "Optional file paths the teammate should read (images are shown to Codex teammates too)."},
                    "fresh": {"type": "boolean", "description": "Start a new conversation with this teammate instead of continuing the earlier one."},
                    "background": {"type": "boolean", "description": "Return at once with a task id and let the teammate work in parallel; collect the result with `wait`. Use it whenever you start several independent tasks."}
                },
                "required": ["role", "task"]
            }
        },
        {
            "name": "wait",
            "description": "Wait for background teammate tasks and return their final messages. Without `tasks`, waits for every task not collected yet.",
            "inputSchema": {
                "type": "object",
                "properties": {"tasks": {"type": "array", "items": {"type": "string"}, "description": "Task ids from `delegate(background: true)`, e.g. [\"t1\", \"t2\"]."}}
            }
        },
        {
            "name": "team",
            "description": "List your teammates (role, agent, model, effort).",
            "inputSchema": {"type": "object", "properties": {}}
        }
    ])
}

fn is_background_delegate(msg: &Value) -> bool {
    let p = msg.get("params");
    p.and_then(|p| p.get("name")).and_then(Value::as_str) == Some("delegate")
        && p.and_then(|p| p.pointer("/arguments/background")).and_then(Value::as_bool) == Some(true)
}

fn call_tool(ctx: &Arc<Context>, bg: &Arc<Background>, params: &Value) -> (String, bool) {
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
    match params.get("name").and_then(Value::as_str).unwrap_or("") {
        "team" => {
            let mut s = format!("You lead ({}). Teammates:\n", ctx.lead);
            for r in ctx.team.usable() {
                s.push_str(&format!("- {}: {}\n", r.name.trim(), r.summary()));
            }
            (s, false)
        }
        "delegate" if ctx.engine => delegate_via_engine(ctx, &args),
        "delegate" if args.get("background").and_then(Value::as_bool) == Some(true) => start_background(ctx, bg, &args),
        "delegate" => delegate(ctx, &args),
        "wait" if ctx.engine => wait_via_engine(ctx, &args),
        "wait" => wait_background(bg, &args),
        other => (format!("Unknown tool: {other}"), true),
    }
}

/// Saved teammate conversations of a job: `.data/team/<job id>.json` → `{ "<role>": "<thread>" }`.
fn threads_file(qp: &QueuePaths, id: &str) -> PathBuf {
    qp.data.join("team").join(format!("{id}.json"))
}

static THREADS: Mutex<()> = Mutex::new(());

fn load_threads(path: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// How many tasks the lead handed out in a job's current run and how they ended (the window's progress bar).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TaskCounts {
    pub started: u32,
    pub done: u32,
    pub failed: u32,
}

/// `.data/team/<job id>-tasks.json`
pub fn tasks_file(qp: &QueuePaths, id: &str) -> PathBuf {
    qp.data.join("team").join(format!("{id}-tasks.json"))
}

pub fn task_counts(qp: &QueuePaths, id: &str) -> TaskCounts {
    std::fs::read_to_string(tasks_file(qp, id)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Counts start over when the job starts in a new conversation.
pub fn reset_task_counts(qp: &QueuePaths, id: &str) {
    let _ = std::fs::remove_file(tasks_file(qp, id));
}

fn bump_tasks(qp: &QueuePaths, id: &str, f: impl FnOnce(&mut TaskCounts)) {
    static TASKS: Mutex<()> = Mutex::new(());
    let _g = TASKS.lock();
    let mut c = task_counts(qp, id);
    f(&mut c);
    let _ = agents::write_json_atomic(&tasks_file(qp, id), &c);
}

pub(crate) fn slug(s: &str) -> String {
    let out: String = s.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let out = out.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if out.is_empty() { "rol".into() } else { out }
}

pub(crate) fn limits_of(qp: &QueuePaths, lane: Lane) -> Option<Limits> {
    serde_json::from_str(std::fs::read_to_string(lane.limits_file(qp)).ok()?.trim_start_matches('\u{feff}')).ok()
}

/// None = go; Some(text) = this agent's quota is used up (5-hour or weekly window, not reset yet).
fn quota_block(qp: &QueuePaths, role: &Role) -> Option<String> {
    let l = limits_of(qp, role.lane())?;
    let now = chrono::Utc::now().timestamp();
    let open = |r: Option<i64>| r.is_none_or(|r| r > now);
    let until = |r: Option<i64>| {
        r.and_then(|r| chrono::DateTime::from_timestamp(r, 0))
            .map(|d| format!(" until {}", d.with_timezone(&chrono::Local).format("%H:%M")))
            .unwrap_or_default()
    };
    // team.roleBlockUsed (default 90).
    let block = crate::defaults::Settings::load(qp).team.role_block_used;
    if l.primary_used >= block && open(l.primary_resets_at) {
        return Some(until(l.primary_resets_at));
    }
    if l.weekly_used.is_some_and(|w| w >= block) && open(l.weekly_resets_at) {
        return Some(until(l.weekly_resets_at));
    }
    None
}

/// Appended to every tool result while the lead's own 5-hour window is nearly used up (team.fallbackLeadUsed).
fn lead_warning(ctx: &Context) -> Option<String> {
    let s = crate::defaults::Settings::load(&ctx.qp);
    let point = s.team.fallback_lead_used;
    let lead = Agent::parse(&ctx.lead_agent).unwrap_or(Agent::Codex);
    // someone must be able to take over: another agent that is on
    if point >= 100.0 || !Agent::ALL.into_iter().any(|a| a != lead && s.agents.get(a).enabled) {
        return None;
    }
    let model = crate::manifest::read(&ctx.qp).items.into_iter().find(|i| i.id == ctx.job_id).and_then(|i| i.model);
    let l = limits_of(&ctx.qp, Lane::of(lead, model.as_deref()))?;
    if l.primary_resets_at.is_some_and(|r| r <= chrono::Utc::now().timestamp()) || l.primary_used < point {
        return None;
    }
    Some(format!(
        "\n\n⚠️ DAWNRUN: your own {} quota is at {:.0}% (handover point {:.0}%). Do not start new tasks. Collect running tasks with `wait`, then write .dawnrun/handover.md in the working folder: what is done, what is left, which files matter, open decisions. Then end; the FIRST line of your final message must be exactly: {HANDOFF_MARK}. Another lead continues from that file and can still collect your teammates' results with `wait`.",
        lead.name(),
        l.primary_used,
        point
    ))
}

/// Checks a delegate request: the role, a non-empty task, the queue not being stopped.
fn precheck<'a>(ctx: &'a Context, args: &Value) -> Result<&'a Role, (String, bool)> {
    let role_name = args.get("role").and_then(Value::as_str).unwrap_or("");
    let task = args.get("task").and_then(Value::as_str).unwrap_or("").trim();
    let Some(role) = ctx.team.find(role_name) else {
        let names = ctx.team.usable().iter().map(|r| r.name.trim()).collect::<Vec<_>>().join(", ");
        return Err((format!("No teammate called \"{role_name}\". Roles: {names}."), true));
    };
    if task.is_empty() {
        return Err(("The task is empty: say what the teammate should do.".into(), true));
    }
    if ctx.qp.stop_now.exists() {
        return Err(("The queue is being stopped (\"Hemen durdur\"): nothing was delegated. Stop too.".into(), true));
    }
    Ok(role)
}

/// Runs a teammate to the end and returns what the lead hears. This is the core shared by the in-process
/// path (`engine == false`) and the engine's `Members`.
fn delegate(ctx: &Context, args: &Value) -> (String, bool) {
    let qp = &ctx.qp;
    let role = match precheck(ctx, args) {
        Ok(r) => r,
        Err(e) => return e,
    };
    if let Some(until) = quota_block(qp, role) {
        let who = format!("{} ({})", role.name.trim(), role.agent_name());
        let agent = role.agent().key();
        let settings = crate::defaults::Settings::load(qp);
        if settings.team.role_fallback == "otherRole" {
            let other = ctx.team.usable().into_iter().find(|r| {
                !std::ptr::eq(*r, role)
                    && settings.agents.get(r.agent()).enabled
                    && quota_block(qp, r).is_none()
            });
            if let Some(other) = other {
                let (a, b) = (role.name.trim(), other.name.trim());
                push_event(qp, agent, tf("team.event_reassigned", &[("title", &ctx.job_title), ("from", a), ("to", b)]));
                let (text, err) = run_role(ctx, other, args);
                return (format!("(Role {a} had no quota; Role {b} did this task.)\n{text}"), err);
            }
        }
        push_event(qp, agent, tf("team.event_no_quota", &[("title", &ctx.job_title), ("who", &who)]));
        let with_quota: Vec<String> = ctx
            .team
            .usable()
            .into_iter()
            .filter(|r| !std::ptr::eq(*r, role) && quota_block(qp, r).is_none())
            .map(|r| format!("{} ({})", r.name.trim(), r.agent_name()))
            .collect();
        let hint = if with_quota.is_empty() {
            " No other role has quota right now.".to_string()
        } else {
            format!(" Roles with quota now: {}; you can give the task to one of them instead.", with_quota.join(", "))
        };
        return (
            format!("QUOTA EXHAUSTED: {who} has no {} quota left{until}. Do this part yourself, or leave it and say so in your summary.{hint}", role.agent_name()),
            false,
        );
    }
    run_role(ctx, role, args)
}

/// Starts `role`'s agent on the task in `args` and waits for it.
fn run_role(ctx: &Context, role: &Role, args: &Value) -> (String, bool) {
    let qp = &ctx.qp;
    let task = args.get("task").and_then(Value::as_str).unwrap_or("").trim();
    let agent = role.agent().key();
    let who = format!("{} ({})", role.name.trim(), role.agent_name());
    let Some(launcher) = (ctx.launcher)(agent) else {
        return (format!("{} is not installed on this computer: do this part yourself.", role.agent_name()), false);
    };

    let fresh = args.get("fresh").and_then(Value::as_bool).unwrap_or(false);
    let tfile = threads_file(qp, &ctx.job_id);
    let key = role.name.trim().to_lowercase();
    let thread = if fresh {
        None
    } else {
        let _g = THREADS.lock();
        load_threads(&tfile).get(&key).cloned()
    };
    let files: Vec<PathBuf> = args
        .get("files")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(|f| {
            let p = PathBuf::from(f);
            if p.is_absolute() { p } else { ctx.cwd.join(p) }
        }).collect())
        .unwrap_or_default();
    let images = files
        .iter()
        .filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| ["png", "jpg", "jpeg", "gif", "webp"].contains(&e.to_ascii_lowercase().as_str())))
        .filter(|p| p.is_file())
        .cloned()
        .collect();
    let rslug = slug(role.name.trim());
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let (model, effort) = crate::defaults::resolve(qp, role.agent(), role.model.as_deref(), role.effort.as_deref());
    let lane = Lane::of(role.agent(), model.as_deref());
    let spec = RunSpec {
        launcher,
        cwd: ctx.cwd.clone(),
        model,
        effort,
        prompt: teammate_prompt(role, &ctx.lead, task, &files),
        title: Some(format!("Dawnrun · {} · {}", ctx.job_title, role.name.trim())),
        thread: thread.clone(),
        stop_file: Some(qp.stop_now.clone()),
        log_file: qp.log.join(format!("{}-{rslug}-{stamp}.jsonl", ctx.job_id)),
        status_file: qp.live.join(format!("{}~{rslug}.json", ctx.job_id)),
        limits_file: Some(lane.limits_file(qp)),
        images,
        mcp: None,
    };
    let short = crate::agents::short(task, 70);
    push_event(qp, agent, tf("team.event_started", &[("title", &ctx.job_title), ("who", &who), ("task", &short)]));
    bump_tasks(qp, &ctx.job_id, |c| c.started += 1);
    let run = |s: &RunSpec| match role.agent() {
        Agent::Codex => agents::codex::run(s),
        Agent::Claude => agents::claude::run(s),
        Agent::Antigravity => agents::antigravity::run(s),
    };
    let mut res: RunResult = run(&spec);
    if res.exit == Exit::ResumeFailed {
        let fresh_spec = RunSpec { thread: None, ..spec.clone() };
        res = run(&fresh_spec);
    }
    let _ = std::fs::remove_file(&spec.status_file);
    if let Some(t) = &res.thread {
        let _g = THREADS.lock();
        let mut map = load_threads(&tfile);
        map.insert(key, t.clone());
        let _ = agents::write_json_atomic(&tfile, &map);
    }
    let last = res.last_message.trim().to_string();
    let flat = crate::agents::short(&last, 90);
    let blocked = crate::agents::says_blocked(&last);
    let ok = res.exit == Exit::Done && !blocked;
    if res.exit != Exit::Stopped {
        bump_tasks(qp, &ctx.job_id, |c| if ok { c.done += 1 } else { c.failed += 1 });
    }
    match res.exit {
        Exit::Done if blocked => {
            push_event(qp, agent, tf("team.event_blocked", &[("title", &ctx.job_title), ("who", &who), ("detail", &flat)]));
            (format!("{who} could not finish:\n{last}"), false)
        }
        Exit::Done => {
            push_event(qp, agent, tf("team.event_done", &[("title", &ctx.job_title), ("who", &who)]));
            (if last.is_empty() { format!("{who} finished without a final message.") } else { last }, false)
        }
        Exit::QuotaLimit => {
            push_event(qp, agent, tf("team.event_quota", &[("title", &ctx.job_title), ("who", &who)]));
            (format!("QUOTA EXHAUSTED: {who} hit its usage limit while working (partial work may be in the folder). Do the rest yourself or leave it and say so.\n{last}"), false)
        }
        Exit::Stopped => ("Stopped: the user stopped the queue. Stop as well.".into(), true),
        _ => {
            push_event(qp, agent, tf("team.event_error", &[("title", &ctx.job_title), ("who", &who), ("detail", &flat)]));
            (format!("{who} failed: {}\n{last}", res.why), true)
        }
    }
}

// ---------------------------------------------------------------- engine mode: requests and results on disk
//
// `qp.data/team/<job id>/requests/<tN>.json` a request, written atomically by an MCP server;
// `requests/<tN>.json.taken`                claimed by the engine (rename = claim);
// `results/<tN>.json`                       the result, written by the engine when the teammate ends.
// The teammates run in the long-lived engine process, so a lead that dies (quota!) does not take them along.

const POLL: Duration = Duration::from_millis(300);

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Request {
    id: String,
    role: String,
    task: String,
    files: Vec<String>,
    fresh: bool,
    at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct TaskResult {
    id: String,
    role: String,
    text: String,
    is_error: bool,
    collected: bool,
    ended: String,
}

fn job_dir(qp: &QueuePaths, job: &str) -> PathBuf {
    qp.data.join("team").join(job)
}
fn request_dir(qp: &QueuePaths, job: &str) -> PathBuf {
    job_dir(qp, job).join("requests")
}
fn result_dir(qp: &QueuePaths, job: &str) -> PathBuf {
    job_dir(qp, job).join("results")
}
fn result_file(qp: &QueuePaths, job: &str, id: &str) -> PathBuf {
    result_dir(qp, job).join(format!("{id}.json"))
}

/// `t12.json` / `t12.json.taken` -> 12
fn task_number(file_name: &str) -> Option<u32> {
    let stem = file_name.strip_suffix(".taken").unwrap_or(file_name).strip_suffix(".json")?;
    stem.strip_prefix('t')?.parse().ok()
}

fn task_numbers(dir: &Path) -> BTreeSet<u32> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| task_number(&e.file_name().to_string_lossy()))
        .collect()
}

/// Every task number of the job (requests and results).
fn known_tasks(qp: &QueuePaths, job: &str) -> BTreeSet<u32> {
    task_numbers(&request_dir(qp, job)).union(&task_numbers(&result_dir(qp, job))).copied().collect()
}

/// Runs `f` while holding the job's lock file (create_new retry; a lock older than 10 s is taken over).
fn with_job_lock<T>(qp: &QueuePaths, job: &str, f: impl FnOnce() -> T) -> T {
    let dir = job_dir(qp, job);
    let _ = std::fs::create_dir_all(&dir);
    let lock = dir.join("lock");
    let start = Instant::now();
    loop {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
            Ok(_) => break,
            Err(_) => {
                let stale = std::fs::metadata(&lock)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(10));
                if stale || start.elapsed() > Duration::from_secs(15) {
                    let _ = std::fs::remove_file(&lock);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
    let out = f();
    let _ = std::fs::remove_file(&lock);
    out
}

/// Files a request under the next free task id of the job (unique across MCP server processes).
fn file_request(ctx: &Context, role: &Role, args: &Value) -> std::io::Result<String> {
    let qp = &ctx.qp;
    let files = args
        .get("files")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    with_job_lock(qp, &ctx.job_id, || {
        let id = format!("t{}", known_tasks(qp, &ctx.job_id).iter().next_back().copied().unwrap_or(0) + 1);
        let req = Request {
            id: id.clone(),
            role: role.name.trim().to_string(),
            task: args.get("task").and_then(Value::as_str).unwrap_or("").trim().to_string(),
            files,
            fresh: args.get("fresh").and_then(Value::as_bool).unwrap_or(false),
            at: chrono::Local::now().to_rfc3339(),
        };
        agents::write_json_atomic(&request_dir(qp, &ctx.job_id).join(format!("{id}.json")), &req)?;
        Ok(id)
    })
}

fn read_result(qp: &QueuePaths, job: &str, id: &str) -> Option<TaskResult> {
    let text = std::fs::read_to_string(result_file(qp, job, id)).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn write_result(qp: &QueuePaths, job: &str, r: &TaskResult) {
    let _ = agents::write_json_atomic(&result_file(qp, job, &r.id), r);
}

fn mark_collected(qp: &QueuePaths, job: &str, id: &str) {
    static COLLECT: Mutex<()> = Mutex::new(());
    let _g = COLLECT.lock();
    if let Some(mut r) = read_result(qp, job, id) {
        if !r.collected {
            r.collected = true;
            write_result(qp, job, &r);
        }
    }
}

/// Role name of a request (claimed or not), for the lists.
fn request_role(qp: &QueuePaths, job: &str, id: &str) -> String {
    let dir = request_dir(qp, job);
    [format!("{id}.json"), format!("{id}.json.taken")]
        .iter()
        .find_map(|n| std::fs::read_to_string(dir.join(n)).ok())
        .and_then(|t| serde_json::from_str::<Request>(t.trim_start_matches('\u{feff}')).ok())
        .map(|r| r.role)
        .unwrap_or_default()
}

fn stopped_text() -> (String, bool) {
    ("Stopped: the user stopped the queue. Stop as well.".into(), true)
}

/// `delegate` in engine mode: file the request; background returns at once, otherwise wait for the result.
fn delegate_via_engine(ctx: &Context, args: &Value) -> (String, bool) {
    let role = match precheck(ctx, args) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let id = match file_request(ctx, role, args) {
        Ok(id) => id,
        Err(e) => return (format!("Could not hand the task to Dawnrun: {e}"), true),
    };
    let role = role.name.trim().to_string();
    if args.get("background").and_then(Value::as_bool) == Some(true) {
        return (
            format!("Started: {role} is working on it in the background as task {id}. Start other independent tasks the same way, then call `wait` to collect the results."),
            false,
        );
    }
    loop {
        if let Some(r) = read_result(&ctx.qp, &ctx.job_id, &id) {
            mark_collected(&ctx.qp, &ctx.job_id, &id);
            return (r.text, r.is_error);
        }
        if ctx.qp.stop_now.exists() {
            return stopped_text();
        }
        std::thread::sleep(POLL);
    }
}

/// `wait` in engine mode: results come from files, also for requests an earlier server of the same job filed.
fn wait_via_engine(ctx: &Context, args: &Value) -> (String, bool) {
    let (qp, job) = (&ctx.qp, ctx.job_id.as_str());
    let known = known_tasks(qp, job);
    let explicit: Vec<String> = args
        .get("tasks")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let asked: Vec<String> = if explicit.is_empty() {
        known.iter().map(|n| format!("t{n}")).filter(|id| !read_result(qp, job, id).is_some_and(|r| r.collected)).collect()
    } else {
        explicit
    };
    let unknown: Vec<&String> = asked.iter().filter(|k| !task_number(&format!("{k}.json")).is_some_and(|n| known.contains(&n))).collect();
    if !unknown.is_empty() {
        return (format!("Unknown task ids: {}.", unknown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")), true);
    }
    if asked.is_empty() {
        return ("No background tasks to wait for.".into(), false);
    }
    let results = loop {
        let got: Vec<Option<TaskResult>> = asked.iter().map(|k| read_result(qp, job, k)).collect();
        if got.iter().all(Option::is_some) {
            break got.into_iter().flatten().collect::<Vec<_>>();
        }
        if qp.stop_now.exists() {
            return stopped_text();
        }
        std::thread::sleep(POLL);
    };
    let mut out = String::new();
    for r in &results {
        mark_collected(qp, job, &r.id);
        out.push_str(&format!("## {} · {}{}\n{}\n\n", r.id, r.role, if r.is_error { " (failed)" } else { "" }, r.text.trim()));
    }
    (out.trim_end().to_string(), false)
}

// ---------------------------------------------------------------- engine side

/// Runs the teammates of every team job for the queue engine: `pump()` every loop tick claims the
/// requests the MCP servers filed and runs each on its own thread.
pub struct Members {
    qp: QueuePaths,
    launcher: Arc<LauncherFor>,
    running: Vec<(String, std::thread::JoinHandle<()>)>,
}

impl Members {
    pub fn new(qp: QueuePaths, launcher_for: LauncherFor) -> Members {
        Members { qp, launcher: Arc::new(launcher_for), running: Vec::new() }
    }

    /// Claims new requests (respecting `team.maxParallel` per job) and starts them.
    pub fn pump(&mut self) {
        self.running.retain(|(_, h)| !h.is_finished());
        let Ok(jobs) = std::fs::read_dir(self.qp.data.join("team")) else { return };
        let mut max_parallel: Option<usize> = None;
        for job in jobs.flatten().filter(|e| e.path().is_dir()) {
            let job_id = job.file_name().to_string_lossy().into_owned();
            let mut pending: Vec<(u32, PathBuf)> = std::fs::read_dir(request_dir(&self.qp, &job_id))
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
                .filter_map(|e| task_number(&e.file_name().to_string_lossy()).map(|n| (n, e.path())))
                .collect();
            if pending.is_empty() {
                continue;
            }
            pending.sort();
            let max = *max_parallel.get_or_insert_with(|| crate::defaults::Settings::load(&self.qp).team.max_parallel);
            let Ok(mut ctx) = Context::from_queue(self.qp.clone(), &job_id) else { continue };
            let launcher = self.launcher.clone();
            ctx.launcher = Box::new(move |a: &str| launcher(a));
            let ctx = Arc::new(ctx);
            for (_, path) in pending {
                if max > 0 && self.running.iter().filter(|(j, _)| *j == job_id).count() >= max {
                    break;
                }
                let claimed = PathBuf::from(format!("{}.taken", path.display()));
                if std::fs::rename(&path, &claimed).is_err() {
                    continue; // someone else claimed it
                }
                self.running.push((job_id.clone(), spawn_member(ctx.clone(), claimed)));
            }
        }
    }

    /// Teammates are running.
    pub fn busy(&self) -> bool {
        self.running.iter().any(|(_, h)| !h.is_finished())
    }

    pub fn join_all(&mut self) {
        for (_, h) in self.running.drain(..) {
            let _ = h.join();
        }
    }
}

fn spawn_member(ctx: Arc<Context>, claimed: PathBuf) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let id = claimed
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".json.taken"))
            .unwrap_or("t0")
            .to_string();
        let req = std::fs::read_to_string(&claimed)
            .ok()
            .and_then(|t| serde_json::from_str::<Request>(t.trim_start_matches('\u{feff}')).ok());
        let (role, text, is_error) = match req {
            None => (String::new(), "The request file could not be read.".to_string(), true),
            Some(req) => {
                let args = json!({"role": req.role, "task": req.task, "files": req.files, "fresh": req.fresh});
                let role = ctx.team.find(&req.role).map(|r| r.name.trim().to_string()).unwrap_or(req.role.clone());
                let (text, is_error) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| delegate(&ctx, &args)))
                    .unwrap_or_else(|_| ("The teammate run crashed.".to_string(), true));
                (role, text, is_error)
            }
        };
        write_result(&ctx.qp, &ctx.job_id, &TaskResult { id, role, text, is_error, collected: false, ended: chrono::Local::now().to_rfc3339() });
    })
}

/// Added to the prompt when a team job continues under a new lead.
pub fn takeover_text(qp: &QueuePaths, job_id: &str, cwd: &Path, from: &str) -> String {
    let tasks: Vec<String> = known_tasks(qp, job_id)
        .iter()
        .filter_map(|n| {
            let id = format!("t{n}");
            let state = match read_result(qp, job_id, &id) {
                Some(r) if r.collected => return None,
                Some(_) => "finished, not collected",
                None => "running",
            };
            Some(format!("{id} ({}) {state}", request_role(qp, job_id, &id)))
        })
        .collect();
    let list = if tasks.is_empty() { "none".to_string() } else { tasks.join("; ") };
    let mut s = format!(
        "DAWNRUN TAKEOVER: the previous lead ({from}) handed this job over because its quota ran low. Read .dawnrun/handover.md first if it exists (its content follows), check the files, then continue the job. Teammate tasks started earlier: {list}; collect them with `wait`.\n"
    );
    if let Ok(devir) = std::fs::read_to_string(cwd.join(".dawnrun").join("handover.md")) {
        let devir: String = devir.trim_start_matches('\u{feff}').trim().chars().take(12_000).collect();
        s.push_str(&format!("\n--- .dawnrun/handover.md ---\n{devir}\n"));
    }
    s
}

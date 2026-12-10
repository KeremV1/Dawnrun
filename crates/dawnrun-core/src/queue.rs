//! Queue engine: parallel slots, per-agent quota decisions, handover, teammates, stops.
//!
//! [`run_engine`] blocks until the queue ends or a stop flag is honoured. Each job runs
//! `agents::codex::run` / `agents::claude::run` / `agents::antigravity::run` on its own thread; the engine loop
//! applies the outcomes to the manifest, starts new jobs (parallel slots, one working folder per job, quota
//! waits per [`Lane`]) and keeps the board (`progress.json`) and `STATUS.md` up to date.
//!
//! Quota is tracked per lane, not per agent: Antigravity has two pools (its Gemini models and the Claude
//! models it runs), so a job's lane is its agent plus, for Antigravity, the pool of its model.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::attachments;
use crate::agents::{self, Exit, Launcher, Limits, McpServer, RunResult, RunSpec};
use crate::defaults::Settings;
use crate::i18n::{t, tf};
use crate::keep_awake::KeepAwake;
use crate::manifest::{self, Item, State};
use crate::orchestrator;
use crate::paths::QueuePaths;
use crate::prompt_meta;
use crate::snapshot;
use crate::team;

/// The agents the queue can drive.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Codex,
    Claude,
    Antigravity,
}

impl Agent {
    /// Every agent, in the order the window shows them and handover tries them.
    pub const ALL: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Antigravity];

    pub fn name(self) -> &'static str {
        match self {
            Agent::Codex => "Codex",
            Agent::Claude => "Claude",
            Agent::Antigravity => "Antigravity",
        }
    }
    pub(crate) fn idx(self) -> usize {
        self as usize
    }
    /// The settings / manifest name ("codex" | "claude" | "antigravity").
    pub fn key(self) -> &'static str {
        match self {
            Agent::Codex => "codex",
            Agent::Claude => "claude",
            Agent::Antigravity => "antigravity",
        }
    }
    /// A settings / manifest / command-line name; `agy` is Antigravity's program name.
    pub fn parse(name: &str) -> Option<Agent> {
        match name.trim().to_ascii_lowercase().as_str() {
            "codex" => Some(Agent::Codex),
            "claude" => Some(Agent::Claude),
            "antigravity" | "agy" => Some(Agent::Antigravity),
            _ => None,
        }
    }
    /// The item's agent; no agent named = Codex.
    pub fn of(item: &Item) -> Agent {
        item.agent.as_deref().and_then(Agent::parse).unwrap_or(Agent::Codex)
    }
    /// The settings name of the item's agent.
    fn of_name(item: &Item) -> &'static str {
        Agent::of(item).key()
    }
    /// False for an agent name the queue cannot drive (e.g. a hand-edited manifest): such a job waits instead of
    /// running on Codex. No agent named = Codex.
    fn supported(item: &Item) -> bool {
        match item.agent.as_deref().map(str::trim) {
            None | Some("") => true,
            Some(a) => Agent::parse(a).is_some() || crate::orchestrator::is_orchestrator_name(a),
        }
    }
}

/// A quota lane: an agent, and for Antigravity the pool its model draws from. Waits and weekly stops are per lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lane {
    Codex,
    Claude,
    /// Antigravity's Gemini models (and its default model).
    AntigravityGemini,
    /// The Claude and GPT models Antigravity runs (its "Claude and GPT models" pool).
    AntigravityThird,
}

impl Lane {
    pub const ALL: [Lane; 4] = [Lane::Codex, Lane::Claude, Lane::AntigravityGemini, Lane::AntigravityThird];

    /// The lane of a job on `agent` running `model` (a family, a slug or none).
    pub fn of(agent: Agent, model: Option<&str>) -> Lane {
        match agent {
            Agent::Codex => Lane::Codex,
            Agent::Claude => Lane::Claude,
            Agent::Antigravity => match agents::antigravity::pool_of(model) {
                agents::antigravity::Pool::Gemini => Lane::AntigravityGemini,
                agents::antigravity::Pool::ThirdParty => Lane::AntigravityThird,
            },
        }
    }
    pub fn agent(self) -> Agent {
        match self {
            Lane::Codex => Agent::Codex,
            Lane::Claude => Agent::Claude,
            Lane::AntigravityGemini | Lane::AntigravityThird => Agent::Antigravity,
        }
    }
    fn idx(self) -> usize {
        self as usize
    }
    /// The file this lane's limits are kept in (runners write it, the window and teammates read it).
    pub fn limits_file(self, qp: &QueuePaths) -> PathBuf {
        match self {
            Lane::Codex => qp.data.join("quota-codex.json"),
            Lane::Claude => qp.claude_limits.clone(),
            Lane::AntigravityGemini => qp.antigravity_gemini_limits.clone(),
            Lane::AntigravityThird => qp.antigravity_third_limits.clone(),
        }
    }
    /// The name in events: the agent, and for Antigravity's second pool "Antigravity (Claude & GPT)".
    pub fn name(self) -> &'static str {
        match self {
            Lane::AntigravityThird => "Antigravity (Claude & GPT)",
            l => l.agent().name(),
        }
    }
}

/// Which agent's jobs this run may start.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AgentFilter {
    #[default]
    All,
    Codex,
    Claude,
    Antigravity,
}

impl AgentFilter {
    fn allows(self, a: Agent) -> bool {
        match self {
            AgentFilter::All => true,
            AgentFilter::Codex => a == Agent::Codex,
            AgentFilter::Claude => a == Agent::Claude,
            AgentFilter::Antigravity => a == Agent::Antigravity,
        }
    }
}

/// Where the engine reads the usage limits of an agent. `None` = unreadable (the engine then just goes).
pub trait QuotaSource {
    fn limits(&mut self, agent: Agent) -> Option<Limits>;
    /// The limits of one lane. Antigravity's two pools differ; by default a lane reads its agent's limits.
    fn limits_for(&mut self, lane: Lane) -> Option<Limits> {
        self.limits(lane.agent())
    }
}

/// A source that never knows anything (the default; always GO).
pub struct NoQuota;

impl QuotaSource for NoQuota {
    fn limits(&mut self, _agent: Agent) -> Option<Limits> {
        None
    }
}

/// The real source. Codex: `account/rateLimits/read` (free), cached 30 s, written to `quota-codex.json`.
/// Claude: `quota-claude.json` when written less than 10 minutes ago (running jobs refresh it),
/// otherwise one haiku probe (never more than one per 10 minutes).
/// Antigravity: `agy usage --json` (free, both pools at once), cached 30 s, written to `quota-antigravity-*.json`.
pub struct LiveQuota {
    qp: QueuePaths,
    codex: Option<(Instant, Option<Limits>)>,
    claude_probe: Option<Instant>,
    antigravity: Option<(Instant, Option<agents::antigravity::Pools>)>,
}

const CLAUDE_FRESH: Duration = Duration::from_secs(600);
/// The paid fallback probes (Codex small model, Claude haiku) run at most this often.
const PROBE_EVERY: Duration = Duration::from_secs(600);

/// Codex limits: the free `account/rateLimits/read`; when that fails, one tiny ephemeral turn on the
/// newest small ("luna") model, at most every 10 minutes (marker file `quota-codex-probe`).
pub fn read_codex_limits(qp: &QueuePaths, launcher: &Launcher) -> Option<Limits> {
    if let Some(l) = agents::codex::read_limits(launcher) {
        return Some(l);
    }
    let marker = qp.data.join("quota-codex-probe");
    let recent = std::fs::metadata(&marker).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age < PROBE_EVERY);
    if recent {
        return None;
    }
    let _ = std::fs::write(&marker, Local::now().to_rfc3339());
    let ids = crate::defaults::cached_codex_ids(qp);
    let model = crate::translate::codex_small_model(ids.iter().map(String::as_str))?;
    agents::codex::probe_limits(launcher, &model, &qp.data)
}
const CODEX_CACHE: Duration = Duration::from_secs(30);

impl LiveQuota {
    pub fn new(qp: QueuePaths) -> Self {
        LiveQuota { qp, codex: None, claude_probe: None, antigravity: None }
    }

    fn read_file(path: &Path) -> Option<Limits> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(text.strip_prefix('\u{FEFF}').unwrap_or(&text)).ok()
    }

    fn file_age(path: &Path) -> Option<Duration> {
        std::fs::metadata(path).ok()?.modified().ok()?.elapsed().ok()
    }

    /// Both Antigravity pools, read at most every 30 s; each pool is also written to its file.
    fn antigravity_pools(&mut self) -> Option<agents::antigravity::Pools> {
        if let Some((at, p)) = &self.antigravity {
            if at.elapsed() < CODEX_CACHE {
                return p.clone();
            }
        }
        let p = agents::find_for("antigravity", &self.qp).and_then(|exe| agents::antigravity::read_usage(&Launcher::exe(exe)));
        if let Some(p) = &p {
            write_antigravity_pools(&self.qp, p);
        }
        self.antigravity = Some((Instant::now(), p.clone()));
        p
    }
}

/// Writes each Antigravity pool to its quota file (a pool agy did not report keeps its old file).
pub fn write_antigravity_pools(qp: &QueuePaths, p: &agents::antigravity::Pools) {
    if let Some(l) = &p.gemini {
        let _ = agents::write_json_atomic(&qp.antigravity_gemini_limits, l);
    }
    if let Some(l) = &p.third_party {
        let _ = agents::write_json_atomic(&qp.antigravity_third_limits, l);
    }
}

impl QuotaSource for LiveQuota {
    fn limits(&mut self, agent: Agent) -> Option<Limits> {
        match agent {
            Agent::Codex => {
                if let Some((at, l)) = &self.codex {
                    if at.elapsed() < CODEX_CACHE {
                        return l.clone();
                    }
                }
                let l = agents::find_for("codex", &self.qp).and_then(|p| read_codex_limits(&self.qp, &Launcher::exe(p)));
                if let Some(l) = &l {
                    let _ = agents::write_json_atomic(&self.qp.data.join("quota-codex.json"), l);
                }
                self.codex = Some((Instant::now(), l.clone()));
                l
            }
            Agent::Claude => {
                let file = &self.qp.claude_limits;
                if Self::file_age(file).is_some_and(|a| a < CLAUDE_FRESH) {
                    return Self::read_file(file);
                }
                if self.claude_probe.is_some_and(|t| t.elapsed() < CLAUDE_FRESH) {
                    return Self::read_file(file);
                }
                self.claude_probe = Some(Instant::now());
                let l = agents::find_for("claude", &self.qp).and_then(|p| agents::claude::read_limits(&Launcher::exe(p)));
                match &l {
                    Some(l) => {
                        let _ = agents::write_json_atomic(file, l);
                        Some(l.clone())
                    }
                    None => Self::read_file(file),
                }
            }
            Agent::Antigravity => self.limits_for(Lane::AntigravityGemini),
        }
    }

    fn limits_for(&mut self, lane: Lane) -> Option<Limits> {
        match lane {
            Lane::AntigravityGemini => {
                let p = self.antigravity_pools();
                p.and_then(|p| p.gemini).or_else(|| Self::read_file(&self.qp.antigravity_gemini_limits))
            }
            Lane::AntigravityThird => {
                let p = self.antigravity_pools();
                p.and_then(|p| p.third_party).or_else(|| Self::read_file(&self.qp.antigravity_third_limits))
            }
            l => self.limits(l.agent()),
        }
    }
}

pub struct EngineOptions {
    /// 1..=5 jobs running at the same time (all agents together).
    pub parallel: usize,
    pub agent: AgentFilter,
    /// Non-empty = only these job ids.
    pub ids: Vec<String>,
    pub max_fails: u32,
    /// None = found through `agents::locate` (Settings path first).
    pub codex: Option<Launcher>,
    /// None = found through `agents::locate` (Settings path first).
    pub claude: Option<Launcher>,
    /// None = found through `agents::locate` (Settings path first).
    pub antigravity: Option<Launcher>,
    pub quota: Box<dyn QuotaSource + Send>,
    /// Loop sleep.
    pub tick: Duration,
    pub keep_awake: bool,
    /// How to start Dawnrun's MCP server for team jobs (the app: itself with `--mcp`); the engine
    /// appends `--dir <queue> --job <id>`. None = team jobs run without their team.
    pub mcp: Option<Launcher>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        EngineOptions {
            parallel: 1,
            agent: AgentFilter::All,
            ids: Vec::new(),
            max_fails: 3,
            codex: None,
            claude: None,
            antigravity: None,
            quota: Box::new(NoQuota),
            tick: Duration::from_secs(2),
            keep_awake: true,
            mcp: None,
        }
    }
}

#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EngineSummary {
    pub done: u32,
    pub failed: u32,
    pub stopped: bool,
}

// ---------------------------------------------------------------- public helpers

/// Asks the running engine to stop: `now` interrupts running jobs, otherwise it waits for them.
pub fn request_stop(qp: &QueuePaths, now: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(&qp.data)?;
    let (path, text) = if now { (&qp.stop_now, "stop now") } else { (&qp.stop_after, "stop after") };
    std::fs::write(path, text)
}

/// The lock file exists and the board was refreshed less than 45 s ago.
pub fn engine_running(qp: &QueuePaths) -> bool {
    if !qp.lock.exists() {
        return false;
    }
    // The board is replaced atomically; a read can hit the instant of the rename (Windows): retry briefly.
    let mut text = None;
    for _ in 0..5 {
        text = std::fs::read_to_string(&qp.board).ok();
        if text.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let Some(text) = text else { return false };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text.strip_prefix('\u{FEFF}').unwrap_or(&text)) else {
        return false;
    };
    let Some(updated) = v.get("updated").and_then(|u| u.as_str()) else { return false };
    let Ok(t) = NaiveDateTime::parse_from_str(updated, "%Y-%m-%d %H:%M:%S") else { return false };
    let age = Local::now().naive_local().signed_duration_since(t).num_seconds();
    age < 45
}

// ---------------------------------------------------------------- quota decision

const GRACE: i64 = 60;

#[derive(Debug, PartialEq)]
pub(crate) enum Decision {
    Go,
    /// Wait until this time (primary reset + 60 s).
    Wait(DateTime<Local>),
    /// Weekly quota nearly gone; carries the weekly reset when known.
    Stop(Option<DateTime<Local>>),
}

fn from_unix(s: i64) -> Option<DateTime<Local>> {
    DateTime::from_timestamp(s, 0).map(|d| d.with_timezone(&Local))
}

/// `threshold`: wait while this much (%) or less of the 5-hour window is left; `weekly_stop`: stop the
/// agent while this much (%) or less of the weekly quota is left.
/// Percent of the 5-hour window left; a reset time that has passed means full again, even if the reading is old.
pub(crate) fn left_5h(l: &Limits, now: DateTime<Local>) -> f64 {
    let target = l.primary_resets_at.and_then(from_unix).map(|t| t + chrono::Duration::seconds(GRACE));
    match target {
        Some(t) if now >= t => 100.0,
        _ => 100.0 - l.primary_used,
    }
}

/// Percent of the weekly quota left (100 when unreported or already reset).
pub(crate) fn left_weekly(l: &Limits, now: DateTime<Local>) -> f64 {
    let reset = l.weekly_resets_at.and_then(from_unix);
    match l.weekly_used {
        Some(u) => match reset {
            Some(r) if now >= r + chrono::Duration::seconds(GRACE) => 100.0,
            _ => 100.0 - u,
        },
        None => 100.0,
    }
}

pub(crate) fn decide(l: Option<&Limits>, threshold: f64, weekly_stop: f64, now: DateTime<Local>) -> Decision {
    let Some(l) = l else { return Decision::Go };
    let grace = chrono::Duration::seconds(GRACE);
    let primary_target = l.primary_resets_at.and_then(from_unix).map(|t| t + grace);
    let primary_left = left_5h(l, now);
    let weekly_reset = l.weekly_resets_at.and_then(from_unix);
    let weekly_left = left_weekly(l, now);
    if weekly_left <= weekly_stop {
        return Decision::Stop(weekly_reset);
    }
    if primary_left > threshold {
        return Decision::Go;
    }
    Decision::Wait(primary_target.unwrap_or(now + chrono::Duration::minutes(10)))
}

// ---------------------------------------------------------------- engine

const HEADER: &str = "DAWNRUN UNATTENDED MODE (these lines come before the task and take precedence over it):\n\
- Nobody is watching. Do not ask questions or wait for confirmation; make reasonable assumptions, note them, and keep going.\n\
- Work inside the current working directory.\n\
- When you finish, end with a short summary: what you did, and how to run or check it.\n\
- If something truly blocks you, start your final message with \"❌ BLOCKED:\" and the reason.\n\n";

const RESUME_TEXT: &str = "Dawnrun: your previous turn on this task was interrupted (quota limit, a stop request or an error). Continue the same task from where you left off. Check the current state of the files first; do not redo finished work. Same rules as before: nobody is watching, do not ask questions.";

/// Put before the prompt when a job continues on another agent (its first agent ran low on quota).
const HANDOVER_TEXT: &str = "DAWNRUN HANDOVER: another agent ({from}) already worked on this job and stopped because its quota ran low. \
Check the current state of the files first and continue from there; do not redo finished work. If .dawnrun/handover.md exists in \
the working folder, read it first: it says what is done and what is left.\n\n";

/// Efforts every agent takes; another effort is dropped when a job moves to another agent.
const COMMON_EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

const BOARD_EVENTS: usize = 100;
const HEARTBEAT: Duration = Duration::from_secs(10);
const IMAGE_EXTS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

struct Active {
    id: String,
    agent: Agent,
    lane: Lane,
    title: String,
    /// Lower-cased working folder, for the "one job per folder" rule.
    cwd: String,
    rx: Receiver<RunResult>,
    handle: Option<JoinHandle<()>>,
}

struct Ev {
    time: String,
    at: String,
    agent: Option<Agent>,
    text: String,
}

/// Whether an agent can take a job now.
enum Gate {
    Go(Launcher),
    /// Not now, nothing to report (waiting for a reset, stopped for the week, not installed).
    Skip,
    Wait(DateTime<Local>),
    Stop(Option<DateTime<Local>>),
}

enum Outcome {
    Gone,
    /// The lead ended with HANDOFF_MARK: the job continues under the other agent.
    Handoff,
    Blocked,
    Done,
    Fresh,
    Stopped,
    Quota,
    Failed,
    Retry,
}

struct Engine<'a> {
    qp: &'a QueuePaths,
    parallel: usize,
    filter: AgentFilter,
    ids: Vec<String>,
    max_fails: u32,
    quota: Box<dyn QuotaSource + Send>,
    tick: Duration,
    /// Per agent ([`Agent::idx`]).
    launchers: [Option<Launcher>; 3],
    resolved: [bool; 3],
    unavailable: [bool; 3],
    events: VecDeque<Ev>,
    note: String,
    active: Vec<Active>,
    /// Per quota lane ([`Lane`]).
    wait_until: [Option<DateTime<Local>>; 4],
    noted: [bool; 4],
    stopped_lane: [bool; 4],
    /// Last Claude plan check: when, and whether the account has no usable plan.
    claude_plan: Option<(Instant, bool)>,
    board_at: Instant,
    summary: EngineSummary,
    mcp: Option<Launcher>,
    /// Read position in the team events file.
    team_pos: u64,
    /// Read fresh every loop turn, so Ayarlar changes apply to a running queue.
    settings: Settings,
    /// Teammates of team jobs: the leads' MCP servers file requests, the engine runs them, so a teammate
    /// keeps working when its lead exits (quota, handover).
    members: team::Members,
    /// The program of an agent, for the orchestrator's workers (the same lookup the teammates use).
    launcher_for: orchestrator::run::LauncherFn,
}

/// The agent whose colour and quota lane an orchestrator job shows: the lead the user named, else the first
/// pick of the lead capability.
pub fn orchestrator_lead_hint(it: &Item, settings: &Settings) -> Agent {
    match it.orchestra.as_ref().map(|o| &o.lead) {
        Some(orchestrator::Lead::Pick(p)) => p.agent,
        _ => settings.capabilities.get(crate::capabilities::Capability::Lead).first().map_or(Agent::Claude, |p| p.agent),
    }
}

/// Runs the queue until it ends (nothing left to do) or a stop flag is honoured. Blocking.
pub fn run_engine(qp: &QueuePaths, opts: EngineOptions) -> std::io::Result<EngineSummary> {
    qp.init()?;
    crate::i18n::set_from_setting(&Settings::load(qp).appearance.language);
    if engine_running(qp) {
        append_status(qp, &t("queue.already_running"));
        return Ok(EngineSummary::default());
    }
    std::fs::write(&qp.lock, std::process::id().to_string())?;
    for f in [&qp.stop_after, &qp.stop_now] {
        let _ = std::fs::remove_file(f);
    }
    let _ = archive_status(qp);
    manifest::sync(qp).map_err(std::io::Error::other)?;
    // A previous engine that died leaves jobs "running": they wait again (and resume their conversation).
    manifest::update(qp, |m| {
        for it in &mut m.items {
            if it.state == State::Running {
                it.state = State::Waiting;
            }
        }
    })
    .map_err(std::io::Error::other)?;

    requeue_orphan_requests(qp);
    let member_launchers = [opts.codex.clone(), opts.claude.clone(), opts.antigravity.clone()];
    let launcher_qp = qp.clone();
    let launcher_for: orchestrator::run::LauncherFn = Arc::new(move |a: &str| {
        let agent = Agent::parse(a).unwrap_or(Agent::Codex);
        member_launchers[agent.idx()].clone().or_else(|| agents::find_for(agent.key(), &launcher_qp).map(Launcher::exe))
    });
    let members_launcher = launcher_for.clone();
    let mut e = Engine {
        members: team::Members::new(qp.clone(), Box::new(move |a: &str| members_launcher(a))),
        launcher_for,
        qp,
        parallel: opts.parallel.clamp(1, 5),
        filter: opts.agent,
        ids: opts.ids,
        max_fails: opts.max_fails.max(1),
        quota: opts.quota,
        tick: opts.tick,
        launchers: [opts.codex, opts.claude, opts.antigravity],
        resolved: [false; 3],
        unavailable: [false; 3],
        events: VecDeque::new(),
        note: String::new(),
        active: Vec::new(),
        wait_until: [None; 4],
        noted: [false; 4],
        stopped_lane: [false; 4],
        claude_plan: None,
        board_at: Instant::now(),
        summary: EngineSummary::default(),
        mcp: opts.mcp,
        team_pos: std::fs::metadata(team::events_file(qp)).map(|m| m.len()).unwrap_or(0),
        settings: Settings::load(qp),
    };
    // A launcher given by the caller counts as resolved; otherwise it is looked up on first use.
    e.resolved = [e.launchers[0].is_some(), e.launchers[1].is_some(), e.launchers[2].is_some()];

    crate::i18n::set_from_setting(&e.settings.appearance.language);
    let _awake = opts.keep_awake.then(KeepAwake::start);
    let par = e.parallel;
    e.log(None, if par > 1 { tf("queue.started_parallel", &[("n", &par.to_string())]) } else { t("queue.started") });
    e.main_loop();
    e.shutdown();
    Ok(e.summary)
}

/// `<cwd>/.dawnrun` (attachments, version snapshots, handover notes) stays out of the folder's own git.
fn hide_dawnrun_folder(cwd: &Path) {
    let dir = cwd.join(".dawnrun");
    let ignore = dir.join(".gitignore");
    if !ignore.exists() && std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(ignore, "*
");
    }
}

/// Teammate requests claimed by an engine that died never got a result: they run again.
fn requeue_orphan_requests(qp: &QueuePaths) {
    let Ok(jobs) = std::fs::read_dir(qp.data.join("team")) else { return };
    for job in jobs.flatten().map(|d| d.path()).filter(|p| p.is_dir()) {
        let Ok(reqs) = std::fs::read_dir(job.join("requests")) else { continue };
        for r in reqs.flatten().map(|d| d.path()) {
            let name = r.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            let Some(base) = name.strip_suffix(".taken") else { continue };
            if !job.join("results").join(base).exists() {
                let _ = std::fs::rename(&r, job.join("requests").join(base));
            }
        }
    }
}

fn append_status(qp: &QueuePaths, text: &str) {
    use std::io::Write;
    let line = format!("- {} · {}\n", Local::now().format("%Y-%m-%d %H:%M"), text);
    let fresh = !qp.status.exists();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&qp.status) {
        if fresh {
            let _ = f.write_all(format!("\u{FEFF}{}\n\n", t("queue.status_title")).as_bytes());
        }
        let _ = f.write_all(line.as_bytes());
    }
}

/// The previous DURUM.md moves to the log folder: `DURUM · 2026-11-28 0642.md`.
fn archive_status(qp: &QueuePaths) -> std::io::Result<()> {
    if !qp.status.exists() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&std::fs::read(&qp.status)?).into_owned();
    let re = regex::Regex::new(r"^- (\d{4}-\d{2}-\d{2}) (\d{2}):(\d{2})").expect("valid regex");
    let first = text.lines().find_map(|l| re.captures(l.trim_start_matches('\u{FEFF}')).map(|c| format!("{} {}{}", &c[1], &c[2], &c[3])));
    let Some(first) = first else {
        return std::fs::remove_file(&qp.status);
    };
    let mut dest = qp.log.join(format!("STATUS · {first}.md"));
    let mut n = 2;
    while dest.exists() {
        dest = qp.log.join(format!("STATUS · {first} ({n}).md"));
        n += 1;
    }
    std::fs::rename(&qp.status, dest)
}

fn collapse(s: &str) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 240 {
        let mut t: String = flat.chars().take(240).collect();
        t.push('…');
        t
    } else {
        flat
    }
}

impl Engine<'_> {
    // ------------------------------------------------------------ events and board

    fn log(&mut self, agent: Option<Agent>, text: String) {
        append_status(self.qp, &text);
        let now = Local::now();
        self.events.push_back(Ev {
            time: now.format("%H:%M").to_string(),
            at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
            agent,
            text,
        });
        while self.events.len() > BOARD_EVENTS {
            self.events.pop_front();
        }
        self.write_board(true);
    }

    fn write_board(&mut self, running: bool) {
        let events: Vec<_> = self
            .events
            .iter()
            .map(|e| json!({"time": e.time, "at": e.at, "agent": e.agent, "text": e.text}))
            .collect();
        let board = json!({
            "updated": Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            "running": running,
            "parallel": self.parallel,
            "note": self.note,
            "active": self.active.iter().map(|a| a.id.clone()).collect::<Vec<_>>(),
            "events": events,
        });
        // The window may be reading the file at this moment (Windows refuses the rename then): next beat.
        let _ = agents::write_json_atomic(&self.qp.board, &board);
        self.board_at = Instant::now();
    }

    // ------------------------------------------------------------ launchers

    fn launcher(&mut self, a: Agent) -> Option<Launcher> {
        let i = a.idx();
        if !self.resolved[i] {
            self.resolved[i] = true;
            self.launchers[i] = agents::locate_cached(a, &self.settings, Some(&self.qp.agent_paths)).map(|l| Launcher::exe(l.path));
        }
        self.launchers[i].clone()
    }

    // ------------------------------------------------------------ loop

    fn matches(&self, it: &Item) -> bool {
        let agent_ok = if orchestrator::is_orchestrator(it) {
            // the orchestrator chooses its agents itself: any agent that is on and allowed in this run will do
            Agent::ALL.into_iter().any(|a| self.settings.agents.get(a).enabled && self.filter.allows(a))
        } else {
            Agent::supported(it) && self.settings.agent(Agent::of_name(it)).is_some_and(|a| a.enabled) && self.filter.allows(Agent::of(it))
        };
        agent_ok && (self.ids.is_empty() || self.ids.contains(&it.id))
    }

    /// Teammate events written by the MCP servers go onto the board in the teammate's colour.
    fn pump_team_events(&mut self) {
        let (events, pos) = team::read_events(self.qp, self.team_pos);
        self.team_pos = pos;
        for e in events {
            let a = Agent::parse(&e.agent).unwrap_or(Agent::Codex);
            self.log(Some(a), e.text);
        }
    }

    fn main_loop(&mut self) {
        loop {
            let before = Agent::ALL.map(|a| self.settings.agents.get(a).path.clone());
            self.settings = Settings::load(self.qp);
            // A changed program path in Settings is picked up without restarting the queue.
            for a in Agent::ALL {
                if before[a.idx()] != self.settings.agents.get(a).path {
                    self.resolved[a.idx()] = false;
                    self.unavailable[a.idx()] = false;
                }
            }
            crate::i18n::set_from_setting(&self.settings.appearance.language);
            self.members.pump();
            self.pump_team_events();
            self.reap();
            let stop_now = self.qp.stop_now.exists();
            let stop_after = self.qp.stop_after.exists();
            let mut started = false;
            if stop_now || stop_after {
                if self.active.is_empty() && !self.members.busy() {
                    self.log(None, t(if stop_now { "queue.stopped_now" } else { "queue.stopped_after" }));
                    self.summary.stopped = true;
                    return;
                }
            } else {
                let m = manifest::read(self.qp);
                let remaining: Vec<Item> = m
                    .items
                    .iter()
                    .filter(|it| {
                        it.state == State::Waiting
                            && self.matches(it)
                            && (orchestrator::is_orchestrator(it) || {
                                let a = Agent::of(it);
                                !self.blocked(Lane::of(a, it.model.as_deref()))
                                    || self.fallbacks_for(it, a).into_iter().any(|b| !self.blocked(Lane::of(b, None)))
                            })
                    })
                    .cloned()
                    .collect();
                if remaining.is_empty() && self.active.is_empty() && !self.members.busy() {
                    let failed = m.items.iter().filter(|it| it.state == State::Failed && self.matches(it)).count();
                    let text = if failed > 0 {
                        tf("queue.finished_failed", &[("n", &failed.to_string())])
                    } else {
                        t("queue.finished")
                    };
                    self.log(None, text);
                    return;
                }
                started = self.try_start(&remaining);
            }
            self.refresh_note(stop_now, stop_after);
            if started {
                continue;
            }
            if self.board_at.elapsed() >= HEARTBEAT {
                self.write_board(true);
            }
            std::thread::sleep(self.tick);
        }
    }

    fn refresh_note(&mut self, stop_now: bool, stop_after: bool) {
        let note = if stop_now {
            t("queue.note_stopping_now")
        } else if stop_after {
            t("queue.note_stopping_after")
        } else {
            let now = Local::now();
            let parts: Vec<String> = Lane::ALL
                .into_iter()
                .filter_map(|l| {
                    let t = self.wait_until[l.idx()].filter(|t| *t > now)?;
                    Some(tf("queue.note_quota_wait", &[("agent", l.name()), ("time", &t.format("%H:%M").to_string())]))
                })
                .collect();
            parts.join(" · ")
        };
        if note != self.note {
            self.note = note;
            self.write_board(true);
        }
    }

    /// The lane is stopped for the week or its agent is not installed.
    fn blocked(&self, l: Lane) -> bool {
        self.stopped_lane[l.idx()] || self.unavailable[l.agent().idx()]
    }

    /// Whether lane `l` can take a job now (quota, weekly stop, installed). Also returns its quota reading.
    fn gate(&mut self, l: Lane, now: DateTime<Local>) -> (Gate, Option<Limits>) {
        let a = l.agent();
        let i = a.idx();
        if self.blocked(l) {
            return (Gate::Skip, None);
        }
        if let Some(t) = self.wait_until[l.idx()] {
            if now < t {
                return (Gate::Skip, None);
            }
            self.wait_until[l.idx()] = None;
        }
        let Some(launcher) = self.launcher(a) else {
            self.unavailable[i] = true;
            let custom = agents::locate::custom_path(a, &self.settings).to_string();
            let msg = if agents::custom_path_invalid(a, &self.settings) {
                tf("queue.agent_path_invalid", &[("agent", a.name()), ("path", custom.as_str())])
            } else {
                tf("queue.agent_missing", &[("agent", a.name())])
            };
            self.log(Some(a), msg);
            return (Gate::Skip, None);
        };
        // Claude Code needs a paid plan or API billing: re-checked at most every 10 minutes, logged once.
        if a == Agent::Claude {
            let stale = self.claude_plan.is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(600));
            if stale {
                let was = self.claude_plan.is_some_and(|(_, no)| no);
                let no = agents::status::claude_plan_ok(&launcher) == Some(false);
                self.claude_plan = Some((Instant::now(), no));
                if no && !was {
                    self.log(Some(a), t("queue.agent_no_plan"));
                }
            }
            if self.claude_plan.is_some_and(|(_, no)| no) {
                return (Gate::Skip, None);
            }
        }
        let same = self.active.iter().filter(|x| x.lane == l).count();
        // 5-hour wait point: the agent's minLeft5h, raised with each job of it already running (cap 60).
        let cfg = self.settings.agent(a.key()).cloned().unwrap_or_default();
        let threshold = if cfg.min_left_5h > 0.0 { (cfg.min_left_5h * (same as f64 + 1.0)).min(60.0).max(cfg.min_left_5h) } else { 0.0 };
        let limits = self.quota.limits_for(l);
        let gate = match decide(limits.as_ref(), threshold, cfg.stop_left_weekly, now) {
            Decision::Go => Gate::Go(launcher),
            Decision::Wait(t) => Gate::Wait(t),
            Decision::Stop(r) => Gate::Stop(r),
        };
        (gate, limits)
    }

    /// The agents a job of `a` may move to when `a` runs low, in the order to try them, if handover is on for
    /// it: Settings "hand over to another agent", or a team job with the fallback lead on. First the agent's
    /// `fallback_order`, then the other agents in their usual order; each must be on and allowed in this run.
    /// A job moves onto the new agent's default model, so Antigravity takes it on its Gemini pool.
    fn fallbacks_for(&self, it: &Item, a: Agent) -> Vec<Agent> {
        let cfg = self.settings.agents.get(a);
        let team_job = it.team.as_ref().is_some_and(|t| !t.usable().is_empty());
        let on = cfg.when_low == "handover" || (team_job && self.settings.team.fallback_lead_used < 100.0);
        if !on {
            return Vec::new();
        }
        handover_order(&cfg.fallback_order, a)
            .into_iter()
            .filter(|b| self.settings.agents.get(*b).enabled && self.filter.allows(*b))
            .collect()
    }

    /// Moves a job to agent `to`: its model goes back to that agent's default, the conversation starts fresh
    /// (the prompt says another agent worked on it). Returns the updated job.
    fn hand_over(&mut self, it: &Item, from: Agent, to: Agent, why: String) -> Option<Item> {
        let id = it.id.clone();
        let moved = manifest::update(self.qp, |m| {
            let x = m.items.iter_mut().find(|x| x.id == id)?;
            x.agent = Some(to.key().into());
            x.handed_from = Some(from.key().into());
            x.model = None;
            if x.effort.as_deref().is_some_and(|e| !COMMON_EFFORTS.contains(&e)) {
                x.effort = None;
            }
            x.thread = None;
            x.state = State::Waiting;
            Some(x.clone())
        })
        .ok()
        .flatten();
        if moved.is_some() {
            self.log(Some(to), tf("queue.handover", &[("title", &it.title), ("from", from.name()), ("why", &why), ("to", to.name())]));
        }
        moved
    }

    /// Starts at most one job. Returns true when something happened that should be followed up at once.
    fn try_start(&mut self, remaining: &[Item]) -> bool {
        if self.active.len() >= self.parallel {
            return false;
        }
        for it in remaining {
            let cwd = manifest::work_dir(self.qp, it);
            let cwd_key = cwd.to_string_lossy().to_lowercase();
            if self.active.iter().any(|x| x.cwd == cwd_key) {
                continue;
            }
            if orchestrator::is_orchestrator(it) {
                // after a quota stop the job waits for the lane it was shown on (the lead's)
                let lane = Lane::of(orchestrator_lead_hint(it, &self.settings), None);
                if self.wait_until[lane.idx()].is_some_and(|t| t > Local::now()) {
                    continue;
                }
                self.start_orchestrator(it, cwd, &cwd_key);
                return true;
            }
            let a = Agent::of(it);
            let lane = Lane::of(a, it.model.as_deref());
            let i = lane.idx();
            let now = Local::now();
            let (own, limits) = self.gate(lane, now);
            // Handover: the job's lane cannot take it (or is below its handover point) and another agent can.
            let fallbacks = self.fallbacks_for(it, a);
            if !fallbacks.is_empty() {
                let cfg = self.settings.agents.get(a).clone();
                let low = match &own {
                    Gate::Go(_) => cfg.when_low == "handover" && limits.as_ref().is_some_and(|l| left_5h(l, now) <= cfg.handover_when_left),
                    _ => true,
                };
                if low {
                    for b in fallbacks {
                        // the job starts on b's default model, so b's default lane decides
                        let b_lane = Lane::of(b, None);
                        if let (Gate::Go(lb), _) = self.gate(b_lane, now) {
                            if let Some(moved) = self.hand_over(it, a, b, t("queue.why_low")) {
                                self.noted[b_lane.idx()] = false;
                                self.start_job(&moved, b, lb, cwd, &cwd_key);
                                return true;
                            }
                        }
                    }
                }
            }
            match own {
                Gate::Go(launcher) => {
                    self.noted[i] = false;
                    self.start_job(it, a, launcher, cwd, &cwd_key);
                    return true;
                }
                Gate::Wait(t) => {
                    self.wait_until[i] = Some(t);
                    if !self.noted[i] {
                        self.noted[i] = true;
                        self.log(Some(a), tf("queue.quota_wait", &[("agent", lane.name()), ("time", &t.format("%H:%M").to_string())]));
                    }
                }
                Gate::Stop(reset) => {
                    self.stopped_lane[i] = true;
                    let when = reset.map(|r| tf("queue.weekly_reset", &[("time", &r.format("%d.%m %H:%M").to_string())])).unwrap_or_default();
                    self.log(Some(a), tf("queue.weekly_stop", &[("agent", lane.name()), ("when", &when)]));
                }
                Gate::Skip => {}
            }
        }
        false
    }

    // ------------------------------------------------------------ starting a job

    /// Starts an orchestrator job: the orchestrator runs on the job's thread and starts the agents itself.
    fn start_orchestrator(&mut self, it: &Item, cwd: PathBuf, cwd_key: &str) {
        let _ = std::fs::create_dir_all(&cwd);
        let a = orchestrator_lead_hint(it, &self.settings);
        let Some(src) = manifest::item_path(self.qp, it) else {
            let id = it.id.clone();
            let _ = manifest::update(self.qp, |m| m.items.retain(|x| x.id != id));
            return;
        };
        let meta = match prompt_meta::read(&src) {
            Ok(m) => m,
            Err(e) => {
                let (id, msg) = (it.id.clone(), tf("queue.prompt_unreadable", &[("error", &e.to_string())]));
                let _ = manifest::update(self.qp, |m| {
                    if let Some(x) = m.items.iter_mut().find(|x| x.id == id) {
                        x.state = State::Failed;
                        x.result = Some(msg.clone());
                    }
                });
                self.log(Some(a), tf("queue.job_unreadable", &[("title", &it.title), ("error", &e.to_string())]));
                return;
            }
        };
        let mut goal = meta.prompt.clone();
        let pdf_prompt = prompt_meta::is_pdf(&src).then_some(src.as_path());
        let staged = attachments::stage(self.qp, &it.id, &it.attachments, pdf_prompt, &cwd);
        if !staged.is_empty() {
            goal.push_str("\n\nAttached files (read them from these paths):\n");
            for full in staged {
                goal.push_str(&format!("- {}\n", full.display()));
            }
        }
        let id = it.id.clone();
        let started = manifest::now_string();
        let moved = manifest::update(self.qp, |m| {
            m.items.iter_mut().find(|x| x.id == id).map(|x| {
                let _ = manifest::move_item_file(self.qp, x, &self.qp.run);
                x.state = State::Running;
                x.started = Some(started.clone());
                x.runs += 1;
                x.result = None;
                x.ended = None;
                x.runs
            })
        });
        let Ok(Some(run_no)) = moved else { return };
        let mut env = orchestrator::Env::new(self.qp, it, &goal, cwd.clone(), self.launcher_for.clone());
        env.resume = it.thread.is_some();
        hide_dawnrun_folder(&cwd);
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new().name(format!("dawnrun-job-{}", it.id)).spawn(move || {
            let _ = tx.send(orchestrator::run_job(env));
        });
        let lane = Lane::of(a, None);
        self.active.push(Active { id: it.id.clone(), agent: a, lane, title: it.title.clone(), cwd: cwd_key.to_string(), rx, handle: handle.ok() });
        let verb = t(if it.thread.is_some() { "queue.verb_resumed" } else { "queue.verb_started" });
        let retry = if run_no > 1 { tf("queue.attempt", &[("n", &run_no.to_string())]) } else { String::new() };
        let name = t(if it.orchestra.as_ref().is_some_and(orchestrator::Orchestra::is_swarm) { "orchestra.name_swarm" } else { "orchestra.name" });
        self.log(Some(a), tf("queue.job_started", &[("title", &it.title), ("verb", &verb), ("model", &name), ("effort", &t("queue.default")), ("extra", &retry)]));
    }

    fn start_job(&mut self, it: &Item, a: Agent, launcher: Launcher, cwd: PathBuf, cwd_key: &str) {
        let _ = std::fs::create_dir_all(&cwd);
        let Some(src) = manifest::item_path(self.qp, it) else {
            let id = it.id.clone();
            let _ = manifest::update(self.qp, |m| m.items.retain(|x| x.id != id));
            return;
        };
        let meta = match prompt_meta::read(&src) {
            Ok(m) => m,
            Err(e) => {
                let (id, msg) = (it.id.clone(), tf("queue.prompt_unreadable", &[("error", &e.to_string())]));
                let _ = manifest::update(self.qp, |m| {
                    if let Some(x) = m.items.iter_mut().find(|x| x.id == id) {
                        x.state = State::Failed;
                        x.result = Some(msg.clone());
                    }
                });
                self.log(Some(a), tf("queue.job_unreadable", &[("title", &it.title), ("error", &e.to_string())]));
                return;
            }
        };
        // Team jobs: the agent leads and gets Dawnrun's MCP server with the `delegate` tool.
        let team = it.team.as_ref().filter(|t| !t.usable().is_empty());
        let mcp = match (team, &self.mcp) {
            (Some(_), Some(l)) => {
                let mut args = l.pre_args.clone();
                args.extend(["--dir".into(), self.qp.root.to_string_lossy().into_owned(), "--job".into(), it.id.clone()]);
                Some(McpServer { name: team::SERVER_NAME.into(), command: l.program.clone(), args })
            }
            _ => None,
        };
        let lead = match (team, &mcp) {
            (Some(t), Some(_)) => team::lead_text(t),
            _ => String::new(),
        };
        // A job that moved from another agent starts fresh with a note about it (team jobs: the takeover notes).
        let takeover = if it.thread.is_none() { it.handed_from.as_deref().and_then(Agent::parse) } else { None };
        let handover = takeover
            .map(|from| {
                let mut h = HANDOVER_TEXT.replace("{from}", from.name());
                if team.is_some() {
                    h.push_str(&team::takeover_text(self.qp, &it.id, &cwd, from.name()));
                    h.push_str("\n\n");
                }
                h
            })
            .unwrap_or_default();
        let mut text = if it.thread.is_some() { RESUME_TEXT.to_string() } else { format!("{HEADER}{lead}{handover}{}", meta.prompt) };
        let mut images = Vec::new();
        // A PDF prompt travels as an attachment: the agent reads the PDF itself.
        let pdf_prompt = prompt_meta::is_pdf(&src).then_some(src.as_path());
        let staged = attachments::stage(self.qp, &it.id, &it.attachments, pdf_prompt, &cwd);
        if !staged.is_empty() {
            text.push_str("\n\nAttached files (read them from these paths):\n");
            for full in staged {
                text.push_str(&format!("- {}\n", full.display()));
                let is_img = full
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()));
                if is_img {
                    images.push(full);
                }
            }
        }
        let stamp = Local::now().format("%Y%m%d-%H%M%S");
        let id = it.id.clone();
        let started = manifest::now_string();
        let moved = manifest::update(self.qp, |m| {
            m.items.iter_mut().find(|x| x.id == id).map(|x| {
                let _ = manifest::move_item_file(self.qp, x, &self.qp.run);
                x.state = State::Running;
                x.started = Some(started.clone());
                x.runs += 1;
                x.result = None;
                x.ended = None;
                x.runs
            })
        });
        let Ok(Some(run_no)) = moved else { return };
        let title = if run_no > 1 { format!("Dawnrun · {} · {run_no}", it.title) } else { format!("Dawnrun · {}", it.title) };
        if it.thread.is_none() && takeover.is_none() {
            // a new conversation: the team's task count and old teammate requests/results start over
            team::reset_task_counts(self.qp, &it.id);
            let _ = std::fs::remove_dir_all(self.qp.data.join("team").join(&it.id));
        }
        let (model, effort) = crate::defaults::resolve(self.qp, a, it.model.as_deref(), it.effort.as_deref());
        let lane = Lane::of(a, model.as_deref());
        let spec = RunSpec {
            launcher,
            cwd,
            model: model.clone(),
            effort: effort.clone(),
            prompt: text,
            title: Some(title),
            thread: it.thread.clone(),
            stop_file: Some(self.qp.stop_now.clone()),
            log_file: self.qp.log.join(format!("{}-{stamp}.jsonl", it.id)),
            status_file: self.qp.live.join(format!("{}.json", it.id)),
            limits_file: Some(lane.limits_file(self.qp)),
            images,
            mcp,
        };
        hide_dawnrun_folder(&spec.cwd);
        let (snap_id, snap_title) = (it.id.clone(), it.title.clone());
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new().name(format!("dawnrun-job-{}", it.id)).spawn(move || {
            // the folder as it was before this run (a snapshot problem never stops the job)
            let _ = snapshot::take(&spec.cwd, &snap_id, snapshot::Kind::Before, &snap_title);
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match a {
                Agent::Codex => agents::codex::run(&spec),
                Agent::Claude => agents::claude::run(&spec),
                Agent::Antigravity => agents::antigravity::run(&spec),
            }))
            .unwrap_or_else(|_| RunResult {
                exit: Exit::Failed,
                thread: spec.thread.clone(),
                last_message: "❌ runner panicked".into(),
                why: "panic".into(),
                resets_at: None,
            });
            let _ = tx.send(res);
        });
        let handle = handle.ok();
        self.active.push(Active { id: it.id.clone(), agent: a, lane, title: it.title.clone(), cwd: cwd_key.to_string(), rx, handle });
        let model = model.unwrap_or_else(|| t("queue.default"));
        let effort = effort.unwrap_or_else(|| t("queue.default"));
        let verb = t(if it.thread.is_some() { "queue.verb_resumed" } else { "queue.verb_started" });
        let retry = if run_no > 1 { tf("queue.attempt", &[("n", &run_no.to_string())]) } else { String::new() };
        let crew = match it.team.as_ref().map(|t| t.usable().len()).filter(|n| *n > 0) {
            Some(n) if self.mcp.is_some() => tf("queue.crew_roles", &[("n", &n.to_string())]),
            Some(_) => t("queue.crew_solo"),
            None => String::new(),
        };
        self.log(Some(a), tf("queue.job_started", &[("title", &it.title), ("verb", &verb), ("model", &model), ("effort", &effort), ("extra", &format!("{retry}{crew}"))]));
    }

    // ------------------------------------------------------------ finishing jobs

    fn reap(&mut self) {
        let mut i = 0;
        while i < self.active.len() {
            let res = match self.active[i].rx.try_recv() {
                Ok(r) => Some(r),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(RunResult {
                    exit: Exit::Failed,
                    thread: None,
                    last_message: "❌ runner thread ended unexpectedly".into(),
                    why: "disconnected".into(),
                    resets_at: None,
                }),
            };
            match res {
                Some(r) => {
                    let mut a = self.active.remove(i);
                    if let Some(h) = a.handle.take() {
                        let _ = h.join();
                    }
                    self.complete(a, r);
                }
                None => i += 1,
            }
        }
    }

    fn complete(&mut self, job: Active, res: RunResult) {
        let flat = collapse(&res.last_message);
        let blocked = res.why == "blocked" || agents::says_blocked(&res.last_message);
        let max_fails = self.max_fails;
        let qp = self.qp;
        let ended = manifest::now_string();
        let outcome = manifest::update(qp, |m| {
            let Some(it) = m.items.iter_mut().find(|x| x.id == job.id) else { return Outcome::Gone };
            if let Some(t) = &res.thread {
                it.thread = Some(t.clone());
            }
            it.ended = Some(ended.clone());
            match res.exit {
                Exit::Done if res.last_message.trim_start().starts_with(team::HANDOFF_MARK) => {
                    it.result = Some(flat.clone());
                    it.state = State::Waiting;
                    Outcome::Handoff
                }
                Exit::Done => {
                    it.result = Some(flat.clone());
                    if blocked {
                        it.state = State::Failed;
                        Outcome::Blocked
                    } else {
                        it.state = State::Done;
                        let _ = manifest::move_item_file(qp, it, &qp.done);
                        Outcome::Done
                    }
                }
                Exit::ResumeFailed => {
                    it.thread = None;
                    it.state = State::Waiting;
                    Outcome::Fresh
                }
                Exit::Stopped => {
                    it.state = State::Waiting;
                    Outcome::Stopped
                }
                Exit::QuotaLimit => {
                    it.state = State::Waiting;
                    Outcome::Quota
                }
                Exit::Failed | Exit::BadArgs => {
                    it.fails += 1;
                    it.result = Some(flat.clone());
                    if it.fails >= max_fails {
                        it.state = State::Failed;
                        Outcome::Failed
                    } else {
                        it.state = State::Waiting;
                        Outcome::Retry
                    }
                }
            }
        })
        .unwrap_or(Outcome::Gone);
        let (a, t) = (Some(job.agent), job.title.as_str());
        let finished = matches!(outcome, Outcome::Done | Outcome::Blocked | Outcome::Failed);
        if finished || matches!(outcome, Outcome::Handoff) {
            // the folder as this run left it, on a side thread (git on a big folder takes a moment)
            if let Some(it) = manifest::read(self.qp).items.into_iter().find(|x| x.id == job.id) {
                let cwd = manifest::work_dir(self.qp, &it);
                let _ = std::thread::Builder::new().name("dawnrun-snapshot".into()).spawn(move || {
                    let _ = snapshot::take(&cwd, &it.id, snapshot::Kind::After, &it.title);
                });
            }
        }
        match outcome {
            Outcome::Gone => {}
            Outcome::Handoff => {
                // The lead wrapped up because its quota is nearly used up: the next usable agent leads from here.
                let order = handover_order(&self.settings.agents.get(job.agent).fallback_order, job.agent);
                let b = order
                    .iter()
                    .copied()
                    .find(|b| self.settings.agents.get(*b).enabled && self.filter.allows(*b) && !self.blocked(Lane::of(*b, None)));
                let item = manifest::read(self.qp).items.into_iter().find(|x| x.id == job.id);
                match (item, b) {
                    (Some(it), Some(b)) => {
                        self.hand_over(&it, job.agent, b, crate::i18n::t("queue.why_lead"));
                    }
                    _ => {
                        let names = order.iter().map(|x| x.name()).collect::<Vec<_>>().join(" / ");
                        self.log(a, tf("queue.handoff_blocked", &[("title", t), ("agent", &names)]));
                        let reset = self.quota.limits_for(job.lane).and_then(|l| l.primary_resets_at).and_then(from_unix);
                        self.wait_until[job.lane.idx()] = Some(reset.unwrap_or_else(|| Local::now() + chrono::Duration::minutes(15)));
                        self.noted[job.lane.idx()] = true;
                    }
                }
            }
            Outcome::Done => {
                self.summary.done += 1;
                self.log(a, tf("queue.job_done", &[("title", t)]));
            }
            Outcome::Blocked => {
                self.summary.failed += 1;
                self.log(a, tf("queue.job_blocked", &[("title", t), ("detail", &flat)]));
            }
            Outcome::Fresh => self.log(a, tf("queue.job_fresh", &[("title", t)])),
            Outcome::Stopped => self.log(a, tf("queue.job_stopped", &[("title", t)])),
            Outcome::Quota => {
                self.log(a, tf("queue.job_quota", &[("title", t)]));
                let now = Local::now();
                let grace = chrono::Duration::seconds(GRACE);
                let reset = res
                    .resets_at
                    .and_then(from_unix)
                    .or_else(|| self.quota.limits_for(job.lane).and_then(|l| l.primary_resets_at).and_then(from_unix))
                    .map(|t| t + grace);
                let until = match reset {
                    Some(t) if t > now => t,
                    Some(_) => now + chrono::Duration::minutes(5),
                    None => now + chrono::Duration::minutes(15),
                };
                self.wait_until[job.lane.idx()] = Some(until);
                self.noted[job.lane.idx()] = true;
            }
            Outcome::Failed => {
                self.summary.failed += 1;
                self.log(a, tf("queue.job_failed", &[("title", t), ("n", &max_fails.to_string()), ("detail", &flat)]));
            }
            Outcome::Retry => self.log(a, tf("queue.job_retry", &[("title", t), ("code", &res.exit.code().to_string())])),
        }
        if finished {
            if let Some(it) = manifest::read(self.qp).items.into_iter().find(|x| x.id == job.id) {
                let r = crate::report::job_report(self.qp, &it);
                self.log(a, crate::report::one_line(&r));
            }
        }
    }

    // ------------------------------------------------------------ exit

    fn shutdown(&mut self) {
        if !self.active.is_empty() || self.members.busy() {
            // Leaving with jobs still running: interrupt them cleanly (they resume next time).
            let _ = std::fs::write(&self.qp.stop_now, "engine exit");
            let deadline = Instant::now() + Duration::from_secs(30);
            while !self.active.is_empty() && Instant::now() < deadline {
                self.reap();
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        self.members.join_all();
        // events a job pushed in its last moments (merges, the final report)
        self.pump_team_events();
        for f in [&self.qp.stop_after, &self.qp.stop_now] {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_file(&self.qp.lock);
        self.note.clear();
        self.log(None, t("queue.closed"));
        self.write_board(false);
    }
}

/// The agents a job of `from` may move to, in order: `fallback_order` first (unknown names and `from` skipped),
/// then the remaining agents in [`Agent::ALL`] order.
pub(crate) fn handover_order(fallback_order: &[String], from: Agent) -> Vec<Agent> {
    let mut out: Vec<Agent> = Vec::new();
    for b in fallback_order.iter().filter_map(|n| Agent::parse(n)).chain(Agent::ALL) {
        if b != from && !out.contains(&b) {
            out.push(b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lim(used: f64, reset_in: i64, weekly_used: Option<f64>) -> Limits {
        let now = Local::now().timestamp();
        Limits {
            primary_used: used,
            primary_resets_at: Some(now + reset_in),
            weekly_used,
            weekly_resets_at: Some(now + 86_400),
            primary_window_mins: None,
            weekly_window_mins: None,
            source: "live".into(),
            at: String::new(),
        }
    }

    #[test]
    fn go_wait_stop() {
        let now = Local::now();
        assert_eq!(decide(None, 10.0, 5.0, now), Decision::Go);
        assert_eq!(decide(Some(&lim(50.0, 3600, Some(10.0))), 10.0, 5.0, now), Decision::Go);
        assert!(matches!(decide(Some(&lim(95.0, 3600, Some(10.0))), 10.0, 5.0, now), Decision::Wait(_)));
        assert!(matches!(decide(Some(&lim(10.0, 3600, Some(96.0))), 10.0, 5.0, now), Decision::Stop(_)));
        // exactly at the threshold waits (left must be strictly greater)
        assert!(matches!(decide(Some(&lim(90.0, 3600, None)), 10.0, 5.0, now), Decision::Wait(_)));
    }

    #[test]
    fn passed_reset_counts_as_full() {
        let now = Local::now();
        assert_eq!(decide(Some(&lim(99.0, -120, None)), 10.0, 5.0, now), Decision::Go);
        // reset passed but still inside the 60 s grace: not yet
        assert!(matches!(decide(Some(&lim(99.0, -30, None)), 10.0, 5.0, now), Decision::Wait(_)));
    }

    #[test]
    fn agent_of_item() {
        let mut it = Item::default();
        assert_eq!(Agent::of(&it), Agent::Codex);
        it.agent = Some("Claude".into());
        assert_eq!(Agent::of(&it), Agent::Claude);
        it.agent = Some("antigravity".into());
        assert_eq!(Agent::of(&it), Agent::Antigravity);
        assert!(Agent::supported(&it));
        it.agent = Some("gemini".into());
        assert!(!Agent::supported(&it));
        assert_eq!(Agent::parse("agy"), Some(Agent::Antigravity));
    }

    #[test]
    fn lanes_split_antigravity_by_pool() {
        assert_eq!(Lane::of(Agent::Codex, Some("claude-x")), Lane::Codex);
        assert_eq!(Lane::of(Agent::Antigravity, None), Lane::AntigravityGemini);
        assert_eq!(Lane::of(Agent::Antigravity, Some("gemini-4-neon-high")), Lane::AntigravityGemini);
        assert_eq!(Lane::of(Agent::Antigravity, Some("claude-opus-5-5-high")), Lane::AntigravityThird);
        assert_eq!(Lane::AntigravityThird.agent(), Agent::Antigravity);
    }

    #[test]
    fn handover_order_puts_the_chosen_order_first() {
        let o = |v: &[&str], a| handover_order(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>(), a);
        assert_eq!(o(&[], Agent::Codex), [Agent::Claude, Agent::Antigravity]);
        assert_eq!(o(&["antigravity"], Agent::Codex), [Agent::Antigravity, Agent::Claude]);
        assert_eq!(o(&["codex", "bogus", "claude"], Agent::Antigravity), [Agent::Codex, Agent::Claude]);
        assert_eq!(o(&["claude"], Agent::Claude), [Agent::Codex, Agent::Antigravity]);
    }
}

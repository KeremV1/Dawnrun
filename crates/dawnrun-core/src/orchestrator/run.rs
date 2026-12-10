//! Runs one orchestrator job to the end: plan, (approval), waves of tasks, merges, tests, review, repair rounds.
//!
//! The job runs on the queue engine's job thread ([`run_job`] returns the [`RunResult`] the engine applies to
//! the manifest). Tasks run on their own threads; this module's main loop owns the scheduler, so merges are serial.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use serde::{Deserialize, Serialize};

use super::gitiso::{self, MergeResult, Repo};
use super::plan::{self, Issue, Plan, TaskPrompt};
use super::routing::{self, Assign, Choice, Ctx, Layout};
use super::schedule::{self, Node, Scheduler, TaskStatus};
use super::state::{approval_file, job_dir, plan_file, read_state, OrchestraState, Phase, ReviewState, Store, TaskKind, TaskState, TestState};
use super::{Isolation, Lead, Orchestra};
use crate::agents::{self, Exit, Launcher, RunResult, RunSpec};
use crate::capabilities::{route, route_excluding, substitute, Availability, Capability, ModelLists, Pick};
use crate::defaults::Settings;
use crate::i18n::tf;
use crate::manifest::Item;
use crate::paths::QueuePaths;
use crate::queue::{Agent, Lane};
use crate::snapshot;

/// What the engine stores as the conversation of an orchestrator job: a marker that a run can be resumed.
pub const THREAD: &str = "orchestrator";
/// Review and test repair rounds after the first pass.
pub const MAX_REPAIR_ROUNDS: u32 = 2;
/// Conflict fixes per task.
pub const MAX_CONFLICT_ROUNDS: u32 = 2;
/// Workers at the same time with an automatic pool ("three focused teammates often outperform five scattered ones").
const AUTO_PARALLEL: usize = 3;

pub type RunFn = Arc<dyn Fn(Agent, &RunSpec) -> RunResult + Send + Sync>;
pub type LauncherFn = Arc<dyn Fn(&str) -> Option<Launcher> + Send + Sync>;
pub type AvailFn = Arc<dyn Fn() -> Availability + Send + Sync>;
pub type ModelsFn = Arc<dyn Fn() -> ModelLists + Send + Sync>;

/// Everything a run needs from outside. [`Env::new`] has the real defaults; tests swap the pieces.
pub struct Env {
    pub qp: QueuePaths,
    pub job_id: String,
    pub title: String,
    /// The job's prompt: the goal.
    pub goal: String,
    pub cwd: PathBuf,
    pub config: Orchestra,
    /// The program of an agent ("codex" | "claude" | "antigravity").
    pub launcher: LauncherFn,
    /// Runs one agent turn; the real one calls the agent's runner.
    pub run: RunFn,
    pub availability: AvailFn,
    pub models: ModelsFn,
    /// Continue an earlier run of this job (its state file) instead of starting over.
    pub resume: bool,
    /// How often loops look at stop files and answers.
    pub poll: Duration,
    /// The Codex login is on the Free plan (it cannot generate images).
    pub codex_free: Arc<dyn Fn() -> bool + Send + Sync>,
}

fn real_run(a: Agent, s: &RunSpec) -> RunResult {
    match a {
        Agent::Codex => agents::codex::run(s),
        Agent::Claude => agents::claude::run(s),
        Agent::Antigravity => agents::antigravity::run(s),
    }
}

/// What can run now, with `team.roleBlockUsed` as the cut: an agent lane whose window is used up to that
/// point (or whose weekly quota is) is not usable for a task.
pub fn task_availability(qp: &QueuePaths, ready: &[(Agent, bool)]) -> Availability {
    let mut settings = Settings::load(qp);
    let left = 100.0 - settings.team.role_block_used;
    for a in Agent::ALL {
        let s = settings.agents.get_mut(a);
        s.min_left_5h = left;
        s.stop_left_weekly = left;
    }
    let limits: Vec<_> = Lane::ALL.iter().map(|l| (*l, crate::team::limits_of(qp, *l))).collect();
    Availability::from_data(&settings, ready, &limits, Local::now())
}

impl Env {
    /// The real environment of a job: agents found through `launcher`, usage read from the quota files.
    pub fn new(qp: &QueuePaths, item: &Item, goal: &str, cwd: PathBuf, launcher: LauncherFn) -> Env {
        let (q, l) = (qp.clone(), launcher.clone());
        let availability: AvailFn = Arc::new(move || {
            let ready: Vec<(Agent, bool)> = Agent::ALL.iter().map(|a| (*a, l(a.key()).is_some())).collect();
            task_availability(&q, &ready)
        });
        let q = qp.clone();
        Env {
            qp: qp.clone(),
            job_id: item.id.clone(),
            title: item.title.clone(),
            goal: goal.to_string(),
            cwd,
            config: item.orchestra.clone().unwrap_or_default(),
            launcher,
            run: Arc::new(real_run),
            availability,
            models: Arc::new(move || ModelLists::load(&q)),
            resume: item.thread.is_some(),
            poll: Duration::from_millis(300),
            codex_free: Arc::new(|| agents::status::codex_plan().is_some_and(|p| p == "free")),
        }
    }
}

// ---------------------------------------------------------------- answers (approve / reject)

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Approval {
    approved: bool,
    reason: String,
    plan: Option<Plan>,
}

fn write_approval(qp: &QueuePaths, job: &str, a: &Approval) -> Result<(), String> {
    match read_state(qp, job) {
        Some(s) if s.phase == Phase::AwaitingApproval => {}
        _ => return Err(format!("job {job} is not waiting for a plan approval")),
    }
    agents::write_json_atomic(&approval_file(qp, job), a).map_err(|e| e.to_string())
}

/// Lets a job that waits for its plan go on; `edited` replaces the plan (it is validated first).
pub fn approve_plan(qp: &QueuePaths, job: &str, edited: Option<Plan>) -> Result<(), String> {
    if let Some(p) = &edited {
        plan::validate(p)?;
    }
    write_approval(qp, job, &Approval { approved: true, reason: String::new(), plan: edited })
}

/// Ends a job that waits for its plan: it fails with "plan rejected" (and the reason).
pub fn reject_plan(qp: &QueuePaths, job: &str, reason: Option<&str>) -> Result<(), String> {
    write_approval(qp, job, &Approval { approved: false, reason: reason.unwrap_or("").trim().to_string(), plan: None })
}

/// Removes the job's worktrees and task branches (the result branch stays). For a job that is removed or whose
/// run left worktrees behind (a crash).
pub fn cleanup_job(item: &Item, cwd: &Path) {
    if let Some(repo) = gitiso::detect(cwd) {
        repo.cleanup_job(&item.id, &[]);
    }
}

// ---------------------------------------------------------------- results

fn result(exit: Exit, text: String, why: &str) -> RunResult {
    RunResult { exit, thread: Some(THREAD.into()), last_message: text, why: why.into(), resets_at: None }
}

fn failed(text: String) -> RunResult {
    // Done with a "❌" message: the job ends blocked, it is not retried blindly
    result(Exit::Done, if text.starts_with('❌') { text } else { format!("❌ {text}") }, "blocked")
}

fn stopped() -> RunResult {
    result(Exit::Stopped, String::new(), "stopped")
}

#[derive(Clone, Debug, PartialEq)]
enum Class {
    Done,
    Blocked,
    Quota,
    Unavailable,
    Stopped,
    Failed,
}

fn classify(r: &RunResult) -> Class {
    match r.exit {
        // a worker that stopped because a tool ran out of quota is a quota stop, so the task can move on
        Exit::Done if crate::agents::says_blocked(&r.last_message) && crate::agents::mentions_quota(&r.last_message) => Class::Quota,
        Exit::Done if r.why == "blocked" || crate::agents::says_blocked(&r.last_message) => Class::Blocked,
        Exit::Done => Class::Done,
        Exit::QuotaLimit => Class::Quota,
        Exit::Stopped => Class::Stopped,
        Exit::BadArgs if r.why == "missing" => Class::Unavailable,
        _ => Class::Failed,
    }
}

fn cut(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "…" }
}

fn who(p: &Pick) -> String {
    match &p.model {
        Some(m) => format!("{} · {m}", p.agent.name()),
        None => p.agent.name().to_string(),
    }
}

fn is_read_only(c: Option<Capability>) -> bool {
    matches!(c, Some(Capability::Research | Capability::Review))
}

// ---------------------------------------------------------------- the run

/// Runs the job. Never panics outward; every ending is a [`RunResult`] for the engine.
pub fn run_job(env: Env) -> RunResult {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| go(env))).unwrap_or_else(|_| failed("the orchestrator crashed".into()))
}

fn free_branch(repo: &Repo, job: &str) -> String {
    let base = Repo::integration_branch(job);
    let mut name = base.clone();
    let mut n = 2;
    while repo.branch_exists(&name) {
        name = format!("{base}-{n}");
        n += 1;
    }
    name
}

fn go(env: Env) -> RunResult {
    let qp = env.qp.clone();
    let prev = if env.resume { read_state(&qp, &env.job_id) } else { None };
    if prev.is_none() {
        let _ = std::fs::remove_dir_all(job_dir(&qp, &env.job_id));
    }
    let settings = Settings::load(&qp);
    let models = (env.models)();
    let av = (env.availability)();
    let profiles = settings.capabilities.clone();

    // who leads
    let lead = match &env.config.lead {
        Lead::Pick(p) => {
            let r = p.resolve(&models);
            if av.usable_for(r.agent, r.model.as_deref()) { Some(r) } else { substitute(&r, &av, &models) }
        }
        Lead::Auto => route(&profiles, Capability::Lead, &av, &models),
    };
    let Some(lead) = lead else {
        let any = Agent::ALL.into_iter().any(|a| settings.agents.get(a).enabled && (env.launcher)(a.key()).is_some());
        return if any { result(Exit::QuotaLimit, String::new(), "quota") } else { failed(tf("orchestra.result_no_agent", &[])) };
    };

    // isolation
    let repo = if env.config.isolation == Isolation::Shared { None } else { gitiso::detect(&env.cwd) };
    let fresh = prev.is_none();
    let mut st = prev.unwrap_or_else(|| OrchestraState {
        job_id: env.job_id.clone(),
        title: env.title.clone(),
        started: Some(crate::manifest::now_string()),
        ..OrchestraState::default()
    });
    if st.isolation == "git" && repo.is_none() {
        return failed(tf("orchestra.result_git_gone", &[]));
    }
    st.lead = Some(lead.clone());
    st.isolation = if repo.is_some() { "git" } else { "shared" }.into();
    st.error = None;
    st.finished = None;
    if fresh {
        st.base_snapshot = snapshot::take(&env.cwd, &env.job_id, snapshot::Kind::Before, &env.title).ok().flatten().map(|s| s.commit);
    }
    let mut integ = None;
    if let Some(r) = &repo {
        let (base, branch) = match (&st.base, &st.branch) {
            (Some(b), Some(br)) => (b.clone(), br.clone()),
            _ => match r.head() {
                Ok(h) => (h, free_branch(r, &env.job_id)),
                Err(e) => return failed(e),
            },
        };
        match r.add_integration(&env.job_id, &branch, &base) {
            Ok(d) => integ = Some(d),
            Err(e) => return failed(format!("git: {e}")),
        }
        st.base = Some(base);
        st.branch = Some(branch);
        st.integration = integ.as_ref().map(|d| d.to_string_lossy().into_owned());
    }
    if !fresh {
        // tasks the engine was killed in: their worktrees still hold the work
        if let (Some(r), Some(b)) = (&repo, st.branch.clone()) {
            for t in st.tasks.iter_mut().filter(|t| t.status == TaskStatus::Running && t.kind != TaskKind::Conflict) {
                t.partial |= r.save_partial(&r.job_root(&env.job_id).join(&t.id), &b, &partial_message(t));
            }
        }
        normalize_for_resume(&mut st, repo.is_some());
    }
    let layout = Layout::new(&env.config.workers, lead, &models);
    // image work: Codex's Free plan cannot generate images
    let image_block = Mutex::new(if (env.codex_free)() { vec![Agent::Codex] } else { Vec::new() });
    let core = Arc::new(Core { store: Store::new(qp.clone(), st), repo, integ, layout, env, attempt: AtomicU32::new(0), image_block });
    core.drive(fresh)
}

/// A resumed run starts the unfinished tasks again: running, failed and skipped ones go back to pending, a
/// finished task whose work never reached the integration branch is redone, conflict fixes are dropped.
fn normalize_for_resume(st: &mut OrchestraState, git: bool) {
    let dropped: Vec<String> = st.tasks.iter().filter(|t| t.kind == TaskKind::Conflict && t.status != TaskStatus::Done).map(|t| t.id.clone()).collect();
    let origins: Vec<String> = st.tasks.iter().filter(|t| dropped.contains(&t.id)).filter_map(|t| t.origin.clone()).collect();
    st.tasks.retain(|t| !dropped.contains(&t.id));
    for t in &mut st.tasks {
        let unmerged = git && t.status == TaskStatus::Done && !t.merged && !is_read_only(t.capability) && t.kind != TaskKind::Conflict;
        if t.status != TaskStatus::Done || unmerged || origins.contains(&t.id) {
            t.status = TaskStatus::Pending;
            t.attempts = 0;
            t.merged = false;
            t.branch = None;
            t.reason = None;
        }
    }
    st.conflict_rounds.clear();
    if st.phase == Phase::Rejected {
        st.phase = Phase::AwaitingApproval;
    }
}

fn partial_message(t: &TaskState) -> String {
    format!("{}: {} (unfinished)", t.id, t.title)
}

struct Core {
    env: Env,
    store: Store,
    repo: Option<Repo>,
    /// The integration worktree (git isolation).
    integ: Option<PathBuf>,
    layout: Layout,
    attempt: AtomicU32,
    /// Agents that get no image tasks: Codex on the Free plan, Antigravity once an image task hit its (hidden,
    /// separate) image quota.
    image_block: Mutex<Vec<Agent>>,
}

/// What one task thread reports back.
struct TaskRun {
    id: String,
    pick: Pick,
    class: Class,
    summary: String,
    /// The task's own branch, committed (isolated tasks).
    branch: Option<String>,
    dir: Option<PathBuf>,
    /// The agent changed on the way (quota, not installed).
    moved: bool,
    /// The task was cut short and what it did so far is kept for the next attempt.
    partial: bool,
}

impl Core {
    fn qp(&self) -> &QueuePaths {
        &self.env.qp
    }

    fn lead(&self) -> &Pick {
        &self.layout.lead
    }

    fn event(&self, agent: Agent, text: String) {
        crate::team::push_event(self.qp(), agent.key(), text);
    }

    fn stop(&self) -> bool {
        self.qp().stop_now.exists()
    }

    fn title(&self) -> &str {
        &self.env.title
    }

    /// The folder read-only tasks, the test and the review work in: the integration worktree, or the job folder.
    fn result_dir(&self) -> PathBuf {
        match (&self.repo, &self.integ) {
            (Some(r), Some(i)) => r.work_dir(i),
            _ => self.env.cwd.clone(),
        }
    }

    /// `av` for a task of this capability: for images, without the agents that cannot do them now.
    fn av_for(&self, cap: Option<Capability>, av: Availability) -> Availability {
        if cap != Some(Capability::Images) {
            return av;
        }
        self.image_block.lock().unwrap_or_else(|e| e.into_inner()).iter().fold(av, |a, x| a.without(*x))
    }

    fn avail(&self) -> (Availability, ModelLists, crate::capabilities::Profiles) {
        ((self.env.availability)(), (self.env.models)(), Settings::load(self.qp()).capabilities)
    }

    // ------------------------------------------------------------ one agent turn

    fn agent_run(&self, pick: &Pick, cwd: &Path, prompt: String, slug: &str, thread: Option<String>) -> RunResult {
        let env = &self.env;
        let a = pick.agent;
        let Some(launcher) = (env.launcher)(a.key()) else {
            return RunResult { exit: Exit::BadArgs, thread: None, last_message: format!("❌ {} is not installed", a.name()), why: "missing".into(), resets_at: None };
        };
        let (model, effort) = crate::defaults::resolve(&env.qp, a, pick.model.as_deref(), pick.effort.as_deref());
        let lane = Lane::of(a, model.as_deref());
        let stamp = Local::now().format("%Y%m%d-%H%M%S");
        let n = self.attempt.fetch_add(1, Ordering::Relaxed);
        let spec = RunSpec {
            launcher,
            cwd: cwd.to_path_buf(),
            model,
            effort,
            prompt,
            title: Some(format!("Dawnrun · {} · {slug}", env.title)),
            thread,
            stop_file: Some(env.qp.stop_now.clone()),
            log_file: env.qp.log.join(format!("{}-{slug}-{stamp}.jsonl", env.job_id)),
            status_file: env.qp.live.join(format!("{}~{slug}-{n}.json", env.job_id)),
            limits_file: Some(lane.limits_file(&env.qp)),
            images: Vec::new(),
            mcp: None,
        };
        let _ = std::fs::create_dir_all(cwd);
        let mut res = (env.run)(a, &spec);
        if res.exit == Exit::ResumeFailed {
            res = (env.run)(a, &RunSpec { thread: None, ..spec.clone() });
        }
        let _ = std::fs::remove_file(&spec.status_file);
        res
    }

    // ------------------------------------------------------------ the whole job

    fn drive(self: &Arc<Self>, fresh: bool) -> RunResult {
        let lead = self.lead().clone();
        let who_lead = who(&lead);
        let branch = self.store.get().branch;
        if fresh {
            self.event(lead.agent, tf("orchestra.event_start", &[("title", self.title()), ("lead", &who_lead), ("how", &match &branch {
                Some(b) => tf("orchestra.how_git", &[("branch", b)]),
                None => tf("orchestra.how_shared", &[]),
            })]));
            if self.repo.as_ref().is_some_and(Repo::is_dirty) {
                self.event(lead.agent, tf("orchestra.event_dirty", &[("title", self.title())]));
            }
        }
        let out = self.drive_inner();
        // worktrees go whatever happened; the result branch (and the branch of a conflicted or unfinished task) stays
        self.cleanup();
        match out {
            Ok(r) | Err(r) => r,
        }
    }

    fn cleanup(&self) {
        if let Some(r) = &self.repo {
            let tasks = self.store.get().tasks;
            let mut keep: Vec<String> = tasks.iter().filter(|t| t.status == TaskStatus::Failed && !t.merged).filter_map(|t| t.branch.clone()).collect();
            keep.extend(tasks.iter().filter(|t| t.partial && !t.merged).map(|t| Repo::task_branch(&self.env.job_id, &t.id)));
            r.cleanup_job(&self.env.job_id, &keep);
            self.store.update(|s| s.integration = None);
        }
    }

    fn drive_inner(self: &Arc<Self>) -> Result<RunResult, RunResult> {
        // plan
        if self.store.get().plan.is_none() {
            self.plan_phase()?;
        }
        let phase = self.store.get().phase;
        if self.env.config.approve_plan && matches!(phase, Phase::Planning | Phase::AwaitingApproval) {
            self.wait_approval()?;
        }
        // waves
        self.store.update(|s| s.phase = Phase::Running);
        self.run_tasks()?;
        // verification and repair rounds
        let verdict = self.verify()?;
        self.finish(verdict)
    }

    // ------------------------------------------------------------ planning

    fn plan_phase(&self) -> Result<(), RunResult> {
        self.store.update(|s| s.phase = Phase::Planning);
        let (av, models, profiles) = self.avail();
        let ctx = Ctx { profiles: &profiles, av: &av, models: &models };
        let lines = routing::pool_lines(&self.layout, &ctx, AUTO_PARALLEL as u32);
        let first = plan::planning_prompt(&self.env.goal, &lines, self.repo.is_some());
        self.event(self.lead().agent, tf("orchestra.event_planning", &[("title", self.title()), ("lead", &who(self.lead()))]));
        let mut prompt = first.clone();
        let mut thread = None;
        for attempt in 0..2 {
            let r = self.agent_run(&self.layout.lead, &self.env.cwd, prompt.clone(), "plan", thread.clone());
            match classify(&r) {
                Class::Stopped => return Err(stopped()),
                Class::Quota => return Err(RunResult { exit: Exit::QuotaLimit, resets_at: r.resets_at, ..result(Exit::QuotaLimit, String::new(), "quota") }),
                Class::Unavailable | Class::Failed | Class::Blocked => {
                    return Err(failed(tf("orchestra.result_plan_failed", &[("detail", &cut(&r.last_message, 200))])));
                }
                Class::Done => {}
            }
            match plan::parse_plan(&r.last_message) {
                Ok(p) => {
                    self.install_plan(p);
                    return Ok(());
                }
                Err(e) if attempt == 0 => {
                    thread = r.thread.clone();
                    let repair = plan::repair_prompt(&e);
                    prompt = if thread.is_some() { repair } else { format!("{first}\n\n--- Your earlier answer ---\n{}\n\n{repair}", cut(&r.last_message, 6000)) };
                }
                Err(e) => return Err(failed(tf("orchestra.result_plan_invalid", &[("error", &e)]))),
            }
        }
        unreachable!("the loop returns on its last attempt")
    }

    /// Makes `p` the job's plan: state, tasks by wave, the plan file. A job that has tasks keeps its finished ones.
    fn install_plan(&self, p: Plan) {
        let nodes: Vec<Node> = p.tasks.iter().map(Node::from).collect();
        let levels = schedule::levels(&nodes);
        let _ = agents::write_json_atomic(&plan_file(self.qp(), &self.env.job_id), &p);
        let waves = levels.values().copied().max().map_or(0, |m| m + 1);
        let n = p.tasks.len();
        self.store.update(|s| {
            s.tasks = p.tasks.iter().map(|t| TaskState::from_plan(t, levels.get(&t.id).copied().unwrap_or(0) as u32)).collect();
            s.plan = Some(p);
            s.phase = Phase::Planning;
        });
        self.event(self.lead().agent, tf("orchestra.event_plan_ready", &[("title", self.title()), ("n", &n.to_string()), ("waves", &waves.to_string())]));
    }

    fn wait_approval(&self) -> Result<(), RunResult> {
        self.store.update(|s| s.phase = Phase::AwaitingApproval);
        self.event(self.lead().agent, tf("orchestra.event_awaiting", &[("title", self.title())]));
        let file = approval_file(self.qp(), &self.env.job_id);
        loop {
            if self.stop() {
                return Err(stopped());
            }
            if let Some(a) = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Approval>(t.trim_start_matches('\u{feff}')).ok()) {
                let _ = std::fs::remove_file(&file);
                if !a.approved {
                    self.store.update(|s| {
                        s.phase = Phase::Rejected;
                        s.note = Some(a.reason.clone());
                    });
                    return Err(failed(tf("orchestra.result_rejected", &[("reason", &a.reason)])));
                }
                if let Some(p) = a.plan {
                    self.install_plan(p);
                }
                return Ok(());
            }
            std::thread::sleep(self.env.poll);
        }
    }

    // ------------------------------------------------------------ waves

    fn test_command(&self) -> Option<String> {
        self.env.config.test.clone().or_else(|| self.store.get().plan.and_then(|p| p.test))
    }

    fn scheduler(&self) -> Scheduler {
        let s = self.store.get();
        let settings = Settings::load(self.qp());
        let total = schedule::total_limit(settings.team.max_parallel, self.layout.pool_total(), AUTO_PARALLEL, settings.team.orchestra_max_parallel);
        let nodes = s
            .tasks
            .iter()
            .map(|t| Node { id: t.id.clone(), deps: t.depends_on.clone(), files: t.files.clone(), status: t.status, entry: None })
            .collect();
        Scheduler::new(nodes, total, self.layout.caps(total), self.repo.is_none())
    }

    /// Runs every pending task (and the tasks that appear on the way) until nothing is left to start.
    /// Err on a stop or when the quota ran out; the state keeps the unfinished tasks pending.
    fn run_tasks(self: &Arc<Self>) -> Result<(), RunResult> {
        let mut sched = self.scheduler();
        let (tx, rx) = mpsc::channel::<TaskRun>();
        let mut handles = Vec::new();
        let mut force_lead: BTreeSet<String> = BTreeSet::new();
        let mut fixes: BTreeMap<String, (PathBuf, String, Vec<String>)> = BTreeMap::new();
        let mut halt: Option<RunResult> = None;
        loop {
            if halt.is_none() && self.stop() {
                halt = Some(stopped());
            }
            if halt.is_none() {
                let (av, models, profiles) = self.avail();
                for id in sched.ready() {
                    let Some(t) = self.store.get().tasks.into_iter().find(|t| t.id == id) else { continue };
                    let av_task = self.av_for(t.capability, av.clone());
                    let ctx = Ctx { profiles: &profiles, av: &av_task, models: &models };
                    let a = if force_lead.contains(&id) {
                        routing::assign_lead(&self.layout, &ctx, &|s| sched.entry_free(s))
                    } else {
                        routing::assign(t.capability.unwrap_or(Capability::Backend), &self.layout, &ctx, &|s| sched.entry_free(s))
                    };
                    let Assign::Run(choice) = a else { continue };
                    if !sched.has_room() {
                        break;
                    }
                    sched.start(&id, choice.slot);
                    handles.push(self.launch(t, choice, &tx, fixes.get(&id).cloned()));
                }
            }
            if sched.running() == 0 {
                break;
            }
            match rx.recv_timeout(self.env.poll.min(Duration::from_millis(100))) {
                Ok(run) => self.handle_done(run, &mut sched, &mut force_lead, &mut fixes, &mut halt),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        for h in handles {
            let _ = h.join();
        }
        match halt {
            Some(r) => Err(r),
            None => Ok(()),
        }
    }

    fn launch(self: &Arc<Self>, t: TaskState, choice: Choice, tx: &Sender<TaskRun>, fix: Option<(PathBuf, String, Vec<String>)>) -> std::thread::JoinHandle<()> {
        let pick = choice.pick.clone();
        let task_who = format!("{} ({})", t.id, pick.agent.name());
        let reason = match (&choice.substituted_from, choice.by_lead) {
            (Some(from), _) => Some(tf("orchestra.reason_subst", &[("from", &who(from)), ("to", &who(&pick))])),
            (None, true) => Some(tf("orchestra.reason_lead", &[])),
            _ => None,
        };
        let (model, effort) = (pick.model.clone(), pick.effort.clone());
        self.store.task(&t.id, |x| {
            x.status = TaskStatus::Running;
            x.agent = Some(pick.agent.key().into());
            x.model = model.clone();
            x.effort = effort.clone();
            x.substituted_from = choice.substituted_from.clone();
            x.reason = reason.clone();
            x.started = Some(crate::manifest::now_string());
            x.attempts += 1;
        });
        if let Some(r) = &reason {
            let key = if choice.by_lead && choice.substituted_from.is_none() { "orchestra.event_lead_does" } else { "orchestra.event_substituted" };
            self.event(pick.agent, tf(key, &[("title", self.title()), ("task", &t.id), ("detail", r)]));
        }
        self.event(pick.agent, tf("team.event_started", &[("title", self.title()), ("who", &task_who), ("task", &cut(&t.title, 70))]));
        let (core, tx) = (self.clone(), tx.clone());
        std::thread::spawn(move || {
            let id = t.id.clone();
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| core.work(&t, pick.clone(), fix)))
                .unwrap_or_else(|_| TaskRun { id: id.clone(), pick: pick.clone(), class: Class::Failed, summary: "the task run crashed".into(), branch: None, dir: None, moved: false, partial: t.partial });
            let _ = tx.send(run);
        })
    }

    /// One task on its own thread: prepare the folder, run the agent (moving on when it has no quota), commit.
    fn work(&self, t: &TaskState, first: Pick, fix: Option<(PathBuf, String, Vec<String>)>) -> TaskRun {
        let read_only = is_read_only(t.capability);
        let isolated = self.repo.is_some() && !read_only;
        let mut branch = None;
        let mut tdir = None;
        let dir = if let (Some(repo), true) = (&self.repo, isolated) {
            let (d, b) = match fix.clone() {
                Some((d, b, _)) => (d, b),
                None => match if t.partial { repo.reopen_task_worktree(&self.env.job_id, &t.id, &gitiso_branch(self)) } else { repo.add_task_worktree(&self.env.job_id, &t.id, &gitiso_branch(self)) } {
                    Ok(x) => x,
                    Err(e) => return TaskRun { id: t.id.clone(), pick: first, class: Class::Failed, summary: format!("git: {e}"), branch: None, dir: None, moved: false, partial: t.partial },
                },
            };
            branch = Some(b);
            tdir = Some(d.clone());
            repo.work_dir(&d)
        } else if read_only {
            self.result_dir()
        } else {
            self.env.cwd.clone()
        };
        let inputs: Vec<(String, String)> = {
            let s = self.store.get();
            t.depends_on.iter().filter_map(|d| s.tasks.iter().find(|x| &x.id == d)).map(|x| (x.id.clone(), cut(&x.summary, 600))).collect()
        };
        let prompt_for = |extra: &str| {
            let e = if t.extra.is_empty() { extra.to_string() } else { format!("{}\n{extra}", t.extra) };
            plan::task_prompt(&TaskPrompt {
                id: &t.id,
                capability: t.capability.unwrap_or(Capability::Backend),
                goal: &self.env.goal,
                prompt: &t.prompt,
                files: &t.files,
                inputs: &inputs,
                read_only,
                isolated,
                extra: &e,
            })
        };
        let slug = format!("task-{}", t.id);
        let mut seq: Vec<Pick> = vec![first.clone()];
        let mut i = 0;
        let mut note = if t.partial {
            "An earlier attempt at this task was cut short: the folder already holds part of the work, possibly with half-written files. Check what is there, then finish the task.".to_string()
        } else {
            String::new()
        };
        let (used, res, class) = loop {
            let p = seq[i].clone();
            let r = self.agent_run(&p, &dir, prompt_for(&note), &slug, None);
            let class = classify(&r);
            if matches!(class, Class::Quota | Class::Unavailable) {
                if t.capability == Some(Capability::Images) && p.agent == Agent::Antigravity {
                    // its image quota is a separate pool that the usage numbers do not show: no more image tasks for it
                    let mut b = self.image_block.lock().unwrap_or_else(|e| e.into_inner());
                    if !b.contains(&Agent::Antigravity) {
                        b.push(Agent::Antigravity);
                    }
                }
                if i == 0 {
                    let (av, models, profiles) = self.avail();
                    let av = self.av_for(t.capability, av);
                    if let Some(alt) = routing::after_quota(&p, &Ctx { profiles: &profiles, av: &av, models: &models }) {
                        seq.push(alt);
                    }
                    if !seq.contains(self.lead()) {
                        seq.push(self.lead().clone());
                    }
                }
                if i + 1 < seq.len() {
                    self.event(seq[i + 1].agent, tf("orchestra.event_moved", &[("title", self.title()), ("task", &t.id), ("from", &who(&p)), ("to", &who(&seq[i + 1]))]));
                    note = "Another agent started this task and ran out of quota: the folder may hold part of the work. Check what is there, then finish the task.".into();
                    i += 1;
                    continue;
                }
            }
            break (p, r, class);
        };
        let moved = i > 0;
        let summary = cut(&res.last_message, 2000);
        let mut class = class;
        // commit what the task did (a conflict fix finishes its merge instead)
        if class == Class::Done && isolated {
            if let (Some(repo), Some(d)) = (&self.repo, &tdir) {
                let done = match &fix {
                    Some((_, _, files)) => repo.finish_conflict_fix(d, files),
                    None => repo.commit_all(d, &format!("{}: {}", t.id, t.title)).map(|_| ()),
                };
                if let Err(e) = done {
                    class = Class::Failed;
                    return TaskRun { id: t.id.clone(), pick: used, class, summary: format!("{summary}\n(git: {e})"), branch, dir: tdir, moved, partial: t.partial };
                }
            }
        }
        // cut short: keep what is there for the next attempt
        let partial = class != Class::Done
            && !read_only
            && fix.is_none()
            && match (&self.repo, &tdir) {
                (Some(repo), Some(d)) => repo.save_partial(d, &gitiso_branch(self), &partial_message(t)),
                _ => true,
            };
        TaskRun { id: t.id.clone(), pick: used, class, summary, branch, dir: tdir, moved, partial }
    }

    fn handle_done(&self, run: TaskRun, sched: &mut Scheduler, force_lead: &mut BTreeSet<String>, fixes: &mut BTreeMap<String, (PathBuf, String, Vec<String>)>, halt: &mut Option<RunResult>) {
        let id = run.id.clone();
        let Some(task) = self.store.get().tasks.into_iter().find(|t| t.id == id) else { return };
        let (agent, task_who) = (run.pick.agent, format!("{} ({})", id, run.pick.agent.name()));
        let t = self.title().to_string();
        let remove = |dir: &Option<PathBuf>| {
            if let (Some(r), Some(d)) = (&self.repo, dir) {
                r.remove_worktree(d);
            }
        };
        if run.moved {
            self.store.task(&id, |x| {
                x.agent = Some(run.pick.agent.key().into());
                x.model = run.pick.model.clone();
            });
        }
        if run.class != Class::Done {
            self.store.task(&id, |x| x.partial = run.partial);
            if run.partial && self.repo.is_some() {
                self.event(agent, tf("orchestra.event_partial", &[("title", &t), ("task", &id)]));
            }
        }
        match run.class {
            Class::Stopped => {
                sched.requeue(&id);
                self.store.task(&id, |x| x.status = TaskStatus::Pending);
                halt.get_or_insert_with(stopped);
                remove(&run.dir);
            }
            Class::Quota | Class::Unavailable => {
                self.event(agent, tf("team.event_quota", &[("title", &t), ("who", &task_who)]));
                sched.requeue(&id);
                self.store.task(&id, |x| x.status = TaskStatus::Pending);
                halt.get_or_insert_with(|| result(Exit::QuotaLimit, String::new(), "quota"));
                remove(&run.dir);
            }
            Class::Blocked | Class::Failed => {
                remove(&run.dir);
                let detail = cut(&run.summary, 90);
                let again = task.kind != TaskKind::Conflict && !force_lead.contains(&id) && run.pick != *self.lead() && !self.stop();
                if again {
                    self.event(agent, tf("team.event_blocked", &[("title", &t), ("who", &task_who), ("detail", &detail)]));
                    self.event(self.lead().agent, tf("orchestra.event_retry", &[("title", &t), ("task", &id)]));
                    force_lead.insert(id.clone());
                    sched.requeue(&id);
                    self.store.task(&id, |x| {
                        x.status = TaskStatus::Pending;
                        x.summary = cut(&run.summary, 2000);
                    });
                } else {
                    self.event(agent, tf("team.event_error", &[("title", &t), ("who", &task_who), ("detail", &detail)]));
                    self.fail_task(&task, sched, &run.summary);
                }
            }
            Class::Done => {
                self.event(agent, tf("team.event_done", &[("title", &t), ("who", &task_who)]));
                self.store.task(&id, |x| x.summary = cut(&run.summary, 2000));
                let (Some(repo), Some(integ), Some(branch)) = (&self.repo, &self.integ, &run.branch) else {
                    // read-only or shared: nothing to merge
                    self.store.task(&id, |x| {
                        x.status = TaskStatus::Done;
                        x.finished = Some(crate::manifest::now_string());
                    });
                    sched.finish(&id, true);
                    return;
                };
                let msg = format!("{id}: {}", task.title);
                match repo.merge(integ, branch, &msg) {
                    MergeResult::Merged => {
                        self.event(agent, tf("orchestra.event_merged", &[("title", &t), ("task", &id), ("branch", &self.store.get().branch.unwrap_or_default())]));
                        self.finish_merged(&task, sched);
                        remove(&run.dir);
                        repo.delete_branch(branch);
                    }
                    MergeResult::Conflict { files } => {
                        let origin = task.origin.clone().unwrap_or_else(|| id.clone());
                        let rounds = self.store.get().conflict_rounds.get(&origin).copied().unwrap_or(0);
                        self.event(agent, tf("orchestra.event_conflict", &[("title", &t), ("task", &id), ("files", &files.join(", "))]));
                        if rounds >= MAX_CONFLICT_ROUNDS {
                            remove(&run.dir);
                            self.store.task(&id, |x| x.branch = Some(branch.clone()));
                            self.fail_task(&task, sched, &format!("merge conflict in {} that could not be resolved; the work is on branch {branch}", files.join(", ")));
                            return;
                        }
                        let fix_id = format!("fix-{origin}-{}", rounds + 1);
                        let from = self.store.get().branch.unwrap_or_default();
                        match repo.prepare_conflict_fix(&self.env.job_id, &fix_id, &from, branch) {
                            Ok((dir, fbranch, cfiles)) => {
                                remove(&run.dir);
                                // keep the task's commits reachable for the fixer's merge, then drop its own branch afterwards
                                let wave = self.store.get().tasks.iter().map(|x| x.wave).max().unwrap_or(0) + 1;
                                let extra = format!(
                                    "MERGE CONFLICT: the work of task {origin} (\"{}\") was merged into the result of the other tasks and conflicts in: {}. This folder holds that merge, unfinished, with conflict markers. Open every conflicting file, combine both sides so that both tasks' intent survives, remove all conflict markers, and make sure the project still builds. Do not run git commit or git merge; Dawnrun finishes the merge.",
                                    task.title,
                                    cfiles.join(", ")
                                );
                                let fix = TaskState {
                                    id: fix_id.clone(),
                                    title: format!("Resolve the merge conflict of {origin}"),
                                    capability: Some(Capability::Lead),
                                    files: cfiles.clone(),
                                    kind: TaskKind::Conflict,
                                    wave,
                                    prompt: format!("Resolve the merge conflict between the work of task {origin} and the rest, in: {}.", cfiles.join(", ")),
                                    extra,
                                    origin: Some(origin.clone()),
                                    branch: Some(fbranch.clone()),
                                    ..TaskState::default()
                                };
                                self.store.update(|s| {
                                    *s.conflict_rounds.entry(origin.clone()).or_insert(0) += 1;
                                    s.tasks.push(fix);
                                });
                                sched.add(Node::new(&fix_id, &[], &[]));
                                sched.redirect_dependents(&id, &fix_id);
                                fixes.insert(fix_id.clone(), (dir, fbranch, cfiles));
                                force_lead.insert(fix_id.clone());
                                // the original is finished as far as the scheduler goes: the fix carries its merge
                                self.store.task(&id, |x| {
                                    x.status = TaskStatus::Done;
                                    x.finished = Some(crate::manifest::now_string());
                                    x.reason = Some(tf("orchestra.reason_conflict", &[("fix", &fix_id)]));
                                });
                                sched.finish(&id, true);
                                if task.kind == TaskKind::Conflict {
                                    // an earlier fix that conflicts again hands over to the next one
                                    self.store.task(&id, |x| x.merged = false);
                                }
                            }
                            Err(e) => {
                                remove(&run.dir);
                                self.fail_task(&task, sched, &format!("git: {e}"));
                            }
                        }
                    }
                    MergeResult::Failed(e) => {
                        remove(&run.dir);
                        self.fail_task(&task, sched, &format!("git merge failed: {e}"));
                    }
                }
            }
        }
    }

    /// A task's work is on the integration branch.
    fn finish_merged(&self, task: &TaskState, sched: &mut Scheduler) {
        self.store.update(|s| {
            let now = crate::manifest::now_string();
            if let Some(x) = s.tasks.iter_mut().find(|x| x.id == task.id) {
                x.status = TaskStatus::Done;
                x.merged = true;
                x.partial = false;
                x.finished = Some(now.clone());
                x.reason = None;
            }
            // a fix lands: the task it fixes is merged too
            if let Some(o) = &task.origin {
                if let Some(x) = s.tasks.iter_mut().find(|x| &x.id == o) {
                    x.merged = true;
                    x.status = TaskStatus::Done;
                    x.reason = None;
                }
            }
        });
        sched.finish(&task.id, true);
    }

    fn fail_task(&self, task: &TaskState, sched: &mut Scheduler, why: &str) {
        let skipped = sched.finish(&task.id, false);
        self.store.update(|s| {
            let now = crate::manifest::now_string();
            for x in &mut s.tasks {
                if x.id == task.id {
                    x.status = TaskStatus::Failed;
                    x.finished = Some(now.clone());
                    x.summary = cut(why, 2000);
                } else if skipped.contains(&x.id) {
                    x.status = TaskStatus::Skipped;
                }
                // the task a failed fix was meant to merge fails with it
                if task.origin.as_deref() == Some(x.id.as_str()) {
                    x.status = TaskStatus::Failed;
                    x.merged = false;
                    x.reason = Some(cut(why, 300));
                }
            }
        });
    }

    // ------------------------------------------------------------ verification

    /// Tests and review, with up to two repair rounds. Ok(verdict) when it ends normally.
    fn verify(self: &Arc<Self>) -> Result<Verdict, RunResult> {
        let mut verdict = Verdict::default();
        loop {
            self.store.update(|s| s.phase = Phase::Verifying);
            let round = self.store.get().repair_rounds;
            let mut issues: Vec<Issue> = Vec::new();
            verdict.tests_ok = true;
            verdict.review_issues.clear();
            if self.store.get().tasks.iter().all(|t| t.status != TaskStatus::Done) {
                // nothing was done: nothing to verify
                return Ok(verdict);
            }
            if let Some(cmd) = self.test_command() {
                let (ok, out) = run_shell(&cmd, &self.result_dir(), &self.qp().stop_now, Duration::from_secs(20 * 60));
                if self.stop() {
                    return Err(stopped());
                }
                self.store.update(|s| s.test = Some(TestState { command: cmd.clone(), ok, round, output: tail(&out, 4000) }));
                self.event(self.lead().agent, tf("orchestra.event_test", &[("title", self.title()), ("result", &tf(if ok { "orchestra.test_pass" } else { "orchestra.test_fail" }, &[]))]));
                if !ok {
                    verdict.tests_ok = false;
                    issues.push(Issue {
                        title: "Make the failing test command pass".into(),
                        prompt: format!(
                            "The command `{cmd}` fails on the combined result of the team's work. Find the cause and fix it (fix the code; change the test only if the test itself is wrong). Its output (end):\n{}",
                            tail(&out, 4000)
                        ),
                        capability: Capability::Backend,
                    });
                }
            }
            if issues.is_empty() {
                match self.review(round + 1)? {
                    Some(r) => {
                        verdict.review_issues = r.issues.iter().map(|i| i.title.clone()).collect();
                        issues = r.issues;
                    }
                    None => verdict.review_skipped = true,
                }
            }
            if issues.is_empty() {
                return Ok(verdict);
            }
            if round >= MAX_REPAIR_ROUNDS {
                return Ok(verdict);
            }
            // a repair wave
            let round = round + 1;
            self.store.update(|s| {
                s.repair_rounds = round;
                let wave = s.tasks.iter().map(|t| t.wave).max().unwrap_or(0) + 1;
                for (i, is) in issues.iter().enumerate() {
                    s.tasks.push(TaskState {
                        id: format!("r{round}-{}", i + 1),
                        title: is.title.clone(),
                        capability: Some(is.capability),
                        kind: TaskKind::Repair,
                        wave,
                        prompt: is.prompt.clone(),
                        ..TaskState::default()
                    });
                }
                s.phase = Phase::Running;
            });
            self.run_tasks()?;
        }
    }

    /// The reviewer's verdict; None when no reviewer could be run (or its answer was unusable).
    fn review(&self, round: u32) -> Result<Option<plan::Review>, RunResult> {
        let (av, models, profiles) = self.avail();
        let st = self.store.get();
        // the agent that did most of the writing is the one to avoid
        let mut count: BTreeMap<&str, usize> = BTreeMap::new();
        for t in st.tasks.iter().filter(|t| t.status == TaskStatus::Done && !is_read_only(t.capability)) {
            if let Some(a) = &t.agent {
                *count.entry(a.as_str()).or_insert(0) += 1;
            }
        }
        let avoid = count.iter().max_by_key(|(_, n)| **n).and_then(|(a, _)| Agent::parse(a)).unwrap_or(self.lead().agent);
        // a reviewer that cannot run or gives no usable answer: once more on another agent, then record the skip
        let mut av = av;
        let mut last: Option<Pick> = None;
        for _ in 0..2 {
            let Some(reviewer) = route_excluding(&profiles, Capability::Review, &av, &models, avoid) else { break };
            match self.review_with(&reviewer, &st, round)? {
                Some(rv) => return Ok(Some(rv)),
                None => {
                    av = av.without(reviewer.agent);
                    last = Some(reviewer);
                }
            }
        }
        self.store.update(|s| s.review = Some(ReviewState { round, reviewer: last.clone(), ok: false, issues: Vec::new(), skipped: true }));
        self.event(last.as_ref().map_or(self.lead().agent, |p| p.agent), tf("orchestra.event_review_skipped", &[("title", self.title())]));
        Ok(None)
    }

    /// One reviewer's verdict (two tries for a usable answer); None when it could not run or answer usably.
    fn review_with(&self, reviewer: &Pick, st: &OrchestraState, round: u32) -> Result<Option<plan::Review>, RunResult> {
        let reviewer = reviewer.clone();
        let summary: String = st
            .tasks
            .iter()
            .map(|t| format!("- {} ({}): {}", t.id, t.title, cut(&t.summary, 300)))
            .collect::<Vec<_>>()
            .join("\n");
        let diff = self.change_text();
        let dir = self.result_dir();
        let first = plan::review_prompt(&self.env.goal, &summary, &diff, round);
        self.event(reviewer.agent, tf("orchestra.event_reviewing", &[("title", self.title()), ("who", &who(&reviewer))]));
        let mut prompt = first.clone();
        let mut thread = None;
        for attempt in 0..2 {
            let r = self.agent_run(&reviewer, &dir, prompt.clone(), "review", thread.clone());
            match classify(&r) {
                Class::Stopped => return Err(stopped()),
                Class::Done => {}
                _ => return Ok(None),
            }
            match plan::parse_review(&r.last_message) {
                Ok(rv) => {
                    let n = rv.issues.len();
                    self.store.update(|s| s.review = Some(ReviewState { round, reviewer: Some(reviewer.clone()), ok: rv.ok, issues: rv.issues.iter().map(|i| i.title.clone()).collect(), skipped: false }));
                    let result = if rv.ok { tf("orchestra.review_ok", &[]) } else { tf("orchestra.review_issues", &[("n", &n.to_string())]) };
                    self.event(reviewer.agent, tf("orchestra.event_review", &[("title", self.title()), ("who", &who(&reviewer)), ("result", &result)]));
                    return Ok(Some(rv));
                }
                Err(e) if attempt == 0 => {
                    thread = r.thread.clone();
                    let again = format!("{} · REPAIR. Your answer could not be used: {e}. Answer again with ONLY the JSON object.", plan::MARK_REVIEW);
                    prompt = if thread.is_some() { again } else { format!("{first}\n\n{again}") };
                }
                Err(_) => return Ok(None),
            }
        }
        Ok(None)
    }

    /// What changed, for the reviewer: the diff of the integration branch, or the files of the shared folder.
    fn change_text(&self) -> String {
        let st = self.store.get();
        if let (Some(r), Some(i), Some(base)) = (&self.repo, &self.integ, &st.base) {
            let (stat, diff) = r.diff(i, base, 60_000);
            return format!("{stat}\n\n{diff}");
        }
        let after = snapshot::take(&self.env.cwd, &self.env.job_id, snapshot::Kind::After, &self.env.title).ok().flatten();
        match (st.base_snapshot, after) {
            (Some(b), Some(a)) => {
                let list: Vec<String> = snapshot::changes(&self.env.cwd, &b, &a.commit).into_iter().map(|c| format!("{} {}", c.status, c.path)).collect();
                format!("Changed files (A added, M modified, D deleted):\n{}", list.join("\n"))
            }
            _ => "(no change list available: read the files the tasks name)".into(),
        }
    }

    // ------------------------------------------------------------ the end

    fn finish(&self, v: Verdict) -> Result<RunResult, RunResult> {
        let st = self.store.get();
        let done = st.tasks.iter().filter(|t| t.status == TaskStatus::Done).count();
        let bad: Vec<&TaskState> = st.tasks.iter().filter(|t| matches!(t.status, TaskStatus::Failed | TaskStatus::Skipped)).collect();
        let total = st.tasks.len();
        let place = match &st.branch {
            Some(b) => tf("orchestra.where_branch", &[("branch", b)]),
            None => tf("orchestra.where_folder", &[]),
        };
        let mut lines = vec![];
        for t in &st.tasks {
            let mark = match t.status {
                TaskStatus::Done => "✓",
                TaskStatus::Failed => "✗",
                _ => "–",
            };
            lines.push(format!("{mark} {} {}{}", t.id, t.title, t.agent.as_deref().map(|a| format!(" ({a})")).unwrap_or_default()));
        }
        let ok = bad.is_empty() && v.tests_ok;
        let mut text = if ok {
            tf("orchestra.result_done", &[("done", &done.to_string()), ("total", &total.to_string()), ("where", &place)])
        } else if !v.tests_ok {
            tf("orchestra.result_tests_failed", &[("where", &place)])
        } else {
            tf("orchestra.result_some_failed", &[("failed", &bad.len().to_string()), ("total", &total.to_string()), ("where", &place)])
        };
        if !v.review_issues.is_empty() {
            text.push(' ');
            text.push_str(&tf("orchestra.result_open_issues", &[("issues", &v.review_issues.join("; "))]));
        }
        self.store.update(|s| {
            s.phase = if ok { Phase::Done } else { Phase::Failed };
            s.summary = format!("{text}\n{}", lines.join("\n"));
            s.finished = Some(crate::manifest::now_string());
            if !ok {
                s.error = Some(text.clone());
            }
        });
        Ok(if ok { result(Exit::Done, text, "done") } else { failed(text) })
    }
}

fn gitiso_branch(core: &Core) -> String {
    core.store.get().branch.unwrap_or_default()
}

#[derive(Default)]
struct Verdict {
    tests_ok: bool,
    review_issues: Vec<String>,
    review_skipped: bool,
}

fn tail(s: &str, n: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    if c.len() <= n { s.to_string() } else { format!("…{}", c[c.len() - n..].iter().collect::<String>()) }
}

/// Runs a shell command in `dir`; (passed, its output). A stop file or the timeout kills it.
pub fn run_shell(cmd: &str, dir: &Path, stop: &Path, timeout: Duration) -> (bool, String) {
    use std::process::{Command, Stdio};
    let out_file = std::env::temp_dir().join(format!("dawnrun-test-{}-{}.log", std::process::id(), Instant::now().elapsed().as_nanos() ^ rand_tag()));
    let Ok(f) = std::fs::File::create(&out_file) else { return (false, "cannot create the output file".into()) };
    let Ok(f2) = f.try_clone() else { return (false, "cannot create the output file".into()) };
    let mut c = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/D", "/C", cmd]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", cmd]);
        c
    };
    c.current_dir(dir).stdin(Stdio::null()).stdout(f).stderr(f2);
    agents::no_window(&mut c);
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            let _ = std::fs::remove_file(&out_file);
            return (false, format!("cannot start the command: {e}"));
        }
    };
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s.success(),
            Ok(None) => {}
            Err(_) => break false,
        }
        if stop.exists() || start.elapsed() > timeout {
            kill_tree(&mut child);
            let _ = child.wait();
            break false;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let text = String::from_utf8_lossy(&std::fs::read(&out_file).unwrap_or_default()).into_owned();
    let _ = std::fs::remove_file(&out_file);
    (ok, text)
}

fn rand_tag() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

fn kill_tree(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &child.id().to_string()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        agents::no_window(&mut c);
        let _ = c.status();
    }
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_runs_and_reports() {
        let tmp = tempfile::tempdir().unwrap();
        let stop = tmp.path().join("STOP");
        let (ok, out) = run_shell("echo hello", tmp.path(), &stop, Duration::from_secs(30));
        assert!(ok && out.contains("hello"), "{out}");
        let (ok, _) = run_shell("exit 3", tmp.path(), &stop, Duration::from_secs(30));
        assert!(!ok);
        let (ok, _) = run_shell("definitely-not-a-command-xyz", tmp.path(), &stop, Duration::from_secs(30));
        assert!(!ok);
    }

    #[test]
    fn classify_results() {
        let r = |exit, text: &str, why: &str| RunResult { exit, thread: None, last_message: text.into(), why: why.into(), resets_at: None };
        assert_eq!(classify(&r(Exit::Done, "ok", "")), Class::Done);
        assert_eq!(classify(&r(Exit::Done, "❌ BLOCKED: x", "")), Class::Blocked);
        // "❌" alone is not a block: a worker that reports "no blockers" is done
        assert_eq!(classify(&r(Exit::Done, "❌ No blocker. All 4 tests pass.", "")), Class::Done);
        assert_eq!(classify(&r(Exit::Done, "❌ blocked - the API key is missing", "")), Class::Blocked);
        // the block can come after a first paragraph; a tool's quota error makes it a quota stop
        assert_eq!(classify(&r(Exit::Done, "I started the images.

❌ BLOCKED: the build needs a key.", "")), Class::Blocked);
        assert_eq!(classify(&r(Exit::Done, "Launched the images.
❌ BLOCKED: Image generation quota is exhausted (RESOURCE_EXHAUSTED, HTTP 429).", "")), Class::Quota);
        assert_eq!(classify(&r(Exit::QuotaLimit, "", "")), Class::Quota);
        assert_eq!(classify(&r(Exit::BadArgs, "", "missing")), Class::Unavailable);
        assert_eq!(classify(&r(Exit::Failed, "", "")), Class::Failed);
    }
}

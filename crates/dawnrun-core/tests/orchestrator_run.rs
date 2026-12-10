//! The orchestrator's run loop with scripted agents (a closure plays every agent; no node, no real agent).
//! Git tests use a temporary repository and skip when git is missing.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dawnrun_core::agents::{Exit, Launcher, RunResult, RunSpec};
use dawnrun_core::capabilities::{Availability, ModelLists};
use dawnrun_core::orchestrator::run::Env;
use dawnrun_core::orchestrator::state::{read_state, Phase, TaskKind};
use dawnrun_core::orchestrator::{self, Isolation, Lead, Orchestra, Worker, Workers};
use dawnrun_core::paths::QueuePaths;
use dawnrun_core::queue::Agent;
use dawnrun_core::capabilities::Pick;

fn have_git() -> bool {
    let ok = Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("SKIP: git not found");
    }
    ok
}

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn lists() -> ModelLists {
    ModelLists {
        codex: vec!["gpt-6.2-sol".into(), "gpt-6.2-terra".into(), "gpt-6.2-luna".into()],
        claude: vec!["opus".into(), "sonnet".into(), "haiku".into()],
        antigravity: vec!["gemini-4-neon".into(), "gemini-4-carbon".into(), "gemini-4-hydrogen".into()],
    }
}

fn ok(text: &str) -> RunResult {
    RunResult { exit: Exit::Done, thread: Some("th".into()), last_message: text.into(), why: String::new(), resets_at: None }
}

fn exit(e: Exit) -> RunResult {
    RunResult { exit: e, thread: None, last_message: String::new(), why: String::new(), resets_at: None }
}

/// Plan JSON: (id, capability, dependsOn); every task owns `<id>.txt`.
fn plan(tasks: &[(&str, &str, &[&str])]) -> String {
    let t: Vec<String> = tasks
        .iter()
        .map(|(id, cap, deps)| {
            let deps = deps.iter().map(|d| format!("\"{d}\"")).collect::<Vec<_>>().join(",");
            format!(r#"{{"id":"{id}","title":"Task {id}","prompt":"make {id}","capability":"{cap}","dependsOn":[{deps}],"files":["{id}.txt"],"size":"s"}}"#)
        })
        .collect();
    format!(r#"{{"tasks":[{}]}}"#, t.join(","))
}

type Writer = Arc<dyn Fn(&Path) + Send + Sync>;

#[derive(Default)]
struct Script {
    plans: Mutex<VecDeque<String>>,
    reviews: Mutex<VecDeque<String>>,
    /// What each task does in its folder.
    writers: Mutex<BTreeMap<String, Writer>>,
    /// (task id, agent) pairs that hit a usage limit.
    quota: Mutex<Vec<(String, Agent)>>,
    failing: Mutex<BTreeSet<String>>,
    /// Seen runs: (agent, kind, task id).
    calls: Mutex<Vec<(Agent, String, String)>>,
    active: AtomicUsize,
    peak: AtomicUsize,
    task_ms: u64,
    /// Tasks wait until this many run side by side (at most 10 s), so a slow machine cannot change the peak.
    meet: usize,
}

impl Script {
    fn new(plans: &[String]) -> Script {
        Script { plans: Mutex::new(plans.iter().cloned().collect()), ..Script::default() }
    }

    fn write(&self, id: &str, f: impl Fn(&Path) + Send + Sync + 'static) {
        self.writers.lock().unwrap().insert(id.into(), Arc::new(f));
    }

    fn next(q: &Mutex<VecDeque<String>>) -> String {
        let mut q = q.lock().unwrap();
        if q.len() > 1 { q.pop_front().unwrap() } else { q.front().cloned().unwrap_or_default() }
    }

    fn respond(&self, agent: Agent, spec: &RunSpec) -> RunResult {
        let p = &spec.prompt;
        let mut calls = self.calls.lock().unwrap();
        if p.contains("DAWNRUN ORCHESTRATOR · PLAN · REPAIR") {
            calls.push((agent, "repair".into(), String::new()));
            return ok(&Script::next(&self.plans));
        }
        if p.contains("DAWNRUN ORCHESTRATOR · PLAN") {
            calls.push((agent, "plan".into(), String::new()));
            return ok(&Script::next(&self.plans));
        }
        if p.contains("DAWNRUN ORCHESTRATOR · REVIEW") {
            calls.push((agent, "review".into(), String::new()));
            let r = Script::next(&self.reviews);
            return ok(if r.is_empty() { r#"{"ok":true,"issues":[]}"# } else { &r });
        }
        let id = p.split("DAWNRUN ORCHESTRATOR · TASK ").nth(1).and_then(|r| r.split_whitespace().next()).unwrap_or("?").to_string();
        calls.push((agent, "task".into(), id.clone()));
        drop(calls);
        if self.quota.lock().unwrap().contains(&(id.clone(), agent)) {
            return exit(Exit::QuotaLimit);
        }
        let n = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(n, Ordering::SeqCst);
        for _ in 0..1000 {
            if self.peak.load(Ordering::SeqCst) >= self.meet {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if self.task_ms > 0 {
            std::thread::sleep(Duration::from_millis(self.task_ms));
        }
        let writer = self.writers.lock().unwrap().get(&id).cloned();
        if let Some(w) = writer {
            w(&spec.cwd);
        } else if !p.contains("READ-ONLY") {
            std::fs::write(spec.cwd.join(format!("{id}.txt")), format!("made by {id}\n")).unwrap();
        }
        self.active.fetch_sub(1, Ordering::SeqCst);
        if self.failing.lock().unwrap().contains(&id) {
            return ok("❌ BLOCKED: cannot");
        }
        ok(&format!("did {id}"))
    }

    fn seen(&self, kind: &str) -> Vec<(Agent, String)> {
        self.calls.lock().unwrap().iter().filter(|c| c.1 == kind).map(|c| (c.0, c.2.clone())).collect()
    }
}

struct Fx {
    _tmp: tempfile::TempDir,
    qp: QueuePaths,
    cwd: PathBuf,
}

fn fx() -> Fx {
    dawnrun_core::i18n::set("en");
    let tmp = tempfile::tempdir().unwrap();
    let qp = QueuePaths::new(tmp.path().join("q"));
    qp.init().unwrap();
    let cwd = tmp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    Fx { qp, cwd, _tmp: tmp }
}

/// A repository with a.txt (three lines) and check.mjs (passes when ok.txt exists).
fn git_fx() -> Option<Fx> {
    if !have_git() {
        return None;
    }
    let f = fx();
    for a in [&["init", "-q"][..], &["config", "user.email", "t@example.com"], &["config", "user.name", "T"], &["config", "commit.gpgsign", "false"], &["config", "core.autocrlf", "false"]] {
        git(&f.cwd, a);
    }
    std::fs::write(f.cwd.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(f.cwd.join("check.mjs"), "import fs from 'node:fs'; process.exit(fs.existsSync('ok.txt') ? 0 : 1);\n").unwrap();
    git(&f.cwd, &["add", "-A"]);
    git(&f.cwd, &["commit", "-q", "-m", "init"]);
    Some(f)
}

fn env(f: &Fx, config: Orchestra, script: &Arc<Script>, av: Availability) -> Env {
    let s = script.clone();
    Env {
        qp: f.qp.clone(),
        job_id: "job1".into(),
        title: "The job".into(),
        goal: "Build the thing".into(),
        cwd: f.cwd.clone(),
        config,
        launcher: Arc::new(|_| Some(Launcher::exe("never-started"))),
        run: Arc::new(move |a, spec| s.respond(a, spec)),
        availability: Arc::new(move || av.clone()),
        models: Arc::new(lists),
        resume: false,
        poll: Duration::from_millis(20),
        codex_free: Arc::new(|| false),
    }
}

fn claude_lead() -> Lead {
    Lead::Pick(Pick::new(Agent::Claude, Some("opus"), None))
}

#[test]
fn image_tasks_skip_codex_on_the_free_plan() {
    let f = fx();
    let script = Arc::new(Script::new(&[plan(&[("pic", "images", &[]), ("code", "frontend", &[])])]));
    let mut e = env(&f, Orchestra { lead: claude_lead(), ..Orchestra::default() }, &script, Availability::all_usable());
    e.codex_free = Arc::new(|| true);
    let r = orchestrator::run_job(e);
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    let by = |id: &str| script.seen("task").into_iter().find(|c| c.1 == id).unwrap().0;
    // Images would go to Codex first; on the Free plan they go to the next pick (Antigravity)
    assert_eq!(by("pic"), Agent::Antigravity);
    // other work still uses Codex
    assert_eq!(by("code"), Agent::Codex);
}

#[test]
fn an_antigravity_image_quota_error_moves_all_image_tasks_away() {
    let f = fx();
    let script = Arc::new(Script::new(&[plan(&[("p1", "images", &[]), ("p2", "images", &["p1"])])]));
    // Codex is not available, so images start on Antigravity, whose separate image quota is gone
    script.quota.lock().unwrap().push(("p1".into(), Agent::Antigravity));
    let av = Availability::all_usable().without(Agent::Codex);
    let r = orchestrator::run_job(env(&f, Orchestra { lead: claude_lead(), ..Orchestra::default() }, &script, av));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    let seen: Vec<(Agent, String)> = script.seen("task");
    assert_eq!(seen, [(Agent::Antigravity, "p1".to_string()), (Agent::Claude, "p1".to_string()), (Agent::Claude, "p2".to_string())]);
}

fn files_on(cwd: &Path, branch: &str) -> Vec<String> {
    git(cwd, &["ls-tree", "-r", "--name-only", branch]).lines().map(str::to_string).collect()
}

#[test]
fn isolated_tasks_end_up_merged_on_the_job_branch() {
    let Some(f) = git_fx() else { return };
    let head = git(&f.cwd, &["rev-parse", "HEAD"]);
    let script = Arc::new(Script::new(&[plan(&[("t1", "frontend", &[]), ("t2", "backend", &[]), ("t3", "docs", &["t1", "t2"])])]));
    let cfg = Orchestra { lead: claude_lead(), ..Orchestra::default() };
    let r = orchestrator::run_job(env(&f, cfg, &script, Availability::all_usable()));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert!(!r.last_message.starts_with('❌'), "{}", r.last_message);
    let files = files_on(&f.cwd, "dawnrun/job1");
    for x in ["t1.txt", "t2.txt", "t3.txt", "a.txt"] {
        assert!(files.contains(&x.to_string()), "{files:?}");
    }
    // the user's folder, branch and worktrees are untouched / cleaned
    assert_eq!(git(&f.cwd, &["rev-parse", "HEAD"]), head);
    assert!(!f.cwd.join("t1.txt").exists());
    assert!(!f.cwd.join(".dawnrun-worktrees").exists());
    assert!(git(&f.cwd, &["branch", "--list", "dawnrun-task/*"]).is_empty());
    assert_eq!(git(&f.cwd, &["status", "--porcelain", "--untracked-files=no"]), "");
    let st = read_state(&f.qp, "job1").unwrap();
    assert_eq!((st.phase, st.isolation.as_str(), st.branch.as_deref()), (Phase::Done, "git", Some("dawnrun/job1")));
    assert!(st.tasks.iter().all(|t| t.merged) && st.tasks.len() == 3);
    // waves: t1 and t2 first, t3 after them
    let w: Vec<u32> = st.tasks.iter().map(|t| t.wave).collect();
    assert_eq!(w, [0, 0, 1]);
    // t3 got the summaries of the tasks it builds on, so it ran after both
    assert_eq!(script.seen("task").len(), 3);
    // a reviewer ran, and not on the agent that wrote most
    assert_eq!(script.seen("review").len(), 1);
}

#[test]
fn conflicting_edits_get_a_fix_task_for_the_lead() {
    let Some(f) = git_fx() else { return };
    let script = Arc::new(Script::new(&[plan(&[("t1", "backend", &[]), ("t2", "backend", &[])])]));
    // t1 is slower, so t2 is merged first and t1 is the one that conflicts
    script.write("t1", |d| {
        std::thread::sleep(Duration::from_millis(400));
        std::fs::write(d.join("a.txt"), "one\nTWO FROM T1\nthree\n").unwrap()
    });
    script.write("t2", |d| std::fs::write(d.join("a.txt"), "one\nTWO FROM T2\nthree\n").unwrap());
    // the fixer resolves the markers
    script.write("fix-t1-1", |d| std::fs::write(d.join("a.txt"), "one\nTWO FROM BOTH\nthree\n").unwrap());
    let cfg = Orchestra {
        lead: claude_lead(),
        workers: Workers::List(vec![Worker { pick: Pick::new(Agent::Claude, Some("sonnet"), None), count: 2, capability: None }]),
        ..Orchestra::default()
    };
    let r = orchestrator::run_job(env(&f, cfg, &script, Availability::all_usable()));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert!(!r.last_message.starts_with('❌'), "{}", r.last_message);
    let text = git(&f.cwd, &["show", "dawnrun/job1:a.txt"]).replace("\r\n", "\n");
    assert_eq!(text, "one\nTWO FROM BOTH\nthree");
    let st = read_state(&f.qp, "job1").unwrap();
    let fix = st.tasks.iter().find(|t| t.kind == TaskKind::Conflict).expect("a conflict fix task");
    assert_eq!((fix.id.as_str(), fix.origin.as_deref(), fix.merged), ("fix-t1-1", Some("t1"), true));
    assert_eq!(st.conflict_rounds.get("t1"), Some(&1));
    // the fix ran on the lead's pick (Claude opus), not on the worker entry
    assert_eq!(fix.model.as_deref(), Some("opus"));
    assert!(st.tasks.iter().find(|t| t.id == "t1").unwrap().merged);
}

#[test]
fn an_unresolved_conflict_fails_after_two_rounds_and_keeps_the_branch() {
    let Some(f) = git_fx() else { return };
    let script = Arc::new(Script::new(&[plan(&[("t1", "backend", &[]), ("t2", "backend", &[]), ("t3", "docs", &["t2"])])]));
    script.write("t1", |d| std::fs::write(d.join("a.txt"), "one\nA\nthree\n").unwrap());
    script.write("t2", |d| {
        std::thread::sleep(Duration::from_millis(400));
        std::fs::write(d.join("a.txt"), "one\nB\nthree\n").unwrap()
    });
    // the fixers leave the conflict markers in
    script.write("fix-t2-1", |_| {});
    script.write("fix-t2-2", |_| {});
    let cfg = Orchestra {
        lead: claude_lead(),
        workers: Workers::List(vec![Worker { pick: Pick::new(Agent::Claude, Some("sonnet"), None), count: 2, capability: None }]),
        ..Orchestra::default()
    };
    let r = orchestrator::run_job(env(&f, cfg, &script, Availability::all_usable()));
    assert!(r.last_message.starts_with('❌'), "{}", r.last_message);
    let st = read_state(&f.qp, "job1").unwrap();
    assert_eq!(st.phase, Phase::Failed);
    let t2 = st.tasks.iter().find(|t| t.id == "t2").unwrap();
    assert_eq!(t2.status, dawnrun_core::orchestrator::schedule::TaskStatus::Failed);
    // t3 depends on t2 and was skipped
    assert_eq!(st.tasks.iter().find(|t| t.id == "t3").unwrap().status, dawnrun_core::orchestrator::schedule::TaskStatus::Skipped);
    assert!(st.tasks.iter().filter(|t| t.kind == TaskKind::Conflict).count() <= 2);
    // t1's work is on the job branch
    assert!(git(&f.cwd, &["show", "dawnrun/job1:a.txt"]).contains('A'));
}

#[test]
fn a_plain_folder_works_shared_with_file_ownership() {
    let f = fx();
    let script = Arc::new(Script::new(&[plan(&[("t1", "backend", &[]), ("t2", "frontend", &[])])]));
    let cfg = Orchestra { lead: claude_lead(), ..Orchestra::default() };
    let r = orchestrator::run_job(env(&f, cfg, &script, Availability::all_usable()));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert!(f.cwd.join("t1.txt").exists() && f.cwd.join("t2.txt").exists());
    let st = read_state(&f.qp, "job1").unwrap();
    assert_eq!((st.isolation.as_str(), st.branch), ("shared", None));
    // isolation: shared on a git repository too
    let Some(g) = git_fx() else { return };
    let s2 = Arc::new(Script::new(&[plan(&[("t1", "backend", &[])])]));
    let cfg = Orchestra { lead: claude_lead(), isolation: Isolation::Shared, ..Orchestra::default() };
    let r = orchestrator::run_job(env(&g, cfg, &s2, Availability::all_usable()));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert!(g.cwd.join("t1.txt").exists());
    assert!(git(&g.cwd, &["branch", "--list", "dawnrun/*"]).is_empty());
}

#[test]
fn an_invalid_plan_is_repaired_once_then_the_job_fails() {
    let f = fx();
    let cyc = plan(&[("a", "backend", &["b"]), ("b", "backend", &["a"])]);
    let good = plan(&[("a", "backend", &[])]);
    let script = Arc::new(Script::new(&[cyc.clone(), good]));
    let cfg = Orchestra { lead: claude_lead(), ..Orchestra::default() };
    let r = orchestrator::run_job(env(&f, cfg.clone(), &script, Availability::all_usable()));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert_eq!(script.seen("plan").len(), 1);
    assert_eq!(script.seen("repair").len(), 1);
    // always invalid
    let f2 = fx();
    let script = Arc::new(Script::new(&[cyc]));
    let r = orchestrator::run_job(env(&f2, cfg, &script, Availability::all_usable()));
    assert!(r.last_message.starts_with('❌') && r.last_message.contains("cycle"), "{}", r.last_message);
    assert!(script.seen("task").is_empty());
    // the plan is saved for the window
    assert!(read_state(&f.qp, "job1").unwrap().plan.is_some());
    assert!(dawnrun_core::orchestrator::state::read_plan(&f.qp, "job1").is_some());
}

#[test]
fn the_plan_waits_for_approval_and_can_be_rejected() {
    let f = fx();
    let script = Arc::new(Script::new(&[plan(&[("a", "backend", &[])])]));
    let cfg = Orchestra { lead: claude_lead(), approve_plan: true, ..Orchestra::default() };
    let e = env(&f, cfg.clone(), &script, Availability::all_usable());
    let h = std::thread::spawn(move || orchestrator::run_job(e));
    let qp = f.qp.clone();
    let wait = |phase: Phase| {
        for _ in 0..300 {
            if read_state(&qp, "job1").is_some_and(|s| s.phase == phase) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("never reached {phase:?}");
    };
    wait(Phase::AwaitingApproval);
    assert!(script.seen("task").is_empty(), "nothing runs before the approval");
    // an edited plan replaces the lead's: two tasks
    let edited = dawnrun_core::orchestrator::plan::parse_plan(&plan(&[("x", "docs", &[]), ("y", "docs", &["x"])])).unwrap();
    orchestrator::approve_plan(&f.qp, "job1", Some(edited)).unwrap();
    let r = h.join().unwrap();
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert_eq!(script.seen("task").iter().map(|c| c.1.clone()).collect::<Vec<_>>(), ["x", "y"]);
    // an invalid edit is refused up front
    assert!(orchestrator::approve_plan(&f.qp, "job1", Some(dawnrun_core::orchestrator::plan::Plan::default())).is_err());

    // rejected
    let f = fx();
    let script = Arc::new(Script::new(&[plan(&[("a", "backend", &[])])]));
    let e = env(&f, cfg, &script, Availability::all_usable());
    let h = std::thread::spawn(move || orchestrator::run_job(e));
    for _ in 0..300 {
        if read_state(&f.qp, "job1").is_some_and(|s| s.phase == Phase::AwaitingApproval) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    orchestrator::reject_plan(&f.qp, "job1", Some("too big")).unwrap();
    let r = h.join().unwrap();
    assert!(r.last_message.starts_with('❌') && r.last_message.contains("too big"), "{}", r.last_message);
    assert_eq!(read_state(&f.qp, "job1").unwrap().phase, Phase::Rejected);
    assert!(script.seen("task").is_empty());
}

#[test]
fn a_swarm_never_runs_more_tasks_than_its_count() {
    let f = fx();
    let ids = ["a", "b", "c", "d", "e", "f"];
    let tasks: Vec<(&str, &str, &[&str])> = ids.iter().map(|i| (*i, "backend", &[][..])).collect();
    let mut s = Script::new(&[plan(&tasks)]);
    s.task_ms = 120;
    let script = Arc::new(s);
    let cfg = Orchestra {
        lead: Lead::Pick(Pick::new(Agent::Codex, None, None)),
        workers: Workers::List(vec![Worker { pick: Pick::new(Agent::Codex, Some("terra"), None), count: 3, capability: None }]),
        ..Orchestra::default()
    };
    let r = orchestrator::run_job(env(&f, cfg, &script, Availability::all_usable()));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert_eq!(script.peak.load(Ordering::SeqCst), 3);
    let st = read_state(&f.qp, "job1").unwrap();
    assert!(st.tasks.iter().all(|t| t.model.as_deref() == Some("gpt-6.2-terra")));
}

#[test]
fn only_claude_available_every_task_runs_on_claude_models() {
    let f = fx();
    let script = Arc::new(Script::new(&[plan(&[("a", "frontend", &[]), ("b", "images", &[]), ("c", "testing", &[])])]));
    let av = Availability::all_usable().only(&[Agent::Claude]);
    let r = orchestrator::run_job(env(&f, Orchestra::default(), &script, av));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert!(script.calls.lock().unwrap().iter().all(|c| c.0 == Agent::Claude));
    let st = read_state(&f.qp, "job1").unwrap();
    assert_eq!(st.lead.unwrap().agent, Agent::Claude);
    // a task that wanted Codex says so
    let a = st.tasks.iter().find(|t| t.id == "a").unwrap();
    assert_eq!(a.substituted_from.as_ref().map(|p| p.agent), Some(Agent::Codex));
    assert!(a.reason.as_deref().is_some_and(|r| r.contains("not available")));
}

#[test]
fn nothing_usable_is_a_quota_wait_and_nothing_installed_is_a_failure() {
    let f = fx();
    let script = Arc::new(Script::new(&[plan(&[("a", "backend", &[])])]));
    let r = orchestrator::run_job(env(&f, Orchestra::default(), &script, Availability::all_usable().only(&[])));
    assert_eq!(r.exit, Exit::QuotaLimit);
    let mut e = env(&f, Orchestra::default(), &script, Availability::all_usable().only(&[]));
    e.launcher = Arc::new(|_| None);
    let r = orchestrator::run_job(e);
    assert!(r.last_message.starts_with('❌'), "{}", r.last_message);
}

#[test]
fn a_quota_hit_moves_the_task_to_another_agent() {
    let f = fx();
    let script = Arc::new(Script::new(&[plan(&[("a", "frontend", &[])])]));
    // Frontend goes to Codex Sol first; Codex is out of quota in the middle of the task
    script.quota.lock().unwrap().push(("a".into(), Agent::Codex));
    let r = orchestrator::run_job(env(&f, Orchestra { lead: claude_lead(), ..Orchestra::default() }, &script, Availability::all_usable()));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    let tasks = script.seen("task");
    assert_eq!(tasks.iter().map(|c| c.0).collect::<Vec<_>>(), [Agent::Codex, Agent::Claude]);
    assert_eq!(read_state(&f.qp, "job1").unwrap().tasks[0].agent.as_deref(), Some("claude"));
    // everyone out of quota: the job waits (QuotaLimit) with the task pending
    let f = fx();
    let script = Arc::new(Script::new(&[plan(&[("a", "frontend", &[])])]));
    for a in Agent::ALL {
        script.quota.lock().unwrap().push(("a".into(), a));
    }
    let r = orchestrator::run_job(env(&f, Orchestra { lead: claude_lead(), ..Orchestra::default() }, &script, Availability::all_usable()));
    assert_eq!(r.exit, Exit::QuotaLimit);
    let st = read_state(&f.qp, "job1").unwrap();
    assert_eq!(st.tasks[0].status, dawnrun_core::orchestrator::schedule::TaskStatus::Pending);
    // resuming runs the pending task (now with quota)
    script.quota.lock().unwrap().clear();
    let mut e = env(&f, Orchestra { lead: claude_lead(), ..Orchestra::default() }, &script, Availability::all_usable());
    e.resume = true;
    let r = orchestrator::run_job(e);
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert_eq!(script.seen("plan").len(), 1, "the plan is not made again");
}

/// A job of two tasks in a repository: "a" finishes, "b" writes half.txt and ends with `cut` until `good` runs
/// were cut short, then finds its half and finishes.
fn cut_short(cut: RunResult, cuts: usize) -> Option<(Fx, Arc<Script>, impl Fn(bool) -> RunResult)> {
    let f = git_fx()?;
    let script = Arc::new(Script::new(&[plan(&[("a", "backend", &[]), ("b", "backend", &["a"])])]));
    let left = Arc::new(AtomicUsize::new(cuts));
    let (s, l) = (script.clone(), left.clone());
    let run: orchestrator::run::RunFn = Arc::new(move |agent, spec| {
        if !spec.prompt.contains("DAWNRUN ORCHESTRATOR · TASK b") {
            return s.respond(agent, spec);
        }
        let half = spec.cwd.join("half.txt");
        assert_eq!(half.exists(), spec.prompt.contains("cut short"), "the prompt tells about the unfinished work");
        assert!(spec.cwd.join("a.txt").exists());
        if l.load(Ordering::SeqCst) > 0 {
            l.fetch_sub(1, Ordering::SeqCst);
            std::fs::write(&half, "half
").unwrap();
            return cut.clone();
        }
        std::fs::write(spec.cwd.join("rest.txt"), "rest
").unwrap();
        ok("did b")
    });
    let f2 = Fx { _tmp: tempfile::tempdir().unwrap(), qp: f.qp.clone(), cwd: f.cwd.clone() };
    let s2 = script.clone();
    let go = move |resume: bool| {
        let only_claude = Orchestra { lead: claude_lead(), workers: Workers::List(vec![Worker { pick: Pick::new(Agent::Claude, Some("opus"), None), count: 1, capability: None }]), ..Orchestra::default() };
        let mut e = env(&f2, only_claude, &s2, Availability::all_usable().only(&[Agent::Claude]));
        e.run = run.clone();
        e.resume = resume;
        orchestrator::run_job(e)
    };
    Some((f, script, go))
}

#[test]
fn unfinished_work_survives_a_quota_wait_and_a_failure() {
    let failure = RunResult { exit: Exit::Failed, thread: None, last_message: "❌ Not logged in · Please run /login".into(), why: "error".into(), resets_at: None };
    for (cut, first) in [(exit(Exit::QuotaLimit), Exit::QuotaLimit), (exit(Exit::Stopped), Exit::Stopped), (failure, Exit::Done)] {
        let Some((f, script, go)) = cut_short(cut, 1) else { return };
        let r = go(false);
        assert!(r.exit == first || r.last_message.starts_with('❌'), "{r:?}");
        let st = read_state(&f.qp, "job1").unwrap();
        assert!(st.tasks[0].merged && st.tasks[1].partial && !st.tasks[1].merged, "{:?}", st.tasks[1]);
        assert!(!f.cwd.join(".dawnrun-worktrees").exists(), "no worktree stays");
        assert_eq!(git(&f.cwd, &["show", "dawnrun-task/job1/b:half.txt"]), "half");
        assert!(!f.cwd.join("half.txt").exists(), "the user's folder is untouched");
        let r = go(true);
        assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
        let st = read_state(&f.qp, "job1").unwrap();
        assert!(st.tasks[1].merged && !st.tasks[1].partial);
        let files = git(&f.cwd, &["ls-tree", "-r", "--name-only", st.branch.as_deref().unwrap()]);
        assert!(["a.txt", "half.txt", "rest.txt"].iter().all(|n| files.contains(n)), "{files}");
        assert_eq!(git(&f.cwd, &["for-each-ref", "refs/heads/dawnrun-task"]), "", "the task branch goes after the merge");
        assert_eq!(script.seen("plan").len(), 1);
    }
}

#[test]
fn a_swarm_runs_its_copies_and_an_orchestra_shares_its_workers() {
    use dawnrun_core::orchestrator::Mode;
    let five = plan(&[("a", "docs", &[]), ("b", "docs", &[]), ("c", "docs", &[]), ("d", "docs", &[]), ("e", "docs", &[])]);
    let peak = |mode: Option<Mode>, count: u32, meet: usize| {
        let f = fx();
        let script = Arc::new(Script { task_ms: 100, meet, ..Script::new(std::slice::from_ref(&five)) });
        let workers = Workers::List(vec![Worker { pick: Pick::new(Agent::Claude, Some("sonnet"), None), count, capability: None }]);
        let r = orchestrator::run_job(env(&f, Orchestra { mode, lead: claude_lead(), workers, ..Orchestra::default() }, &script, Availability::all_usable()));
        assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
        script.peak.load(Ordering::SeqCst)
    };
    assert_eq!(peak(Some(Mode::Swarm), 5, 5), 5);
    assert_eq!(peak(Some(Mode::Swarm), 2, 2), 2);
    // no number: the plan's width decides, up to six
    assert_eq!(peak(Some(Mode::Swarm), 0, 5), 5);
    // an orchestra's worker has no count of its own
    assert_eq!(peak(Some(Mode::Orchestra), 1, 5), 5);
}

#[test]
fn a_failing_worker_is_retried_by_the_lead_once() {
    let f = fx();
    let script = Arc::new(Script::new(&[plan(&[("a", "docs", &[]), ("b", "docs", &["a"])])]));
    script.failing.lock().unwrap().insert("a".into());
    let r = orchestrator::run_job(env(&f, Orchestra { lead: claude_lead(), ..Orchestra::default() }, &script, Availability::all_usable()));
    // the lead failed it too: the task failed, its dependent was skipped, the job is blocked
    assert!(r.last_message.starts_with('❌'), "{}", r.last_message);
    assert_eq!(script.seen("task").len(), 2);
    let st = read_state(&f.qp, "job1").unwrap();
    use dawnrun_core::orchestrator::schedule::TaskStatus as S;
    assert_eq!((st.tasks[0].status, st.tasks[1].status), (S::Failed, S::Skipped));
}

#[test]
fn failing_tests_and_review_issues_become_repair_rounds() {
    if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("SKIP: node not found");
        return;
    }
    let Some(f) = git_fx() else { return };
    // the test command passes once ok.txt exists; only the repair task makes it
    let script = Arc::new(Script::new(&[plan(&[("t1", "backend", &[])])]));
    script.write("r1-1", |d| std::fs::write(d.join("ok.txt"), "ok").unwrap());
    let cfg = Orchestra { lead: claude_lead(), test: Some("node check.mjs".into()), ..Orchestra::default() };
    let r = orchestrator::run_job(env(&f, cfg, &script, Availability::all_usable()));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert!(!r.last_message.starts_with('❌'), "{}", r.last_message);
    let st = read_state(&f.qp, "job1").unwrap();
    assert_eq!(st.repair_rounds, 1);
    assert!(st.test.as_ref().unwrap().ok);
    assert!(files_on(&f.cwd, "dawnrun/job1").contains(&"ok.txt".to_string()));
    let repair = st.tasks.iter().find(|t| t.id == "r1-1").unwrap();
    assert_eq!(repair.kind, TaskKind::Repair);

    // tests that never pass: two rounds, then the job fails honestly
    let Some(f) = git_fx() else { return };
    let script = Arc::new(Script::new(&[plan(&[("t1", "backend", &[])])]));
    let cfg = Orchestra { lead: claude_lead(), test: Some("node check.mjs".into()), ..Orchestra::default() };
    let r = orchestrator::run_job(env(&f, cfg, &script, Availability::all_usable()));
    assert!(r.last_message.starts_with('❌'), "{}", r.last_message);
    let st = read_state(&f.qp, "job1").unwrap();
    assert_eq!((st.repair_rounds, st.phase), (2, Phase::Failed));
    assert_eq!(st.tasks.iter().filter(|t| t.kind == TaskKind::Repair).count(), 2);

    // review issues: found in round 1, gone in round 2
    let Some(f) = git_fx() else { return };
    let script = Arc::new(Script::new(&[plan(&[("t1", "backend", &[])])]));
    *script.reviews.lock().unwrap() = VecDeque::from([
        r#"{"ok":false,"issues":[{"title":"Missing docs","prompt":"write the docs","capability":"docs"}]}"#.to_string(),
        r#"{"ok":true,"issues":[]}"#.to_string(),
    ]);
    let r = orchestrator::run_job(env(&f, Orchestra { lead: claude_lead(), ..Orchestra::default() }, &script, Availability::all_usable()));
    assert_eq!(r.exit, Exit::Done, "{}", r.last_message);
    assert_eq!(script.seen("review").len(), 2);
    let st = read_state(&f.qp, "job1").unwrap();
    assert_eq!((st.repair_rounds, st.review.unwrap().ok), (1, true));
    assert!(files_on(&f.cwd, "dawnrun/job1").contains(&"r1-1.txt".to_string()));
}

#[test]
fn a_stop_ends_the_run_and_cleans_the_worktrees() {
    let Some(f) = git_fx() else { return };
    let script = Arc::new(Script::new(&[plan(&[("t1", "backend", &[]), ("t2", "backend", &["t1"])])]));
    let stop = f.qp.stop_now.clone();
    let qp = f.qp.clone();
    let s = script.clone();
    let mut e = env(&f, Orchestra { lead: claude_lead(), ..Orchestra::default() }, &script, Availability::all_usable());
    // a task run that waits for the stop file, like a real runner does
    e.run = Arc::new(move |a, spec| {
        if spec.prompt.contains("ORCHESTRATOR · TASK t1") {
            std::fs::write(spec.cwd.join("half.txt"), "partial").unwrap();
            while !qp.stop_now.exists() {
                std::thread::sleep(Duration::from_millis(10));
            }
            return exit(Exit::Stopped);
        }
        s.respond(a, spec)
    });
    let h = std::thread::spawn(move || orchestrator::run_job(e));
    for _ in 0..300 {
        if read_state(&f.qp, "job1").is_some_and(|s| s.tasks.iter().any(|t| t.id == "t1" && t.status == dawnrun_core::orchestrator::schedule::TaskStatus::Running)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::write(&stop, "stop").unwrap();
    let r = h.join().unwrap();
    assert_eq!(r.exit, Exit::Stopped);
    assert!(!f.cwd.join(".dawnrun-worktrees").exists());
    // what the stopped task had done stays on its branch for the next start
    assert_eq!(git(&f.cwd, &["for-each-ref", "--format=%(refname:short)", "refs/heads/dawnrun-task"]), "dawnrun-task/job1/t1");
    let st = read_state(&f.qp, "job1").unwrap();
    assert!(st.tasks.iter().all(|t| t.status == dawnrun_core::orchestrator::schedule::TaskStatus::Pending));
    assert!(script.seen("task").is_empty(), "t2 never started");
}

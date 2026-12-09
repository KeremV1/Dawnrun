//! An orchestrator job through the whole queue engine, with the Node fake agents (no real agent, no quota).
//! The fake lead returns a JSON plan, the fake workers write files, the fake reviewer approves.
//! Skipped when `node` or `git` is missing.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dawnrun_core::agents::Launcher;
use dawnrun_core::manifest::{self, ItemPatch, State};
use dawnrun_core::orchestrator::state::{read_state, Phase};
use dawnrun_core::orchestrator::Orchestra;
use dawnrun_core::paths::QueuePaths;
use dawnrun_core::queue::{self, EngineOptions};
use serde_json::{json, Value};

fn have(program: &str, arg: &str) -> bool {
    let ok = Command::new(program).arg(arg).output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("SKIP: {program} not found on PATH");
    }
    ok
}

fn fake(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("tests").join(name);
    std::fs::canonicalize(p).unwrap().to_string_lossy().trim_start_matches(r"\\?\").to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

struct Fx {
    _tmp: tempfile::TempDir,
    qp: QueuePaths,
    repo: PathBuf,
    cfg: PathBuf,
}

fn fx(plan: Value, tasks: Value) -> Option<Fx> {
    if !have("node", "--version") || !have("git", "--version") {
        return None;
    }
    std::env::set_var("DAWNRUN_LANG", "tr");
    dawnrun_core::i18n::set("tr");
    let tmp = tempfile::tempdir().unwrap();
    let qp = QueuePaths::new(tmp.path().join("q"));
    qp.init().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for a in [&["init", "-q"][..], &["config", "user.email", "t@example.com"], &["config", "user.name", "T"], &["config", "commit.gpgsign", "false"]] {
        git(&repo, a);
    }
    std::fs::write(repo.join("README.md"), "# project\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let cfg = tmp.path().join("fake-orchestra.json");
    std::fs::write(&cfg, json!({"plan": plan, "tasks": tasks, "log": tmp.path().join("calls.log")}).to_string()).unwrap();
    Some(Fx { qp, repo, cfg, _tmp: tmp })
}

fn launcher(script: &str, cfg: &Path) -> Launcher {
    Launcher { program: "node".into(), pre_args: vec![fake(script)], env: vec![("FAKE_ORCHESTRA".into(), cfg.to_string_lossy().into_owned())] }
}

impl Fx {
    fn opts(&self) -> EngineOptions {
        EngineOptions {
            codex: Some(launcher("fake-app-server.mjs", &self.cfg)),
            claude: Some(launcher("fake-claude.mjs", &self.cfg)),
            // every agent gets a fake: a test must never find a real agent program on this computer
            antigravity: Some(launcher("fake-agy.mjs", &self.cfg)),
            tick: Duration::from_millis(50),
            keep_awake: false,
            ..EngineOptions::default()
        }
    }

    fn add_job(&self, orchestra: Option<Orchestra>) -> String {
        let src = self.qp.root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let file = src.join("site.md");
        std::fs::write(&file, format!("---\nagent: orchestrator\ncwd: {}\n---\nBuild the site.\n", self.repo.display())).unwrap();
        manifest::add_files(&self.qp, &[file]).unwrap();
        let id = manifest::read(&self.qp).items[0].id.clone();
        if let Some(o) = orchestra {
            manifest::set_fields(&self.qp, &id, ItemPatch { orchestra: Some(Some(o)), ..ItemPatch::default() }).unwrap();
        }
        id
    }

    fn events(&self) -> Vec<String> {
        for _ in 0..50 {
            if let Ok(v) = std::fs::read_to_string(&self.qp.board).map_err(|_| ()).and_then(|t| serde_json::from_str::<Value>(&t).map_err(|_| ())) {
                return v["events"].as_array().unwrap().iter().map(|e| e["text"].as_str().unwrap().to_string()).collect();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("board unreadable");
    }
}

fn plan() -> Value {
    json!({"tasks": [
        {"id": "ui", "title": "Pages", "prompt": "Write the pages", "capability": "frontend", "dependsOn": [], "files": ["web/"], "size": "m"},
        {"id": "api", "title": "API", "prompt": "Write the API", "capability": "backend", "dependsOn": [], "files": ["api/"], "size": "m"},
        {"id": "docs", "title": "Docs", "prompt": "Write the docs", "capability": "docs", "dependsOn": ["ui", "api"], "files": ["DOCS.md"], "size": "s"}
    ]})
}

fn tasks() -> Value {
    json!({
        "ui": {"write": {"web/index.html": "<h1>hi</h1>"}, "reply": "Pages done."},
        "api": {"write": {"api/server.txt": "server"}, "reply": "API done."},
        "docs": {"write": {"DOCS.md": "# docs"}, "reply": "Docs done."}
    })
}

#[test]
fn an_orchestrator_job_runs_end_to_end_through_the_engine() {
    let Some(f) = fx(plan(), tasks()) else { return };
    let id = f.add_job(None);
    let head = git(&f.repo, &["rev-parse", "HEAD"]);
    let s = queue::run_engine(&f.qp, f.opts()).unwrap();
    assert_eq!((s.done, s.failed), (1, 0), "{:?}", f.events());

    let it = manifest::read(&f.qp).items.into_iter().find(|i| i.id == id).unwrap();
    assert_eq!(it.state, State::Done, "{:?}", it.result);
    assert!(it.result.as_deref().unwrap().contains(&format!("dawnrun/{id}")), "{:?}", it.result);
    assert!(f.qp.done.join(&it.file).exists());

    // the result is a branch; the user's own branch and folder are as they were
    let files = git(&f.repo, &["ls-tree", "-r", "--name-only", &format!("dawnrun/{id}")]);
    for x in ["web/index.html", "api/server.txt", "DOCS.md", "README.md"] {
        assert!(files.lines().any(|l| l == x), "{x} missing in {files}");
    }
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), head);
    assert!(!f.repo.join("web").exists() && !f.repo.join(".dawnrun-worktrees").exists());

    // the state file the window reads
    let st = read_state(&f.qp, &id).unwrap();
    assert_eq!((st.phase, st.tasks.len()), (Phase::Done, 3));
    assert!(st.tasks.iter().all(|t| t.merged && t.agent.is_some()));
    // frontend went to Codex, backend and docs to Claude, and the reviewer is not the busiest agent
    let agent = |t: &str| st.tasks.iter().find(|x| x.id == t).unwrap().agent.clone().unwrap();
    assert_eq!((agent("ui").as_str(), agent("api").as_str(), agent("docs").as_str()), ("codex", "claude", "claude"));
    assert_eq!(st.review.unwrap().reviewer.unwrap().agent, dawnrun_core::queue::Agent::Codex);

    // events in the team-event style
    let ev = f.events();
    for needle in ["plan hazır", "Pages", "birleştirildi", "incelemesi"] {
        assert!(ev.iter().any(|t| t.contains(needle)), "no event with {needle}: {ev:?}");
    }
    // the report reads the workers' logs as roles
    let item = manifest::read(&f.qp).items.into_iter().find(|i| i.id == id).unwrap();
    let r = dawnrun_core::report::job_report(&f.qp, &item);
    assert!(r.runs.len() >= 5, "plan + 3 tasks + review: {}", r.runs.len());
    assert!(r.runs.iter().any(|x| x.role.as_deref() == Some("task ui")));
}

#[test]
fn a_task_whose_agent_hits_its_limit_goes_on_another_agent() {
    let mut t = tasks();
    t["ui"]["mode"] = json!("quota-once");
    let Some(f) = fx(plan(), t) else { return };
    let id = f.add_job(Some(Orchestra::default()));
    let s = queue::run_engine(&f.qp, f.opts()).unwrap();
    assert_eq!(s.done, 1, "{:?}", f.events());
    let st = read_state(&f.qp, &id).unwrap();
    // Codex got "ui" first, hit the limit, and Claude finished it
    let ui = st.tasks.iter().find(|x| x.id == "ui").unwrap();
    assert_eq!(ui.agent.as_deref(), Some("claude"));
    assert!(ui.merged);
    assert!(f.events().iter().any(|e| e.contains("kotası bitti")), "{:?}", f.events());
}

#[test]
fn stopping_the_queue_leaves_a_resumable_job_and_no_worktrees() {
    let mut t = tasks();
    // the api task never finishes by itself
    t["api"]["mode"] = json!("quota");
    let Some(f) = fx(plan(), t) else { return };
    let id = f.add_job(None);
    // every agent is out of quota for "api": the job waits instead of failing
    let opts = f.opts();
    let qp = f.qp.clone();
    let h = std::thread::spawn(move || queue::run_engine(&qp, opts).unwrap());
    // wait until the engine is up, then ask it to stop after the job (it parks itself on the quota)
    for _ in 0..600 {
        if manifest::read(&f.qp).items.iter().any(|i| i.state == State::Running) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for _ in 0..600 {
        let it = manifest::read(&f.qp).items.into_iter().find(|i| i.id == id).unwrap();
        if it.state == State::Waiting && it.runs >= 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    queue::request_stop(&f.qp, true).unwrap();
    let s = h.join().unwrap();
    assert!(s.stopped);
    let it = manifest::read(&f.qp).items.into_iter().find(|i| i.id == id).unwrap();
    assert_eq!(it.state, State::Waiting);
    assert_eq!(it.thread.as_deref(), Some("orchestrator"), "a marker to resume the run");
    assert!(!f.repo.join(".dawnrun-worktrees").exists());
    let st = read_state(&f.qp, &id).unwrap();
    assert!(st.tasks.iter().any(|x| x.id == "api" && x.status == dawnrun_core::orchestrator::schedule::TaskStatus::Pending));
    assert!(st.tasks.iter().any(|x| x.id == "ui" && x.merged), "finished work is kept on the branch");
}

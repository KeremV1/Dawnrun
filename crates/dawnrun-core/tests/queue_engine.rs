//! Queue engine against the Node fakes (no real Codex / Claude, no quota). Skipped when `node` is missing.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dawnrun_core::agents::{Launcher, Limits};
use dawnrun_core::attachments;
use dawnrun_core::manifest::{self, Item, State};
use dawnrun_core::paths::QueuePaths;
use dawnrun_core::queue::{self, Agent, AgentFilter, EngineOptions, EngineSummary, QuotaSource};
use serde_json::Value;

fn have_node() -> bool {
    let ok = std::process::Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("SKIP: node not found on PATH");
    }
    ok
}

fn fake(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("tests").join(name);
    std::fs::canonicalize(p).unwrap().to_string_lossy().trim_start_matches(r"\\?\").to_string()
}

struct Env {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    qp: QueuePaths,
    codex_rec: PathBuf,
    claude_rec: PathBuf,
    agy_rec: PathBuf,
}

fn env() -> Option<Env> {
    if !have_node() {
        return None;
    }
    // the engine resolves its language from settings/OS: pin it so the asserted log text is Turkish
    std::env::set_var("DAWNRUN_LANG", "tr");
    dawnrun_core::i18n::set("tr");
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let qp = QueuePaths::new(dir.join("q"));
    qp.init().unwrap();
    Some(Env { codex_rec: dir.join("codex.jsonl"), claude_rec: dir.join("claude.jsonl"), agy_rec: dir.join("agy.jsonl"), _tmp: tmp, dir, qp })
}

fn launcher(script: &str, rec: &Path) -> Launcher {
    Launcher {
        program: "node".into(),
        pre_args: vec![fake(script)],
        env: vec![("FAKE_RECORD".into(), rec.to_string_lossy().into_owned())],
    }
}

impl Env {
    fn opts(&self) -> EngineOptions {
        EngineOptions {
            codex: Some(launcher("fake-app-server.mjs", &self.codex_rec)),
            claude: Some(launcher("fake-claude.mjs", &self.claude_rec)),
            // every agent gets a fake: a test must never find a real agent program on this computer
            antigravity: Some(launcher("fake-agy.mjs", &self.agy_rec)),
            tick: Duration::from_millis(50),
            keep_awake: false,
            ..EngineOptions::default()
        }
    }

    /// Adds a job file; returns its id. Manifest order = call order.
    fn add(&self, name: &str, agent: &str, cwd: Option<&str>, scenario: &str) -> String {
        let src = self.dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let file = src.join(format!("{name}.md"));
        let cwd_line = cwd.map(|c| format!("cwd: {c}\n")).unwrap_or_default();
        std::fs::write(&file, format!("---\nagent: {agent}\n{cwd_line}---\nscenario:{scenario}\n")).unwrap();
        manifest::add_files(&self.qp, &[file]).unwrap();
        self.items().into_iter().find(|i| i.file == format!("{name}.md")).unwrap().id
    }

    fn items(&self) -> Vec<Item> {
        manifest::read(&self.qp).items
    }

    fn item(&self, id: &str) -> Item {
        self.items().into_iter().find(|i| i.id == id).unwrap()
    }

    /// The board is replaced atomically; on Windows a read can hit the instant of the rename, so retry.
    fn board(&self) -> Value {
        for _ in 0..50 {
            if let Ok(v) = std::fs::read_to_string(&self.qp.board).map_err(|_| ()).and_then(|t| serde_json::from_str(&t).map_err(|_| ())) {
                return v;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("board unreadable");
    }

    fn event_texts(&self) -> Vec<String> {
        self.board()["events"].as_array().unwrap().iter().map(|e| e["text"].as_str().unwrap().to_string()).collect()
    }

    fn has_event(&self, needle: &str) -> bool {
        self.event_texts().iter().any(|t| t.contains(needle))
    }

    fn spawn(&self, opts: EngineOptions) -> std::thread::JoinHandle<EngineSummary> {
        let qp = self.qp.clone();
        std::thread::spawn(move || queue::run_engine(&qp, opts).unwrap())
    }

    fn records(&self, rec: &Path) -> Vec<Value> {
        std::fs::read_to_string(rec)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for: {what}");
}

fn lim(primary_used: f64, weekly_used: f64) -> Limits {
    let now = chrono::Utc::now().timestamp();
    Limits {
        primary_used,
        primary_resets_at: Some(now + 3600),
        weekly_used: Some(weekly_used),
        weekly_resets_at: Some(now + 86_400),
        primary_window_mins: None,
        weekly_window_mins: None,
        source: "live".into(),
        at: String::new(),
    }
}

struct FnQuota(Box<dyn FnMut(Agent) -> Option<Limits> + Send>);
impl QuotaSource for FnQuota {
    fn limits(&mut self, agent: Agent) -> Option<Limits> {
        (self.0)(agent)
    }
}

#[test]
fn sequential_codex_jobs_run_in_manifest_order() {
    let Some(e) = env() else { return };
    let a = e.add("a", "codex", None, "happy");
    let b = e.add("b", "codex", None, "happy");
    let s = queue::run_engine(&e.qp, e.opts()).unwrap();
    assert_eq!((s.done, s.failed, s.stopped), (2, 0, false));
    for id in [&a, &b] {
        let it = e.item(id);
        assert_eq!(it.state, State::Done);
        assert_eq!(it.runs, 1);
        assert_eq!(it.result.as_deref(), Some("All done."));
        assert!(it.started.is_some() && it.ended.is_some());
        assert!(e.qp.done.join(&it.file).exists());
        assert!(!e.qp.wait.join(&it.file).exists());
        assert_eq!(it.thread.as_deref(), Some("fake-thread-1"));
    }
    let ev = e.event_texts();
    let pos = |needle: &str| ev.iter().position(|t| t.contains(needle)).unwrap_or_else(|| panic!("no event {needle}: {ev:?}"));
    assert!(pos("\"a\" başladı") < pos("\"a\" bitti"));
    assert!(pos("\"a\" bitti") < pos("\"b\" başladı"));
    assert!(pos("\"b\" bitti") < pos("Sıra bitti"));
    let board = e.board();
    assert_eq!(board["running"], false);
    assert_eq!(board["active"].as_array().unwrap().len(), 0);
    assert!(!e.qp.lock.exists());
    let durum = std::fs::read_to_string(&e.qp.status).unwrap();
    assert!(durum.contains("· ▶ \"a\" başladı"));
    assert!(!queue::engine_running(&e.qp));
}

fn max_running(e: &Env, opts: EngineOptions) -> usize {
    let stop = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (qp, st, pk) = (e.qp.clone(), stop.clone(), peak.clone());
    let mon = std::thread::spawn(move || {
        while st.load(Ordering::Relaxed) == 0 {
            let n = manifest::read(&qp).items.iter().filter(|i| i.state == State::Running).count();
            pk.fetch_max(n, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let s = queue::run_engine(&e.qp, opts).unwrap();
    assert_eq!(s.done, 2);
    stop.store(1, Ordering::Relaxed);
    mon.join().unwrap();
    peak.load(Ordering::Relaxed)
}

#[test]
fn parallel_same_cwd_is_serial() {
    let Some(e) = env() else { return };
    let shared = e.dir.join("shared").to_string_lossy().into_owned();
    e.add("a", "codex", Some(&shared), "slow");
    // Windows paths ignore case: the same folder written in capitals still counts as the same folder
    let other_spelling = if cfg!(windows) { shared.to_uppercase() } else { shared.clone() };
    e.add("b", "codex", Some(&other_spelling), "slow");
    let mut o = e.opts();
    o.parallel = 2;
    assert_eq!(max_running(&e, o), 1);
}

#[test]
fn parallel_different_cwd_overlaps() {
    let Some(e) = env() else { return };
    let (c1, c2) = (e.dir.join("w1").to_string_lossy().into_owned(), e.dir.join("w2").to_string_lossy().into_owned());
    e.add("a", "codex", Some(&c1), "slow");
    e.add("b", "claude", Some(&c2), "slow");
    let mut o = e.opts();
    o.parallel = 2;
    assert_eq!(max_running(&e, o), 2);
}

#[test]
fn agent_filter_claude_runs_only_claude_jobs() {
    let Some(e) = env() else { return };
    let x = e.add("x", "codex", None, "happy");
    let y = e.add("y", "claude", None, "happy");
    let mut o = e.opts();
    o.agent = AgentFilter::Claude;
    let s = queue::run_engine(&e.qp, o).unwrap();
    assert_eq!(s.done, 1);
    assert_eq!(e.item(&x).state, State::Waiting);
    assert_eq!(e.item(&y).state, State::Done);
    assert!(e.records(&e.codex_rec).is_empty());
    assert_eq!(e.records(&e.claude_rec).len(), 1);
    assert_eq!(e.item(&y).thread.as_deref(), Some("fake-session-1"));
}

fn write_settings(e: &Env, json: &str) {
    std::fs::write(&e.qp.settings, json).unwrap();
}

fn claude_inputs(e: &Env) -> Vec<String> {
    e.records(&e.claude_rec).iter().filter_map(|r| r["stdin"].as_str().map(str::to_string)).collect()
}

#[test]
fn low_agent_hands_its_waiting_job_to_the_other_agent() {
    let Some(e) = env() else { return };
    write_settings(&e, r#"{"agents":{"codex":{"whenLow":"handover"}}}"#);
    let id = e.add("x", "codex", None, "happy");
    let mut o = e.opts();
    o.quota = Box::new(FnQuota(Box::new(|a| if a == Agent::Codex { Some(lim(97.0, 10.0)) } else { None })));
    let s = queue::run_engine(&e.qp, o).unwrap();
    assert_eq!(s.done, 1);
    let it = e.item(&id);
    assert_eq!(it.state, State::Done);
    assert_eq!((it.agent.as_deref(), it.handed_from.as_deref()), (Some("claude"), Some("codex")));
    assert!(e.records(&e.codex_rec).iter().all(|r| r["method"] != "turn/start"), "codex never ran it");
    assert!(claude_inputs(&e).iter().any(|t| t.contains("DAWNRUN HANDOVER") && t.contains("Codex")));
    assert!(e.has_event("Claude ajanına devredildi"));
}

#[test]
fn handover_point_moves_the_job_before_the_wait_point() {
    let Some(e) = env() else { return };
    // 40% left: above the 10% wait point, below the 50% handover point
    write_settings(&e, r#"{"agents":{"codex":{"whenLow":"handover","handoverWhenLeft":50}}}"#);
    let id = e.add("x", "codex", None, "happy");
    let mut o = e.opts();
    o.quota = Box::new(FnQuota(Box::new(|a| if a == Agent::Codex { Some(lim(60.0, 10.0)) } else { None })));
    queue::run_engine(&e.qp, o).unwrap();
    assert_eq!(e.item(&id).agent.as_deref(), Some("claude"));
}

#[test]
fn no_handover_when_waiting_is_chosen_or_the_other_agent_is_off() {
    let Some(e) = env() else { return };
    write_settings(&e, r#"{"agents":{"codex":{"whenLow":"handover"},"claude":{"enabled":false},"antigravity":{"enabled":false}}}"#);
    let id = e.add("x", "codex", None, "happy");
    let mut o = e.opts();
    o.quota = Box::new(FnQuota(Box::new(|a| if a == Agent::Codex { Some(lim(97.0, 10.0)) } else { None })));
    let h = e.spawn(o);
    wait_for("wait event", || e.has_event("Codex kota beklemesi — devam"));
    queue::request_stop(&e.qp, false).unwrap();
    h.join().unwrap();
    let it = e.item(&id);
    assert_eq!((it.state, it.agent.as_deref(), it.handed_from.as_deref()), (State::Waiting, Some("codex"), None));
    assert!(claude_inputs(&e).is_empty());
}

#[test]
fn lead_handoff_message_moves_the_job_to_the_other_agent() {
    let Some(e) = env() else { return };
    let id = e.add("x", "codex", None, "handoff");
    let s = queue::run_engine(&e.qp, e.opts()).unwrap();
    assert_eq!(s.done, 1);
    let it = e.item(&id);
    assert_eq!((it.state, it.runs), (State::Done, 2));
    assert_eq!((it.agent.as_deref(), it.handed_from.as_deref()), (Some("claude"), Some("codex")));
    assert!(claude_inputs(&e).iter().any(|t| t.contains("DAWNRUN HANDOVER")));
    assert!(e.has_event("devretti"));
}

#[test]
fn a_job_leaves_before_and_after_snapshots_and_hides_dawnrun_from_git() {
    let Some(e) = env() else { return };
    if std::process::Command::new("git").arg("--version").output().is_err() {
        eprintln!("SKIP: git not found");
        return;
    }
    let cwd = e.dir.join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(cwd.join("a.txt"), "v1").unwrap();
    let id = e.add("x", "codex", Some(cwd.to_str().unwrap()), "happy");
    queue::run_engine(&e.qp, e.opts()).unwrap();
    // the "after" snapshot is taken on a side thread: give it a moment
    wait_for("after snapshot", || dawnrun_core::snapshot::list(&cwd, Some(&id)).len() >= 2);
    let kinds: Vec<String> = dawnrun_core::snapshot::list(&cwd, Some(&id)).into_iter().map(|s| s.kind).collect();
    assert_eq!(kinds, vec!["after".to_string(), "before".to_string()]);
    assert_eq!(std::fs::read_to_string(cwd.join(".dawnrun").join(".gitignore")).unwrap().trim(), "*");
}

#[test]
fn ids_filter_runs_only_chosen_jobs() {
    let Some(e) = env() else { return };
    let a = e.add("a", "codex", None, "happy");
    let b = e.add("b", "codex", None, "happy");
    let mut o = e.opts();
    o.ids = vec![b.clone()];
    let s = queue::run_engine(&e.qp, o).unwrap();
    assert_eq!(s.done, 1);
    assert_eq!(e.item(&a).state, State::Waiting);
    assert_eq!(e.item(&b).state, State::Done);
}

#[test]
fn codex_quota_wait_does_not_block_claude() {
    let Some(e) = env() else { return };
    let cx = e.add("cx", "codex", None, "happy");
    let cl = e.add("cl", "claude", None, "happy");
    let mut o = e.opts();
    o.quota = Box::new(FnQuota(Box::new(|a| if a == Agent::Codex { Some(lim(97.0, 10.0)) } else { None })));
    let h = e.spawn(o);
    wait_for("claude job done", || e.item(&cl).state == State::Done);
    wait_for("wait event", || e.has_event("Codex kota beklemesi — devam"));
    assert_eq!(e.item(&cx).state, State::Waiting);
    assert_eq!(e.item(&cx).runs, 0);
    assert!(e.board()["note"].as_str().unwrap().contains("Codex kota beklemesi"));
    assert!(queue::engine_running(&e.qp));
    queue::request_stop(&e.qp, false).unwrap();
    let s = h.join().unwrap();
    assert!(s.stopped);
    assert_eq!(s.done, 1);
    assert!(e.has_event("Bitince durdur"));
}

#[test]
fn weekly_stop_blocks_only_that_agent() {
    let Some(e) = env() else { return };
    let cx = e.add("cx", "codex", None, "happy");
    let cl = e.add("cl", "claude", None, "happy");
    let mut o = e.opts();
    o.quota = Box::new(FnQuota(Box::new(|a| if a == Agent::Codex { Some(lim(10.0, 97.0)) } else { Some(lim(10.0, 10.0)) })));
    let s = queue::run_engine(&e.qp, o).unwrap();
    assert_eq!((s.done, s.stopped), (1, false));
    assert_eq!(e.item(&cx).state, State::Waiting);
    assert_eq!(e.item(&cl).state, State::Done);
    assert!(e.has_event("Codex haftalık kotası bitmek üzere"));
    assert!(e.has_event("Sıra bitti"));
}

#[test]
fn quota_limit_returns_to_waiting_and_resumes_same_thread() {
    let Some(e) = env() else { return };
    let id = e.add("a", "codex", None, "limit");
    let h = e.spawn(e.opts());
    wait_for("quota event", || e.has_event("kota sınırına takıldı"));
    let it = e.item(&id);
    assert_eq!(it.state, State::Waiting);
    assert_eq!(it.thread.as_deref(), Some("fake-thread-1"));
    assert_eq!(it.runs, 1);
    queue::request_stop(&e.qp, false).unwrap();
    assert!(h.join().unwrap().stopped);

    // Second engine: the stored thread is resumed (resume text, thread/resume).
    let s = queue::run_engine(&e.qp, e.opts()).unwrap();
    assert_eq!(s.done, 1);
    let it = e.item(&id);
    assert_eq!((it.state, it.runs), (State::Done, 2));
    let rec = e.records(&e.codex_rec);
    assert!(rec.iter().any(|r| r["method"] == "thread/resume" && r["params"]["threadId"] == "fake-thread-1"));
    let turns: Vec<_> = rec.iter().filter(|r| r["method"] == "turn/start").collect();
    assert_eq!(turns.len(), 2);
    assert!(turns[1]["params"]["input"][0]["text"].as_str().unwrap().starts_with("Dawnrun: your previous turn"));
    assert!(e.has_event("sürüyor (aynı sohbet)"));
}

#[test]
fn failing_job_is_retried_then_failed() {
    let Some(e) = env() else { return };
    let id = e.add("a", "codex", None, "fail");
    let mut o = e.opts();
    o.codex.as_mut().unwrap().env.push(("FAKE_RESUME".into(), "fail".into())); // retries resume the thread: keep failing
    o.max_fails = 2;
    let s = queue::run_engine(&e.qp, o).unwrap();
    assert_eq!((s.done, s.failed), (0, 1));
    let it = e.item(&id);
    assert_eq!((it.state, it.fails, it.runs), (State::Failed, 2, 2));
    assert!(it.result.unwrap().contains("❌"));
    assert!(e.has_event("yeniden denenecek"));
    assert!(e.has_event("2 kez denendi"));
    assert!(e.has_event("1 iş hatalı"));
}

#[test]
fn blocked_message_marks_job_failed() {
    let Some(e) = env() else { return };
    let id = e.add("a", "claude", None, "blocked");
    let s = queue::run_engine(&e.qp, e.opts()).unwrap();
    assert_eq!((s.done, s.failed), (0, 1));
    let it = e.item(&id);
    assert_eq!(it.state, State::Failed);
    assert!(it.result.unwrap().starts_with("❌ BLOCKED"));
    assert!(!e.qp.done.join(&it.file).exists());
}

#[test]
fn stop_after_lets_running_job_finish_and_starts_nothing_new() {
    let Some(e) = env() else { return };
    let a = e.add("a", "codex", None, "slow");
    let b = e.add("b", "codex", None, "slow");
    let h = e.spawn(e.opts());
    wait_for("a running", || e.item(&a).state == State::Running);
    queue::request_stop(&e.qp, false).unwrap();
    let s = h.join().unwrap();
    assert!(s.stopped);
    assert_eq!(e.item(&a).state, State::Done);
    assert_eq!(e.item(&b).state, State::Waiting);
    assert!(e.has_event("Bitince durdur"));
    assert!(!e.qp.stop_after.exists());
}

#[test]
fn stop_now_interrupts_and_keeps_thread() {
    let Some(e) = env() else { return };
    let a = e.add("a", "codex", None, "interrupt");
    let h = e.spawn(e.opts());
    wait_for("a running", || e.item(&a).state == State::Running);
    std::thread::sleep(Duration::from_millis(500)); // let the turn start so there is something to interrupt
    queue::request_stop(&e.qp, true).unwrap();
    let s = h.join().unwrap();
    assert!(s.stopped);
    let it = e.item(&a);
    assert_eq!(it.state, State::Waiting);
    assert_eq!(it.thread.as_deref(), Some("fake-thread-1"));
    assert!(e.has_event("durduruldu"));
    assert!(e.has_event("Hemen durdur"));
    assert!(!e.qp.stop_now.exists());
}

#[test]
fn second_engine_refuses_while_one_runs() {
    let Some(e) = env() else { return };
    assert!(!queue::engine_running(&e.qp));
    let a = e.add("a", "codex", None, "slow");
    let h = e.spawn(e.opts());
    wait_for("running", || queue::engine_running(&e.qp));
    let second = queue::run_engine(&e.qp, e.opts()).unwrap();
    assert_eq!(second, EngineSummary::default());
    assert!(std::fs::read_to_string(&e.qp.status).unwrap().contains("Sıra zaten çalışıyor"));
    let s = h.join().unwrap();
    assert_eq!(s.done, 1);
    assert_eq!(e.item(&a).state, State::Done);
    assert!(!queue::engine_running(&e.qp));

    queue::request_stop(&e.qp, false).unwrap();
    assert!(e.qp.stop_after.exists());
    queue::request_stop(&e.qp, true).unwrap();
    assert!(e.qp.stop_now.exists());
}

#[test]
fn attachments_are_staged_in_the_work_folder_and_images_passed_to_codex() {
    let Some(e) = env() else { return };
    let id = e.add("a", "codex", None, "happy");
    let (png, notes) = (e.dir.join("logo.png"), e.dir.join("notes.txt"));
    std::fs::write(&png, b"x").unwrap();
    std::fs::write(&notes, b"n").unwrap();
    let r = attachments::add(&e.qp, &id, &[png.clone(), notes, e.dir.join("missing.txt")]).unwrap();
    assert_eq!((r.added.len(), r.skipped.len()), (2, 1));
    std::fs::remove_file(&png).unwrap(); // the queue keeps its own copy
    let s = queue::run_engine(&e.qp, e.opts()).unwrap();
    assert_eq!(s.done, 1);
    let rec = e.records(&e.codex_rec);
    let turn = rec.iter().find(|r| r["method"] == "turn/start").unwrap();
    let input = turn["params"]["input"].as_array().unwrap();
    let text = input[0]["text"].as_str().unwrap();
    assert!(text.starts_with("DAWNRUN UNATTENDED MODE"));
    assert!(text.contains("Attached files (read them from these paths):"));
    let work = manifest::work_dir(&e.qp, &e.item(&id));
    let staged = work.join(".dawnrun").join("attachments");
    assert!(staged.join("logo.png").is_file() && staged.join("notes.txt").is_file());
    assert!(work.join(".dawnrun").join(".gitignore").is_file());
    assert!(text.contains(&staged.join("notes.txt").display().to_string()), "{text}");
    let imgs: Vec<_> = input.iter().filter(|i| i["type"] == "localImage").collect();
    assert_eq!(imgs.len(), 1);
    assert!(Path::new(imgs[0]["path"].as_str().unwrap()).starts_with(&staged));
}

#[test]
fn claude_attachments_in_stdin() {
    let Some(e) = env() else { return };
    let id = e.add("a", "claude", None, "happy");
    let spec = e.dir.join("spec.pdf");
    std::fs::write(&spec, b"%PDF").unwrap();
    attachments::add(&e.qp, &id, &[spec]).unwrap();
    queue::run_engine(&e.qp, e.opts()).unwrap();
    let rec = e.records(&e.claude_rec);
    let stdin = rec[0]["stdin"].as_str().unwrap();
    assert!(stdin.contains("Attached files") && stdin.contains("spec.pdf"));
}

#[test]
fn pdf_prompt_goes_to_the_agent_as_an_attachment() {
    let Some(e) = env() else { return };
    let pdf = e.dir.join("Logo brief.pdf");
    std::fs::write(&pdf, b"%PDF-1.4").unwrap();
    manifest::add_files(&e.qp, std::slice::from_ref(&pdf)).unwrap();
    let id = e.items().into_iter().find(|i| i.file == "Logo brief.pdf").unwrap().id;
    manifest::set_fields(&e.qp, &id, serde_json::from_value(serde_json::json!({"agent": "claude"})).unwrap()).unwrap();
    queue::run_engine(&e.qp, e.opts()).unwrap();
    let stdin = e.records(&e.claude_rec)[0]["stdin"].as_str().unwrap().to_string();
    assert!(stdin.contains("The task is written in the attached PDF \"Logo brief.pdf\""), "{stdin}");
    let staged = manifest::work_dir(&e.qp, &e.item(&id)).join(".dawnrun").join("attachments").join("Logo brief.pdf");
    assert!(staged.is_file());
    assert!(stdin.contains(&staged.display().to_string()));
}

fn set_team(e: &Env, id: &str, roles: serde_json::Value) {
    manifest::set_fields(&e.qp, id, serde_json::from_value(serde_json::json!({ "team": { "roles": roles } })).unwrap()).unwrap();
}

fn mcp_launcher() -> Launcher {
    Launcher { program: "dawnrun-app.exe".into(), pre_args: vec!["--mcp".into()], env: vec![] }
}

#[test]
fn team_job_gets_the_mcp_server_and_the_lead_text_claude() {
    let Some(e) = env() else { return };
    let id = e.add("a", "claude", None, "happy");
    set_team(&e, &id, serde_json::json!([{ "name": "Tasarım", "agent": "codex", "model": "gpt-6.2-sol", "effort": "high" }]));
    let s = queue::run_engine(&e.qp, EngineOptions { mcp: Some(mcp_launcher()), ..e.opts() }).unwrap();
    assert_eq!(s.done, 1);
    let rec = &e.records(&e.claude_rec)[0];
    let argv: Vec<String> = rec["argv"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    let at = argv.iter().position(|a| a == "--mcp-config").expect("--mcp-config passed");
    let cfg: Value = serde_json::from_str(&std::fs::read_to_string(&argv[at + 1]).unwrap()).unwrap();
    let srv = &cfg["mcpServers"]["dawnrun"];
    assert_eq!(srv["command"], "dawnrun-app.exe");
    let args: Vec<&str> = srv["args"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(args[0], "--mcp");
    assert_eq!(&args[3..], ["--job", id.as_str()]);
    assert!(argv.windows(2).any(|w| w[0] == "--allowedTools" && w[1] == "mcp__dawnrun"));
    let stdin = rec["stdin"].as_str().unwrap();
    assert!(stdin.contains("DAWNRUN TEAM") && stdin.contains("- Tasarım (Codex · gpt-6.2-sol · high)"), "{stdin}");
    assert!(e.has_event("ekip: 1 rol"));
}

#[test]
fn team_job_codex_lead_and_no_team_without_mcp() {
    let Some(e) = env() else { return };
    let a = e.add("a", "codex", None, "happy");
    set_team(&e, &a, serde_json::json!([{ "name": "Belgeler", "agent": "claude", "model": "haiku" }]));
    queue::run_engine(&e.qp, EngineOptions { mcp: Some(mcp_launcher()), ..e.opts() }).unwrap();
    let recs = e.records(&e.codex_rec);
    let start = recs.iter().find(|r| r["method"] == "thread/start").unwrap();
    assert_eq!(start["params"]["config"]["mcp_servers"]["dawnrun"]["command"], "dawnrun-app.exe");
    let turn = recs.iter().find(|r| r["method"] == "turn/start").unwrap();
    assert!(turn["params"]["input"][0]["text"].as_str().unwrap().contains("DAWNRUN TEAM"));

    // Same kind of job, but the engine cannot start the MCP server: it runs alone and says so.
    let b = e.add("b", "claude", None, "happy");
    set_team(&e, &b, serde_json::json!([{ "name": "Testler", "agent": "codex" }]));
    queue::run_engine(&e.qp, e.opts()).unwrap();
    let rec = &e.records(&e.claude_rec)[0];
    assert!(!rec["argv"].as_array().unwrap().iter().any(|v| v == "--mcp-config"));
    assert!(!rec["stdin"].as_str().unwrap().contains("DAWNRUN TEAM"));
    assert!(e.has_event("ekip bağlanamadı"));
}

fn write_request(e: &Env, job: &str, file: &str, role: &str) {
    let dir = e.qp.data.join("team").join(job).join("requests");
    std::fs::create_dir_all(&dir).unwrap();
    let body = serde_json::json!({ "id": "t1", "role": role, "task": "scenario:happy write docs", "files": [], "fresh": false, "at": "" });
    std::fs::write(dir.join(file), body.to_string()).unwrap();
}

fn result_text(e: &Env, job: &str) -> Option<String> {
    let t = std::fs::read_to_string(e.qp.data.join("team").join(job).join("results").join("t1.json")).ok()?;
    serde_json::from_str::<Value>(&t).ok()?["text"].as_str().map(str::to_string)
}

#[test]
fn engine_runs_a_teammate_request_and_waits_for_it_before_ending() {
    let Some(e) = env() else { return };
    // the lead finishes quickly; the teammate it asked for must still run and be waited for
    let id = e.add("a", "codex", None, "slow");
    set_team(&e, &id, serde_json::json!([{ "name": "Belgeler", "agent": "claude" }]));
    let h = e.spawn(EngineOptions { mcp: Some(mcp_launcher()), ..e.opts() });
    wait_for("lead running", || e.item(&id).state == State::Running);
    write_request(&e, &id, "t1.json", "Belgeler");
    h.join().unwrap();
    assert_eq!(result_text(&e, &id).as_deref(), Some("All done."), "the engine ran the teammate before it ended");
    assert!(e.has_event("Belgeler (Claude) başladı"));
}

#[test]
fn request_claimed_by_a_dead_engine_runs_again() {
    let Some(e) = env() else { return };
    let id = e.add("a", "codex", None, "happy");
    set_team(&e, &id, serde_json::json!([{ "name": "Belgeler", "agent": "claude" }]));
    // the job was mid-run (it has a conversation) when the engine died with t1 claimed and unfinished
    manifest::update(&e.qp, |m| m.items.iter_mut().for_each(|x| x.thread = Some("fake-thread-1".into()))).unwrap();
    write_request(&e, &id, "t1.json.taken", "Belgeler");
    queue::run_engine(&e.qp, EngineOptions { mcp: Some(mcp_launcher()), ..e.opts() }).unwrap();
    assert_eq!(result_text(&e, &id).as_deref(), Some("All done."));
}

#[test]
fn teammate_events_reach_the_board() {
    let Some(e) = env() else { return };
    let id = e.add("a", "codex", None, "slow");
    let h = e.spawn(e.opts());
    wait_for("job running", || e.item(&id).state == State::Running);
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(dawnrun_core::team::events_file(&e.qp))
        .and_then(|mut f| std::io::Write::write_all(&mut f, "{\"agent\":\"claude\",\"text\":\"↳ \\\"a\\\" · Belgeler (Claude) başladı\"}\n".as_bytes()))
        .unwrap();
    h.join().unwrap();
    let board = e.board();
    let ev = board["events"].as_array().unwrap().iter().find(|v| v["text"].as_str().unwrap().contains("Belgeler (Claude) başladı")).expect("teammate event on the board");
    assert_eq!(ev["agent"], "claude");
}

#[test]
fn min_left_5h_setting_makes_that_agent_wait_while_others_run() {
    let Some(e) = env() else { return };
    std::fs::write(&e.qp.settings, r#"{"agents":{"codex":{"minLeft5h":50}}}"#).unwrap();
    let cx = e.add("cx", "codex", None, "happy");
    let cl = e.add("cl", "claude", None, "happy");
    let mut o = e.opts();
    // codex has 40 % left: above the default 10 %, below the configured 50 %
    o.quota = Box::new(FnQuota(Box::new(|a| if a == Agent::Codex { Some(lim(60.0, 10.0)) } else { None })));
    let h = e.spawn(o);
    wait_for("claude job done", || e.item(&cl).state == State::Done);
    wait_for("wait event", || e.has_event("Codex kota beklemesi — devam"));
    assert_eq!(e.item(&cx).state, State::Waiting);
    assert_eq!(e.item(&cx).runs, 0);
    queue::request_stop(&e.qp, false).unwrap();
    assert!(h.join().unwrap().stopped);
}

#[test]
fn stop_left_weekly_setting_stops_that_agent() {
    let Some(e) = env() else { return };
    std::fs::write(&e.qp.settings, r#"{"agents":{"codex":{"stopLeftWeekly":20}}}"#).unwrap();
    let cx = e.add("cx", "codex", None, "happy");
    let cl = e.add("cl", "claude", None, "happy");
    let mut o = e.opts();
    // codex has 15 % of the week left: fine by default (5 %), stopped at 20 %
    o.quota = Box::new(FnQuota(Box::new(|a| if a == Agent::Codex { Some(lim(10.0, 85.0)) } else { None })));
    let s = queue::run_engine(&e.qp, o).unwrap();
    assert_eq!(s.done, 1);
    assert_eq!(e.item(&cx).state, State::Waiting);
    assert_eq!(e.item(&cl).state, State::Done);
    assert!(e.has_event("Codex haftalık kotası bitmek üzere"));
}

#[test]
fn disabled_agent_keeps_its_jobs_waiting() {
    let Some(e) = env() else { return };
    std::fs::write(&e.qp.settings, r#"{"agents":{"claude":{"enabled":false}}}"#).unwrap();
    let cl = e.add("cl", "claude", None, "happy");
    let cx = e.add("cx", "codex", None, "happy");
    let s = queue::run_engine(&e.qp, e.opts()).unwrap();
    assert_eq!(s.done, 1);
    assert_eq!(e.item(&cl).state, State::Waiting);
    assert_eq!(e.item(&cl).runs, 0);
    assert_eq!(e.item(&cx).state, State::Done);
    assert!(e.records(&e.claude_rec).is_empty());
}

#[test]
fn claude_without_a_paid_plan_is_not_started() {
    let Some(e) = env() else { return };
    let y = e.add("y", "claude", None, "happy");
    let mut o = e.opts();
    o.claude = Some(Launcher {
        program: "node".into(),
        pre_args: vec![fake("fake-claude.mjs")],
        env: vec![("FAKE_RECORD".into(), e.claude_rec.to_string_lossy().into_owned()), ("FAKE_PLAN".into(), "none".into())],
    });
    let h = e.spawn(o);
    wait_for("no-plan message", || e.has_event("Claude Code"));
    queue::request_stop(&e.qp, true).unwrap();
    h.join().unwrap();
    assert_eq!(e.item(&y).state, State::Waiting);
    assert!(e.records(&e.claude_rec).is_empty());
}

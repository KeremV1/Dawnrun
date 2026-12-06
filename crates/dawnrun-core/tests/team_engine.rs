//! Team teammates run by the queue engine (`Members`), role fallback, lead warning and takeover text.
//! Fake agents (Node) play the teammates; tests skip without node.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use dawnrun_core::agents::Launcher;
use dawnrun_core::manifest::{self, Item};
use dawnrun_core::paths::QueuePaths;
use dawnrun_core::team::{self, Context, Members, Role, Team, HANDOFF_MARK};
use serde_json::{json, Value};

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

fn role(name: &str, agent: &str, model: Option<&str>) -> Role {
    Role { name: name.into(), agent: agent.into(), model: model.map(Into::into), effort: None }
}

fn the_team() -> Team {
    Team { roles: vec![role("Tasarım", "codex", Some("gpt-6.2-sol")), role("Belgeler", "claude", Some("haiku"))] }
}

fn fake_launcher(rec: String) -> team::LauncherFor {
    Box::new(move |a: &str| {
        let script = match a {
                    "claude" => "fake-claude.mjs",
                    "antigravity" => "fake-agy.mjs",
                    _ => "fake-app-server.mjs",
                };
        Some(Launcher { program: "node".into(), pre_args: vec![fake(script)], env: vec![("FAKE_RECORD".into(), rec.clone())] })
    })
}

struct Env {
    _tmp: tempfile::TempDir,
    qp: QueuePaths,
    cwd: PathBuf,
    rec: PathBuf,
}

fn env() -> Option<Env> {
    if !have_node() {
        return None;
    }
    // the engine resolves its language from settings/OS: pin it so the asserted log text is Turkish
    std::env::set_var("DAWNRUN_LANG", "tr");
    dawnrun_core::i18n::set("tr");
    let tmp = tempfile::tempdir().unwrap();
    let qp = QueuePaths::new(tmp.path().join("q"));
    qp.init().unwrap();
    let cwd = tmp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    manifest::update(&qp, |m| {
        m.items.push(Item {
            id: "job1".into(),
            title: "Site".into(),
            agent: Some("claude".into()),
            cwd: Some(cwd.to_string_lossy().into_owned()),
            team: Some(the_team()),
            ..Item::default()
        })
    })
    .unwrap();
    Some(Env { cwd, rec: tmp.path().join("rec.jsonl"), qp, _tmp: tmp })
}

impl Env {
    fn ctx(&self, engine: bool) -> Arc<Context> {
        Arc::new(Context {
            qp: self.qp.clone(),
            job_id: "job1".into(),
            job_title: "Site".into(),
            lead: "Claude · opus · high".into(),
            cwd: self.cwd.clone(),
            team: the_team(),
            launcher: fake_launcher(self.rec.to_string_lossy().into_owned()),
            engine,
            lead_agent: "claude".into(),
        })
    }

    fn session(&self, engine: bool, requests: &[Value]) -> Vec<Value> {
        let input = requests.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n";
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        team::serve(self.ctx(engine), Cursor::new(input), out.clone());
        let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
        let mut replies: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        replies.sort_by_key(|r| r["id"].as_i64().unwrap_or(0));
        replies
    }

    /// Runs `f` while a thread plays the engine: `Members::pump` in a loop.
    fn with_engine<R>(&self, f: impl FnOnce() -> R) -> R {
        let stop = Arc::new(AtomicBool::new(false));
        let (qp, rec, flag) = (self.qp.clone(), self.rec.to_string_lossy().into_owned(), stop.clone());
        let pump = std::thread::spawn(move || {
            let mut members = Members::new(qp, fake_launcher(rec));
            while !flag.load(Ordering::SeqCst) {
                members.pump();
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            members.pump();
            members.join_all();
            assert!(!members.busy());
        });
        let r = f();
        stop.store(true, Ordering::SeqCst);
        pump.join().unwrap();
        r
    }

    fn limits(&self, claude_used: f64) {
        let future = chrono::Utc::now().timestamp() + 3600;
        std::fs::write(&self.qp.claude_limits, json!({"primaryUsed": claude_used, "primaryResetsAt": future, "source": "run", "at": "x"}).to_string()).unwrap();
    }
}

fn call(id: i64, name: &str, args: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}})
}

fn text(reply: &Value) -> &str {
    reply["result"]["content"][0]["text"].as_str().unwrap()
}

#[test]
fn engine_mode_members_run_the_background_tasks() {
    let Some(e) = env() else { return };
    e.with_engine(|| {
        let r = e.session(true, &[
            call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:slow one", "background": true})),
            call(2, "delegate", json!({"role": "Tasarım", "task": "scenario:slow two", "background": true})),
        ]);
        let ids: Vec<&str> = r.iter().map(text).collect();
        assert!(ids.iter().any(|t| t.contains("task t1")) && ids.iter().any(|t| t.contains("task t2")), "{ids:?}");
        let w = e.session(true, &[call(1, "wait", json!({}))]);
        let w = text(&w[0]);
        assert!(w.contains(" · Belgeler\nSlow done.") && w.contains(" · Tasarım\nSlow done."), "{w}");
        // collected: nothing left to wait for
        assert_eq!(text(&e.session(true, &[call(1, "wait", json!({}))])[0]), "No background tasks to wait for.");
    });
    // The teammates (not the server) counted and reported: once per task.
    let c = team::task_counts(&e.qp, "job1");
    assert_eq!((c.started, c.done, c.failed), (2, 2, 0));
    let (events, _) = team::read_events(&e.qp, 0);
    assert_eq!(events.iter().filter(|ev| ev.text.contains("başladı")).count(), 2, "{events:?}");
}

#[test]
fn a_request_of_an_earlier_server_is_collected_by_a_later_one() {
    let Some(e) = env() else { return };
    // Server 1 files t1 and goes away (its lead hit the quota) before the result exists.
    let r = e.session(true, &[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:slow old", "background": true}))]);
    assert!(text(&r[0]).contains("task t1"));
    e.with_engine(|| {
        // Server 2 (the fallback lead) continues the numbering and waits for everything.
        let r = e.session(true, &[call(1, "delegate", json!({"role": "Tasarım", "task": "scenario:slow new", "background": true}))]);
        assert!(text(&r[0]).contains("task t2"), "{}", text(&r[0]));
        let w = e.session(true, &[call(1, "wait", json!({}))]);
        let w = text(&w[0]);
        assert!(w.contains("## t1 · Belgeler\nSlow done.") && w.contains("## t2 · Tasarım\nSlow done."), "{w}");
    });
}

#[test]
fn plain_delegate_in_engine_mode_waits_for_the_member() {
    let Some(e) = env() else { return };
    e.with_engine(|| {
        let r = e.session(true, &[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy x"}))]);
        assert_eq!(text(&r[0]), "All done.");
        assert_eq!(r[0]["result"]["isError"], false);
    });
}

#[test]
fn max_parallel_one_runs_requests_one_after_the_other() {
    let Some(e) = env() else { return };
    std::fs::write(&e.qp.settings, r#"{"team":{"maxParallel":1}}"#).unwrap();
    e.with_engine(|| {
        e.session(true, &[
            call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:slow one", "background": true})),
            call(2, "delegate", json!({"role": "Tasarım", "task": "scenario:slow two", "background": true})),
        ]);
        let w = e.session(true, &[call(1, "wait", json!({}))]);
        assert_eq!(text(&w[0]).matches("Slow done.").count(), 2);
    });
    let (events, _) = team::read_events(&e.qp, 0);
    assert!(events[0].text.contains("başladı") && events[1].text.contains("bitirdi") && events[2].text.contains("başladı"), "{events:?}");
}

#[test]
fn role_fallback_other_role_runs_the_task_elsewhere() {
    let Some(e) = env() else { return };
    e.limits(100.0);
    std::fs::write(&e.qp.settings, r#"{"team":{"roleFallback":"otherRole"}}"#).unwrap();
    let r = e.session(false, &[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy x"}))]);
    assert!(text(&r[0]).starts_with("(Role Belgeler had no quota; Role Tasarım did this task.)\nAll done."), "{}", text(&r[0]));
    let (events, _) = team::read_events(&e.qp, 0);
    assert!(events.iter().any(|ev| ev.text == "↪ \"Site\" · Belgeler kotasız, iş Tasarım rolüne verildi"), "{events:?}");
    assert_eq!(team::task_counts(&e.qp, "job1").started, 1);
}

#[test]
fn lead_does_it_lists_roles_with_quota() {
    let Some(e) = env() else { return };
    e.limits(100.0);
    let r = e.session(false, &[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy x"}))]);
    let t = text(&r[0]);
    assert!(t.starts_with("QUOTA EXHAUSTED: Belgeler (Claude)") && t.contains("Roles with quota now: Tasarım (Codex)"), "{t}");
}

#[test]
fn lead_warning_follows_the_handover_point() {
    let Some(e) = env() else { return };
    e.limits(95.0);
    let t = text(&e.session(false, &[call(1, "team", json!({}))])[0]).to_string();
    assert!(t.contains("⚠️ DAWNRUN: your own Claude quota is at 95% (handover point 90%)") && t.contains(&format!("exactly: {HANDOFF_MARK}")), "{t}");
    assert!(t.contains(".dawnrun/handover.md"));
    // Below the point: no warning.
    e.limits(80.0);
    assert!(!text(&e.session(false, &[call(1, "team", json!({}))])[0]).contains("DAWNRUN"));
    // 100 switches the handover off.
    e.limits(99.0);
    std::fs::write(&e.qp.settings, r#"{"team":{"fallbackLeadUsed":100}}"#).unwrap();
    assert!(!text(&e.session(false, &[call(1, "team", json!({}))])[0]).contains("DAWNRUN"));
    // One other agent still on: the warning stays.
    std::fs::write(&e.qp.settings, r#"{"agents":{"codex":{"enabled":false}}}"#).unwrap();
    assert!(text(&e.session(false, &[call(1, "team", json!({}))])[0]).contains("DAWNRUN"));
    // Every other agent switched off: nobody to hand over to.
    std::fs::write(&e.qp.settings, r#"{"agents":{"codex":{"enabled":false},"antigravity":{"enabled":false}}}"#).unwrap();
    assert!(!text(&e.session(false, &[call(1, "team", json!({}))])[0]).contains("DAWNRUN"));
}

#[test]
fn takeover_text_has_devir_and_uncollected_tasks() {
    let Some(e) = env() else { return };
    e.session(true, &[call(1, "delegate", json!({"role": "Belgeler", "task": "a", "background": true}))]);
    e.session(true, &[call(1, "delegate", json!({"role": "Tasarım", "task": "b", "background": true}))]);
    e.session(true, &[call(1, "delegate", json!({"role": "Tasarım", "task": "c", "background": true}))]);
    let res = e.qp.data.join("team").join("job1").join("results");
    std::fs::create_dir_all(&res).unwrap();
    std::fs::write(res.join("t2.json"), json!({"id": "t2", "role": "Tasarım", "text": "ok", "is_error": false, "collected": false, "ended": "x"}).to_string()).unwrap();
    std::fs::write(res.join("t3.json"), json!({"id": "t3", "role": "Tasarım", "text": "ok", "is_error": false, "collected": true, "ended": "x"}).to_string()).unwrap();
    std::fs::create_dir_all(e.cwd.join(".dawnrun")).unwrap();
    std::fs::write(e.cwd.join(".dawnrun").join("handover.md"), "Done: header. Left: footer.").unwrap();

    let t = team::takeover_text(&e.qp, "job1", &e.cwd, "Claude");
    assert!(t.starts_with("DAWNRUN TAKEOVER: the previous lead (Claude) handed this job over because its quota ran low."), "{t}");
    assert!(t.contains("t1 (Belgeler) running") && t.contains("t2 (Tasarım) finished, not collected") && !t.contains("t3 ("), "{t}");
    assert!(t.contains("Done: header. Left: footer."));
    std::fs::remove_file(e.cwd.join(".dawnrun").join("handover.md")).unwrap();
    assert!(!team::takeover_text(&e.qp, "job1", &e.cwd, "Codex").contains("handover.md ---"));
}

//! Codex runner against tests/fake-app-server.mjs (no real Codex, no quota). Port of tests/run-codex.test.mjs.
//! Skipped (with a note) when `node` is not on PATH.

use std::path::{Path, PathBuf};

use dawnrun_core::agents::{codex, Exit, Launcher, Limits, LiveStatus, RunResult, RunSpec};
use serde_json::Value;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn have_node() -> bool {
    let ok = std::process::Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("SKIP: node not found on PATH");
    }
    ok
}

struct Case {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    spec: RunSpec,
    record: PathBuf,
}

fn case(prompt: &str) -> Case {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let record = dir.join("record.jsonl");
    let fake = std::fs::canonicalize(root().join("tests").join("fake-app-server.mjs")).unwrap();
    let spec = RunSpec {
        launcher: Launcher {
            program: "node".into(),
            pre_args: vec![fake.to_string_lossy().trim_start_matches(r"\\?\").to_string()],
            env: vec![("FAKE_RECORD".into(), record.to_string_lossy().into_owned())],
        },
        cwd: dir.join("work").join("nested"), // does not exist yet: run must create it
        model: Some("m1".into()),
        effort: Some("low".into()),
        prompt: prompt.into(),
        title: None,
        thread: None,
        stop_file: None,
        log_file: dir.join("events.jsonl"),
        status_file: dir.join("status.json"),
        limits_file: None,
        images: vec![],
        mcp: None,
    };
    Case { _tmp: tmp, dir, spec, record }
}

impl Case {
    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.record)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    fn methods(&self) -> Vec<String> {
        self.records().iter().filter_map(|r| r["method"].as_str().map(String::from)).collect()
    }
    fn status(&self) -> LiveStatus {
        serde_json::from_str(&std::fs::read_to_string(&self.spec.status_file).unwrap()).unwrap()
    }
    fn log(&self) -> String {
        std::fs::read_to_string(&self.spec.log_file).unwrap()
    }
}

fn run(c: &Case) -> RunResult {
    codex::run(&c.spec)
}

#[test]
fn happy_path_exit_0_last_message_status_filtered_log() {
    if !have_node() {
        return;
    }
    let mut c = case("\u{feff}happy do the thing");
    c.spec.title = Some("Day 01".into());
    let r = run(&c);
    assert_eq!(r.exit, Exit::Done, "{r:?}");
    assert!(c.spec.cwd.exists(), "cwd created");
    assert_eq!(r.last_message, "All done.");
    assert_eq!(r.thread.as_deref(), Some("fake-thread-1"));
    let s = c.status();
    assert_eq!(s.state, "finished");
    assert_eq!(s.exit, Some(0));
    assert_eq!(s.thread_id.as_deref(), Some("fake-thread-1"));
    assert_eq!(s.turn_id.as_deref(), Some("fake-turn-1"));
    assert_eq!(s.title.as_deref(), Some("Day 01"));
    assert_eq!(s.model.as_deref(), Some("m1"));
    assert_eq!(s.effort.as_deref(), Some("low"));
    assert_eq!(s.activity.as_deref(), Some("All done."));
    assert!(s.pid > 0 && !s.cwd.is_empty() && !s.started_at.is_empty() && s.activity_at.is_some() && s.why.is_some());
    let log = c.log();
    assert!(!log.contains("delta"), "delta notifications skipped");
    assert!(!log.contains("WRONG THREAD"), "other threads skipped");
    let m = c.methods();
    assert!(m.contains(&"thread/start".to_string()) && m.contains(&"thread/name/set".to_string()) && !m.contains(&"thread/resume".to_string()));
    let recs = c.records();
    let ts = recs.iter().find(|x| x["method"] == "turn/start").unwrap();
    assert_eq!(ts["params"]["input"][0]["text"], "happy do the thing", "BOM stripped");
    assert_eq!(ts["params"]["effort"], "low");
    assert!(ts["params"].get("model").is_none(), "no model on a fresh thread");
    assert_eq!(ts["params"]["sandboxPolicy"]["type"], "workspaceWrite");
    let start = recs.iter().find(|x| x["method"] == "thread/start").unwrap();
    assert_eq!(start["params"]["model"], "m1");
    assert_eq!(start["params"]["approvalsReviewer"], "auto_review");
    let decline = recs.iter().find(|x| x["id"] == 1001 && x.get("method").is_none()).unwrap();
    assert_eq!(decline["result"], serde_json::json!({"decision": "decline"}), "approval request declined");
}

#[test]
fn resume_existing_thread_switches_model_on_turn_start() {
    if !have_node() {
        return;
    }
    let mut c = case("happy");
    c.spec.thread = Some("thread-abc".into());
    let r = run(&c);
    assert_eq!(r.exit, Exit::Done, "{r:?}");
    let m = c.methods();
    assert!(m.contains(&"thread/resume".to_string()) && !m.contains(&"thread/start".to_string()));
    let recs = c.records();
    let ts = recs.iter().find(|x| x["method"] == "turn/start").unwrap();
    assert_eq!(ts["params"]["threadId"], "thread-abc");
    assert_eq!(ts["params"]["model"], "m1");
    assert_eq!(c.status().thread_id.as_deref(), Some("thread-abc"));
}

#[test]
fn bogus_thread_exit_3_status_written() {
    if !have_node() {
        return;
    }
    let mut c = case("happy");
    c.spec.thread = Some("bogus-123".into());
    let r = run(&c);
    assert_eq!(r.exit, Exit::ResumeFailed, "{r:?}");
    assert!(r.last_message.starts_with("❌ thread/resume"), "{}", r.last_message);
    let s = c.status();
    assert_eq!((s.state.as_str(), s.exit), ("finished", Some(3)));
    assert!(!c.methods().contains(&"turn/start".to_string()));
}

#[test]
fn bogus_thread_with_stop_file_present_still_exit_3() {
    if !have_node() {
        return;
    }
    let mut c = case("happy");
    c.spec.thread = Some("bogus-9".into());
    c.spec.stop_file = Some(c.dir.join("STOP"));
    std::fs::write(c.dir.join("STOP"), "").unwrap();
    assert_eq!(run(&c).exit, Exit::ResumeFailed);
}

#[test]
fn stop_file_present_before_turn_sends_no_turn() {
    if !have_node() {
        return;
    }
    let mut c = case("happy");
    c.spec.stop_file = Some(c.dir.join("STOP"));
    std::fs::write(c.dir.join("STOP"), "").unwrap();
    let r = run(&c);
    assert_eq!(r.exit, Exit::Stopped, "{r:?}");
    assert!(!c.methods().contains(&"turn/start".to_string()), "turn/start must not be sent");
    assert_eq!(c.status().exit, Some(4));
}

#[test]
fn stop_file_created_mid_turn_interrupts_once() {
    if !have_node() {
        return;
    }
    let mut c = case("interrupt");
    let stop = c.dir.join("STOP");
    c.spec.stop_file = Some(stop.clone());
    let h = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        std::fs::write(stop, "").unwrap();
    });
    let r = run(&c);
    h.join().unwrap();
    assert_eq!(r.exit, Exit::Stopped, "{r:?}");
    let recs = c.records();
    let ti: Vec<_> = recs.iter().filter(|x| x["method"] == "turn/interrupt").collect();
    assert_eq!(ti.len(), 1, "interrupt sent once");
    assert_eq!(ti[0]["params"], serde_json::json!({"threadId": "fake-thread-1", "turnId": "fake-turn-1"}));
    let s = c.status();
    assert_eq!((s.exit, s.state.as_str()), (Some(4), "finished"));
}

#[test]
fn usage_limit_exit_5() {
    if !have_node() {
        return;
    }
    let c = case("limit");
    let r = run(&c);
    assert_eq!(r.exit, Exit::QuotaLimit, "{r:?}");
    assert!(r.last_message.starts_with("❌ ") && r.last_message.contains("usage limit"), "{}", r.last_message);
    assert_eq!(c.status().exit, Some(5));
}

#[test]
fn failed_turn_exit_1() {
    if !have_node() {
        return;
    }
    let r = run(&case("fail"));
    assert_eq!(r.exit, Exit::Failed, "{r:?}");
    assert!(r.last_message.contains("stream disconnected"), "{}", r.last_message);
}

#[test]
fn app_server_crash_exit_1() {
    if !have_node() {
        return;
    }
    let c = case("crash");
    let r = run(&c);
    assert_eq!(r.exit, Exit::Failed, "{r:?}");
    let s = c.status();
    assert_eq!(s.exit, Some(1));
    assert!(s.why.unwrap().contains("app-server exited"));
}

#[test]
fn local_images_are_sent_as_inputs() {
    if !have_node() {
        return;
    }
    let mut c = case("happy look at these");
    c.spec.images = vec![c.dir.join("a.png"), c.dir.join("b.png")];
    assert_eq!(run(&c).exit, Exit::Done);
    let recs = c.records();
    let ts = recs.iter().find(|x| x["method"] == "turn/start").unwrap();
    let input = ts["params"]["input"].as_array().unwrap();
    assert_eq!(input.len(), 3);
    assert_eq!(input[0]["type"], "text");
    assert_eq!(input[1]["type"], "localImage");
    assert_eq!(input[1]["path"], c.dir.join("a.png").to_string_lossy().as_ref());
    assert_eq!(input[2]["path"], c.dir.join("b.png").to_string_lossy().as_ref());
}

#[test]
fn rate_limits_notification_writes_limits_file() {
    if !have_node() {
        return;
    }
    let mut c = case("limits");
    let lf = c.dir.join("limits.json");
    c.spec.limits_file = Some(lf.clone());
    let r = run(&c);
    assert_eq!(r.exit, Exit::Done, "{r:?}");
    let l: Limits = serde_json::from_str(&std::fs::read_to_string(lf).unwrap()).unwrap();
    assert_eq!(l.source, "run");
    assert_eq!((l.primary_used, l.primary_resets_at), (12.0, Some(1795891200)));
    assert_eq!((l.weekly_used, l.weekly_resets_at), (Some(34.0), Some(1795950000)));
    assert!(!l.at.is_empty());
}

#[test]
fn small_model_probe_reads_limits_from_an_ephemeral_turn() {
    if !have_node() {
        return;
    }
    let c = case("happy");
    let l = codex::probe_limits(&c.spec.launcher, "gpt-6-luna", &c.dir).expect("limits");
    assert_eq!(l.source, "probe");
    assert_eq!((l.primary_used, l.weekly_used), (12.0, Some(34.0)));
    let rec = c.records();
    let start = rec.iter().find(|r| r["method"] == "thread/start").expect("thread/start");
    assert_eq!(start["params"]["ephemeral"], true);
    assert_eq!(start["params"]["model"], "gpt-6-luna");
    let turn = rec.iter().find(|r| r["method"] == "turn/start").expect("turn/start");
    assert_eq!(turn["params"]["effort"], "low");
}

#[test]
fn uncreatable_cwd_is_bad_args() {
    if !have_node() {
        return;
    }
    let mut c = case("happy");
    let blocker = c.dir.join("file");
    std::fs::write(&blocker, "x").unwrap();
    c.spec.cwd = blocker.join("sub");
    assert_eq!(run(&c).exit, Exit::BadArgs);
}

#[test]
fn missing_program_is_bad_args() {
    let mut c = case("happy");
    c.spec.launcher = Launcher::exe(c.dir.join("no-such-program.exe"));
    let r = run(&c);
    assert_eq!(r.exit, Exit::BadArgs, "{r:?}");
    assert_eq!(c.status().exit, Some(2));
}

/// Manual check against the real codex.exe (free: initialize + account/rateLimits/read only).
/// `cargo test -p dawnrun-core --test codex_runner -- --ignored --nocapture`
#[test]
#[ignore]
fn real_codex_read_limits() {
    let exe = dawnrun_core::agents::find_codex().expect("codex not found");
    let l = codex::read_limits(&Launcher::exe(exe)).expect("read_limits returned None");
    println!("{}", serde_json::to_string(&l).unwrap());
}

#[test]
fn team_mcp_server_in_thread_config_and_its_approvals_accepted() {
    if !have_node() {
        return;
    }
    let mut c = case("elicit");
    c.spec.mcp = Some(dawnrun_core::agents::McpServer { name: "dawnrun".into(), command: "dr.exe".into(), args: vec!["--mcp".into(), "--job".into(), "j1".into()] });
    let r = run(&c);
    assert_eq!(r.exit, Exit::Done, "{r:?}");
    let recs = c.records();
    let start = recs.iter().find(|x| x["method"] == "thread/start").unwrap();
    let cfg = &start["params"]["config"];
    assert_eq!(cfg["sandbox_workspace_write"]["network_access"], true, "existing overrides kept");
    let srv = &cfg["mcp_servers"]["dawnrun"];
    assert_eq!(srv["command"], "dr.exe");
    assert_eq!(srv["args"], serde_json::json!(["--mcp", "--job", "j1"]));
    assert!(srv["tool_timeout_sec"].as_u64().unwrap() >= 3600);
    let ours = recs.iter().find(|x| x["id"] == 901 && x.get("method").is_none()).unwrap();
    assert_eq!(ours["result"]["action"], "accept");
    let other = recs.iter().find(|x| x["id"] == 902 && x.get("method").is_none()).unwrap();
    assert_eq!(other["result"]["action"], "decline");
}

#[test]
fn team_mcp_server_on_resume_too() {
    if !have_node() {
        return;
    }
    let mut c = case("happy");
    c.spec.thread = Some("thread-abc".into());
    c.spec.mcp = Some(dawnrun_core::agents::McpServer { name: "dawnrun".into(), command: "dr.exe".into(), args: vec![] });
    assert_eq!(run(&c).exit, Exit::Done);
    let recs = c.records();
    let resume = recs.iter().find(|x| x["method"] == "thread/resume").unwrap();
    assert_eq!(resume["params"]["config"]["mcp_servers"]["dawnrun"]["command"], "dr.exe");
}

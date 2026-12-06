//! The Antigravity (`agy`) runner against tests/fake-agy.mjs (no real agy, no quota).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use dawnrun_core::agents::antigravity::{self, Pool};
use dawnrun_core::agents::{Exit, Launcher, Limits, LiveStatus, McpServer, RunSpec};
use serde_json::Value;

fn node_ok() -> bool {
    let ok = Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        println!("SKIP: node not found");
    }
    ok
}

fn fake_path() -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("tests").join("fake-agy.mjs").canonicalize().unwrap();
    p.display().to_string().trim_start_matches(r"\\?\").to_string()
}

fn launcher(env: Vec<(String, String)>) -> Launcher {
    Launcher { program: "node".into(), pre_args: vec![fake_path()], env }
}

struct Case {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    spec: RunSpec,
}

impl Case {
    fn new(prompt: &str) -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let spec = RunSpec {
            launcher: launcher(vec![("FAKE_RECORD".into(), dir.join("record.jsonl").display().to_string())]),
            cwd: dir.join("work").join("nested"),
            model: Some("gemini-4-neon-low".into()),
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
        Case { _tmp: tmp, dir, spec }
    }
    fn status(&self) -> LiveStatus {
        serde_json::from_str(&std::fs::read_to_string(&self.spec.status_file).unwrap()).unwrap()
    }
    fn log(&self) -> String {
        std::fs::read_to_string(&self.spec.log_file).unwrap()
    }
    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("record.jsonl"))
            .map(|s| s.lines().filter(|l| !l.is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect())
            .unwrap_or_default()
    }
}

fn arg_after<'a>(argv: &'a [Value], key: &str) -> Option<&'a str> {
    let i = argv.iter().position(|a| a == key)?;
    argv.get(i + 1)?.as_str()
}

fn all_after<'a>(argv: &'a [Value], key: &str) -> Vec<&'a str> {
    argv.iter().enumerate().filter(|(_, a)| *a == key).filter_map(|(i, _)| argv.get(i + 1)?.as_str()).collect()
}

#[test]
fn happy_path_and_argv() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("\u{feff}do the thing");
    c.spec.title = Some("Day 01".into());
    let r = antigravity::run(&c.spec);
    assert_eq!(r.exit, Exit::Done, "{r:?}");
    assert!(c.spec.cwd.exists(), "cwd created");
    assert_eq!(r.last_message, "Hello world");
    assert_eq!(r.thread.as_deref(), Some("agy-conv-1"));
    let s = c.status();
    assert_eq!(s.state, "finished");
    assert_eq!(s.exit, Some(0));
    assert_eq!(s.thread_id.as_deref(), Some("agy-conv-1"));
    assert_eq!(s.title.as_deref(), Some("Day 01"));
    assert_eq!(s.model.as_deref(), Some("gemini-4-neon-low"));
    assert_eq!(s.effort.as_deref(), Some("low"));
    assert_eq!(s.activity.as_deref(), Some("Hello world"));
    assert!(s.pid > 0 && !s.cwd.is_empty() && !s.started_at.is_empty() && s.activity_at.is_some() && s.why.is_some());
    let log = c.log();
    assert!(log.lines().count() >= 5, "events logged: {log}");
    assert!(log.contains("\"event\":\"init\"") && log.contains("npm test"));

    let rec = &c.records()[0];
    let a = rec["argv"].as_array().unwrap();
    assert_eq!(arg_after(a, "--input-format"), Some("stream-json"));
    assert_eq!(arg_after(a, "--output-format"), Some("stream-json"));
    assert_eq!(arg_after(a, "--model"), Some("gemini-4-neon-low"));
    assert!(!a.iter().any(|x| x == "--effort"), "effort is part of the model slug");
    assert!(!a.iter().any(|x| x == "--dangerously-skip-permissions"));
    assert!(!a.iter().any(|x| x == "--conversation"), "no --conversation on a fresh run");
    let cwd = rec["cwd"].as_str().unwrap().replace('\\', "/").to_lowercase();
    assert!(cwd.ends_with("work/nested"), "cwd = spec.cwd: {cwd}");

    // stdin: one valid JSON line, no BOM, even though the prompt started with U+FEFF
    let stdin = rec["stdin"].as_str().unwrap();
    assert!(!stdin.contains('\u{feff}'));
    assert!(stdin.ends_with('\n') && stdin.trim_end().lines().count() == 1);
    let v: Value = serde_json::from_str(stdin.trim_end()).unwrap();
    assert_eq!(v["event"], "user");
    assert_eq!(v["message"]["content"][0]["type"], "text");
    assert_eq!(v["message"]["content"][0]["text"], "do the thing");
}

#[test]
fn model_omitted_when_none() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("hi");
    c.spec.model = None;
    assert_eq!(antigravity::run(&c.spec).exit, Exit::Done);
    let a = c.records()[0]["argv"].as_array().unwrap().clone();
    assert!(!a.iter().any(|x| x == "--model"));
}

#[test]
fn resume_passes_conversation_and_keeps_id() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("continue");
    c.spec.thread = Some("agy-conv-9".into());
    let r = antigravity::run(&c.spec);
    assert_eq!(r.exit, Exit::Done, "{r:?}");
    assert_eq!(r.thread.as_deref(), Some("agy-conv-9"));
    assert_eq!(arg_after(c.records()[0]["argv"].as_array().unwrap(), "--conversation"), Some("agy-conv-9"));
}

#[test]
fn bad_resume_is_resume_failed() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("continue");
    c.spec.thread = Some("BAD".into());
    let r = antigravity::run(&c.spec);
    assert_eq!(r.exit, Exit::ResumeFailed, "{r:?}");
    assert_eq!(c.status().exit, Some(3));
}

#[test]
fn quota_is_exit_5() {
    if !node_ok() {
        return;
    }
    let c = Case::new("QUOTA now");
    let r = antigravity::run(&c.spec);
    assert_eq!(r.exit, Exit::QuotaLimit, "{r:?}");
    assert_eq!(r.resets_at, None);
    assert!(r.last_message.starts_with('❌') && r.last_message.contains("usage limit"));
    assert_eq!(c.status().exit, Some(5));
}

#[test]
fn failure_is_failed_with_message() {
    if !node_ok() {
        return;
    }
    let c = Case::new("FAIL now");
    let r = antigravity::run(&c.spec);
    assert_eq!(r.exit, Exit::Failed, "{r:?}");
    assert!(r.last_message.starts_with("❌") && r.last_message.contains("boom"), "{}", r.last_message);
}

#[test]
fn exit_without_result_is_failed() {
    if !node_ok() {
        return;
    }
    let c = Case::new("NORESULT");
    let r = antigravity::run(&c.spec);
    assert_eq!(r.exit, Exit::Failed, "{r:?}");
    assert!(r.last_message.starts_with("❌"));
    assert!(r.why.contains("without a result"));
}

#[test]
fn stop_file_mid_run_is_stopped() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("HANG");
    let stop = c.dir.join("STOP");
    c.spec.stop_file = Some(stop.clone());
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        std::fs::write(stop, "").unwrap();
    });
    let t0 = Instant::now();
    let r = antigravity::run(&c.spec);
    t.join().unwrap();
    assert_eq!(r.exit, Exit::Stopped, "{r:?}");
    assert!(t0.elapsed() < Duration::from_secs(15));
    let s = c.status();
    assert_eq!((s.exit, s.state.as_str()), (Some(4), "finished"));
    assert_eq!(s.thread_id.as_deref(), Some("agy-conv-1"));
}

#[test]
fn stop_file_before_start_does_not_spawn() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("hi");
    let stop = c.dir.join("STOP");
    std::fs::write(&stop, "").unwrap();
    c.spec.stop_file = Some(stop);
    let r = antigravity::run(&c.spec);
    assert_eq!(r.exit, Exit::Stopped, "{r:?}");
    assert!(c.records().is_empty());
}

#[test]
fn missing_program_is_bad_args() {
    let mut c = Case::new("hi");
    c.spec.launcher = Launcher::exe("definitely-not-a-real-program-xyz");
    let r = antigravity::run(&c.spec);
    assert_eq!(r.exit, Exit::BadArgs, "{r:?}");
}

#[test]
fn team_mcp_config_lives_next_to_status_file() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("hi");
    c.spec.mcp = Some(McpServer { name: "dawnrun".into(), command: "dawnrun-app.exe".into(), args: vec!["--mcp".into(), "--x".into()] });
    let r = antigravity::run(&c.spec);
    assert_eq!(r.exit, Exit::Done, "{r:?}");
    let dir = c.dir.join("status.agy");
    assert!(dir.join(".agents").join("mcp_config.json").exists());
    assert!(!c.spec.cwd.join(".agents").exists(), "nothing written into the job's folder");
    let rec = &c.records()[0];
    let a = rec["argv"].as_array().unwrap();
    assert!(all_after(a, "--add-dir").iter().any(|d| Path::new(d).ends_with("status.agy")), "{a:?}");
    let settings: Value = serde_json::from_str(arg_after(a, "--settings").unwrap()).unwrap();
    assert_eq!(settings["permissions"]["allow"][0], "mcp(dawnrun/*)");
    let s = &rec["mcp"]["mcpServers"]["dawnrun"];
    assert_eq!(s["command"], "dawnrun-app.exe");
    assert_eq!(s["args"], serde_json::json!(["--mcp", "--x"]));
    assert_eq!(s["timeoutSeconds"], dawnrun_core::agents::MCP_TOOL_TIMEOUT_SECS);
}

#[test]
fn image_folders_outside_cwd_are_added_once() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("hi");
    let imgs = c.dir.join("imgs");
    c.spec.images = vec![imgs.join("a.png"), imgs.join("b.png"), c.spec.cwd.join("inside.png")];
    assert_eq!(antigravity::run(&c.spec).exit, Exit::Done);
    let rec = &c.records()[0];
    let dirs = all_after(rec["argv"].as_array().unwrap(), "--add-dir");
    assert_eq!(dirs.len(), 1, "{dirs:?}");
    assert!(Path::new(dirs[0]).ends_with("imgs"));
    assert!(rec.get("settings").is_none(), "no --settings without a team");
}

#[test]
fn limits_file_gets_the_models_pool() {
    if !node_ok() {
        return;
    }
    let read = |p: &Path| -> Limits { serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap() };

    let mut c = Case::new("hi");
    let lim = c.dir.join("limits.json");
    c.spec.limits_file = Some(lim.clone());
    assert_eq!(antigravity::run(&c.spec).exit, Exit::Done);
    let g = read(&lim);
    assert_eq!(g.primary_used, 0.0);
    assert_eq!(g.weekly_used, Some(0.0));
    assert_eq!(g.source, "live");

    let mut c = Case::new("hi");
    let lim = c.dir.join("limits.json");
    c.spec.limits_file = Some(lim.clone());
    c.spec.model = Some("claude-opus-5-5-high".into());
    assert_eq!(antigravity::run(&c.spec).exit, Exit::Done);
    let t = read(&lim);
    assert_eq!(t.weekly_used, Some(78.9));
    assert_eq!(t.primary_resets_at, None);
    assert_eq!(t.weekly_window_mins, Some(10080));
}

#[test]
fn limits_failure_is_noted_not_fatal() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("hi");
    c.spec.launcher.env.push(("FAKE_AGY_USAGE".into(), "fail".into()));
    let lim = c.dir.join("limits.json");
    c.spec.limits_file = Some(lim.clone());
    assert_eq!(antigravity::run(&c.spec).exit, Exit::Done);
    assert!(!lim.exists());
    assert!(c.log().contains("limits-failed"));
}

#[test]
fn read_usage_and_models_helpers() {
    if !node_ok() {
        return;
    }
    let p = antigravity::read_usage(&launcher(vec![])).unwrap();
    assert!(p.get(Pool::Gemini).is_some() && p.get(Pool::ThirdParty).is_some());
    assert_eq!(p.get(Pool::ThirdParty).unwrap().primary_resets_at, None, "1970 reset");
    assert!(antigravity::read_usage(&launcher(vec![("FAKE_AGY_USAGE".into(), "fail".into())])).is_none());
    assert!(antigravity::read_usage(&Launcher::exe("definitely-not-a-real-program-xyz")).is_none());

    let m = antigravity::list_models(&launcher(vec![])).unwrap();
    assert_eq!(m.len(), 3);
    assert_eq!(m[0], ("gemini-4-neon-high".to_string(), "Gemini 4 Neon (High)".to_string()));
}

#[test]
fn ask_returns_the_response() {
    if !node_ok() {
        return;
    }
    let r = antigravity::ask(&launcher(vec![]), Some("gemini-4-neon-low"), "Be brief.", "say hi", Duration::from_secs(20));
    assert_eq!(r.as_deref(), Ok("Hello world"));
    // the system text comes first in the one prompt, so its first word picks the fake's scenario
    let f = antigravity::ask(&launcher(vec![]), None, "FAIL", "x", Duration::from_secs(20));
    assert_eq!(f, Err("boom".to_string()));
}

#[test]
fn ask_times_out_without_hanging() {
    if !node_ok() {
        return;
    }
    let t0 = Instant::now();
    let r = antigravity::ask(&launcher(vec![]), None, "HANG", "x", Duration::from_secs(2));
    assert!(r.is_err());
    assert!(t0.elapsed() < Duration::from_secs(10));
}

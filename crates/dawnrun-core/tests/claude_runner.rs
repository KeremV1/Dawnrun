//! Port of tests/run-claude.test.mjs: the Claude runner against tests/fake-claude.mjs (no real Claude, no quota).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use dawnrun_core::agents::{claude, find_claude, Exit, Launcher, Limits, LiveStatus, RunSpec};
use serde_json::Value;

fn node_ok() -> bool {
    let ok = Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        println!("SKIP: node not found");
    }
    ok
}

fn fake_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("tests").join("fake-claude.mjs").canonicalize().unwrap()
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
        // Windows: strip the \\?\ prefix canonicalize adds, node does not mind it but keep paths plain.
        let fake = fake_path().display().to_string().trim_start_matches(r"\\?\").to_string();
        let launcher = Launcher {
            program: "node".into(),
            pre_args: vec![fake],
            env: vec![
                ("FAKE_RECORD".into(), dir.join("record.jsonl").display().to_string()),
                ("FAKE_PIDFILE".into(), dir.join("grandchild.pid").display().to_string()),
            ],
        };
        let spec = RunSpec {
            launcher,
            cwd: dir.join("work").join("nested"),
            model: Some("haiku".into()),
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

fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
    } else {
        Command::new("kill").args(["-0", &pid.to_string()]).status().is_ok_and(|s| s.success())
    }
}

fn arg_after<'a>(argv: &'a [Value], key: &str) -> Option<&'a str> {
    let i = argv.iter().position(|a| a == key)?;
    argv.get(i + 1)?.as_str()
}

#[test]
fn happy_path() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("\u{feff}happy do the thing");
    c.spec.title = Some("Day 01".into());
    let limits = c.dir.join("limits.json");
    c.spec.limits_file = Some(limits.clone());
    let r = claude::run(&c.spec);
    assert_eq!(r.exit, Exit::Done, "{r:?}");
    assert!(c.spec.cwd.exists(), "cwd created");
    assert_eq!(r.last_message, "All done.");
    assert_eq!(r.thread.as_deref(), Some("fake-session-1"));
    let s = c.status();
    assert_eq!(s.state, "finished");
    assert_eq!(s.exit, Some(0));
    assert_eq!(s.thread_id.as_deref(), Some("fake-session-1"));
    assert_eq!(s.turn_id, None);
    assert_eq!(s.title.as_deref(), Some("Day 01"));
    assert_eq!(s.model.as_deref(), Some("haiku"));
    assert_eq!(s.effort.as_deref(), Some("low"));
    assert_eq!(s.activity.as_deref(), Some("All done."));
    assert!(s.pid > 0 && !s.cwd.is_empty() && !s.started_at.is_empty() && s.activity_at.is_some() && s.why.is_some());
    let log = c.log();
    assert!(!log.contains("HOOK NOISE"), "hook_response skipped");
    assert!(!log.contains("STREAM NOISE"), "stream_event skipped");
    assert!(log.contains("\"subtype\":\"init\""), "init logged");
    let lim: Limits = serde_json::from_str(&std::fs::read_to_string(limits).unwrap()).unwrap();
    assert_eq!(lim.primary_used, 7.0);
    assert_eq!(lim.primary_resets_at, Some(1795891200));
    assert_eq!(lim.weekly_used, Some(67.3));
    assert_eq!(lim.weekly_resets_at, Some(1795950000));
    assert_eq!(lim.source, "run");
    assert!(!lim.at.is_empty());
    let rec = &c.records()[0];
    assert_eq!(rec["stdin"], "happy do the thing", "prompt via stdin, BOM stripped");
    let a = rec["argv"].as_array().unwrap();
    assert!(a.iter().any(|x| x == "-p") && a.iter().any(|x| x == "--verbose"));
    assert_eq!(arg_after(a, "--output-format"), Some("stream-json"));
    assert_eq!(arg_after(a, "--input-format"), Some("text"));
    assert_eq!(arg_after(a, "--model"), Some("haiku"));
    assert_eq!(arg_after(a, "--effort"), Some("low"));
    assert_eq!(arg_after(a, "--permission-mode"), Some("auto"));
    assert_eq!(arg_after(a, "--permission-prompts"), Some("none"));
    assert!(!a.iter().any(|x| x == "--resume"), "no --resume on a fresh run");
}

#[test]
fn model_and_effort_omitted_when_none() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("happy");
    c.spec.model = None;
    c.spec.effort = None;
    assert_eq!(claude::run(&c.spec).exit, Exit::Done);
    let a = c.records()[0]["argv"].as_array().unwrap().clone();
    assert!(!a.iter().any(|x| x == "--model" || x == "--effort"));
}

#[test]
fn assistant_blocks_reach_the_log() {
    if !node_ok() {
        return;
    }
    let c = Case::new("happy");
    assert_eq!(claude::run(&c.spec).exit, Exit::Done);
    let log = c.log();
    for w in ["\"name\":\"Bash\"", "\"name\":\"Edit\"", "\"name\":\"Grep\"", "\"type\":\"thinking\""] {
        assert!(log.contains(w), "{w}");
    }
}

#[test]
fn resume_passes_flag_and_keeps_thread() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("happy");
    c.spec.thread = Some("sess-abc".into());
    let r = claude::run(&c.spec);
    assert_eq!(r.exit, Exit::Done, "{r:?}");
    assert_eq!(arg_after(c.records()[0]["argv"].as_array().unwrap(), "--resume"), Some("sess-abc"));
    assert_eq!(c.status().thread_id.as_deref(), Some("sess-abc"));
    assert_eq!(r.thread.as_deref(), Some("sess-abc"));
}

#[test]
fn bogus_resume_exit_3() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("happy");
    c.spec.thread = Some("bogus-123".into());
    let r = claude::run(&c.spec);
    assert_eq!(r.exit, Exit::ResumeFailed, "{r:?}");
    assert!(r.last_message.starts_with("❌ resume failed"), "{}", r.last_message);
    assert!(r.last_message.contains("No conversation found"));
    let s = c.status();
    assert_eq!(s.state, "finished");
    assert_eq!(s.exit, Some(3));
}

#[test]
fn stop_file_before_start_does_not_spawn() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("happy");
    let stop = c.dir.join("STOP");
    std::fs::write(&stop, "").unwrap();
    c.spec.stop_file = Some(stop);
    let r = claude::run(&c.spec);
    assert_eq!(r.exit, Exit::Stopped, "{r:?}");
    assert!(c.records().is_empty(), "claude must not be spawned");
    assert_eq!(c.status().exit, Some(4));
}

#[test]
fn stop_file_mid_run_kills_tree() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("interrupt");
    let stop = c.dir.join("STOP");
    c.spec.stop_file = Some(stop.clone());
    let t = std::thread::spawn({
        let stop = stop.clone();
        move || {
            std::thread::sleep(Duration::from_millis(1500));
            std::fs::write(stop, "").unwrap();
        }
    });
    let t0 = Instant::now();
    let r = claude::run(&c.spec);
    t.join().unwrap();
    assert_eq!(r.exit, Exit::Stopped, "{r:?}");
    assert!(t0.elapsed() < Duration::from_secs(15));
    let s = c.status();
    assert_eq!(s.exit, Some(4));
    assert_eq!(s.state, "finished");
    let gpid: u32 = std::fs::read_to_string(c.dir.join("grandchild.pid")).unwrap().trim().parse().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(!alive(gpid), "grandchild {gpid} must be dead");
}

#[test]
fn rejected_rate_limit_event_exit_5() {
    if !node_ok() {
        return;
    }
    let c = Case::new("limit_event");
    let r = claude::run(&c.spec);
    assert_eq!(r.exit, Exit::QuotaLimit, "{r:?}");
    assert_eq!(r.resets_at, Some(1795891200));
    let s = c.status();
    assert_eq!(s.exit, Some(5));
    assert_eq!(s.resets_at, Some(1795891200));
}

#[test]
fn limit_text_exit_5() {
    if !node_ok() {
        return;
    }
    let c = Case::new("limit_text");
    let r = claude::run(&c.spec);
    assert_eq!(r.exit, Exit::QuotaLimit, "{r:?}");
    assert!(r.last_message.starts_with("❌ ") && r.last_message.contains("hit your session limit"), "{}", r.last_message);
    assert_eq!(c.status().exit, Some(5));
}

#[test]
fn failed_result_exit_1() {
    if !node_ok() {
        return;
    }
    let c = Case::new("fail");
    let r = claude::run(&c.spec);
    assert_eq!(r.exit, Exit::Failed, "{r:?}");
    assert!(r.last_message.starts_with("❌ ran out of turns"), "{}", r.last_message);
}

#[test]
fn a_passing_login_error_is_tried_again() {
    if !node_ok() {
        return;
    }
    let runs = |c: &Case| std::fs::read_to_string(c.dir.join("record.jsonl")).unwrap().lines().count();
    let mut c = Case::new("signed_out");
    c.spec.launcher.env.push(("FAKE_LOGIN_FAILS".into(), "1".into()));
    let r = claude::run(&c.spec);
    assert_eq!((r.exit, r.last_message.as_str()), (Exit::Done, "Back in."));
    assert_eq!(runs(&c), 2);
    // really signed out: reported at once
    let mut c = Case::new("signed_out");
    c.spec.launcher.env.push(("FAKE_LOGGED_IN".into(), "0".into()));
    let r = claude::run(&c.spec);
    assert_eq!(r.exit, Exit::Failed, "{r:?}");
    assert!(r.last_message.contains("Not logged in"), "{}", r.last_message);
    assert_eq!(runs(&c), 1);
}

#[test]
fn crash_exit_1() {
    if !node_ok() {
        return;
    }
    let c = Case::new("crash");
    let r = claude::run(&c.spec);
    assert_eq!(r.exit, Exit::Failed, "{r:?}");
    let s = c.status();
    assert_eq!(s.exit, Some(1));
    assert!(s.why.unwrap().contains("exited (9)"));
}

#[test]
fn uncreatable_cwd_is_bad_args() {
    let mut c = Case::new("happy");
    let file = c.dir.join("afile");
    std::fs::write(&file, "x").unwrap();
    c.spec.cwd = file.join("sub");
    assert_eq!(claude::run(&c.spec).exit, Exit::BadArgs);
}

#[test]
fn missing_program_is_bad_args() {
    let mut c = Case::new("happy");
    c.spec.launcher = Launcher::exe("definitely-not-a-real-program-xyz");
    let r = claude::run(&c.spec);
    assert_eq!(r.exit, Exit::BadArgs, "{r:?}");
}

#[test]
fn probe_limits_shape_and_args() {
    if !node_ok() {
        return;
    }
    let c = Case::new("x");
    let t0 = Instant::now();
    let l = claude::probe_limits(&c.spec.launcher).expect("limits");
    assert!(t0.elapsed() < Duration::from_secs(10), "fast");
    assert_eq!(l.primary_used, 7.0);
    assert_eq!(l.weekly_used, Some(67.3));
    assert_eq!(l.primary_resets_at, Some(1795891200));
    assert_eq!(l.weekly_resets_at, Some(1795950000));
    assert_eq!(l.source, "probe");
    assert!(!l.at.is_empty());
    let a = c.records()[0]["argv"].as_array().unwrap().clone();
    assert_eq!(arg_after(&a, "-p"), Some("."));
    assert_eq!(arg_after(&a, "--model"), Some("haiku"));
    for f in ["--max-turns", "--no-session-persistence", "--disable-slash-commands", "--strict-mcp-config"] {
        assert!(a.iter().any(|x| x == f), "{f}");
    }
}

#[test]
fn usage_command_reads_limits_without_a_model_turn() {
    if !node_ok() {
        return;
    }
    let c = Case::new("x");
    let l = claude::read_usage(&c.spec.launcher).expect("limits");
    assert_eq!(l.primary_used, 80.0);
    assert_eq!(l.primary_resets_at, Some(1796033400)); // 2026-11-30T10:10:00Z
    assert_eq!(l.weekly_used, Some(43.0), "the all-models weekly row, not a per-model one");
    assert_eq!(l.weekly_resets_at, Some(1796554800));
    assert_eq!(l.source, "usage");
    let rec = &c.records()[0];
    assert!(rec["stdin"].as_str().unwrap().contains("\"/usage\""));
    let a = rec["argv"].as_array().unwrap();
    assert_eq!(arg_after(a, "--input-format"), Some("stream-json"));
    assert!(!a.iter().any(|x| x == "--disable-slash-commands"));
}

#[test]
fn usage_command_missing_gives_none() {
    if !node_ok() {
        return;
    }
    let mut c = Case::new("x");
    c.spec.launcher.env.push(("FAKE_NO_USAGE".into(), "1".into()));
    assert!(claude::read_usage(&c.spec.launcher).is_none());
}

#[test]
#[ignore = "uses real Claude quota"]
fn real_claude_smoke() {
    let Some(exe) = find_claude() else {
        println!("SKIP: claude not found");
        return;
    };
    let launcher = Launcher::exe(exe);
    let mut c = Case::new("Reply with just: ok");
    c.spec.launcher = launcher.clone();
    c.spec.model = Some("haiku".into());
    c.spec.effort = None;
    c.spec.cwd = c.dir.join("cwd");
    let limits = c.dir.join("limits.json");
    c.spec.limits_file = Some(limits.clone());
    let r = claude::run(&c.spec);
    println!("RUN RESULT: {r:?}");
    println!("STATUS: {:?}", c.status());
    println!("LIMITS FILE: {:?}", std::fs::read_to_string(&limits).ok());
    assert_eq!(r.exit, Exit::Done);
    let p = claude::probe_limits(&launcher);
    println!("PROBE: {p:?}");
    assert!(p.is_some());
}

// ---- status line (stdin of Claude Code's statusLine command)

#[test]
fn statusline_reads_both_windows() {
    let v: Value = serde_json::json!({
        "model": { "display_name": "Opus 5.5" },
        "workspace": { "current_dir": r"C:\Users\x\Projects\Dawnrun" },
        "rate_limits": {
            "five_hour": { "used_percentage": 23.5, "resets_at": 1738425600 },
            "seven_day": { "used_percentage": 41.2, "resets_at": 1738857600 }
        }
    });
    let l = claude::limits_from_statusline(&v).unwrap();
    assert_eq!(l.primary_used, 23.5);
    assert_eq!(l.primary_resets_at, Some(1738425600));
    assert_eq!(l.weekly_used, Some(41.2));
    assert_eq!(l.weekly_resets_at, Some(1738857600));
    assert_eq!(l.source, "statusline");
    dawnrun_core::i18n::set("tr");
    assert_eq!(claude::statusline_text(&v, Some(&l)), "Opus 5.5 · Dawnrun · 5 sa %24 dolu · hafta %41 dolu");
}

#[test]
fn statusline_without_limits_writes_nothing() {
    let v: Value = serde_json::json!({ "model": { "display_name": "Haiku" }, "cwd": "/home/a/proj/" });
    assert!(claude::limits_from_statusline(&v).is_none());
    assert!(claude::limits_from_statusline(&serde_json::json!({ "rate_limits": {} })).is_none());
    assert_eq!(claude::statusline_text(&v, None), "Haiku · proj");
}

#[test]
fn statusline_dropped_five_hour_window_counts_as_reset() {
    let v: Value = serde_json::json!({ "rate_limits": { "seven_day": { "used_percentage": 80, "resets_at": 1 } } });
    let l = claude::limits_from_statusline(&v).unwrap();
    assert_eq!(l.primary_used, 0.0);
    assert_eq!(l.primary_resets_at, None);
    assert_eq!(l.weekly_used, Some(80.0));
}

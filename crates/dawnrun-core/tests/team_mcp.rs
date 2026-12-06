//! Dawnrun's team MCP server, in-process, with the fake agents as teammates (no real model, no quota).

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dawnrun_core::agents::Launcher;
use dawnrun_core::paths::QueuePaths;
use dawnrun_core::team::{self, Context, Role, Team};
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
    Some(Env { cwd: tmp.path().join("work"), rec: tmp.path().join("rec.jsonl"), qp, _tmp: tmp })
}

fn role(name: &str, agent: &str, model: Option<&str>) -> Role {
    Role { name: name.into(), agent: agent.into(), model: model.map(Into::into), effort: None }
}

impl Env {
    fn ctx(&self) -> Arc<Context> {
        let rec = self.rec.to_string_lossy().into_owned();
        Arc::new(Context {
            qp: self.qp.clone(),
            job_id: "job1".into(),
            job_title: "Site".into(),
            lead: "Claude · opus · high".into(),
            cwd: self.cwd.clone(),
            team: Team { roles: vec![role("Tasarım", "codex", Some("gpt-6.2-sol")), role("Belgeler", "claude", Some("haiku")), role("Görsel", "antigravity", Some("gemini-4-neon")), role("  ", "codex", None)] },
            launcher: Box::new(move |a: &str| {
                let script = match a {
                    "claude" => "fake-claude.mjs",
                    "antigravity" => "fake-agy.mjs",
                    _ => "fake-app-server.mjs",
                };
                Some(Launcher { program: "node".into(), pre_args: vec![fake(script)], env: vec![("FAKE_RECORD".into(), rec.clone())] })
            }),
            engine: false,
            lead_agent: "claude".into(),
        })
    }

    /// Sends the requests, returns the replies by id.
    fn session(&self, requests: &[Value]) -> Vec<Value> {
        let input = requests.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n";
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        team::serve(self.ctx(), Cursor::new(input), out.clone());
        let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
        let mut replies: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        replies.sort_by_key(|r| r["id"].as_i64().unwrap_or(0));
        replies
    }

    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.rec).unwrap_or_default().lines().filter(|l| !l.is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}

fn call(id: i64, name: &str, args: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}})
}

fn text(reply: &Value) -> &str {
    reply["result"]["content"][0]["text"].as_str().unwrap()
}

#[test]
fn handshake_lists_tools_and_team() {
    let Some(e) = env() else { return };
    let r = e.session(&[
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        call(3, "team", json!({})),
        json!({"jsonrpc": "2.0", "id": 4, "method": "resources/list"}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "ping"}),
    ]);
    assert_eq!(r.len(), 5, "no reply to the notification");
    assert_eq!(r[0]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(r[0]["result"]["serverInfo"]["name"], "dawnrun");
    let tools = r[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>(), ["delegate", "wait", "team"]);
    assert_eq!(tools[0]["inputSchema"]["properties"]["role"]["enum"], json!(["Tasarım", "Belgeler", "Görsel"]), "nameless roles left out");
    let t = text(&r[2]);
    assert!(t.contains("You lead (Claude · opus · high)") && t.contains("- Tasarım: Codex · gpt-6.2-sol") && t.contains("- Belgeler: Claude · haiku") && t.contains("- Görsel: Antigravity · gemini-4-neon"), "{t}");
    assert_eq!(r[3]["error"]["code"], -32601);
    assert_eq!(r[4]["result"], json!({}));
}

#[test]
fn delegate_runs_the_teammate_and_continues_its_conversation() {
    let Some(e) = env() else { return };
    let r = e.session(&[call(1, "delegate", json!({"role": "belgeler", "task": "scenario:happy write the README", "files": ["spec.md"]}))]);
    assert_eq!(r[0]["result"]["isError"], false, "{r:?}");
    assert_eq!(text(&r[0]), "All done.");
    let rec = &e.records()[0];
    let stdin = rec["stdin"].as_str().unwrap();
    assert!(stdin.starts_with("DAWNRUN TEAMMATE (role: Belgeler). The team lead (Claude · opus · high)"), "{stdin}");
    assert!(stdin.contains("write the README") && stdin.contains(&e.cwd.join("spec.md").display().to_string()));
    let argv: Vec<&str> = rec["argv"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(argv.windows(2).any(|w| w == ["--model", "haiku"]));
    assert!(!argv.contains(&"--mcp-config"), "teammates get no team of their own");

    // Same role again: same conversation. `fresh` starts a new one.
    e.session(&[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy fix it"}))]);
    e.session(&[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy again", "fresh": true}))]);
    let recs = e.records();
    let resumed = |i: usize| recs[i]["argv"].as_array().unwrap().iter().any(|v| v == "--resume");
    assert!(!resumed(0) && resumed(1) && !resumed(2));

    let (events, pos) = team::read_events(&e.qp, 0);
    let texts: Vec<&str> = events.iter().map(|e| e.text.as_str()).collect();
    assert!(texts[0].starts_with("↳ \"Site\" · Belgeler (Claude) başladı: scenario:happy write the README"), "{texts:?}");
    assert_eq!(texts[1], "✓ \"Site\" · Belgeler (Claude) bitirdi");
    assert!(events.iter().all(|e| e.agent == "claude"));
    assert_eq!(team::read_events(&e.qp, pos).0.len(), 0, "nothing new after the position");
}

#[test]
fn delegate_to_an_antigravity_teammate() {
    let Some(e) = env() else { return };
    let r = e.session(&[call(3, "delegate", json!({"role": "Görsel", "task": "draw the hero image"}))]);
    assert_eq!(r[0]["result"]["isError"], false, "{r:?}");
    assert_eq!(text(&r[0]), "Hello world");
    let rec = e.records().into_iter().find(|x| x["stdin"].as_str().is_some_and(|s| s.contains("draw the hero image"))).expect("agy ran");
    let argv: Vec<&str> = rec["argv"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    // no model list cached: the family joins the default effort
    assert!(argv.windows(2).any(|w| w == ["--model", "gemini-4-neon-medium"]), "{argv:?}");
    assert!(!argv.contains(&"--add-dir"), "teammates get no team of their own");
    let (events, _) = team::read_events(&e.qp, 0);
    assert!(events.iter().all(|e| e.agent == "antigravity"), "{events:?}");
    // the same role continues its conversation
    e.session(&[call(4, "delegate", json!({"role": "Görsel", "task": "make it brighter"}))]);
    let again = e.records().into_iter().find(|x| x["stdin"].as_str().is_some_and(|s| s.contains("make it brighter"))).expect("agy ran again");
    let argv: Vec<&str> = again["argv"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(argv.windows(2).any(|w| w == ["--conversation", "agy-conv-1"]), "{argv:?}");
}

#[test]
fn delegate_to_a_codex_teammate() {
    let Some(e) = env() else { return };
    let r = e.session(&[call(7, "delegate", json!({"role": "Tasarım", "task": "scenario:happy draw the logo"}))]);
    assert_eq!(text(&r[0]), "All done.");
    let start = e.records().into_iter().find(|x| x["method"] == "thread/start").unwrap();
    assert_eq!(start["params"]["model"], "gpt-6.2-sol");
    assert!(start["params"]["config"].get("mcp_servers").is_none());
}

#[test]
fn quota_unknown_role_empty_task_and_stop() {
    let Some(e) = env() else { return };
    let future = chrono::Utc::now().timestamp() + 3600;
    std::fs::write(&e.qp.claude_limits, json!({"primaryUsed": 100.0, "primaryResetsAt": future, "weeklyUsed": 40.0, "source": "run", "at": "x"}).to_string()).unwrap();
    let r = e.session(&[
        call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy x"})),
        call(2, "delegate", json!({"role": "Nobody", "task": "x"})),
        call(3, "delegate", json!({"role": "Tasarım", "task": "  "})),
    ]);
    assert!(text(&r[0]).starts_with("QUOTA EXHAUSTED: Belgeler (Claude) has no Claude quota left until"), "{}", text(&r[0]));
    assert_eq!(r[0]["result"]["isError"], false);
    assert!(text(&r[1]).contains("Roles: Tasarım, Belgeler") && r[1]["result"]["isError"] == true);
    assert_eq!(r[2]["result"]["isError"], true);
    assert!(e.records().is_empty(), "no agent was started");

    // A reset that already passed does not block.
    std::fs::write(&e.qp.claude_limits, json!({"primaryUsed": 100.0, "primaryResetsAt": 1, "source": "run", "at": "x"}).to_string()).unwrap();
    assert_eq!(text(&e.session(&[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy x"}))])[0]), "All done.");

    std::fs::write(&e.qp.stop_now, "stop").unwrap();
    let r = e.session(&[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy x"}))]);
    assert!(text(&r[0]).contains("being stopped") && r[0]["result"]["isError"] == true);
}

#[test]
fn templates_save_replace_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let qp = QueuePaths::new(tmp.path());
    qp.init().unwrap();
    assert!(team::templates(&qp).is_empty());
    team::save_template(&qp, "Web", vec![role("Tasarım", "codex", None)]).unwrap();
    team::save_template(&qp, "Belge", vec![role("Belgeler", "claude", Some("haiku"))]).unwrap();
    let list = team::save_template(&qp, " web ", vec![role("Testler", "codex", None)]).unwrap();
    assert_eq!(list.len(), 2, "same name (any case) replaces");
    assert_eq!(list[0].roles[0].name, "Testler");
    assert!(team::save_template(&qp, " ", vec![]).is_err());
    assert_eq!(team::delete_template(&qp, "WEB").unwrap().len(), 1);
    assert_eq!(team::templates(&qp)[0].name, "Belge");
}

#[test]
fn lead_text_lists_roles() {
    let t = Team { roles: vec![role("Tasarım", "codex", Some("gpt-6.2-sol")), role("", "claude", None)] };
    let s = team::lead_text(&t);
    assert!(s.starts_with("DAWNRUN TEAM:") && s.contains("- Tasarım (Codex · gpt-6.2-sol)\n") && !s.contains("- ("));
}

#[test]
fn lead_text_asks_for_parallel_waves() {
    let s = team::lead_text(&Team { roles: vec![role("A", "codex", None)] });
    assert!(s.contains("parallel waves") && s.contains("background: true") && s.contains("`wait`"));
}

#[test]
fn background_tasks_run_at_the_same_time_and_wait_collects_them() {
    let Some(e) = env() else { return };
    // Each fake teammate takes ~0.7 s plus node start-up. In the background two of them overlap; `wait` returns both.
    let r = e.session(&[
        call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:slow one", "background": true})),
        call(2, "delegate", json!({"role": "Tasarım", "task": "scenario:slow two", "background": true})),
        call(3, "wait", json!({})),
    ]);
    assert!(text(&r[0]).contains("task t1") && text(&r[1]).contains("task t2"), "{r:?}");
    let w = text(&r[2]);
    assert!(w.contains("## t1 · Belgeler\nSlow done.") && w.contains("## t2 · Tasarım\nSlow done."), "{w}");

    // Overlap is visible in the events (no timing assumptions): both started before either finished.
    let (events, _) = team::read_events(&e.qp, 0);
    let first_done = events.iter().position(|ev| ev.text.contains("bitirdi")).unwrap();
    assert_eq!(events[..first_done].iter().filter(|ev| ev.text.contains("başladı")).count(), 2, "{events:?}");
}

#[test]
fn wait_edge_cases() {
    let Some(e) = env() else { return };
    let r = e.session(&[
        call(1, "wait", json!({})),
        call(2, "wait", json!({"tasks": ["t9"]})),
        call(3, "delegate", json!({"role": "Nobody", "task": "x", "background": true})),
    ]);
    assert_eq!(text(&r[0]), "No background tasks to wait for.");
    assert!(text(&r[1]).contains("Unknown task ids: t9") && r[1]["result"]["isError"] == true);
    assert!(text(&r[2]).contains("No teammate called") && r[2]["result"]["isError"] == true);
}

#[test]
fn background_task_finishes_even_without_wait() {
    let Some(e) = env() else { return };
    e.session(&[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy x", "background": true}))]);
    // serve() returned only after the teammate finished: its end event is there.
    let (events, _) = team::read_events(&e.qp, 0);
    assert!(events.iter().any(|ev| ev.text.contains("Belgeler (Claude) bitirdi")), "{events:?}");
}

#[test]
fn role_block_used_setting_sets_the_quota_block_point() {
    let Some(e) = env() else { return };
    let future = chrono::Utc::now().timestamp() + 3600;
    let limits = json!({"primaryUsed": 85.0, "primaryResetsAt": future, "weeklyUsed": 40.0, "source": "run", "at": "x"}).to_string();
    std::fs::write(&e.qp.claude_limits, &limits).unwrap();
    // 85 % used is fine at the default 99 %
    assert_eq!(text(&e.session(&[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy x"}))])[0]), "All done.");
    // a finished run rewrites the limits file: put the reading back
    std::fs::write(&e.qp.claude_limits, &limits).unwrap();
    std::fs::write(&e.qp.settings, r#"{"team":{"roleBlockUsed":80}}"#).unwrap();
    let r = e.session(&[call(1, "delegate", json!({"role": "Belgeler", "task": "scenario:happy x"}))]);
    assert!(text(&r[0]).starts_with("QUOTA EXHAUSTED"), "{}", text(&r[0]));
}

use dawnrun_core::manifest::{self, NewJob, State};
use dawnrun_core::paths::QueuePaths;
use dawnrun_core::report;
use dawnrun_core::team::{Role, Team};

fn queue() -> (tempfile::TempDir, QueuePaths) {
    let t = tempfile::tempdir().unwrap();
    let qp = QueuePaths::new(t.path().join("q"));
    qp.init().unwrap();
    (t, qp)
}

#[test]
fn create_writes_front_matter_and_queues_with_team() {
    let (_t, qp) = queue();
    let team = Team { roles: vec![Role { name: "Arayüz".into(), agent: "claude".into(), model: Some("sonnet".into()), effort: None }] };
    let id = manifest::create(&qp, &NewJob {
        title: "Site: revize 2".into(),
        prompt: "# Görev\n\nHer şeyi düzelt.".into(),
        agent: Some("claude".into()),
        model: Some("opus".into()),
        effort: Some("medium".into()),
        cwd: Some("C:/x/y".into()),
        team: Some(team),
        ..Default::default()
    })
    .unwrap();
    let m = manifest::read(&qp);
    let it = m.items.iter().find(|i| i.id == id).unwrap();
    assert_eq!(it.title, "Site: revize 2");
    assert_eq!(it.agent.as_deref(), Some("claude"));
    assert_eq!(it.model.as_deref(), Some("opus"));
    assert_eq!(it.cwd.as_deref(), Some("C:/x/y"));
    assert_eq!(it.state, State::Waiting);
    assert_eq!(it.team.as_ref().unwrap().roles.len(), 1);
    let text = std::fs::read_to_string(qp.wait.join(&it.file)).unwrap();
    assert!(text.starts_with("---\ntitle: \"Site: revize 2\"\n"), "{text}");
    assert!(text.contains("Her şeyi düzelt."));

    // editing the prompt keeps the front matter
    manifest::save_prompt(&qp, &id, "Yeni metin").unwrap();
    let text = std::fs::read_to_string(qp.wait.join(&it.file)).unwrap();
    assert!(text.contains("model: opus"));
    assert!(text.trim_end().ends_with("Yeni metin"));
    assert!(!text.contains("Her şeyi"));

    // the first change kept the original aside, a second change does not overwrite that copy
    let backup = manifest::prompt_backup_path(&qp, it);
    assert!(std::fs::read_to_string(&backup).unwrap().contains("Her şeyi düzelt."));
    manifest::save_prompt(&qp, &id, "Üçüncü metin").unwrap();
    assert!(std::fs::read_to_string(&backup).unwrap().contains("Her şeyi düzelt."));
}

#[test]
fn append_prompt_adds_block_below_and_keeps_front_matter() {
    let (_t, qp) = queue();
    let id = manifest::create(&qp, &NewJob { prompt: "# App\n\nBuild the app.".into(), model: Some("opus".into()), ..Default::default() }).unwrap();
    let block = dawnrun_core::translate::addition_block("- Use the colors from the attached palette.", "30.11.2026 14:20");
    manifest::append_prompt(&qp, &id, &block).unwrap();
    let m = manifest::read(&qp);
    let it = m.items.iter().find(|i| i.id == id).unwrap();
    let text = std::fs::read_to_string(qp.wait.join(&it.file)).unwrap();
    assert!(text.starts_with("---\n"), "{text}");
    assert!(text.contains("model: opus"));
    let body = text.split_once("# App").unwrap().1;
    assert!(body.contains("Build the app.\n\n---\n\n## ★ Additional instructions from the user (30.11.2026 14:20)"), "{text}");
    assert!(text.trim_end().ends_with("- Use the colors from the attached palette."));
    // what the agent gets still has the original task and the block
    let meta = dawnrun_core::prompt_meta::read(&qp.wait.join(&it.file)).unwrap();
    assert!(meta.prompt.contains("Build the app.") && meta.prompt.contains("attached palette"));
}

#[test]
fn create_rejects_empty_prompt_and_titles_from_first_line() {
    let (_t, qp) = queue();
    assert!(manifest::create(&qp, &NewJob { prompt: "  ".into(), ..Default::default() }).is_err());
    let id = manifest::create(&qp, &NewJob { prompt: "# Hesap makinesi\nYap.".into(), ..Default::default() }).unwrap();
    let m = manifest::read(&qp);
    assert_eq!(m.items.iter().find(|i| i.id == id).unwrap().title, "Hesap makinesi");
}

const CODEX_LOG: &str = r#"{"dawnrun":"thread","t":"2026-11-29T13:00:00Z","threadId":"x"}
{"method":"account/rateLimits/updated","params":{"rateLimits":{"primary":{"usedPercent":10,"resetsAt":100},"secondary":{"usedPercent":50,"resetsAt":200}}},"emittedAtMs":1}
{"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"total":{"inputTokens":1500,"cachedInputTokens":500,"outputTokens":60},"last":{"inputTokens":500,"cachedInputTokens":100,"outputTokens":10}}},"emittedAtMs":2}
{"method":"item/completed","params":{"item":{"type":"imageGeneration","result":"AAAA"}}}
{"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"total":{"inputTokens":3000,"cachedInputTokens":1500,"outputTokens":160},"last":{"inputTokens":1500,"cachedInputTokens":1000,"outputTokens":100}}},"emittedAtMs":3}
{"method":"account/rateLimits/updated","params":{"rateLimits":{"primary":{"usedPercent":14,"resetsAt":100},"secondary":{"usedPercent":51,"resetsAt":200}}},"emittedAtMs":4}
{"method":"item/completed","params":{"item":{"type":"agentMessage","text":"Bitti, 1 görsel."}}}
{"code":0,"dawnrun":"exit","t":"2026-11-29T13:05:00Z","why":"turn completed"}
"#;

const CLAUDE_LOG: &str = r#"{"args":["-p"],"dawnrun":"spawn","t":"2026-11-29T12:59:00Z"}
{"type":"system","subtype":"init","model":"claude-opus-5-5"}
{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.2,"resetsAt":9},"seven_day":{"utilization":0.03,"resetsAt":10}}}}
{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.31,"resetsAt":9},"seven_day":{"utilization":0.04,"resetsAt":10}}}}
{"type":"result","result":"Hazır.","total_cost_usd":1.25,"usage":{"input_tokens":10,"cache_creation_input_tokens":90,"cache_read_input_tokens":1000,"output_tokens":40}}
{"code":0,"dawnrun":"exit","t":"2026-11-29T13:10:00Z","why":"result success"}
"#;

#[test]
fn report_reads_codex_and_claude_logs() {
    let (_t, qp) = queue();
    let id = manifest::create(&qp, &NewJob {
        prompt: "x".into(),
        agent: Some("claude".into()),
        model: Some("opus".into()),
        team: Some(Team { roles: vec![Role { name: "Ürün görselleri 1".into(), agent: "codex".into(), model: Some("gpt-6.2-sol".into()), effort: None }] }),
        ..Default::default()
    })
    .unwrap();
    manifest::update(&qp, |m| {
        let it = m.items.iter_mut().find(|i| i.id == id).unwrap();
        it.state = State::Done;
        it.started = Some("2026-11-29 12:00:00".into());
        it.ended = Some("2026-11-29 23:00:00".into());
    })
    .unwrap();
    std::fs::write(qp.log.join(format!("{id}-20261129-155900.jsonl")), CLAUDE_LOG).unwrap();
    std::fs::write(qp.log.join(format!("{id}-ürün-görselleri-1-20261129-160000.jsonl")), CODEX_LOG).unwrap();
    // another job's log is ignored
    std::fs::write(qp.log.join("ffffffff-20261129-160000.jsonl"), CLAUDE_LOG).unwrap();

    let it = manifest::read(&qp).items.into_iter().find(|i| i.id == id).unwrap();
    let r = report::job_report(&qp, &it);
    assert_eq!(r.runs.len(), 2);
    let lead = &r.runs[0];
    assert_eq!(lead.role, None);
    assert_eq!(lead.agent, "claude");
    assert_eq!(lead.secs, 11 * 60);
    assert_eq!((lead.tokens.input, lead.tokens.cached, lead.tokens.output), (100, 1000, 40));
    assert_eq!(lead.cost_usd, Some(1.25));
    assert_eq!(lead.five_hour.used(), Some(11.0));

    let img = &r.runs[1];
    assert_eq!(img.role.as_deref(), Some("Ürün görselleri 1"));
    assert_eq!(img.model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(img.images, 1);
    assert_eq!(img.secs, 300);
    // tokens of this run only: final total minus what the thread had before its first turn
    assert_eq!((img.tokens.input, img.tokens.cached, img.tokens.output), (1500 - 600, 1500 - 400, 160 - 50));
    assert_eq!(img.five_hour.used(), Some(4.0));
    assert_eq!(img.last_text, "Bitti, 1 görsel.");

    assert_eq!(r.peak_parallel, 2);
    assert_eq!(r.totals.len(), 2);
    dawnrun_core::i18n::set("tr");
    let line = report::one_line(&r);
    assert!(line.contains("Claude 1 iş") && line.contains("Codex 1 iş") && line.contains("aynı anda en çok 2 ajan"), "{line}");
}

const AGY_LOG: &str = r#"{"agent":"antigravity","args":["--input-format","stream-json"],"dawnrun":"spawn","t":"2026-11-29T14:00:00Z"}
{"event":"init","conversation_id":"c1","init":{"model":"gemini-4-neon-high","cwd":"C:\x","tools":["run_command"],"permission_mode":"request-review"}}
{"event":"step_update","step_update":{"conversation_id":"c1","step_index":2,"state":"DONE","step_type":"tool","tool_name":"generate_image","tool_info":{"name":"generate_image","parameters":{},"output":"ok"}}}
{"event":"step_update","step_update":{"conversation_id":"c1","step_index":3,"state":"DONE","step_type":"agent_response","text_delta":"\n","usage":{"input_tokens":5,"output_tokens":1}}}
{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"Görsel hazır.\n","num_turns":1,"usage":{"input_tokens":1200,"output_tokens":30,"thinking_tokens":20,"cache_read_tokens":800,"total_tokens":1250}}}
{"code":0,"dawnrun":"exit","t":"2026-11-29T14:04:00Z","why":"result success"}
"#;

#[test]
fn report_reads_antigravity_logs() {
    let (_t, qp) = queue();
    let id = manifest::create(&qp, &NewJob { prompt: "x".into(), agent: Some("antigravity".into()), model: Some("gemini-4-neon".into()), ..Default::default() }).unwrap();
    manifest::update(&qp, |m| {
        let it = m.items.iter_mut().find(|i| i.id == id).unwrap();
        it.state = State::Done;
        it.started = Some("2026-11-29 12:00:00".into());
        it.ended = Some("2026-11-29 23:00:00".into());
    })
    .unwrap();
    std::fs::write(qp.log.join(format!("{id}-20261129-170000.jsonl")), AGY_LOG).unwrap();
    let it = manifest::read(&qp).items.into_iter().find(|i| i.id == id).unwrap();
    let r = report::job_report(&qp, &it);
    assert_eq!(r.runs.len(), 1);
    let run = &r.runs[0];
    assert_eq!(run.agent, "antigravity");
    assert_eq!(run.secs, 4 * 60);
    assert_eq!((run.tokens.input, run.tokens.cached, run.tokens.output), (1200, 800, 50));
    assert_eq!(run.images, 1);
    assert_eq!(run.last_text, "Görsel hazır.");
    dawnrun_core::i18n::set("tr");
    assert!(report::one_line(&r).contains("Antigravity 1 iş"), "{}", report::one_line(&r));
}

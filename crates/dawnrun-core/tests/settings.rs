//! `.data/settings.json` as typed settings: defaults, merge-on-save, clamping.

use dawnrun_core::defaults::{self, Settings};
use dawnrun_core::paths::QueuePaths;
use serde_json::{json, Value};

fn qp() -> (tempfile::TempDir, QueuePaths) {
    let t = tempfile::tempdir().unwrap();
    let qp = QueuePaths::new(t.path().join("q"));
    qp.init().unwrap();
    (t, qp)
}

fn raw(qp: &QueuePaths) -> Value {
    serde_json::from_str(&std::fs::read_to_string(&qp.settings).unwrap()).unwrap()
}

#[test]
fn missing_file_gives_todays_defaults() {
    let (_t, qp) = qp();
    let s = Settings::load(&qp);
    assert_eq!(s.default_effort, "medium");
    assert_eq!((s.general.parallel, s.general.keep_awake), (1, true));
    assert_eq!((s.appearance.theme.as_str(), s.appearance.language.as_str()), ("system", "system"));
    for name in ["codex", "claude"] {
        let a = s.agent(name).unwrap();
        assert_eq!((a.min_left_5h, a.stop_left_weekly, a.handover_when_left), (10.0, 5.0, 50.0), "{name}");
        assert_eq!(a.when_low, "wait");
        assert!(a.fallback_order.is_empty());
    }
    assert!(s.agent("codex").unwrap().enabled && s.agent("claude").unwrap().enabled);
    assert!(s.agent("nobody").is_none());
    assert_eq!((s.team.role_block_used, s.team.fallback_lead_used, s.team.max_parallel), (90.0, 90.0, 0));
    assert_eq!(s.team.role_fallback, "leadDoesIt");
    assert_eq!(s.planner.switch_below_left, 25.0);
}

#[test]
fn old_file_keeps_default_effort_and_fills_the_rest() {
    let (_t, qp) = qp();
    std::fs::write(&qp.settings, "\u{feff}{\"defaultEffort\": \"high\"}").unwrap();
    let s = Settings::load(&qp);
    assert_eq!(s.default_effort, "high");
    assert_eq!(s.agent("codex").unwrap().min_left_5h, 10.0);
    // the old command still works on the same file
    assert_eq!(defaults::default_effort(&qp), "high");
}

#[test]
fn partial_agent_entry_keeps_per_agent_defaults() {
    let (_t, qp) = qp();
    std::fs::write(&qp.settings, r#"{"agents":{"claude":{"enabled":false,"minLeft5h":20},"other":{"enabled":false}}}"#).unwrap();
    let s = Settings::load(&qp);
    assert!(!s.agent("claude").unwrap().enabled);
    assert_eq!(s.agent("claude").unwrap().min_left_5h, 20.0);
    assert_eq!(s.agent("claude").unwrap().stop_left_weekly, 5.0, "the rest keeps its default");
    assert!(s.agent("other").is_none());
    assert!(s.agent("codex").unwrap().enabled);
}

#[test]
fn invalid_file_gives_defaults() {
    let (_t, qp) = qp();
    std::fs::write(&qp.settings, "not json").unwrap();
    assert_eq!(Settings::load(&qp).general.parallel, 1);
    std::fs::write(&qp.settings, r#"{"general":{"parallel":"many"}}"#).unwrap();
    assert_eq!(Settings::load(&qp).general.parallel, 1);
}

#[test]
fn save_merges_and_unknown_keys_survive() {
    let (_t, qp) = qp();
    std::fs::write(&qp.settings, r#"{"other": 1, "general": {"future": true}}"#).unwrap();
    let mut s = Settings::load(&qp);
    s.general.parallel = 3;
    s.agents.codex.min_left_5h = 30.0;
    Settings::save(&qp, &s).unwrap();
    let v = raw(&qp);
    assert_eq!(v["other"], 1);
    assert_eq!(v["general"]["future"], true);
    assert_eq!(v["general"]["parallel"], 3);
    assert_eq!(v["agents"]["codex"]["minLeft5h"], 30.0);
    assert_eq!(v["defaultEffort"], "medium");
    let back = Settings::load(&qp);
    assert_eq!((back.general.parallel, back.agents.codex.min_left_5h), (3, 30.0));
}

#[test]
fn clamping_and_unknown_enums() {
    let (_t, qp) = qp();
    let v = json!({
        "defaultEffort": "huge",
        "general": {"parallel": 99},
        "appearance": {"theme": "neon", "language": "xx"},
        "agents": {"codex": {"minLeft5h": 500, "stopLeftWeekly": 99, "handoverWhenLeft": 400, "whenLow": "panic"}},
        "team": {"roleBlockUsed": 10, "fallbackLeadUsed": 1000, "roleFallback": "??"},
        "planner": {"switchBelowLeft": 95}
    });
    std::fs::write(&qp.settings, v.to_string()).unwrap();
    let s = Settings::load(&qp);
    assert_eq!(s.default_effort, "medium");
    assert_eq!(s.general.parallel, 5);
    assert_eq!((s.appearance.theme.as_str(), s.appearance.language.as_str()), ("system", "system"));
    let c = s.agent("codex").unwrap();
    assert_eq!((c.min_left_5h, c.stop_left_weekly, c.handover_when_left, c.when_low.as_str()), (90.0, 50.0, 100.0, "wait"));
    assert_eq!((s.team.role_block_used, s.team.fallback_lead_used, s.team.role_fallback.as_str()), (50.0, 100.0, "leadDoesIt"));
    assert_eq!(s.planner.switch_below_left, 90.0);

    let mut low = Settings::default();
    low.general.parallel = 0;
    low.agents.claude.min_left_5h = -4.0;
    low.clamp();
    assert_eq!((low.general.parallel, low.agents.claude.min_left_5h), (1, 0.0));
}

#[test]
fn auto_update_defaults_on_and_is_camel_case() {
    let (_t, qp) = qp();
    // an older settings file without the key keeps updates on
    std::fs::create_dir_all(&qp.data).unwrap();
    std::fs::write(&qp.settings, r#"{"general":{"parallel":2}}"#).unwrap();
    let s = Settings::load(&qp);
    assert!(s.general.auto_update);
    assert_eq!(s.general.parallel, 2);
    assert_eq!(serde_json::to_value(&s).unwrap()["general"]["autoUpdate"], true);
}

#[test]
fn json_shape_is_camel_case() {
    let v = serde_json::to_value(Settings::default()).unwrap();
    assert_eq!(v["defaultEffort"], "medium");
    assert_eq!(v["general"]["keepAwake"], true);
    assert_eq!(v["agents"]["claude"]["enabled"], true);
    assert_eq!(v["agents"]["codex"]["fallbackOrder"], json!([]));
    assert_eq!(v["team"]["roleBlockUsed"], 90.0);
    assert_eq!(v["planner"]["switchBelowLeft"], 25.0);
}

#[test]
fn language_accepts_system_and_the_seven_codes() {
    let (_t, qp) = qp();
    for code in ["system", "en", "tr", "ru", "de", "es", "fr", "pt-BR"] {
        std::fs::write(&qp.settings, json!({"appearance": {"language": code}}).to_string()).unwrap();
        assert_eq!(Settings::load(&qp).appearance.language, code);
    }
    std::fs::write(&qp.settings, json!({"appearance": {"language": "pt"}}).to_string()).unwrap();
    assert_eq!(Settings::load(&qp).appearance.language, "system");
}

#[test]
fn orchestra_parallel_snaps_down_to_an_offered_value() {
    let (_t, qp) = qp();
    assert_eq!(Settings::load(&qp).team.orchestra_max_parallel, 6);
    for (given, want) in [(0, 1), (2, 1), (3, 3), (5, 3), (7, 6), (13, 12), (24, 24), (99, 24)] {
        std::fs::write(&qp.settings, json!({"team": {"orchestraMaxParallel": given}}).to_string()).unwrap();
        assert_eq!(Settings::load(&qp).team.orchestra_max_parallel, want, "{given}");
    }
}

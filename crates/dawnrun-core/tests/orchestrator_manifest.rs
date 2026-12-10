//! The `orchestra` block in the manifest, in `manifest::create` and in a prompt file's front matter.

use dawnrun_core::capabilities::Pick;
use dawnrun_core::manifest::{self, ItemPatch, NewJob};
use dawnrun_core::orchestrator::{self, Isolation, Lead, Orchestra, Worker, Workers};
use dawnrun_core::paths::QueuePaths;
use dawnrun_core::queue::Agent;

fn queue() -> (tempfile::TempDir, QueuePaths) {
    let tmp = tempfile::tempdir().unwrap();
    let qp = QueuePaths::new(tmp.path().join("q"));
    qp.init().unwrap();
    (tmp, qp)
}

#[test]
fn the_manifest_carries_the_orchestra_block() {
    let (_t, qp) = queue();
    let cfg = Orchestra {
        mode: Some(dawnrun_core::orchestrator::Mode::Swarm),
        lead: Lead::Pick(Pick::new(Agent::Claude, Some("opus"), None)),
        workers: Workers::List(vec![Worker { pick: Pick::new(Agent::Codex, Some("terra"), None), count: 3, capability: None }]),
        approve_plan: true,
        ..Orchestra::default()
    };
    let id = manifest::create(&qp, &NewJob { prompt: "Build it".into(), agent: Some("orchestrator".into()), orchestra: Some(cfg.clone()), ..NewJob::default() }).unwrap();
    let it = manifest::read(&qp).items.into_iter().find(|i| i.id == id).unwrap();
    assert_eq!((it.agent.as_deref(), it.orchestra.as_ref()), (Some("orchestrator"), Some(&cfg)));
    assert!(orchestrator::is_orchestrator(&it));

    // an orchestrator job without a block gets the defaults
    let id2 = manifest::create(&qp, &NewJob { prompt: "Again".into(), agent: Some("Orchestrator".into()), ..NewJob::default() }).unwrap();
    assert_eq!(manifest::read(&qp).items.iter().find(|i| i.id == id2).unwrap().orchestra, Some(Orchestra::default()));

    // a block in a dropped-in prompt file's front matter
    let src = qp.root.join("drop.md");
    std::fs::write(&src, "---\nagent: orchestrator\norchestra: {\"workers\":[{\"agent\":\"claude\",\"count\":2}],\"isolation\":\"shared\"}\n---\nDo it\n").unwrap();
    manifest::add_files(&qp, &[src]).unwrap();
    let dropped = manifest::read(&qp).items.into_iter().find(|i| i.file == "drop.md").unwrap();
    assert_eq!(dropped.agent.as_deref(), Some("orchestrator"));
    let o = dropped.orchestra.unwrap();
    assert_eq!(o.isolation, Isolation::Shared);
    assert!(matches!(o.workers, Workers::List(ref w) if w[0].count == 2));

    // the window changes it; an unknown agent is an error before it reaches the manifest
    let patch: ItemPatch = serde_json::from_str(r#"{"orchestra":{"approvePlan":true,"lead":{"agent":"claude","model":"opus"}}}"#).unwrap();
    manifest::set_fields(&qp, &id2, patch).unwrap();
    assert!(manifest::read(&qp).items.iter().find(|i| i.id == id2).unwrap().orchestra.as_ref().unwrap().approve_plan);
    assert!(serde_json::from_str::<ItemPatch>(r#"{"orchestra":{"lead":{"agent":"gemini"}}}"#).is_err());

    // a bad block written by hand reads as "not set" and does not drop the job
    let text = std::fs::read_to_string(&qp.manifest).unwrap().replace("\"approvePlan\": true", "\"approvePlan\": \"yes\"");
    std::fs::write(&qp.manifest, text).unwrap();
    let items = manifest::read(&qp).items;
    assert_eq!(items.len(), 3);
    assert!(items.iter().any(|i| i.id == id && i.orchestra.is_none()));
}

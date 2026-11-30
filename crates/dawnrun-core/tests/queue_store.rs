use dawnrun_core::manifest::{self, Item, ItemPatch, State};
use dawnrun_core::paths::QueuePaths;
use dawnrun_core::prompt_meta;
use dawnrun_core::Error;
use std::path::PathBuf;

struct Env {
    _tmp: tempfile::TempDir,
    src: PathBuf,
    qp: QueuePaths,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("kaynak");
    std::fs::create_dir_all(&src).unwrap();
    let qp = QueuePaths::new(tmp.path().join("Sira"));
    qp.init().unwrap();
    Env { _tmp: tmp, src, qp }
}

fn w(dir: &std::path::Path, name: &str, text: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

fn sources(e: &Env) -> Vec<PathBuf> {
    w(&e.src, "plain.md", "Bana bir hesap makinesi yap.\n");
    w(
        &e.src,
        "front.md",
        "---\nmodel: gpt-6.2-astra\neffort: High\ncwd: C:\\code\\app\nagent: Claude Code\ntitle: Ön bilgili iş\n---\n# Başlık burada değil\nYap.\n",
    );
    w(
        &e.src,
        "71.gün.md",
        "**Gün 71 — Uçuş**\nModel: `gpt-6.2-sol` · efor: `xhigh`\n\n📋 PAKET\n```text\nPAKET METNİ\n```\n",
    );
    w(
        &e.src,
        "loose.md",
        "# Gevşek\n\n- **Model:** gpt-6.1-terra\nEfor: medium\n\nModel: this line is a sentence about the data model and should be ignored\n",
    );
    w(&e.src, "notes.txt", "txt de olur");
    w(&e.src, "image.png", "x");
    ["plain.md", "front.md", "71.gün.md", "loose.md", "notes.txt", "image.png"]
        .iter()
        .map(|n| e.src.join(n))
        .collect()
}

fn by_file(m: &manifest::Manifest, f: &str) -> Item {
    m.items.iter().find(|i| i.file == f).unwrap().clone()
}

#[test]
fn full_flow_ported_from_powershell() {
    let e = env();
    let r = manifest::add_files(&e.qp, &sources(&e)).unwrap();
    assert_eq!(r.added.len(), 5);
    assert!(r.skipped.contains(&"image.png".to_string()));

    let m = manifest::read(&e.qp);
    let files: Vec<_> = m.items.iter().map(|i| i.file.as_str()).collect();
    assert_eq!(files, ["plain.md", "front.md", "71.gün.md", "loose.md", "notes.txt"]);

    let plain = by_file(&m, "plain.md");
    assert!(plain.model.is_none());
    assert_eq!(plain.title, "plain");

    let front = by_file(&m, "front.md");
    assert_eq!(front.model.as_deref(), Some("gpt-6.2-astra"));
    assert_eq!(front.effort.as_deref(), Some("high"));
    assert_eq!(front.cwd.as_deref(), Some("C:\\code\\app"));
    assert_eq!(front.agent.as_deref(), Some("claude"));
    assert_eq!(front.title, "Ön bilgili iş");

    let legacy = by_file(&m, "71.gün.md");
    assert_eq!(legacy.model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(legacy.effort.as_deref(), Some("xhigh"));
    let pm = prompt_meta::read(&manifest::item_path(&e.qp, &legacy).unwrap()).unwrap();
    assert_eq!(pm.prompt.trim(), "PAKET METNİ");

    let loose = by_file(&m, "loose.md");
    assert_eq!(loose.model.as_deref(), Some("gpt-6.1-terra"));
    assert_eq!(loose.effort.as_deref(), Some("medium"));
    assert_eq!(loose.title, "Gevşek");

    assert!(m.items.iter().all(|i| i.state == State::Waiting));
    let mut ids: Vec<_> = m.items.iter().map(|i| i.id.clone()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 5);
    assert!(ids.iter().all(|i| i.len() == 8 && i.chars().all(|c| c.is_ascii_hexdigit())));

    // Same name twice.
    let r2 = manifest::add_files(&e.qp, &[e.src.join("plain.md")]).unwrap();
    assert_eq!(r2.added, ["plain (2).md"]);

    // Reorder the last item to the top.
    let last = manifest::read(&e.qp).items.last().unwrap().id.clone();
    manifest::reorder(&e.qp, &last, 0).unwrap();
    assert_eq!(manifest::read(&e.qp).items[0].file, "plain (2).md");

    // Sync: hand-dropped file joins, deleted file leaves.
    w(&e.qp.wait, "elle.md", "Elle kondu");
    std::fs::remove_file(e.qp.wait.join("notes.txt")).unwrap();
    manifest::sync(&e.qp).unwrap();
    let files: Vec<_> = manifest::read(&e.qp).items.into_iter().map(|i| i.file).collect();
    assert_eq!(files.last().unwrap(), "elle.md");
    assert!(!files.contains(&"notes.txt".to_string()));

    // Move to Done keeps the item findable.
    let done = e.qp.done.clone();
    manifest::update(&e.qp, |m| {
        let it = m.items.iter_mut().find(|i| i.file == "front.md").unwrap();
        manifest::move_item_file(&e.qp, it, &done).unwrap();
        it.state = State::Done;
    })
    .unwrap();
    let m = manifest::read(&e.qp);
    let f = by_file(&m, "front.md");
    assert!(manifest::item_path(&e.qp, &f).unwrap().starts_with(&e.qp.done));

    // JSON.
    let raw = std::fs::read_to_string(&e.qp.manifest).unwrap();
    assert!(!raw.contains("\"Count\""));
    assert!(raw.contains("Ön bilgili iş"));
    assert!(!raw.starts_with('\u{FEFF}'));

    // Work dir.
    let plain = by_file(&m, "plain.md");
    assert_eq!(manifest::work_dir(&e.qp, &plain), e.qp.work.join("plain"));
    assert_eq!(manifest::work_dir(&e.qp, &f), PathBuf::from("C:\\code\\app"));
}

#[test]
fn move_item_file_renames_on_collision() {
    let e = env();
    w(&e.src, "a.md", "one");
    manifest::add_files(&e.qp, &[e.src.join("a.md")]).unwrap();
    w(&e.qp.done, "a.md", "other");
    let mut it = manifest::read(&e.qp).items[0].clone();
    manifest::move_item_file(&e.qp, &mut it, &e.qp.done).unwrap();
    assert_eq!(it.file, "a (2).md");
    assert!(e.qp.done.join("a (2).md").exists());
    assert!(!e.qp.wait.join("a.md").exists());
}

#[test]
fn reorder_clamps_and_reports_missing() {
    let e = env();
    for n in ["a.md", "b.md", "c.md"] {
        w(&e.src, n, n);
    }
    manifest::add_files(&e.qp, &["a.md", "b.md", "c.md"].map(|n| e.src.join(n))).unwrap();
    let id_a = manifest::read(&e.qp).items[0].id.clone();
    manifest::reorder(&e.qp, &id_a, 99).unwrap();
    let files: Vec<_> = manifest::read(&e.qp).items.into_iter().map(|i| i.file).collect();
    assert_eq!(files, ["b.md", "c.md", "a.md"]);
    manifest::reorder(&e.qp, &id_a, 1).unwrap();
    let files: Vec<_> = manifest::read(&e.qp).items.into_iter().map(|i| i.file).collect();
    assert_eq!(files, ["b.md", "a.md", "c.md"]);
    assert!(matches!(manifest::reorder(&e.qp, "nope", 0), Err(Error::NotFound(_))));
}

#[test]
fn remove_refuses_running_and_deletes_waiting() {
    let e = env();
    for n in ["a.md", "b.md", "c.md"] {
        w(&e.src, n, n);
    }
    manifest::add_files(&e.qp, &["a.md", "b.md", "c.md"].map(|n| e.src.join(n))).unwrap();
    let m = manifest::read(&e.qp);
    let (a, b, c) = (m.items[0].id.clone(), m.items[1].id.clone(), m.items[2].id.clone());
    manifest::update(&e.qp, |m| {
        m.items[0].state = State::Running;
        m.items[2].state = State::Failed;
    })
    .unwrap();

    assert!(matches!(manifest::remove(&e.qp, &a), Err(Error::Busy(_))));
    assert!(e.qp.wait.join("a.md").exists());

    assert!(manifest::remove(&e.qp, &b).unwrap());
    assert!(!e.qp.wait.join("b.md").exists());
    assert!(manifest::remove(&e.qp, &c).unwrap());
    assert_eq!(manifest::read(&e.qp).items.len(), 1);
    assert!(matches!(manifest::remove(&e.qp, &b), Err(Error::NotFound(_))));

    // a finished job leaves the list but its file stays where it is
    manifest::update(&e.qp, |m| m.items[0].state = State::Done).unwrap();
    assert!(manifest::remove(&e.qp, &a).unwrap());
    assert!(manifest::read(&e.qp).items.is_empty());
    assert!(e.qp.wait.join("a.md").exists());
}

#[test]
fn retry_requeues_failed_jobs_only() {
    let e = env();
    for n in ["a.md", "b.md"] {
        w(&e.src, n, n);
    }
    manifest::add_files(&e.qp, &["a.md", "b.md"].map(|n| e.src.join(n))).unwrap();
    let m = manifest::read(&e.qp);
    let (a, b) = (m.items[0].id.clone(), m.items[1].id.clone());
    // a: failed after running (its file sits in "Running"), with a conversation.
    manifest::update(&e.qp, |m| {
        let it = &mut m.items[0];
        manifest::move_item_file(&e.qp, it, &e.qp.run).unwrap();
        it.state = State::Failed;
        it.fails = 3;
        it.result = Some("❌ broke".into());
        it.ended = Some("x".into());
        it.thread = Some("t1".into());
    })
    .unwrap();

    assert!(matches!(manifest::retry(&e.qp, &b, false), Err(Error::Busy(_))));
    assert!(matches!(manifest::retry(&e.qp, "nope", false), Err(Error::NotFound(_))));

    manifest::retry(&e.qp, &a, false).unwrap();
    let it = by_file(&manifest::read(&e.qp), "a.md");
    assert_eq!((it.state, it.fails, it.result.clone(), it.ended.clone()), (State::Waiting, 0, None, None));
    assert_eq!(it.thread.as_deref(), Some("t1"), "plain retry keeps the conversation");
    assert!(e.qp.wait.join("a.md").exists() && !e.qp.run.join("a.md").exists());

    manifest::update(&e.qp, |m| m.items[0].state = State::Failed).unwrap();
    manifest::retry(&e.qp, &a, true).unwrap();
    assert_eq!(by_file(&manifest::read(&e.qp), "a.md").thread, None, "fresh retry forgets it");
}

#[test]
fn set_fields_sets_clears_and_refuses_running() {
    let e = env();
    w(&e.src, "a.md", "---\nmodel: m1\ncwd: X\n---\nhi");
    manifest::add_files(&e.qp, &[e.src.join("a.md")]).unwrap();
    let id = manifest::read(&e.qp).items[0].id.clone();

    manifest::set_fields(
        &e.qp,
        &id,
        ItemPatch {
            agent: Some(Some("claude".into())),
            effort: Some(Some("high".into())),
            cwd: Some(None),
            attachments: Some(vec!["C:\\x\\y.png".into()]),
            ..ItemPatch::default()
        },
    )
    .unwrap();
    let it = manifest::read(&e.qp).items[0].clone();
    assert_eq!(it.agent.as_deref(), Some("claude"));
    assert_eq!(it.effort.as_deref(), Some("high"));
    assert_eq!(it.model.as_deref(), Some("m1")); // untouched
    assert_eq!(it.cwd, None); // cleared
    assert_eq!(it.attachments, ["C:\\x\\y.png"]);

    // Missing JSON field vs explicit null.
    let p: ItemPatch = serde_json::from_str(r#"{"cwd":null,"model":"z"}"#).unwrap();
    assert_eq!(p.cwd, Some(None));
    assert_eq!(p.model, Some(Some("z".into())));
    assert_eq!(p.agent, None);

    manifest::update(&e.qp, |m| m.items[0].state = State::Running).unwrap();
    let r = manifest::set_fields(&e.qp, &id, ItemPatch::default());
    assert!(matches!(r, Err(Error::Busy(_))));
}

#[test]
fn powershell_manifest_round_trip() {
    let e = env();
    // Written by hand the way ConvertTo-Json writes it: nulls, no "attachments".
    let ps = r#"{
  "version": 1,
  "items": [
    {
      "id": "a1b2c3d4",
      "file": "gün.md",
      "title": "Çalış",
      "agent": null,
      "model": "gpt-6.2-sol",
      "effort": "high",
      "cwd": null,
      "state": "failed",
      "thread": "t-1",
      "runs": 2,
      "fails": 1,
      "added": "2026-11-28 06:42:00",
      "started": "2026-11-28 06:43:00",
      "ended": "2026-11-28 06:50:00",
      "result": "boom"
    },
    { "id": "ffffffff", "file": "x.md", "title": "x", "state": "weird", "runs": null, "fails": null }
  ]
}"#;
    w(&e.qp.data, "queue.json", ps);
    let m = manifest::read(&e.qp);
    assert_eq!(m.items.len(), 2);
    let a = &m.items[0];
    assert_eq!(a.state, State::Failed);
    assert_eq!((a.runs, a.fails), (2, 1));
    assert_eq!(a.thread.as_deref(), Some("t-1"));
    assert_eq!(a.result.as_deref(), Some("boom"));
    assert!(a.attachments.is_empty());
    assert_eq!(m.items[1].state, State::Waiting);
    assert_eq!((m.items[1].runs, m.items[1].fails), (0, 0));

    manifest::update(&e.qp, |_| {}).unwrap();
    let out: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&e.qp.manifest).unwrap()).unwrap();
    let first = out["items"][0].as_object().unwrap();
    for k in [
        "id", "file", "title", "agent", "model", "effort", "cwd", "state", "thread", "runs",
        "fails", "added", "started", "ended", "result",
    ] {
        assert!(first.contains_key(k), "missing {k}");
    }
    assert_eq!(first["state"], "failed");
    assert_eq!(first["title"], "Çalış");
    assert_eq!(out["version"], 1);
}

#[test]
fn corrupt_or_missing_manifest_is_empty() {
    let e = env();
    assert!(manifest::read(&e.qp).items.is_empty());
    w(&e.qp.data, "queue.json", "{ not json");
    assert!(manifest::read(&e.qp).items.is_empty());
}

#[test]
fn prompt_meta_edge_cases() {
    let m = prompt_meta::parse("\u{FEFF}---\nmodel: x\nAjan: SomethingElse\n---\n# T\n", "f");
    assert_eq!(m.model.as_deref(), Some("x"));
    assert_eq!(m.agent.as_deref(), Some("codex"));
    assert_eq!(m.title, "T");
    let long = format!("# {}\n", "ü".repeat(120));
    let m = prompt_meta::parse(&long, "f");
    assert_eq!(m.title.chars().count(), 89);
    assert!(m.title.ends_with('…'));
    assert!(prompt_meta::is_prompt_file(std::path::Path::new("A.MD")));
    assert!(!prompt_meta::is_prompt_file(std::path::Path::new("a.png")));
}

#[test]
fn add_skips_files_inside_queue_folders() {
    let e = env();
    let p = w(&e.qp.wait, "in.md", "x");
    let r = manifest::add_files(&e.qp, &[p]).unwrap();
    assert!(r.added.is_empty());
    assert_eq!(r.skipped, ["in.md"]);
}

#[test]
fn concurrent_updates_do_not_lose_items() {
    let e = env();
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let qp = e.qp.clone();
            std::thread::spawn(move || {
                manifest::update(&qp, |m| {
                    m.items.push(Item {
                        id: format!("{i:08x}"),
                        file: format!("{i}.md"),
                        title: format!("t{i}"),
                        ..Item::default()
                    });
                })
                .unwrap();
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(manifest::read(&e.qp).items.len(), 8);
}

#[test]
fn layout_names_match_powershell() {
    let e = env();
    assert!(e.qp.wait.ends_with("Waiting"));
    assert!(e.qp.run.ends_with("Running"));
    assert!(e.qp.done.ends_with("Done"));
    assert!(e.qp.live.exists() && e.qp.data.starts_with(&e.qp.log));
    assert!(e.qp.claude_limits.ends_with("quota-claude.json"));
}

#[test]
fn attachments_add_remove_and_leave_with_the_job() {
    use dawnrun_core::attachments;
    let e = env();
    w(&e.src, "a.md", "hi");
    manifest::add_files(&e.qp, &[e.src.join("a.md")]).unwrap();
    let id = manifest::read(&e.qp).items[0].id.clone();
    let img = w(&e.src, "logo.png", "x");
    let r = attachments::add(&e.qp, &id, &[img.clone(), img.clone(), e.src.clone()]).unwrap();
    assert_eq!(r.added, ["logo.png", "logo (2).png"]);
    assert_eq!(r.skipped, ["kaynak"], "folders are skipped");
    let store = attachments::store_dir(&e.qp, &id);
    assert!(store.join("logo (2).png").is_file());
    assert_eq!(attachments::resolve(&e.qp, &id, "logo.png"), store.join("logo.png"));

    attachments::remove(&e.qp, &id, "logo (2).png").unwrap();
    assert!(!store.join("logo (2).png").exists());
    assert_eq!(manifest::read(&e.qp).items[0].attachments, ["logo.png"]);
    assert!(matches!(attachments::remove(&e.qp, &id, "nope"), Err(Error::NotFound(_))));

    manifest::update(&e.qp, |m| m.items[0].state = State::Running).unwrap();
    assert!(matches!(attachments::add(&e.qp, &id, &[img]), Err(Error::Busy(_))));
    manifest::update(&e.qp, |m| m.items[0].state = State::Waiting).unwrap();

    manifest::remove(&e.qp, &id).unwrap();
    assert!(!store.exists(), "removing the job deletes its attachments");
}

#[test]
fn docx_and_pdf_prompts_are_accepted() {
    use std::io::Write;
    let e = env();
    let docx = e.src.join("Brief.docx");
    {
        let mut z = zip::ZipWriter::new(std::fs::File::create(&docx).unwrap());
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(
            br#"<w:document><w:body><w:p><w:r><w:t>Model: gpt-6.2-sol</w:t></w:r></w:p><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Yeni logo</w:t></w:r></w:p><w:p><w:r><w:t>Logoyu &amp; simgeyi yap.</w:t></w:r></w:p></w:body></w:document>"#,
        )
        .unwrap();
        z.finish().unwrap();
    }
    let pdf = w(&e.src, "Spec.pdf", "%PDF-1.4");
    let r = manifest::add_files(&e.qp, &[docx, pdf]).unwrap();
    assert_eq!(r.added, ["Brief.docx", "Spec.pdf"]);
    let m = prompt_meta::read(&e.qp.wait.join("Brief.docx")).unwrap();
    assert_eq!(m.model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(m.title, "Yeni logo");
    assert!(m.prompt.contains("# Yeni logo\n\nLogoyu & simgeyi yap."), "{}", m.prompt);
    let p = prompt_meta::read(&e.qp.wait.join("Spec.pdf")).unwrap();
    assert_eq!(p.title, "Spec");
    assert!(p.prompt.contains("attached PDF \"Spec.pdf\""));
}

#[test]
fn migrate_moves_the_turkish_layout_to_english_names() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("q");
    let old_data = root.join("4 - KAYITLAR").join(".veri");
    std::fs::create_dir_all(old_data.join("ekip").join("job1").join("istek")).unwrap();
    std::fs::create_dir_all(root.join("1 - BEKLEYEN")).unwrap();
    std::fs::create_dir_all(root.join("Projeler").join("Site")).unwrap();
    let old_cwd = root.join("Projeler").join("Site");
    let item = serde_json::json!({ "items": [{ "id": "a", "file": "a.md", "title": "A", "cwd": old_cwd.to_string_lossy() }] });
    std::fs::write(old_data.join("sira.json"), item.to_string()).unwrap();
    std::fs::write(old_data.join("ayarlar.json"), "{}").unwrap();
    std::fs::write(old_data.join("ekip").join("job1-gorevler.json"), "[]").unwrap();

    let qp = dawnrun_core::paths::QueuePaths::new(&root);
    qp.init().unwrap();

    assert!(qp.wait.is_dir() && !root.join("1 - BEKLEYEN").exists());
    assert!(qp.settings.is_file());
    assert!(qp.data.join("team").join("job1").join("requests").is_dir());
    assert!(qp.data.join("team").join("job1-tasks.json").is_file());
    assert!(qp.work.join("Site").is_dir());
    let text = std::fs::read_to_string(&qp.manifest).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["items"][0]["cwd"].as_str().unwrap(), qp.work.join("Site").to_string_lossy());
    // a second run finds nothing to move
    qp.init().unwrap();
    assert!(qp.manifest.is_file());
}

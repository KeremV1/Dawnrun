//! Sample data for design review and screenshots: `DAWNRUN_DEMO=1`.
//! Nothing is read from or written to disk in demo mode.

use dawnrun_core::manifest::{Item, State};
use dawnrun_core::team::{Role, Team, Template};
use dawnrun_core::i18n::{t, tf};
use serde_json::json;

use crate::{AgentQuota, EventView, ItemView, Quota, QuotaWindow, Snapshot};

/// A sample text in the current language: Turkish when the language is Turkish, English otherwise.
fn p(tr: &str, en: &str) -> String {
    if tr_active() { tr } else { en }.to_string()
}

fn tr_active() -> bool {
    dawnrun_core::i18n::current() == "tr"
}

pub fn enabled() -> bool {
    std::env::var("DAWNRUN_DEMO").map(|v| v == "1").unwrap_or(false)
}

fn item(id: &str, title: &str, agent: &str, model: Option<&str>, effort: Option<&str>, state: State, runs: u32) -> Item {
    Item {
        id: id.into(),
        file: format!("{title}.md"),
        title: title.into(),
        agent: Some(agent.into()),
        model: model.map(Into::into),
        effort: effort.map(Into::into),
        state,
        runs,
        ..Default::default()
    }
}

/// `DAWNRUN_DEMO_DIALOG=guide`: an empty queue, to show the first-run hints.
fn demo_dialog_is(name: &str) -> bool {
    std::env::var("DAWNRUN_DEMO_DIALOG").map(|v| v == name).unwrap_or(false)
}

pub fn snapshot(dir: &str) -> Snapshot {
    let mut snap = full_snapshot(dir);
    if demo_dialog_is("guide") {
        snap.items.clear();
        snap.events.clear();
        snap.running = false;
        snap.note = None;
    }
    snap
}

fn full_snapshot(dir: &str) -> Snapshot {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let rows = vec![
        (Item {
            team: Some(Team { roles: vec![
                Role { name: p("Görseller", "Visuals"), agent: "codex".into(), model: Some("gpt-6.2-sol".into()), effort: Some("high".into()) },
                Role { name: p("Arayüz", "Interface"), agent: "claude".into(), model: Some("sonnet".into()), effort: None },
                Role { name: p("Denetim", "Review"), agent: "codex".into(), model: Some("gpt-6.1-terra".into()), effort: None },
                Role { name: p("Araştırma", "Research"), agent: "antigravity".into(), model: Some("gemini-4-neon".into()), effort: Some("high".into()) },
            ] }),
            ..item("a1c3e5f7", &p("Giriş sayfasını yeniden tasarla, mobil görünümü düzelt ve tüm bileşenleri yeni tasarım sistemine taşı", "Redesign the landing page, fix the mobile layout and move every component to the new design system"), "claude", Some("opus"), Some("high"), State::Running, 1) }, Some(p("↳ Görseller (Codex) başladı: ürün fotoğrafları", "↳ Visuals (Codex) started: product photos"))),
        (item("b2d4f6a8", &p("API testlerini tamamla", "Finish the API tests"), "codex", Some("gpt-6.2-sol"), Some("high"), State::Running, 1), Some(p("$ npm test -- api --runInBand --coverage --reporter=verbose (412 test, 3 dosya kaldı)", "$ npm test -- api --runInBand --coverage --reporter=verbose (412 tests, 3 files left)"))),
        (item("c3e5a7b9", &p("Logoyu uygulama simgesi yap", "Turn the logo into the app icon"), "claude", Some("sonnet"), Some("medium"), State::Running, 2), Some("✎ src-tauri/icons/icon.ico".to_string())),
        (item("a9c1e3f5", &p("Ürün videosu için kare kare açıklama yaz", "Write a frame-by-frame description for the product video"), "antigravity", Some("gemini-4-neon"), Some("high"), State::Running, 1), Some("🔎 product-demo.mp4".to_string())),
        (Item {
            attachments: vec![p("tasarim-taslagi.png", "design-draft.png"), p("renk-paleti.pdf", "color-palette.pdf")],
            team: Some(Team { roles: vec![
                Role { name: p("Arayüz", "Interface"), agent: "claude".into(), model: Some("opus".into()), effort: Some("high".into()) },
                Role { name: p("Testler", "Tests"), agent: "codex".into(), model: Some("gpt-6-luna".into()), effort: None },
                Role { name: p("Görseller", "Images"), agent: "antigravity".into(), model: Some("gemini-4-neon".into()), effort: Some("high".into()) },
            ] }),
            ..item("d4f6b8c0", &p("Hesap makinesi uygulaması", "Calculator app"), "codex", None, None, State::Waiting, 0) }, None),
        (Item { handed_from: Some("codex".into()), ..item("e5a7c9d1", &p("README'yi İngilizceye çevir", "Translate the README to English"), "claude", Some("haiku"), Some("low"), State::Waiting, 0) }, None),
        (Item { result: Some(p("3 kez denendi: migration testi geçmedi; users tablosundaki last_login sütunu eski kayıtlarda boş kaldı ve geri alma adımı hata verdi", "Failed after 3 attempts: the migration test did not pass; the users.last_login column stayed empty for old rows and the rollback step failed")), thread: Some("019ac1d2-demo".into()), ..item("f6b8d0e2", &p("Veritabanı göçünü yaz", "Write the database migration"), "codex", Some("gpt-6.2-astra"), Some("xhigh"), State::Failed, 3) }, None),
    ];
    let items = rows
        .into_iter()
        .map(|(item, activity)| ItemView {
            agent_effective: item.agent.clone().unwrap_or_else(|| "codex".into()),
            // a neutral path in screenshots, not the real user folder
            work_dir: format!(r"C:\Users\you\Dawnrun\Projects\{}", item.title),
            activity,
            // the running team job has handed out 6 tasks, 3 are done
            tasks: (item.team.is_some() && item.state == State::Running).then_some(dawnrun_core::team::TaskCounts { started: 6, done: 3, failed: 0 }),
            item,
        })
        .collect();
    let ev = |time: &str, text: String, agent: Option<&str>| EventView { time: time.into(), text, agent: agent.map(Into::into) };
    let (t_login, t_api, t_logo, t_db) = (
        p("Giriş sayfasını yeniden tasarla", "Redesign the landing page"),
        p("API testlerini tamamla", "Finish the API tests"),
        p("Logoyu uygulama simgesi yap", "Turn the logo into the app icon"),
        p("Veritabanı göçünü yaz", "Write the database migration"),
    );
    let started = |title: &str, resumed: bool, model: &str, effort: &str, extra: &str| {
        let verb = t(if resumed { "queue.verb_resumed" } else { "queue.verb_started" });
        tf("queue.job_started", &[("title", title), ("verb", &verb), ("model", model), ("effort", effort), ("extra", extra)])
    };
    Snapshot {
        dir: dir.into(),
        demo: true,
        running: true,
        note: Some(tf("queue.note_quota_wait", &[("agent", "Claude"), ("time", "06:10")])),
        items,
        quota: Quota {
            codex: Some(AgentQuota {
                five_hour: QuotaWindow { left: Some(62.0), resets: Some(json!(now + 2 * 3600 + 14 * 60)) },
                weekly: QuotaWindow { left: Some(71.0), resets: Some(json!(now + 6 * 86400)) },
                five_hour_mins: Some(300),
                weekly_mins: Some(10080),
                read_at: Some(now),
            }),
            claude: Some(AgentQuota {
                five_hour: QuotaWindow { left: Some(18.0), resets: Some(json!(now + 47 * 60)) },
                weekly: QuotaWindow { left: Some(33.0), resets: Some(json!(now + 2 * 86400 + 5 * 3600)) },
                five_hour_mins: None,
                weekly_mins: None,
                read_at: Some(now),
            }),
            antigravity: Some(AgentQuota {
                five_hour: QuotaWindow { left: Some(98.0), resets: Some(json!(now + 4 * 3600 + 51 * 60)) },
                weekly: QuotaWindow { left: Some(98.0), resets: Some(json!(now + 6 * 86400 + 23 * 3600)) },
                five_hour_mins: Some(300),
                weekly_mins: Some(10080),
                read_at: Some(now),
            }),
            antigravity_third: Some(AgentQuota {
                five_hour: QuotaWindow { left: Some(100.0), resets: None },
                weekly: QuotaWindow { left: Some(21.0), resets: Some(json!(now + 5 * 86400 + 2 * 3600)) },
                five_hour_mins: Some(300),
                weekly_mins: Some(10080),
                read_at: Some(now),
            }),
        },
        events: vec![
            ev("03:30", tf("queue.started_parallel", &[("n", "2")]), None),
            ev("03:30", started(&t_login, false, "opus", "high", ""), Some("claude")),
            ev("05:02", tf("queue.job_done", &[("title", &t_login)]), Some("claude")),
            ev("05:41", tf("queue.job_quota", &[("title", &t_logo)]), Some("claude")),
            ev("06:08", tf("queue.job_failed", &[("title", &t_db), ("n", "3"), ("detail", &p("migration testi geçmedi", "the migration test did not pass"))]), Some("codex")),
            ev("06:09", started(&t_api, false, "gpt-6.2-sol", "high", ""), Some("codex")),
            ev("06:12", started(&t_logo, true, "sonnet", "medium", &tf("queue.attempt", &[("n", "2")])), Some("claude")),
            ev("06:14", started(&p("Ürün videosu için kare kare açıklama yaz", "Write a frame-by-frame description for the product video"), false, "gemini-4-neon-high", "high", ""), Some("antigravity")),
        ],
    }
}

/// Sample prompt for the panel's preview.
pub fn prompt(id: &str) -> String {
    match id {
        "d4f6b8c0" if tr_active() => "# Hesap makinesi uygulaması\n\nTarayıcıda çalışan küçük bir hesap makinesi yaz.\n\n## İstenenler\n- Dört işlem, yüzde ve geri alma\n- Klavye ile kullanım (Enter = eşittir, Esc = temizle)\n- Açık ve koyu tema\n\n## Bitti sayılması için\n1. `npm test` geçsin.\n2. README'de nasıl çalıştırılacağı yazsın.\n\nSoru sorma; emin olmadığın yerde makul bir varsayım yap ve README'ye not düş.".into(),
        "f6b8d0e2" if tr_active() => "# Veritabanı göçünü yaz\n\n`users` tablosuna `last_login` sütunu ekleyen bir göç yaz ve eski kayıtları `created_at` ile doldur.\n\n- Göç geri alınabilir olsun.\n- `cargo test -p db` geçsin.".into(),
        "d4f6b8c0" => "# Calculator app\n\nWrite a small calculator that runs in the browser.\n\n## Requirements\n- Four operations, percent and undo\n- Keyboard use (Enter = equals, Esc = clear)\n- Light and dark theme\n\n## Done when\n1. `npm test` passes.\n2. The README says how to run it.\n\nDo not ask questions; where unsure, make a reasonable assumption and note it in the README.".into(),
        "f6b8d0e2" => "# Write the database migration\n\nWrite a migration that adds a `last_login` column to the `users` table and fills old rows from `created_at`.\n\n- The migration must be reversible.\n- `cargo test -p db` must pass.".into(),
        _ if tr_active() => "# Örnek iş\n\nBu, örnek veri kipindeki bir prompt'tur.".into(),
        _ => "# Sample job\n\nThis is a prompt in demo mode.".into(),
    }
}

/// Sample run summary.
pub fn report(id: &str) -> dawnrun_core::report::JobReport {
    use dawnrun_core::report::{AgentTotals, JobReport, Reading, RunStats, Tokens, Window};
    let t0 = chrono::Utc::now() - chrono::Duration::minutes(58);
    let win = |a: f64, b: f64| Window {
        first: Some(Reading { percent: a, resets_at: Some(0) }),
        last: Some(Reading { percent: b, resets_at: Some(0) }),
    };
    let run = |role: Option<&str>, agent: &str, model: &str, from: i64, mins: i64, tok: (u64, u64, u64), images: u32, text: &str| RunStats {
        role: role.map(Into::into),
        agent: agent.into(),
        model: Some(model.into()),
        started: Some(t0 + chrono::Duration::minutes(from)),
        ended: Some(t0 + chrono::Duration::minutes(from + mins)),
        secs: (mins * 60) as u64,
        tokens: Tokens { input: tok.0, cached: tok.1, output: tok.2 },
        cost_usd: (agent == "claude").then_some(tok.2 as f64 / 15_000.0),
        five_hour: Window::default(),
        week: Window::default(),
        images,
        last_text: text.into(),
        ok: true,
    };
    let runs = vec![
        run(None, "claude", "opus", 0, 58, (170_000, 10_192_000, 78_000), 0, &p("Site hazır; derleme ve testler geçti.", "Site ready; build and tests pass.")),
        run(Some(&p("Arayüz", "Interface")), "claude", "sonnet", 4, 11, (90_000, 4_100_000, 40_000), 0, &p("Tasarım sistemi ve 7 sayfa iskeleti hazır.", "Design system and 7 page skeletons ready.")),
        run(Some(&p("Sepet ve sipariş", "Cart and orders")), "codex", "gpt-6.2-sol", 3, 5, (60_000, 900_000, 12_000), 0, &p("Sepet, sipariş ve 63 test.", "Cart, orders and 63 tests.")),
        run(Some(&p("Ürün görselleri 1", "Product images 1")), "codex", "gpt-6.2-sol", 4, 7, (40_000, 700_000, 8_000), 21, &p("20 şerbetli ürün fotoğrafı.", "20 syrup-pastry product photos.")),
        run(Some(&p("Araştırma", "Research")), "antigravity", "gemini-4-neon-high", 2, 6, (50_000, 300_000, 9_000), 0, &p("Rakip siteler ve fiyatlar özetlendi.", "Competitor sites and prices summarised.")),
    ];
    JobReport {
        id: id.into(),
        title: p("Pastane sitesi", "Bakery website"),
        wall_secs: Some(58 * 60),
        idle_secs: 0,
        work_secs: runs.iter().map(|r| r.secs).sum(),
        peak_parallel: 4,
        totals: vec![
            AgentTotals { agent: "claude".into(), runs: 2, secs: 69 * 60, tokens: Tokens { input: 260_000, cached: 14_292_000, output: 118_000 }, cost_usd: Some(7.9), five_hour: win(24.0, 41.0), week: win(3.0, 6.0), images: 0 },
            AgentTotals { agent: "codex".into(), runs: 2, secs: 12 * 60, tokens: Tokens { input: 100_000, cached: 1_600_000, output: 20_000 }, cost_usd: None, five_hour: win(0.0, 38.0), week: win(61.0, 68.0), images: 21 },
            AgentTotals { agent: "antigravity".into(), runs: 1, secs: 6 * 60, tokens: Tokens { input: 50_000, cached: 300_000, output: 9_000 }, cost_usd: None, five_hour: win(0.0, 2.0), week: win(1.0, 2.0), images: 0 },
        ],
        runs,
        orchestra: None,
    }
}

/// Sample team templates.
pub fn templates() -> Vec<Template> {
    let r = |name: &str, agent: &str, model: Option<&str>| Role { name: name.into(), agent: agent.into(), model: model.map(Into::into), effort: None };
    vec![
        Template { name: p("Web ekibi", "Web team"), roles: vec![r(&p("Tasarım", "Design"), "codex", Some("gpt-6.2-sol")), r(&p("Testler", "Tests"), "codex", Some("gpt-6-luna"))] },
        Template { name: p("Belge", "Docs"), roles: vec![r(&p("Belgeler", "Documents"), "claude", Some("haiku"))] },
    ]
}

/// Sample version snapshots of a finished job.
pub fn snapshots() -> Vec<dawnrun_core::snapshot::Snap> {
    let snap = |c: &str, par: &str, kind: &str, at: &str, files: u32| dawnrun_core::snapshot::Snap {
        commit: c.into(),
        parent: par.into(),
        job_id: "demo".into(),
        kind: kind.into(),
        at: at.into(),
        title: p("Örnek iş", "Sample job"),
        files,
    };
    vec![
        snap("c3", "c2", "after", "2026-11-28 14:42:10", 7),
        snap("c2", "c1", "before", "2026-11-28 13:44:03", 0),
        snap("c1", "", "before-restore", "2026-11-27 21:05:31", 3),
    ]
}

/// Sample changed-file list.
pub fn snapshot_changes() -> Vec<dawnrun_core::snapshot::Change> {
    [("M", "src/App.tsx"), ("A", "src/components/Hero.tsx"), ("A", "src/styles/hero.css"), ("D", "src/old/Banner.tsx"), ("M", "package.json")]
        .into_iter()
        .map(|(s, p)| dawnrun_core::snapshot::Change { status: s.into(), path: p.into() })
        .collect()
}

/// Sample agent status: Codex through the VS Code extension, Claude on PATH, Antigravity from its installer; all signed in.
///
/// With `DAWNRUN_DEMO_AGENTS=partial` (or the `welcome` dialog) Antigravity is not installed and Codex is not
/// signed in, to show the Install and Sign in buttons.
pub fn agent_statuses() -> crate::AgentStatuses {
    use dawnrun_core::agents::AgentStatus;
    let ok = |path: &str, source: &str, editor: Option<&str>, version: &str, plan: &str| AgentStatus {
        plan: Some(plan.into()),
        plan_ok: Some(true),
        installed: true,
        path: Some(path.into()),
        source: source.into(),
        editor: editor.map(Into::into),
        version: Some(version.into()),
        signed_in: Some(true),
        ..Default::default()
    };
    let mut s = crate::AgentStatuses {
        codex: ok("~/.vscode/extensions/openai.chatgpt/bin/codex", "editor", Some("VS Code"), "0.130.0", "plus"),
        claude: ok("~/.local/bin/claude", "path", None, "2.1.332", "max"),
        antigravity: ok("~/AppData/Local/agy/bin/agy.exe", "installer", None, "1.5.25", "Google AI Pro"),
    };
    let partial = std::env::var("DAWNRUN_DEMO_AGENTS").map(|v| v == "partial").unwrap_or(false) || demo_dialog_is("welcome");
    if partial {
        s.codex.path = Some("~/.local/bin/codex".into());
        s.codex.source = "path".into();
        s.codex.editor = None;
        s.codex.signed_in = Some(false);
        s.codex.plan = None;
        s.codex.plan_ok = None;
        s.antigravity = AgentStatus { source: "none".into(), ..Default::default() };
    }
    s
}

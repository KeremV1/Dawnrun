//! Sample data for design review and screenshots: `DAWNRUN_DEMO=1`.
//! Nothing is read from or written to disk in demo mode.

use dawnrun_core::capabilities::{Capability, Pick};
use dawnrun_core::manifest::{Item, State};
use dawnrun_core::orchestrator::plan::{Plan, PlanTask, Size};
use dawnrun_core::orchestrator::schedule::TaskStatus;
use dawnrun_core::orchestrator::state::{OrchestraState, Phase, ReviewState, TaskKind, TaskState, TestState};
use dawnrun_core::orchestrator::{self, Isolation, Lead, Mode, Orchestra, Worker, Workers};
use dawnrun_core::queue::Agent;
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
        (orch_item("0a1b2c3d", &p("Pastane sitesi: mağaza, sepet ve ürün fotoğrafları", "Bakery site: shop, cart and product photos"), State::Running, 1), Some(p("↳ 3 görev çalışıyor (dalga 2)", "↳ 3 tasks running (wave 2)"))),
        (orch_item("0b2c3d4e", &p("Blog bölümünü ekle ve eski yazıları taşı", "Add a blog section and move the old posts"), State::Waiting, 1), None),
        (orch_item("0c3d4e5f", &p("Ödeme sayfasını sadeleştir", "Simplify the checkout page"), State::Done, 1), None),
        (Item { result: Some(p("3 kez denendi: migration testi geçmedi; users tablosundaki last_login sütunu eski kayıtlarda boş kaldı ve geri alma adımı hata verdi", "Failed after 3 attempts: the migration test did not pass; the users.last_login column stayed empty for old rows and the rollback step failed")), thread: Some("019ac1d2-demo".into()), ..item("f6b8d0e2", &p("Veritabanı göçünü yaz", "Write the database migration"), "codex", Some("gpt-6.2-astra"), Some("xhigh"), State::Failed, 3) }, None),
    ];
    let items = rows
        .into_iter()
        .map(|(item, activity)| ItemView {
            agent_effective: if orchestrator::is_orchestrator(&item) { "claude".into() } else { item.agent.clone().unwrap_or_else(|| "codex".into()) },
            // a neutral path in screenshots, not the real user folder
            work_dir: format!(r"C:\Users\you\Dawnrun\Projects\{}", item.title),
            activity,
            // the running team job has handed out 6 tasks, 3 are done
            tasks: if orchestrator::is_orchestrator(&item) {
                orchestra_state(&item.id).filter(|s| !s.tasks.is_empty()).map(|s| dawnrun_core::team::TaskCounts {
                    started: s.tasks.len() as u32,
                    done: s.tasks.iter().filter(|t| t.status == TaskStatus::Done).count() as u32,
                    failed: 0,
                })
            } else {
                (item.team.is_some() && item.state == State::Running).then_some(dawnrun_core::team::TaskCounts { started: 6, done: 3, failed: 0 })
            },
            phase: orchestra_state(&item.id).and_then(|s| serde_json::to_value(s.phase).ok()).and_then(|v| v.as_str().map(str::to_string)),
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
        orchestra: (id == "0c3d4e5f").then(|| orchestra_state(id)).flatten().map(|s| dawnrun_core::report::OrchestraSummary {
            tasks: s.tasks.len() as u32,
            done: s.tasks.len() as u32,
            failed: 0,
            merged: s.tasks.len() as u32,
            waves: 4,
            repair_rounds: s.repair_rounds,
            branch: s.branch.clone(),
            tests_ok: Some(true),
            review_ok: Some(true),
            agents: vec!["claude".into(), "codex".into(), "antigravity".into()],
        }),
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

fn demo_pool() -> Orchestra {
    let w = |agent: Agent, model: &str, count: u32, capability: Option<Capability>| Worker { pick: Pick::new(agent, Some(model), None), count, capability };
    Orchestra {
        mode: Some(Mode::Orchestra),
        lead: Lead::Pick(Pick::new(Agent::Claude, Some("opus"), Some("high"))),
        workers: Workers::List(vec![
            w(Agent::Codex, "gpt-6.2-sol", 1, Some(Capability::Frontend)),
            w(Agent::Codex, "gpt-6.1-terra", 1, None),
            w(Agent::Antigravity, "gemini-4-hydrogen", 1, Some(Capability::Testing)),
        ]),
        approve_plan: false,
        isolation: Isolation::Auto,
        test: Some("npm test".into()),
    }
}

fn orch_item(id: &str, title: &str, state: State, runs: u32) -> Item {
    let mut o = demo_pool();
    if id == "0b2c3d4e" {
        o.approve_plan = true;
    }
    Item { orchestra: Some(o), ..item(id, title, "orchestrator", None, None, state, runs) }
}

fn ago(mins: i64) -> String {
    (chrono::Local::now() - chrono::Duration::minutes(mins)).format("%Y-%m-%d %H:%M:%S").to_string()
}

fn plan_task(id: &str, title: &str, prompt: &str, cap: Capability, deps: &[&str], files: &[&str], size: Size) -> PlanTask {
    PlanTask {
        id: id.into(),
        title: title.into(),
        prompt: prompt.into(),
        capability: cap,
        depends_on: deps.iter().map(|d| d.to_string()).collect(),
        files: files.iter().map(|f| f.to_string()).collect(),
        size,
    }
}

fn demo_plan() -> Plan {
    Plan {
        tasks: vec![
            plan_task("schema", &p("Veri modeli ve API şeması", "Data model and API schema"), &p("Ürün, sepet ve sipariş için veri modelini ve API şemasını yaz.", "Write the data model and API schema for products, cart and orders."), Capability::Architecture, &[], &["db/schema.sql", "docs/api.md"], Size::M),
            plan_task("api", &p("Sepet ve sipariş API'si", "Cart and orders API"), &p("Şemaya göre sepet ve sipariş uç noktalarını yaz.", "Implement the cart and order endpoints from the schema."), Capability::Backend, &["schema"], &["src/api/cart.ts", "src/api/orders.ts"], Size::L),
            plan_task("pages", &p("Ürün sayfaları", "Product pages"), &p("Ürün listesi ve ürün ayrıntı sayfalarını yap.", "Build the product list and product detail pages."), Capability::Frontend, &["schema"], &["src/pages/products/"], Size::L),
            plan_task("tests", &p("API testleri", "API tests"), &p("Sepet ve sipariş API'si için testleri yaz.", "Write the tests for the cart and order API."), Capability::Testing, &["api"], &["tests/api/"], Size::M),
            plan_task("hero", &p("Ana sayfa görseli", "Landing hero artwork"), &p("Ana sayfa için üç görsel üret.", "Make three images for the landing page."), Capability::Images, &[], &["public/hero/"], Size::S),
            plan_task("docs", &p("README ve kurulum notları", "README and setup notes"), &p("Çalıştırma ve dağıtım adımlarını README'ye yaz.", "Document how to run and deploy in the README."), Capability::Docs, &["api", "pages"], &["README.md"], Size::S),
        ],
        test: Some("npm test".into()),
    }
}

type Who<'a> = (&'a str, &'a str, Option<&'a str>);

fn demo_task(pt: &PlanTask, wave: u32, status: TaskStatus, who: Who, mins: Option<(i64, Option<i64>)>, merged: bool, summary: &str) -> TaskState {
    let mut t = TaskState::from_plan(pt, wave);
    t.status = status;
    t.agent = Some(who.0.into());
    t.model = Some(who.1.into());
    t.effort = who.2.map(Into::into);
    t.merged = merged;
    t.summary = summary.into();
    t.attempts = 1;
    if let Some((from, to)) = mins {
        t.started = Some(ago(from));
        t.finished = to.map(ago);
    }
    t.branch = Some(format!("dawnrun/0a1b2c3d/{}", pt.id));
    t
}

/// Sample orchestrator states: `0a1b2c3d` running, `0b2c3d4e` waiting for approval, `0c3d4e5f` done.
pub fn orchestra_state(id: &str) -> Option<OrchestraState> {
    let plan = demo_plan();
    let by = |i: &str| plan.tasks.iter().find(|t| t.id == i).cloned().unwrap();
    let lead = Some(Pick::new(Agent::Claude, Some("opus"), Some("high")));
    let base = OrchestraState { version: 1, job_id: id.into(), lead, isolation: "git".into(), base: Some("4be91f0".into()), ..Default::default() };
    match id {
        "0a1b2c3d" => {
            let mut hero = demo_task(&by("hero"), 0, TaskStatus::Done, ("antigravity", "gemini-4-neon", None), Some((34, Some(27))), true, &p("Üç ana sayfa görseli hazır.", "Three landing images ready."));
            hero.substituted_from = Some(Pick::new(Agent::Codex, Some("gpt-6.2-sol"), None));
            hero.reason = Some(p("Codex'in kotası bitti, Antigravity yapıyor", "Codex had no quota left, Antigravity does it"));
            let terra: Who = ("codex", "gpt-6.1-terra", None);
            let mut cart = demo_task(&by("tests"), 2, TaskStatus::Running, terra, Some((6, None)), false, "");
            cart.id = "tests-cart".into();
            cart.title = p("API testleri: sepet", "API tests: cart");
            let mut orders = demo_task(&by("tests"), 2, TaskStatus::Running, terra, Some((6, None)), false, "");
            orders.id = "tests-orders".into();
            orders.title = p("API testleri: sipariş", "API tests: orders");
            let mut auth = demo_task(&by("tests"), 2, TaskStatus::Done, terra, Some((6, Some(2))), true, &p("Kimlik doğrulama için 18 test geçti.", "18 auth tests pass."));
            auth.id = "tests-auth".into();
            auth.title = p("API testleri: kimlik doğrulama", "API tests: auth");
            let mut docs = demo_task(&by("docs"), 3, TaskStatus::Pending, ("claude", "sonnet", None), None, false, "");
            docs.agent = None;
            docs.model = None;
            docs.branch = None;
            docs.attempts = 0;
            Some(OrchestraState {
                phase: Phase::Running,
                title: p("Pastane sitesi", "Bakery site"),
                branch: Some("dawnrun/0a1b2c3d".into()),
                plan: Some(plan.clone()),
                tasks: vec![
                    demo_task(&by("schema"), 0, TaskStatus::Done, ("claude", "opus", Some("high")), Some((40, Some(33))), true, &p("Şema ve API belgesi yazıldı; 9 tablo.", "Schema and API doc written; 9 tables.")),
                    hero,
                    demo_task(&by("api"), 1, TaskStatus::Done, ("codex", "gpt-6.2-sol", Some("high")), Some((32, Some(14))), true, &p("Sepet ve sipariş uç noktaları hazır.", "Cart and order endpoints done.")),
                    demo_task(&by("pages"), 1, TaskStatus::Running, ("codex", "gpt-6.2-sol", Some("high")), Some((12, None)), false, ""),
                    cart,
                    orders,
                    auth,
                    docs,
                ],
                started: Some(ago(42)),
                ..base
            })
        }
        "0b2c3d4e" => Some(OrchestraState { phase: Phase::AwaitingApproval, title: p("Blog bölümü", "Blog section"), plan: Some(plan), started: Some(ago(3)), ..base }),
        "0c3d4e5f" => {
            let who = |c: Capability| -> Who {
                match c {
                    Capability::Architecture => ("claude", "opus", Some("high")),
                    Capability::Backend | Capability::Frontend => ("codex", "gpt-6.2-sol", Some("high")),
                    Capability::Images => ("antigravity", "gemini-4-neon", None),
                    Capability::Docs => ("claude", "sonnet", None),
                    _ => ("codex", "gpt-6.1-terra", None),
                }
            };
            let waves = [("schema", 0), ("hero", 0), ("api", 1), ("pages", 1), ("tests", 2), ("docs", 2)];
            let mut tasks: Vec<TaskState> = waves
                .iter()
                .enumerate()
                .map(|(i, (tid, w))| {
                    let pt = by(tid);
                    demo_task(&pt, *w, TaskStatus::Done, who(pt.capability), Some((70 - i as i64 * 9, Some(62 - i as i64 * 9))), true, &p("Tamamlandı.", "Completed."))
                })
                .collect();
            let mut fix = demo_task(&by("pages"), 3, TaskStatus::Done, ("claude", "sonnet", None), Some((8, Some(4))), true, &p("İnceleyicinin bulduğu 2 sorun giderildi.", "Fixed the 2 issues the reviewer found."));
            fix.id = "repair-1".into();
            fix.title = p("Düzeltme: ürün sayfası erişilebilirliği", "Repair: product page accessibility");
            fix.kind = TaskKind::Repair;
            tasks.push(fix);
            Some(OrchestraState {
                phase: Phase::Done,
                title: p("Ödeme sayfası", "Checkout page"),
                branch: Some("dawnrun/0c3d4e5f".into()),
                plan: Some(plan),
                tasks,
                repair_rounds: 1,
                review: Some(ReviewState { round: 2, reviewer: Some(Pick::new(Agent::Codex, Some("gpt-6.1-terra"), None)), skipped: false, ok: true, issues: vec![] }),
                test: Some(TestState { command: "npm test".into(), ok: true, round: 2, output: "Tests: 112 passed, 112 total".into() }),
                summary: p("6 görev, 3 dalga; test ve inceleme geçti.", "6 tasks in 3 waves; tests and review pass."),
                started: Some(ago(75)),
                finished: Some(ago(2)),
                ..base
            })
        }
        _ => None,
    }
}

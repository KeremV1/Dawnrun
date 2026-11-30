//! Sample data for design review and screenshots: `DAWNRUN_DEMO=1`.
//! Nothing is read from or written to disk in demo mode.

use dawnrun_core::manifest::{Item, State};
use dawnrun_core::team::{Role, Team, Template};
use serde_json::json;

use crate::{AgentQuota, EventView, ItemView, Quota, QuotaWindow, Snapshot};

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

pub fn snapshot(dir: &str) -> Snapshot {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let rows = vec![
        (Item {
            team: Some(Team { roles: vec![
                Role { name: "Görseller".into(), agent: "codex".into(), model: Some("gpt-6.2-sol".into()), effort: Some("high".into()) },
                Role { name: "Arayüz".into(), agent: "claude".into(), model: Some("sonnet".into()), effort: None },
                Role { name: "Denetim".into(), agent: "codex".into(), model: Some("gpt-6.1-terra".into()), effort: None },
            ] }),
            ..item("a1c3e5f7", "Giriş sayfasını yeniden tasarla, mobil görünümü düzelt ve tüm bileşenleri yeni tasarım sistemine taşı", "claude", Some("opus"), Some("high"), State::Running, 1) }, Some("↳ Görseller (Codex) başladı: ürün fotoğrafları")),
        (item("b2d4f6a8", "API testlerini tamamla", "codex", Some("gpt-6.2-sol"), Some("high"), State::Running, 1), Some("$ npm test -- api --runInBand --coverage --reporter=verbose (412 test, 3 dosya kaldı)")),
        (item("c3e5a7b9", "Logoyu uygulama simgesi yap", "claude", Some("sonnet"), Some("medium"), State::Running, 2), Some("✎ src-tauri/icons/icon.ico")),
        (Item {
            attachments: vec!["tasarim-taslagi.png".into(), "renk-paleti.pdf".into()],
            team: Some(Team { roles: vec![
                Role { name: "Arayüz".into(), agent: "claude".into(), model: Some("opus".into()), effort: Some("high".into()) },
                Role { name: "Testler".into(), agent: "codex".into(), model: Some("gpt-6-luna".into()), effort: None },
            ] }),
            ..item("d4f6b8c0", "Hesap makinesi uygulaması", "codex", None, None, State::Waiting, 0) }, None),
        (Item { handed_from: Some("codex".into()), ..item("e5a7c9d1", "README'yi İngilizceye çevir", "claude", Some("claude-haiku-5-5-20261101-experimental-preview"), Some("low"), State::Waiting, 0) }, None),
        (Item { result: Some("3 kez denendi: migration testi geçmedi; users tablosundaki last_login sütunu eski kayıtlarda boş kaldı ve geri alma adımı hata verdi".into()), thread: Some("019ac1d2-demo".into()), ..item("f6b8d0e2", "Veritabanı göçünü yaz", "codex", Some("gpt-6.2-astra"), Some("xhigh"), State::Failed, 3) }, None),
    ];
    let items = rows
        .into_iter()
        .map(|(item, activity)| ItemView {
            agent_effective: item.agent.clone().unwrap_or_else(|| "codex".into()),
            // a neutral path in screenshots, not the real user folder
            work_dir: format!(r"C:\Users\you\Dawnrun\Projeler\{}", item.title),
            activity: activity.map(Into::into),
            // the running team job has handed out 6 tasks, 3 are done
            tasks: (item.team.is_some() && item.state == State::Running).then_some(dawnrun_core::team::TaskCounts { started: 6, done: 3, failed: 0 }),
            item,
        })
        .collect();
    let ev = |time: &str, text: &str, agent: Option<&str>| EventView { time: time.into(), text: text.into(), agent: agent.map(Into::into) };
    Snapshot {
        dir: dir.into(),
        demo: true,
        running: true,
        note: Some("⏳ Claude kota beklemesi · 06:10'da sürecek".into()),
        items,
        quota: Quota {
            codex: Some(AgentQuota {
                five_hour: QuotaWindow { left: Some(62.0), resets: Some(json!(now + 2 * 3600 + 14 * 60)) },
                weekly: QuotaWindow { left: Some(71.0), resets: Some(json!(now + 6 * 86400)) },
                read_at: Some(now),
            }),
            claude: Some(AgentQuota {
                five_hour: QuotaWindow { left: Some(18.0), resets: Some(json!(now + 47 * 60)) },
                weekly: QuotaWindow { left: Some(33.0), resets: Some(json!(now + 2 * 86400 + 5 * 3600)) },
                read_at: Some(now),
            }),
        },
        events: vec![
            ev("03:30", "🌙 Sıra başladı · paralel 2", None),
            ev("03:30", "▶ \"Giriş sayfasını yeniden tasarla\" başladı · opus · high", Some("claude")),
            ev("05:02", "✅ \"Giriş sayfasını yeniden tasarla\" bitti → 3 - BİTTİ", Some("claude")),
            ev("05:41", "⏳ \"Logoyu uygulama simgesi yap\" kota sınırına takıldı — 06:10'da sürecek", Some("claude")),
            ev("06:08", "❌ \"Veritabanı göçünü yaz\" 3 kez denendi, olmadı", Some("codex")),
            ev("06:09", "▶ \"API testlerini tamamla\" başladı · gpt-6.2-sol · high", Some("codex")),
            ev("06:12", "▶ \"Logoyu uygulama simgesi yap\" sürüyor (aynı sohbet) · sonnet · medium · 2. deneme", Some("claude")),
        ],
    }
}

/// Sample prompt for the panel's preview.
pub fn prompt(id: &str) -> String {
    match id {
        "d4f6b8c0" => "# Hesap makinesi uygulaması\n\nTarayıcıda çalışan küçük bir hesap makinesi yaz.\n\n## İstenenler\n- Dört işlem, yüzde ve geri alma\n- Klavye ile kullanım (Enter = eşittir, Esc = temizle)\n- Açık ve koyu tema\n\n## Bitti sayılması için\n1. `npm test` geçsin.\n2. README'de nasıl çalıştırılacağı yazsın.\n\nSoru sorma; emin olmadığın yerde makul bir varsayım yap ve README'ye not düş.".into(),
        "f6b8d0e2" => "# Veritabanı göçünü yaz\n\n`users` tablosuna `last_login` sütunu ekleyen bir göç yaz ve eski kayıtları `created_at` ile doldur.\n\n- Göç geri alınabilir olsun.\n- `cargo test -p db` geçsin.".into(),
        _ => "# Örnek iş\n\nBu, örnek veri kipindeki bir prompt'tur.".into(),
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
        run(None, "claude", "opus", 0, 58, (170_000, 10_192_000, 78_000), 0, "Site hazır; derleme ve testler geçti."),
        run(Some("Arayüz"), "claude", "sonnet", 4, 11, (90_000, 4_100_000, 40_000), 0, "Tasarım sistemi ve 7 sayfa iskeleti hazır."),
        run(Some("Sepet ve sipariş"), "codex", "gpt-6.2-sol", 3, 5, (60_000, 900_000, 12_000), 0, "Sepet, sipariş ve 63 test."),
        run(Some("Ürün görselleri 1"), "codex", "gpt-6.2-sol", 4, 7, (40_000, 700_000, 8_000), 21, "20 şerbetli ürün fotoğrafı."),
    ];
    JobReport {
        id: id.into(),
        title: "Pastane sitesi".into(),
        wall_secs: Some(58 * 60),
        idle_secs: 0,
        work_secs: runs.iter().map(|r| r.secs).sum(),
        peak_parallel: 4,
        totals: vec![
            AgentTotals { agent: "claude".into(), runs: 2, secs: 69 * 60, tokens: Tokens { input: 260_000, cached: 14_292_000, output: 118_000 }, cost_usd: Some(7.9), five_hour: win(24.0, 41.0), week: win(3.0, 6.0), images: 0 },
            AgentTotals { agent: "codex".into(), runs: 2, secs: 12 * 60, tokens: Tokens { input: 100_000, cached: 1_600_000, output: 20_000 }, cost_usd: None, five_hour: win(0.0, 38.0), week: win(61.0, 68.0), images: 21 },
        ],
        runs,
    }
}

/// Sample team templates.
pub fn templates() -> Vec<Template> {
    let r = |name: &str, agent: &str, model: Option<&str>| Role { name: name.into(), agent: agent.into(), model: model.map(Into::into), effort: None };
    vec![
        Template { name: "Web ekibi".into(), roles: vec![r("Tasarım", "codex", Some("gpt-6.2-sol")), r("Testler", "codex", Some("gpt-6-luna"))] },
        Template { name: "Belge".into(), roles: vec![r("Belgeler", "claude", Some("haiku"))] },
    ]
}

/// Sample version snapshots of a finished job.
pub fn snapshots() -> Vec<dawnrun_core::snapshot::Snap> {
    let snap = |c: &str, p: &str, kind: &str, at: &str, files: u32| dawnrun_core::snapshot::Snap {
        commit: c.into(),
        parent: p.into(),
        job_id: "demo".into(),
        kind: kind.into(),
        at: at.into(),
        title: "Örnek iş".into(),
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

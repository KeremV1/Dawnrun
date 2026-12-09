//! Dawnrun desktop app (Tauri 2). The window talks to the queue through these commands;
//! all queue logic lives in `dawnrun-core`.

use std::path::{Path, PathBuf};

use dawnrun_core::{manifest, paths::QueuePaths};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use dawnrun_core::i18n::{t, tf};

mod demo;
mod models;

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    /// Percent left (0–100).
    pub left: Option<f64>,
    /// Reset time: unix seconds (number) or local "yyyy-MM-dd HH:mm:ss" (string).
    pub resets: Option<Value>,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct AgentQuota {
    pub five_hour: QuotaWindow,
    pub weekly: QuotaWindow,
    /// Window lengths in minutes when the agent reports them (Codex): the card names the rows after them.
    pub five_hour_mins: Option<i64>,
    pub weekly_mins: Option<i64>,
    /// When the numbers were read (file time, unix seconds).
    pub read_at: Option<u64>,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Quota {
    pub codex: Option<AgentQuota>,
    pub claude: Option<AgentQuota>,
    /// Antigravity's Gemini models.
    pub antigravity: Option<AgentQuota>,
    /// The Claude and GPT models Antigravity runs (a separate, smaller pool).
    pub antigravity_third: Option<AgentQuota>,
}

fn quota(qp: &QueuePaths) -> Quota {
    Quota {
        codex: codex_quota(qp),
        claude: claude_quota(qp),
        antigravity: quota_from(&qp.antigravity_gemini_limits),
        antigravity_third: quota_from(&qp.antigravity_third_limits),
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct EventView {
    /// "HH:mm"
    pub time: String,
    pub text: String,
    /// "codex" | "claude" | "antigravity" | null (queue-level event)
    pub agent: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ItemView {
    #[serde(flatten)]
    pub item: manifest::Item,
    /// Agent the job runs on ("codex" when the job does not say).
    pub agent_effective: String,
    /// Live activity of a running job (from canli/<id>.json).
    pub activity: Option<String>,
    /// Team jobs: tasks handed to teammates in the current run and how many ended.
    pub tasks: Option<dawnrun_core::team::TaskCounts>,
    /// Orchestrator jobs: where the job is ("planning", "awaitingApproval", "running", ...).
    pub phase: Option<String>,
    pub work_dir: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub dir: String,
    pub demo: bool,
    pub running: bool,
    pub note: Option<String>,
    pub items: Vec<ItemView>,
    pub quota: Quota,
    pub events: Vec<EventView>,
}

/// The queue folder the window last talked to; `ui_language` reads its settings.
static QUEUE_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

fn queue(dir: &str) -> Result<QueuePaths, String> {
    let qp = QueuePaths::new(PathBuf::from(dir));
    qp.init().map_err(|e| e.to_string())?;
    if let Ok(mut last) = QUEUE_DIR.lock() {
        *last = Some(qp.root.clone());
    }
    Ok(qp)
}

/// Sets the process language from a queue folder's settings (the default folder when none is given).
fn apply_language(dir: Option<PathBuf>) -> &'static str {
    let qp = QueuePaths::new(dir.unwrap_or_else(dawnrun_core::paths::default_queue_dir));
    let lang = dawnrun_core::i18n::resolve(&dawnrun_core::defaults::Settings::load(&qp).appearance.language);
    dawnrun_core::i18n::set(lang);
    lang
}

/// The language the window should use: Ayarlar "language" resolved (`system` follows the OS).
#[tauri::command]
fn ui_language() -> String {
    let dir = QUEUE_DIR.lock().ok().and_then(|d| d.clone());
    apply_language(dir).to_string()
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn file_time(path: &Path) -> Option<u64> {
    let t = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs())
}

fn num(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

/// Codex limits file (`.data/quota-codex.json`), written by the window and by running Codex jobs.
fn codex_limits_file(qp: &QueuePaths) -> PathBuf {
    qp.data.join("quota-codex.json")
}

/// Limits file (agents::Limits shape: % used, unix reset times) → what the quota card shows (% left).
fn quota_from(path: &Path) -> Option<AgentQuota> {
    let v = read_json(path)?;
    let used5 = num(&v, "primaryUsed")?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as f64).unwrap_or(0.0);
    // A window whose reset time has passed is full again, even if the reading is older.
    let left = |used: f64, resets: Option<f64>| if resets.is_some_and(|r| r > 0.0 && r <= now) { 100.0 } else { 100.0 - used };
    let r5 = num(&v, "primaryResetsAt");
    let rw = num(&v, "weeklyResetsAt");
    Some(AgentQuota {
        five_hour: QuotaWindow { left: Some(left(used5, r5)), resets: v.get("primaryResetsAt").cloned() },
        weekly: QuotaWindow { left: num(&v, "weeklyUsed").map(|u| left(u, rw)), resets: v.get("weeklyResetsAt").cloned() },
        five_hour_mins: v.get("primaryWindowMins").and_then(Value::as_i64),
        weekly_mins: v.get("weeklyWindowMins").and_then(Value::as_i64),
        read_at: file_time(path),
    })
}

fn codex_quota(qp: &QueuePaths) -> Option<AgentQuota> {
    quota_from(&codex_limits_file(qp))
}

fn claude_quota(qp: &QueuePaths) -> Option<AgentQuota> {
    quota_from(&qp.claude_limits)
}

/// Read the quotas live and store them. All are free: Codex `account/rateLimits/read`, Claude its `/usage`
/// command, Antigravity `agy usage --json` (both of its pools). Fallbacks when those fail: a tiny Codex
/// small-model turn (at most every 10 min) and a haiku probe.
#[tauri::command]
async fn refresh_quota(dir: String, claude: bool) -> Result<Quota, String> {
    use dawnrun_core::agents::{self, Launcher};
    let qp = queue(&dir)?;
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(l) = agents::find_for("codex", &qp).and_then(|exe| dawnrun_core::queue::read_codex_limits(&qp, &Launcher::exe(exe))) {
            let _ = agents::write_json_atomic(&codex_limits_file(&qp), &l);
        }
        if claude {
            if let Some(l) = agents::find_for("claude", &qp).and_then(|exe| agents::claude::read_limits(&Launcher::exe(exe))) {
                let _ = agents::write_json_atomic(&qp.claude_limits, &l);
            }
        }
        if let Some(p) = agents::find_for("antigravity", &qp).and_then(|exe| agents::antigravity::read_usage(&Launcher::exe(exe))) {
            dawnrun_core::queue::write_antigravity_pools(&qp, &p);
        }
        quota(&qp)
    })
    .await
    .map_err(|e| e.to_string())
}

/// Events shown in the window: the last week, and nothing from before "Clear" (`.data/events-cleared`).
const EVENTS_DAYS: i64 = 7;
fn events_cleared_file(qp: &QueuePaths) -> PathBuf {
    qp.data.join("events-cleared")
}
fn events_cutoff(qp: &QueuePaths) -> chrono::DateTime<chrono::FixedOffset> {
    let week = (chrono::Local::now() - chrono::Duration::days(EVENTS_DAYS)).fixed_offset();
    std::fs::read_to_string(events_cleared_file(qp))
        .ok()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s.trim()).ok())
        .map_or(week, |c| c.max(week))
}

/// "Clear" in the events card: later events only. The engine's file is left alone, so a running queue is fine.
#[tauri::command]
fn clear_events(dir: String) -> Result<(), String> {
    if demo::enabled() {
        return Ok(());
    }
    let qp = queue(&dir)?;
    let now = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
    std::fs::write(events_cleared_file(&qp), now).map_err(|e| e.to_string())
}

fn events(board: &Option<Value>, items: &[ItemView], cutoff: chrono::DateTime<chrono::FixedOffset>) -> Vec<EventView> {
    let Some(list) = board.as_ref().and_then(|b| b.get("events")).and_then(Value::as_array) else { return vec![] };
    list.iter()
        // An event without a time (very old format) counts as old.
        .filter(|e| e.get("at").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).is_some_and(|t| t > cutoff))
        .map(|e| {
            if let Some(s) = e.as_str() {
                // Legacy line: "2026-11-28 15:06 · text" — the agent is guessed from the job title in the text.
                let (stamp, text) = s.split_once(" · ").unwrap_or(("", s));
                let time = stamp.get(11..16).unwrap_or("").to_string();
                let agent = items
                    .iter()
                    .find(|i| !i.item.title.is_empty() && text.contains(&format!("\"{}\"", i.item.title)))
                    .map(|i| i.agent_effective.clone());
                EventView { time, text: text.to_string(), agent }
            } else {
                EventView {
                    time: e.get("time").and_then(Value::as_str).unwrap_or("").to_string(),
                    text: e.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
                    agent: e.get("agent").and_then(Value::as_str).map(str::to_string),
                }
            }
        })
        .collect()
}

/// Theme forced from the environment (`DAWNRUN_THEME=light|dark|system`), for screenshots.
#[tauri::command]
fn forced_theme() -> Option<String> {
    std::env::var("DAWNRUN_THEME").ok().filter(|t| matches!(t.as_str(), "light" | "dark" | "system"))
}

/// Demo only, for screenshots: `DAWNRUN_DEMO_OPEN=<row>` opens a job panel (1-based row),
/// `DAWNRUN_DEMO_DIALOG=start|parallel|stop` opens a dialog.
#[derive(Serialize)]
struct DemoOpen {
    row: Option<usize>,
    dialog: Option<String>,
}

#[tauri::command]
fn demo_open() -> Option<DemoOpen> {
    if !demo::enabled() {
        return None;
    }
    Some(DemoOpen {
        row: std::env::var("DAWNRUN_DEMO_OPEN").ok().and_then(|v| v.parse().ok()),
        dialog: std::env::var("DAWNRUN_DEMO_DIALOG").ok(),
    })
}

#[tauri::command]
fn default_dir() -> String {
    // `DAWNRUN_QUEUE_DIR` opens another queue folder (trial runs, development) without touching the usual one
    if let Some(d) = std::env::var_os("DAWNRUN_QUEUE_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d).to_string_lossy().into_owned();
    }
    dawnrun_core::paths::default_queue_dir().to_string_lossy().into_owned()
}

#[tauri::command]
fn snapshot(dir: String) -> Result<Snapshot, String> {
    if demo::enabled() {
        return Ok(demo::snapshot(&dir));
    }
    let qp = queue(&dir)?;
    manifest::sync(&qp).map_err(|e| e.to_string())?;
    let m = manifest::read(&qp);
    let items: Vec<ItemView> = m
        .items
        .into_iter()
        .map(|item| {
            let live = read_json(&qp.live.join(format!("{}.json", item.id)));
            let activity = if item.state == manifest::State::Running {
                live.as_ref().and_then(|l| l.get("activity")).and_then(Value::as_str).map(str::to_string)
            } else {
                None
            };
            let mut tasks = item.team.as_ref().map(|_| dawnrun_core::team::task_counts(&qp, &item.id)).filter(|c| c.started > 0);
            let mut phase = None;
            let mut agent_effective = item.agent.clone().unwrap_or_else(|| "codex".into());
            if dawnrun_core::orchestrator::is_orchestrator(&item) {
                // the row wears the lead's colour; its bar counts the plan's tasks
                agent_effective = dawnrun_core::queue::orchestrator_lead_hint(&item, &dawnrun_core::defaults::Settings::load(&qp)).key().to_string();
                if let Some(st) = dawnrun_core::orchestrator::read_state(&qp, &item.id) {
                    use dawnrun_core::orchestrator::schedule::TaskStatus;
                    let n = |f: &dyn Fn(TaskStatus) -> bool| st.tasks.iter().filter(|t| f(t.status)).count() as u32;
                    tasks = (!st.tasks.is_empty()).then(|| dawnrun_core::team::TaskCounts {
                        started: st.tasks.len() as u32,
                        done: n(&|s| s == TaskStatus::Done),
                        failed: n(&|s| matches!(s, TaskStatus::Failed | TaskStatus::Skipped)),
                    });
                    phase = serde_json::to_value(st.phase).ok().and_then(|v| v.as_str().map(str::to_string));
                }
            }
            ItemView {
                agent_effective,
                phase,
                work_dir: manifest::work_dir(&qp, &item).to_string_lossy().into_owned(),
                activity,
                tasks,
                item,
            }
        })
        .collect();
    let board = read_json(&qp.board);
    let running = dawnrun_core::queue::engine_running(&qp);
    let note = board.as_ref().and_then(|b| b.get("note")).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    Ok(Snapshot {
        dir,
        demo: false,
        running,
        note,
        events: events(&board, &items, events_cutoff(&qp)),
        quota: quota(&qp),
        items,
    })
}

#[tauri::command]
fn add_files(dir: String, paths: Vec<String>) -> Result<manifest::AddResult, String> {
    let qp = queue(&dir)?;
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    manifest::add_files(&qp, &paths).map_err(|e| e.to_string())
}

#[tauri::command]
fn reorder(dir: String, id: String, index: usize) -> Result<(), String> {
    if demo::enabled() {
        return Ok(());
    }
    manifest::reorder(&queue(&dir)?, &id, index).map_err(|e| e.to_string())
}

/// "Yeniden dene" on a failed job (`fresh`: start over in a new conversation).
#[tauri::command]
fn retry_item(dir: String, id: String, fresh: bool) -> Result<(), String> {
    if demo::enabled() {
        return Err(t("demo.retry"));
    }
    let qp = queue(&dir)?;
    if fresh {
        // a fresh start of an orchestrator job drops its leftover worktrees and task branches (the result branch stays)
        if let Ok((it, folder)) = job_folder(&qp, &id) {
            if dawnrun_core::orchestrator::is_orchestrator(&it) {
                dawnrun_core::orchestrator::cleanup_job(&it, &folder);
            }
        }
    }
    manifest::retry(&qp, &id, fresh).map_err(|e| e.to_string())
}

/// Run summary of a finished job (time, tokens, cost, quota), read from its logs.
#[tauri::command]
async fn job_report(dir: String, id: String) -> Result<dawnrun_core::report::JobReport, String> {
    if demo::enabled() {
        return Ok(demo::report(&id));
    }
    let qp = queue(&dir)?;
    let m = manifest::read(&qp);
    let it = m.items.into_iter().find(|i| i.id == id).ok_or_else(|| t("err.job_not_in_queue"))?;
    tauri::async_runtime::spawn_blocking(move || dawnrun_core::report::job_report(&qp, &it))
        .await
        .map_err(|e| e.to_string())
}

/// Working folder of a job, from the manifest.
fn job_folder(qp: &QueuePaths, id: &str) -> Result<(manifest::Item, PathBuf), String> {
    let it = manifest::read(qp).items.into_iter().find(|i| i.id == id).ok_or_else(|| t("err.job_not_in_queue"))?;
    let folder = manifest::work_dir(qp, &it);
    Ok((it, folder))
}

/// Version snapshots of the job's working folder, newest first.
#[tauri::command]
async fn job_snapshots(dir: String, id: String) -> Result<Vec<dawnrun_core::snapshot::Snap>, String> {
    if demo::enabled() {
        return Ok(demo::snapshots());
    }
    let qp = queue(&dir)?;
    let (_, folder) = job_folder(&qp, &id)?;
    tauri::async_runtime::spawn_blocking(move || dawnrun_core::snapshot::list(&folder, Some(&id))).await.map_err(|e| e.to_string())
}

/// Files that differ between two snapshots (`to` may be "work" for the folder as it is now).
#[tauri::command]
async fn snapshot_changes(dir: String, id: String, from: String, to: String) -> Result<Vec<dawnrun_core::snapshot::Change>, String> {
    if demo::enabled() {
        return Ok(demo::snapshot_changes());
    }
    let qp = queue(&dir)?;
    let (_, folder) = job_folder(&qp, &id)?;
    tauri::async_runtime::spawn_blocking(move || dawnrun_core::snapshot::changes(&folder, &from, &to)).await.map_err(|e| e.to_string())
}

/// Copies a snapshot into a new sibling folder and opens it in the file manager. Returns its path.
#[tauri::command]
async fn export_snapshot(dir: String, id: String, commit: String) -> Result<String, String> {
    if demo::enabled() {
        return Err(t("demo.export"));
    }
    let qp = queue(&dir)?;
    let (_, folder) = job_folder(&qp, &id)?;
    let out = tauri::async_runtime::spawn_blocking(move || -> Result<PathBuf, String> {
        let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| t("export.folder_fallback"));
        let parent = folder.parent().ok_or_else(|| t("err.no_parent_folder"))?;
        let stamp = chrono::Local::now().format("%Y-%m-%d %H%M");
        let mut dest = parent.join(tf("export.folder_name", &[("name", &name), ("stamp", &stamp.to_string())]));
        let mut n = 2;
        while dest.exists() {
            dest = parent.join(format!("{} ({n})", tf("export.folder_name", &[("name", &name), ("stamp", &stamp.to_string())])));
            n += 1;
        }
        dawnrun_core::snapshot::export(&folder, &commit, &dest)
    })
    .await
    .map_err(|e| e.to_string())??;
    let path = out.to_string_lossy().into_owned();
    open_folder(path.clone())?;
    Ok(path)
}

/// Rolls the working folder back to a snapshot (the current state is saved first). Refused while the job runs.
#[tauri::command]
async fn restore_snapshot(dir: String, id: String, commit: String) -> Result<(), String> {
    if demo::enabled() {
        return Err(t("demo.restore"));
    }
    let qp = queue(&dir)?;
    let (it, folder) = job_folder(&qp, &id)?;
    if it.state == manifest::State::Running {
        return Err(t("err.restore_while_running"));
    }
    tauri::async_runtime::spawn_blocking(move || dawnrun_core::snapshot::restore(&folder, &id, &commit)).await.map_err(|e| e.to_string())?
}

/// "＋ İş oluştur": writes the prompt as a Markdown job, queues it and attaches the given files.
#[tauri::command]
fn create_job(dir: String, job: manifest::NewJob, attachments: Vec<String>) -> Result<String, String> {
    if demo::enabled() {
        return Err(t("demo.create"));
    }
    let qp = queue(&dir)?;
    let id = manifest::create(&qp, &job).map_err(|e| e.to_string())?;
    if !attachments.is_empty() {
        let paths: Vec<PathBuf> = attachments.into_iter().map(PathBuf::from).collect();
        dawnrun_core::attachments::add(&qp, &id, &paths).map_err(|e| e.to_string())?;
    }
    Ok(id)
}

/// Text of a dropped prompt file (.md / .txt / .docx) for the new-job panel: (title, prompt).
#[tauri::command]
fn read_prompt_file(path: String) -> Result<(String, String), String> {
    let p = PathBuf::from(&path);
    if !dawnrun_core::prompt_meta::is_prompt_file(&p) || dawnrun_core::prompt_meta::is_pdf(&p) {
        return Err(t("err.not_text_prompt"));
    }
    let m = dawnrun_core::prompt_meta::read(&p).map_err(|e| e.to_string())?;
    Ok((m.title, m.prompt.trim().to_string()))
}

/// Saves a job's prompt edited in the panel (front matter kept).
#[tauri::command]
fn save_prompt(dir: String, id: String, text: String) -> Result<(), String> {
    if demo::enabled() {
        return Err(t("demo.save_prompt"));
    }
    manifest::save_prompt(&queue(&dir)?, &id, &text).map_err(|e| e.to_string())
}

/// Appends the user's extra instructions below a job's prompt as a dated block.
#[tauri::command]
fn append_prompt(dir: String, id: String, text: String) -> Result<(), String> {
    if demo::enabled() {
        return Err(t("demo.save_prompt"));
    }
    if text.trim().is_empty() {
        return Err(t("err.append_empty"));
    }
    let stamp = chrono::Local::now().format("%d.%m.%Y %H:%M").to_string();
    let block = dawnrun_core::translate::addition_block(&text, &stamp);
    manifest::append_prompt(&queue(&dir)?, &id, &block).map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Translation {
    text: String,
    /// "Codex GPT-6-Luna" / "Claude Haiku"
    by: String,
}

/// The families of Antigravity's model list (Gemini and the small Claude/GPT pool), for slugs and small models.
fn agy_families(qp: &QueuePaths, exe: Option<std::path::PathBuf>) -> Vec<dawnrun_core::defaults::AgyFamily> {
    models::antigravity_models(&qp.models_antigravity, false, || exe)
        .0
        .into_iter()
        .map(|m| dawnrun_core::defaults::AgyFamily { id: m.id, name: m.name, efforts: m.efforts })
        .collect()
}

/// Translates prompt text into English with a small model: Codex Luna, Claude Haiku or a small Gemini of
/// Antigravity, whichever has the most of its 5-hour window left; the others are tried when it fails.
/// `mode`: "whole" (the prompt itself) or "addition" (notes to append; the job's prompt is the context).
#[tauri::command]
async fn translate_text(dir: String, id: Option<String>, text: String, mode: String, cache: tauri::State<'_, AgentStatusCache>) -> Result<Translation, String> {
    use dawnrun_core::agents::{self, Launcher};
    use dawnrun_core::translate;
    let mode = translate::Mode::parse(&mode).ok_or_else(|| t("err.translate_mode"))?;
    if text.trim().is_empty() {
        return Err(t("err.translate_empty"));
    }
    let qp = queue(&dir)?;
    // Skip an agent that is turned off, or that the last status check found signed out or without a plan.
    let settings = dawnrun_core::defaults::Settings::load(&qp);
    let last = cache.0.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|(_, _, s)| s.clone());
    let usable = |name: &str| {
        let on = match name {
            "codex" => settings.agents.codex.enabled,
            "antigravity" => settings.agents.antigravity.enabled,
            _ => settings.agents.claude.enabled,
        };
        let st = last.as_ref().map(|s| match name {
            "codex" => &s.codex,
            "antigravity" => &s.antigravity,
            _ => &s.claude,
        });
        on && st.is_none_or(|s| s.signed_in != Some(false) && s.plan_ok != Some(false))
    };
    let (use_codex, use_claude, use_agy) = (usable("codex"), usable("claude"), usable("antigravity"));
    tauri::async_runtime::spawn_blocking(move || {
        let context = match (&mode, &id) {
            (translate::Mode::Addition, Some(id)) => manifest::read(&qp)
                .items
                .iter()
                .find(|i| &i.id == id)
                .and_then(|it| manifest::item_path(&qp, it))
                .and_then(|p| dawnrun_core::prompt_meta::read(&p).ok())
                .map(|m| m.prompt)
                .unwrap_or_default(),
            _ => String::new(),
        };
        let request = translate::request(mode, &text, &context);
        let codex = agents::find_for("codex", &qp).filter(|_| use_codex);
        let claude = agents::find_for("claude", &qp).filter(|_| use_claude);
        let agy = agents::find_for("antigravity", &qp).filter(|_| use_agy);
        let left = |q: Option<AgentQuota>| q.and_then(|q| q.five_hour.left);
        let order = translate::pick(&[
            ("codex", codex.as_ref().map(|_| left(codex_quota(&qp)))),
            ("claude", claude.as_ref().map(|_| left(claude_quota(&qp)))),
            ("antigravity", agy.as_ref().map(|_| left(quota(&qp).antigravity))),
        ]);
        if order.is_empty() {
            return Err(t("err.translate_no_agent"));
        }
        let timeout = std::time::Duration::from_secs(180);
        let mut errors = Vec::new();
        for agent in order {
            let got = if agent == "codex" {
                let ids: Vec<String> = models::codex_models(&qp.models, false, || codex.clone()).0.into_iter().map(|m| m.id).collect();
                let Some(model) = translate::codex_small_model(ids.iter().map(String::as_str)) else {
                    errors.push(t("err.luna_missing"));
                    continue;
                };
                let name = format!("Codex {}", model.split('-').map(|p| { let mut c = p.chars(); c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default() }).collect::<Vec<_>>().join("-").replacen("Gpt", "GPT", 1));
                agents::codex::ask(&Launcher::exe(codex.clone().expect("found")), &model, Some("low"), &qp.data, &request, timeout).map(|t| (t, name))
            } else if agent == "antigravity" {
                let fams = agy_families(&qp, agy.clone());
                let Some((slug, name)) = translate::antigravity_small_model(&fams) else {
                    errors.push(t("err.gemini_missing"));
                    continue;
                };
                let system = "You are a precise translator for prompts given to AI coding agents. Reply with the translation only.";
                agents::antigravity::ask(&Launcher::exe(agy.clone().expect("found")), Some(&slug), system, &request, timeout).map(|t| (t, name))
            } else {
                let system = "You are a precise translator for prompts given to AI coding agents. Reply with the translation only.";
                agents::claude::ask(&Launcher::exe(claude.clone().expect("found")), "haiku", None, system, &request, timeout).map(|t| (t, "Claude Haiku".to_string()))
            };
            match got {
                Ok((t, by)) => {
                    let t = translate::clean(&t);
                    if !t.is_empty() {
                        return Ok(Translation { text: t, by });
                    }
                    errors.push(tf("err.empty_reply", &[("agent", agent)]));
                }
                Err(e) => errors.push(format!("{agent}: {e}")),
            }
        }
        Err(tf("err.translate_failed", &[("errors", &errors.join(" · "))]))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TeamPick {
    suggestion: dawnrun_core::team_suggest::Suggestion,
    /// The model that made the suggestion.
    by: dawnrun_core::team_suggest::Lead,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TeamAdvice {
    primary: Option<TeamPick>,
    /// The second opinion, when asked for and it worked.
    alternative: Option<TeamPick>,
    /// Both answers propose the same lead and teammates.
    same: bool,
    errors: Vec<String>,
}

/// The model the window picked to make suggestions (settings under ⚙). Missing = Claude's newest Sonnet.
#[derive(Deserialize, Clone, Debug)]
struct Planner {
    agent: String,
    model: Option<String>,
    effort: Option<String>,
}

/// "Prompttan ekip öner": the chosen planner (default Claude's newest Sonnet, medium) reads the prompt and
/// proposes the lead and teammates. The planner may be any of the three agents. The second opinion is the
/// default planner (medium) of the next available agent in the order Claude, Codex, Antigravity, skipping the
/// planner's own; with `second` it is asked at the same time, otherwise it
/// stands in when the planner is missing, has less than 25 % of its 5-hour window left, or fails.
/// `id` = a queued job (its prompt and attachments are read); otherwise `prompt` and `attachments` come
/// from the new-job panel.
#[tauri::command]
async fn suggest_team(dir: String, id: Option<String>, prompt: Option<String>, attachments: Vec<String>, second: bool, planner: Option<Planner>) -> Result<TeamAdvice, String> {
    use dawnrun_core::agents::{self, Launcher};
    use dawnrun_core::team_suggest::{self as ts, Lead, ModelBrief};
    let qp = queue(&dir)?;
    tauri::async_runtime::spawn_blocking(move || {
        let (prompt, attachments) = match &id {
            Some(id) => {
                let m = manifest::read(&qp);
                let it = m.items.iter().find(|i| &i.id == id).ok_or_else(|| t("err.job_not_found"))?;
                let p = manifest::item_path(&qp, it).and_then(|p| dawnrun_core::prompt_meta::read(&p).ok()).map(|m| m.prompt).unwrap_or_default();
                let names = it.attachments.iter().map(|a| a.rsplit(['\\', '/']).next().unwrap_or(a).to_string()).collect::<Vec<_>>();
                (p, names)
            }
            None => (prompt.unwrap_or_default(), attachments),
        };
        if prompt.trim().is_empty() {
            return Err(t("err.write_prompt_first"));
        }
        let brief = |l: Vec<models::ModelInfo>| -> Vec<ModelBrief> {
            l.into_iter().map(|m| ModelBrief { id: m.id, name: m.name, description: m.description, efforts: m.efforts, default_effort: m.default_effort }).collect()
        };
        let codex_exe = agents::find_for("codex", &qp);
        let claude_exe = agents::find_for("claude", &qp);
        let codex = if codex_exe.is_some() { brief(models::codex_models(&qp.models, false, || codex_exe.clone()).0) } else { vec![] };
        let claude = if claude_exe.is_some() { brief(models::claude_models(&qp.data.join("models-claude.json"), false, || claude_exe.clone()).0) } else { vec![] };
        let agy_exe = agents::find_for("antigravity", &qp);
        let agy_fams = if agy_exe.is_some() { agy_families(&qp, agy_exe.clone()) } else { vec![] };
        // The suggesting model sees Antigravity's families with their efforts (Gemini first, as listed).
        let antigravity: Vec<ModelBrief> = agy_fams
            .iter()
            .map(|f| ModelBrief { id: f.id.clone(), name: f.name.clone(), description: String::new(), efforts: f.efforts.clone(), default_effort: None })
            .collect();
        let list_of = |agent: &str| match agent {
            "codex" => &codex,
            "antigravity" => &antigravity,
            _ => &claude,
        };
        let request = ts::request(&prompt, &attachments, &codex, &claude, &antigravity);

        // The planner, and the other agent's default planner (second opinion / stand-in).
        let make = |agent: &str, model: Option<String>, effort: Option<&str>| -> Option<Lead> {
            let list = list_of(agent);
            let model = model
                .filter(|m| list.iter().any(|x| &x.id == m))
                .or_else(|| ts::default_planner(agent, list.iter().map(|m| m.id.as_str())))?;
            Some(Lead { agent: agent.to_string(), effort: ts::planner_effort(&model, effort, list), model: Some(model) })
        };
        let exe_of = |agent: &str| match agent {
            "codex" => codex_exe.clone(),
            "antigravity" => agy_exe.clone(),
            _ => claude_exe.clone(),
        };
        let left_over = |agent: &str, min: f64| {
            let q = match agent {
                "codex" => codex_quota(&qp),
                "antigravity" => quota(&qp).antigravity,
                _ => claude_quota(&qp),
            };
            q.and_then(|q| q.five_hour.left).is_none_or(|l| l > min)
        };
        // Ayarlar: planner.switchBelowLeft (default 25).
        let switch_below = dawnrun_core::defaults::Settings::load(&qp).planner.switch_below_left;
        let p = planner.unwrap_or(Planner { agent: "claude".into(), model: None, effort: None });
        let main_agent = match p.agent.as_str() {
            "codex" => "codex",
            "antigravity" => "antigravity",
            _ => "claude",
        };
        let main = make(main_agent, p.model.clone(), p.effort.as_deref()).filter(|_| exe_of(main_agent).is_some());
        // Second opinion / stand-in: the next agent in the order Claude, Codex, Antigravity that is not the
        // planner's own, is installed, has a default planner and has more than 1 % of its 5-hour window left.
        let other = ["claude", "codex", "antigravity"]
            .into_iter()
            .filter(|a| *a != main_agent)
            .find_map(|a| make(a, None, Some("medium")).filter(|_| exe_of(a).is_some() && left_over(a, 1.0)));
        let main_ok = main.is_some() && left_over(main_agent, switch_below);
        let main_last = main.is_some() && left_over(main_agent, 1.0);
        let other_ok = other.is_some();
        // first round (asked at the same time), then what to try if every answer of it failed
        let (order, fallback): (Vec<Lead>, Option<Lead>) = match (main_ok, other_ok) {
            (true, true) if second => (vec![main.clone().expect("ok"), other.clone().expect("ok")], None),
            (true, true) => (vec![main.clone().expect("ok")], other.clone()),
            (true, false) => (vec![main.clone().expect("ok")], None),
            (false, true) => (vec![other.clone().expect("ok")], main.clone().filter(|_| main_last)),
            (false, false) if main_last => (vec![main.clone().expect("some")], None),
            (false, false) => return Err(t("err.suggest_no_agent")),
        };
        let timeout = std::time::Duration::from_secs(300);
        let ask = |by: &Lead| -> Result<TeamPick, String> {
            let model = by.model.clone().unwrap_or_default();
            let exe = exe_of(&by.agent).ok_or_else(|| t("err.agent_not_found"))?;
            let system = "You plan teams of AI coding agents. You know the listed models only from the given list. Reply with one JSON object only.";
            let reply = if by.agent == "claude" {
                agents::claude::ask(&Launcher::exe(exe), &model, by.effort.as_deref(), system, &request, timeout)
            } else if by.agent == "antigravity" {
                let (slug, _) = dawnrun_core::defaults::antigravity_slug(&agy_fams, &model, by.effort.as_deref());
                agents::antigravity::ask(&Launcher::exe(exe), Some(&slug), system, &request, timeout)
            } else {
                agents::codex::ask(&Launcher::exe(exe), &model, by.effort.as_deref(), &qp.data, &request, timeout)
            };
            let text = reply.map_err(|e| format!("{}: {e}", by.agent))?;
            ts::parse(&text, &codex, &claude, &antigravity)
                .map(|suggestion| TeamPick { suggestion, by: by.clone() })
                .map_err(|e| format!("{}: {e}", by.agent))
        };
        let results: Vec<Result<TeamPick, String>> = std::thread::scope(|s| {
            let hs: Vec<_> = order.iter().map(|b| s.spawn(|| ask(b))).collect();
            hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(t("err.crashed")))).collect()
        });
        let mut errors = Vec::new();
        let mut picks: Vec<TeamPick> = Vec::new();
        for r in results {
            match r {
                Ok(p) => picks.push(p),
                Err(e) => errors.push(e),
            }
        }
        if picks.is_empty() {
            if let Some(f) = &fallback {
                match ask(f) {
                    Ok(p) => picks.push(p),
                    Err(e) => errors.push(e),
                }
            }
        }
        if picks.is_empty() {
            return Err(tf("err.suggest_failed", &[("errors", &errors.join(" · "))]));
        }
        let primary = picks.remove(0);
        let alternative = picks.pop();
        let same = alternative.as_ref().is_some_and(|a| ts::same(&primary.suggestion, &a.suggestion));
        Ok(TeamAdvice { primary: Some(primary), alternative, same, errors })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The effort jobs and teammates run with when they do not name one (Ayarlar).
#[tauri::command]
fn default_effort(dir: String) -> Result<String, String> {
    Ok(dawnrun_core::defaults::default_effort(&queue(&dir)?))
}

#[tauri::command]
fn set_default_effort(dir: String, effort: String) -> Result<(), String> {
    if demo::enabled() {
        return Ok(());
    }
    dawnrun_core::defaults::set_default_effort(&queue(&dir)?, &effort).map_err(|e| e.to_string())
}

/// Every agent's status for the window.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct AgentStatuses {
    codex: dawnrun_core::agents::AgentStatus,
    claude: dawnrun_core::agents::AgentStatus,
    antigravity: dawnrun_core::agents::AgentStatus,
}

/// The last status check, with the program paths of the settings it was made for.
#[derive(Default)]
struct AgentStatusCache(std::sync::Mutex<Option<(std::time::Instant, [String; 3], AgentStatuses)>>);

const AGENT_STATUS_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// Installed / version / signed in for every agent. Free checks only (no prompt, no quota); the agents
/// are checked side by side. `recheck: false` answers from a result younger than 10 minutes.
#[tauri::command]
async fn agent_status(dir: String, recheck: bool, cache: tauri::State<'_, AgentStatusCache>) -> Result<AgentStatuses, String> {
    use dawnrun_core::agents::{self, locate::custom_path};
    use dawnrun_core::{defaults::Settings, queue::Agent};
    if demo::enabled() {
        return Ok(demo::agent_statuses());
    }
    let qp = queue(&dir)?;
    let settings = Settings::load(&qp);
    let cache_file = qp.agent_paths.clone();
    let key = Agent::ALL.map(|a| custom_path(a, &settings).to_string());
    if recheck {
        agents::discover::forget_misses();
    }
    if !recheck {
        if let Some((at, k, s)) = cache.0.lock().map_err(|e| e.to_string())?.as_ref() {
            if k == &key && at.elapsed() < AGENT_STATUS_TTL {
                return Ok(s.clone());
            }
        }
    }
    let statuses = tauri::async_runtime::spawn_blocking(move || {
        std::thread::scope(|s| {
            let codex = s.spawn(|| agents::agent_status(Agent::Codex, &settings, Some(&cache_file)));
            let antigravity = s.spawn(|| agents::agent_status(Agent::Antigravity, &settings, Some(&cache_file)));
            let claude = agents::agent_status(Agent::Claude, &settings, Some(&cache_file));
            AgentStatuses { codex: codex.join().unwrap_or_default(), claude, antigravity: antigravity.join().unwrap_or_default() }
        })
    })
    .await
    .map_err(|e| e.to_string())?;
    *cache.0.lock().map_err(|e| e.to_string())? = Some((std::time::Instant::now(), key, statuses.clone()));
    Ok(statuses)
}

/// What `agent_action_plan` tells the confirmation layer.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct ActionPlanInfo {
    /// False: nothing to run; `reason` says why ("notInstalled" | "appManaged" | "editorManaged").
    available: bool,
    reason: Option<String>,
    /// English fallback text for `reason`.
    reason_text: Option<String>,
    description: String,
    /// The command as shell text.
    command: String,
    /// Opens a terminal window (sign-in) instead of running in the background.
    visible_terminal: bool,
    admin: bool,
    /// Programs the command needs that are not on PATH (`npm`).
    missing: Vec<String>,
}

fn action_context(dir: &str, agent: dawnrun_core::queue::Agent) -> Result<dawnrun_core::agents::install::Context, String> {
    use dawnrun_core::{agents, defaults::Settings};
    let qp = queue(dir)?;
    let settings = Settings::load(&qp);
    let found = agents::locate_cached(agent, &settings, Some(&qp.agent_paths));
    Ok(agents::install::Context::from_located(found.as_ref()))
}

/// The command an install / update / sign-in would run, for the confirmation layer. Runs nothing.
#[tauri::command]
async fn agent_action_plan(dir: String, agent: dawnrun_core::queue::Agent, action: dawnrun_core::agents::install::Action) -> Result<ActionPlanInfo, String> {
    use dawnrun_core::agents::install::{self, Spawner};
    tauri::async_runtime::spawn_blocking(move || {
        // demo mode plans against an agent that is "installed" on PATH (nothing on this computer is looked at)
        let ctx = if demo::enabled() {
            use dawnrun_core::agents::locate::Source;
            let found = !matches!(action, install::Action::Install);
            install::Context { path: found.then(|| std::path::PathBuf::from(agent.key())), source: found.then_some(Source::Path) }
        } else {
            action_context(&dir, agent)?
        };
        Ok(match install::try_plan(agent, action, std::env::consts::OS, &ctx) {
            Ok(p) => ActionPlanInfo {
                available: true,
                reason: None,
                reason_text: None,
                missing: p.needs.iter().filter(|n| !install::SystemSpawner.has_program(n)).cloned().collect(),
                description: p.description,
                command: p.command_line,
                visible_terminal: p.visible_terminal,
                admin: p.admin,
            },
            Err(u) => ActionPlanInfo { available: false, reason: Some(u.key().into()), reason_text: Some(u.text().into()), description: String::new(), command: String::new(), visible_terminal: false, admin: false, missing: vec![] },
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

static ACTION_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Runs install / update / sign-in for an agent (the window asked the user first, with `agent_action_plan`).
/// Returns a run id at once; output arrives as `agent-action-progress` `{ id, line }` events and the end as
/// `agent-action-done` `{ id, ok, code, reason, message }`. Afterwards the agent status cache and the remembered
/// program paths are dropped, so the next `agent_status` finds the agent where it is now.
#[tauri::command]
async fn agent_action(app: tauri::AppHandle, dir: String, agent: dawnrun_core::queue::Agent, action: dawnrun_core::agents::install::Action) -> Result<u64, String> {
    use dawnrun_core::agents::install;
    use tauri::{Emitter, Manager};
    if demo::enabled() {
        return Err("demo mode".into());
    }
    let ctx = {
        let dir = dir.clone();
        tauri::async_runtime::spawn_blocking(move || action_context(&dir, agent)).await.map_err(|e| e.to_string())??
    };
    let cache_file = queue(&dir)?.agent_paths;
    let id = ACTION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::thread::spawn(move || {
        let outcome = install::run(agent, action, std::env::consts::OS, &ctx, &install::SystemSpawner, &mut |line| {
            let _ = app.emit("agent-action-progress", serde_json::json!({ "id": id, "line": line }));
        });
        install::forget_found(agent, Some(&cache_file));
        if let Some(c) = app.try_state::<AgentStatusCache>() {
            if let Ok(mut slot) = c.0.lock() {
                *slot = None;
            }
        }
        let _ = app.emit("agent-action-done", serde_json::json!({ "id": id, "ok": outcome.ok, "code": outcome.code, "reason": outcome.reason, "message": outcome.message }));
    });
    Ok(id)
}

/// The built-in capability profiles, for "Back to default" in Settings.
#[tauri::command]
fn capability_defaults() -> dawnrun_core::capabilities::Profiles {
    dawnrun_core::capabilities::Profiles::default()
}

/// All settings (Ayarlar), clamped; defaults for whatever the file does not say.
#[tauri::command]
fn settings(dir: String) -> Result<dawnrun_core::defaults::Settings, String> {
    use dawnrun_core::defaults::Settings;
    if demo::enabled() {
        return Ok(Settings::default());
    }
    Ok(Settings::load(&queue(&dir)?))
}

/// Saves the settings (merged into the file) and returns them clamped, as read back.
#[tauri::command]
fn save_settings(dir: String, settings: dawnrun_core::defaults::Settings) -> Result<dawnrun_core::defaults::Settings, String> {
    use dawnrun_core::defaults::Settings;
    if demo::enabled() {
        let mut s = settings;
        s.clamp();
        dawnrun_core::i18n::set_from_setting(&s.appearance.language);
        return Ok(s);
    }
    let qp = queue(&dir)?;
    Settings::save(&qp, &settings).map_err(|e| e.to_string())?;
    let saved = Settings::load(&qp);
    dawnrun_core::i18n::set_from_setting(&saved.appearance.language);
    Ok(saved)
}

/// An image pasted from the clipboard, saved as a file so it can become an attachment.
#[tauri::command]
fn save_pasted(dir: String, name: String, data: Vec<u8>) -> Result<String, String> {
    let qp = queue(&dir)?;
    let folder = qp.data.join("pasted");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let safe: String = name.chars().filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
    let path = folder.join(format!("{stamp}-{}", if safe.is_empty() { "image.png".into() } else { safe }));
    std::fs::write(&path, data).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}

/// Starts the system's own dictation for the focused text box:
/// Windows voice typing (Win+H) or macOS Dictation.
#[tauri::command]
fn dictate(app: tauri::AppHandle) -> Result<(), String> {
    let _ = &app;
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn keybd_event(vk: u8, scan: u8, flags: u32, extra: usize);
        }
        const VK_LWIN: u8 = 0x5B;
        const VK_H: u8 = 0x48;
        const KEYUP: u32 = 0x2;
        // SAFETY: plain synthetic key presses; no pointers are passed.
        unsafe {
            keybd_event(VK_LWIN, 0, 0, 0);
            keybd_event(VK_H, 0, 0, 0);
            keybd_event(VK_H, 0, KEYUP, 0);
            keybd_event(VK_LWIN, 0, KEYUP, 0);
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        // `startDictation:` travels the responder chain from the window's first responder. After a dialog
        // closes or the window regains focus, AppKit's first responder may no longer be the web view (the DOM
        // focus alone does not move it), so make the web view first responder before sending the action.
        use tauri::Manager;
        let window = app.get_webview_window("main").ok_or_else(|| t("err.no_dictation"))?;
        window
            .with_webview(|wv| {
                use objc2::runtime::{AnyObject, Bool};
                use objc2::{class, msg_send, sel};
                // SAFETY: with_webview runs on the main thread; the pointers are the live WKWebView and its NSWindow.
                unsafe {
                    let web = wv.inner() as *mut AnyObject;
                    let ns_window = wv.ns_window() as *mut AnyObject;
                    if !web.is_null() && !ns_window.is_null() {
                        // Only when the web view (or a view inside it) is not already first responder:
                        // resigning and re-taking it would end the text field's input session.
                        let fr: *mut AnyObject = msg_send![ns_window, firstResponder];
                        let inside = !fr.is_null()
                            && (fr == web || {
                                let is_view: Bool = msg_send![fr, respondsToSelector: sel!(isDescendantOf:)];
                                is_view.as_bool() && { let d: Bool = msg_send![fr, isDescendantOf: web]; d.as_bool() }
                            });
                        if !inside {
                            let _: Bool = msg_send![ns_window, makeFirstResponder: web];
                        }
                    }
                    let ns_app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
                    let none: *mut AnyObject = std::ptr::null_mut();
                    let _: Bool = msg_send![ns_app, sendAction: sel!(startDictation:), to: none, from: none];
                }
            })
        .map_err(|e| e.to_string())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    Err(t("err.no_dictation"))
}

/// Linux offline dictation state: the running microphone capture, if any.
#[derive(Default)]
struct DictationState {
    #[cfg(target_os = "linux")]
    recorder: std::sync::Mutex<Option<dawnrun_core::dictation::Recorder>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DictationInfo {
    /// "system" (Windows, macOS: the OS dictation) | "whisper" (Linux: offline Whisper)
    engine: &'static str,
    model: String,
    downloaded: bool,
    size_mb: u32,
}

/// The configured Whisper model (settings.dictation.model), "base" when unreadable.
#[cfg(target_os = "linux")]
fn dictation_size(dir: &str) -> dawnrun_core::dictation::ModelSize {
    use dawnrun_core::dictation::ModelSize;
    let model = if demo::enabled() {
        String::new()
    } else {
        queue(dir).map(|qp| dawnrun_core::defaults::Settings::load(&qp).dictation.model).unwrap_or_default()
    };
    ModelSize::parse(&model).unwrap_or(ModelSize::Base)
}

/// Which dictation the window should offer, and (on Linux) whether the Whisper model is on disk.
#[tauri::command]
fn dictation_info(dir: String) -> DictationInfo {
    #[cfg(target_os = "linux")]
    {
        let size = dictation_size(&dir);
        DictationInfo {
            engine: "whisper",
            model: if size == dawnrun_core::dictation::ModelSize::Small { "small" } else { "base" }.into(),
            downloaded: dawnrun_core::dictation::is_downloaded(size),
            size_mb: size.size_mb(),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        DictationInfo { engine: "system", model: "base".into(), downloaded: false, size_mb: 0 }
    }
}

/// Downloads the configured Whisper model, emitting `dictation-progress` `{ done, total }`.
#[tauri::command]
async fn dictation_download(app: tauri::AppHandle, dir: String) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        use tauri::Emitter;
        let size = dictation_size(&dir);
        tauri::async_runtime::spawn_blocking(move || {
            dawnrun_core::dictation::download(size, |done, total| {
                let _ = app.emit("dictation-progress", serde_json::json!({ "done": done, "total": total }));
            })
            .map(|_| ())
        })
        .await
        .map_err(|e| e.to_string())?
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (app, dir);
        Err(t("err.no_dictation"))
    }
}

/// Starts recording from the default microphone.
#[tauri::command]
fn dictation_start(state: tauri::State<'_, DictationState>) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let mut slot = state.recorder.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_some() {
            return Err(t("err.dictation_busy"));
        }
        *slot = Some(dawnrun_core::dictation::Recorder::start()?);
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = state;
        Err(t("err.no_dictation"))
    }
}

/// Stops recording and returns the transcribed text (empty when nothing was said).
#[tauri::command]
async fn dictation_stop(state: tauri::State<'_, DictationState>, dir: String) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        let recorder = state.recorder.lock().unwrap_or_else(|p| p.into_inner()).take().ok_or_else(|| t("err.dictation_idle"))?;
        let model = dawnrun_core::dictation::model_path(dictation_size(&dir));
        tauri::async_runtime::spawn_blocking(move || dawnrun_core::dictation::transcribe(&model, &recorder.stop()))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (state, dir);
        Err(t("err.no_dictation"))
    }
}

/// Drops a running recording without transcribing it.
#[tauri::command]
fn dictation_cancel(state: tauri::State<'_, DictationState>) {
    #[cfg(target_os = "linux")]
    drop(state.recorder.lock().unwrap_or_else(|p| p.into_inner()).take());
    #[cfg(not(target_os = "linux"))]
    let _ = state;
}

/// `dawnrun-app --report <id> [--dir <queue>]`: prints a job's run summary as JSON.
pub fn report_cli(args: &[String]) -> i32 {
    let mut dir = dawnrun_core::paths::default_queue_dir();
    let mut id = String::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dir" => if let Some(v) = it.next() { dir = PathBuf::from(v) },
            v => id = v.to_string(),
        }
    }
    let qp = QueuePaths::new(dir);
    apply_language(Some(qp.root.clone()));
    let Some(item) = manifest::read(&qp).items.into_iter().find(|i| i.id == id) else {
        eprintln!("{}", tf("cli.no_such_job", &[("id", &id)]));
        return 2;
    };
    let r = dawnrun_core::report::job_report(&qp, &item);
    println!("{}", dawnrun_core::report::one_line(&r));
    println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
    0
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PromptPreview {
    /// The prompt as the agent gets it (front matter removed), cut at [`PREVIEW_MAX`] characters.
    text: String,
    path: String,
    chars: usize,
    truncated: bool,
}

const PREVIEW_MAX: usize = 60_000;

/// The job's prompt for the panel's preview.
#[tauri::command]
fn prompt_preview(dir: String, id: String) -> Result<PromptPreview, String> {
    if demo::enabled() {
        let text = demo::prompt(&id);
        return Ok(PromptPreview { chars: text.chars().count(), text, path: String::new(), truncated: false });
    }
    let qp = queue(&dir)?;
    let m = manifest::read(&qp);
    let it = m.items.iter().find(|i| i.id == id).ok_or_else(|| t("err.job_not_in_queue"))?;
    let path = manifest::item_path(&qp, it).ok_or_else(|| t("err.prompt_file_not_found"))?;
    let meta = dawnrun_core::prompt_meta::read(&path).map_err(|e| e.to_string())?;
    let body = meta.prompt.trim();
    let chars = body.chars().count();
    Ok(PromptPreview {
        text: body.chars().take(PREVIEW_MAX).collect(),
        path: path.to_string_lossy().into_owned(),
        chars,
        truncated: chars > PREVIEW_MAX,
    })
}

/// Open the job's prompt file in the system's default app for its type (to edit it).
#[tauri::command]
fn open_prompt(dir: String, id: String) -> Result<(), String> {
    if demo::enabled() {
        return Err(t("demo.open_file"));
    }
    let qp = queue(&dir)?;
    let m = manifest::read(&qp);
    let it = m.items.iter().find(|i| i.id == id).ok_or_else(|| t("err.job_not_in_queue"))?;
    let path = manifest::item_path(&qp, it).ok_or_else(|| t("err.prompt_file_not_found"))?;
    #[cfg(target_os = "windows")]
    let mut cmd = std::process::Command::new("explorer");
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(&path).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Files dropped on a job (or picked in its panel) become its attachments.
#[tauri::command]
fn add_attachments(dir: String, id: String, paths: Vec<String>) -> Result<dawnrun_core::attachments::AddResult, String> {
    if demo::enabled() {
        return Err(t("demo.add_attachment"));
    }
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    dawnrun_core::attachments::add(&queue(&dir)?, &id, &paths).map_err(|e| e.to_string())
}

#[tauri::command]
fn remove_attachment(dir: String, id: String, name: String) -> Result<(), String> {
    if demo::enabled() {
        return Err(t("demo.remove_attachment"));
    }
    dawnrun_core::attachments::remove(&queue(&dir)?, &id, &name).map_err(|e| e.to_string())
}

#[tauri::command]
fn remove_item(dir: String, id: String) -> Result<bool, String> {
    let qp = queue(&dir)?;
    let orchestrator = job_folder(&qp, &id).ok().filter(|(it, _)| dawnrun_core::orchestrator::is_orchestrator(it));
    let removed = manifest::remove(&qp, &id).map_err(|e| e.to_string())?;
    // an orchestrator job leaves no worktrees or task branches behind (its result branch stays)
    if let Some((it, folder)) = orchestrator {
        dawnrun_core::orchestrator::cleanup_job(&it, &folder);
    }
    Ok(removed)
}

/// The orchestration state of a job (plan, waves, tasks, review, test); null before it has one.
#[tauri::command]
fn orchestra_state(dir: String, id: String) -> Result<Option<dawnrun_core::orchestrator::OrchestraState>, String> {
    if demo::enabled() {
        return Ok(demo::orchestra_state(&id));
    }
    Ok(dawnrun_core::orchestrator::read_state(&queue(&dir)?, &id))
}

/// Approves a job's plan, optionally with the user's edits (validated here; an invalid plan is an error).
#[tauri::command]
fn orchestra_approve(dir: String, id: String, plan: Option<dawnrun_core::orchestrator::plan::Plan>) -> Result<(), String> {
    if demo::enabled() {
        return plan.as_ref().map_or(Ok(()), dawnrun_core::orchestrator::plan::validate);
    }
    dawnrun_core::orchestrator::approve_plan(&queue(&dir)?, &id, plan)
}

/// Rejects a job's plan; the job ends as failed ("plan rejected") with the reason.
#[tauri::command]
fn orchestra_reject(dir: String, id: String, reason: Option<String>) -> Result<(), String> {
    if demo::enabled() {
        return Ok(());
    }
    dawnrun_core::orchestrator::reject_plan(&queue(&dir)?, &id, reason.as_deref())
}

/// What a new orchestrator job would run: the lead and every worker line, with a substitute for a pick
/// that cannot be used now. Reads the last agent check (no new one) and the quota files; calls no agent.
#[tauri::command]
fn orchestra_preview(dir: String, orchestra: dawnrun_core::orchestrator::Orchestra, cache: tauri::State<'_, AgentStatusCache>) -> Result<dawnrun_core::orchestrator::Preview, String> {
    use dawnrun_core::capabilities::{Availability, ModelLists};
    use dawnrun_core::{defaults::Settings, queue::Agent};
    let qp = queue(&dir)?;
    let statuses = if demo::enabled() { Some(demo::agent_statuses()) } else { cache.0.lock().map_err(|e| e.to_string())?.as_ref().map(|(_, _, s)| s.clone()) };
    let ready: Vec<(Agent, bool)> = statuses
        .map(|s| {
            [(Agent::Codex, s.codex), (Agent::Claude, s.claude), (Agent::Antigravity, s.antigravity)]
                .into_iter()
                .map(|(a, st)| (a, st.installed && !st.custom_path_invalid && st.signed_in != Some(false) && st.plan_ok != Some(false)))
                .collect()
        })
        .unwrap_or_default();
    let (av, profiles) = if demo::enabled() {
        (Availability::from_data(&Settings::default(), &ready, &[], chrono::Local::now()), dawnrun_core::capabilities::Profiles::default())
    } else {
        (Availability::load(&qp, &ready), Settings::load(&qp).capabilities)
    };
    Ok(dawnrun_core::orchestrator::preview(&orchestra, &av, &ModelLists::load(&qp), &profiles))
}

/// Model lists for the job panel (Codex live, Claude aliases, Antigravity families). Runs off the UI thread.
#[tauri::command]
async fn models(dir: String, force: bool) -> Result<models::ModelLists, String> {
    let qp = queue(&dir)?;
    tauri::async_runtime::spawn_blocking(move || {
        let claude_cache = qp.data.join("models-claude.json");
        let (claude, claude_source) = models::claude_models(&claude_cache, force, || dawnrun_core::agents::find_for("claude", &qp));
        let (codex, codex_source) = models::codex_models(&qp.models, force, || dawnrun_core::agents::find_for("codex", &qp));
        let (antigravity, antigravity_source) =
            models::antigravity_models(&qp.models_antigravity, force, || dawnrun_core::agents::find_for("antigravity", &qp));
        models::ModelLists { codex, claude, antigravity, codex_source, claude_source, antigravity_source }
    })
    .await
    .map_err(|e| e.to_string())
}

/// Change a job's agent / model / effort / cwd. A missing field is left alone, null clears it.
#[tauri::command]
fn set_fields(dir: String, id: String, patch: manifest::ItemPatch) -> Result<(), String> {
    if demo::enabled() {
        return Ok(());
    }
    manifest::set_fields(&queue(&dir)?, &id, patch).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.exists() {
        std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let program = "xdg-open";
    std::process::Command::new(program).arg(&p).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Start the queue engine as a separate, windowless process (this same program with `--run-queue`),
/// so closing the window does not stop the queue.
#[tauri::command]
fn start_queue(dir: String, parallel: usize, agent: Option<String>, ids: Vec<String>) -> Result<(), String> {
    if demo::enabled() {
        return Err(t("demo.start"));
    }
    let qp = queue(&dir)?;
    if dawnrun_core::queue::engine_running(&qp) {
        return Err(t("queue.already_running"));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["--run-queue", "--dir", &dir, "--parallel", &parallel.clamp(1, 5).to_string()]);
    if let Some(a) = agent.filter(|a| dawnrun_core::queue::Agent::parse(a).is_some()) {
        cmd.args(["--agent", &a]);
    }
    if !ids.is_empty() {
        cmd.args(["--ids", &ids.join(",")]);
    }
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW: survives the window, no console.
        cmd.creation_flags(0x0000_0008 | 0x0000_0200 | 0x0800_0000);
    }
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// "Bitince durdur" (now = false) or "Hemen durdur" (now = true).
#[tauri::command]
fn stop_queue(dir: String, now: bool) -> Result<(), String> {
    if demo::enabled() {
        return Ok(());
    }
    dawnrun_core::queue::request_stop(&queue(&dir)?, now).map_err(|e| e.to_string())
}

/// Windowless engine entry (see main.rs). Returns the process exit code.
pub fn run_queue_cli(args: &[String]) -> i32 {
    use dawnrun_core::queue::{run_engine, AgentFilter, EngineOptions};
    let mut dir = dawnrun_core::paths::default_queue_dir();
    let mut opts = EngineOptions::default();
    let mut parallel_flag = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dir" => if let Some(v) = it.next() { dir = PathBuf::from(v) },
            "--parallel" => if let Some(v) = it.next() { opts.parallel = v.parse().unwrap_or(1).clamp(1, 5); parallel_flag = true },
            "--agent" => {
                opts.agent = match it.next().map(String::as_str) {
                    Some("codex") => AgentFilter::Codex,
                    Some("claude") => AgentFilter::Claude,
                    Some("antigravity") | Some("agy") => AgentFilter::Antigravity,
                    _ => AgentFilter::All,
                }
            }
            "--ids" => if let Some(v) = it.next() { opts.ids = v.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect() },
            _ => {}
        }
    }
    let qp = QueuePaths::new(dir);
    if qp.init().is_err() {
        return 2;
    }
    apply_language(Some(qp.root.clone()));
    // Ayarlar: general.keepAwake and (unless --parallel is given) general.parallel.
    let general = dawnrun_core::defaults::Settings::load(&qp).general;
    opts.keep_awake = general.keep_awake;
    if !parallel_flag {
        opts.parallel = general.parallel;
    }
    opts.quota = Box::new(dawnrun_core::queue::LiveQuota::new(qp.clone()));
    // Team jobs get this same program as their MCP server.
    opts.mcp = std::env::current_exe().ok().map(|exe| dawnrun_core::agents::Launcher { program: exe, pre_args: vec!["--mcp".into()], env: vec![] });
    match run_engine(&qp, opts) {
        Ok(_) => 0,
        Err(_) => 1,
    }
}

/// Team MCP server entry (see main.rs): serves stdio until the agent closes it.
pub fn mcp_cli(args: &[String]) -> i32 {
    let (mut dir, mut job) = (dawnrun_core::paths::default_queue_dir(), String::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dir" => if let Some(v) = it.next() { dir = PathBuf::from(v) },
            "--job" => if let Some(v) = it.next() { job = v.clone() },
            _ => {}
        }
    }
    apply_language(Some(dir.clone()));
    let ctx = match dawnrun_core::team::Context::from_queue(QueuePaths::new(dir), &job) {
        Ok(c) => std::sync::Arc::new(c),
        Err(e) => {
            eprintln!("dawnrun --mcp: {e}");
            return 2;
        }
    };
    let out: std::sync::Arc<std::sync::Mutex<dyn std::io::Write + Send>> = std::sync::Arc::new(std::sync::Mutex::new(std::io::stdout()));
    dawnrun_core::team::serve(ctx, std::io::stdin().lock(), out);
    0
}

/// Team templates (saved teams that can be put on any job).
#[tauri::command]
fn team_templates(dir: String) -> Result<Vec<dawnrun_core::team::Template>, String> {
    if demo::enabled() {
        return Ok(demo::templates());
    }
    Ok(dawnrun_core::team::templates(&queue(&dir)?))
}

#[tauri::command]
fn save_team_template(dir: String, name: String, roles: Vec<dawnrun_core::team::Role>) -> Result<Vec<dawnrun_core::team::Template>, String> {
    if demo::enabled() {
        return Err(t("demo.save_template"));
    }
    dawnrun_core::team::save_template(&queue(&dir)?, &name, roles).map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_team_template(dir: String, name: String) -> Result<Vec<dawnrun_core::team::Template>, String> {
    if demo::enabled() {
        return Err(t("demo.delete_template"));
    }
    dawnrun_core::team::delete_template(&queue(&dir)?, &name).map_err(|e| e.to_string())
}

/// Claude Code statusLine entry (see main.rs). Always exits 0: a failing command blanks the status line.
pub fn statusline_cli(args: &[String]) -> i32 {
    use dawnrun_core::agents::{claude, write_json_atomic};
    use std::io::{Read, Write};
    let mut dir = dawnrun_core::paths::default_queue_dir();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--dir" {
            if let Some(v) = it.next() {
                dir = PathBuf::from(v);
            }
        }
    }
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    let input: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).unwrap_or(Value::Null);
    apply_language(Some(dir.clone()));
    let limits = claude::limits_from_statusline(&input);
    if let Some(l) = &limits {
        let qp = QueuePaths::new(dir);
        // Only into an existing queue: the status line runs in every Claude session, Dawnrun or not.
        if qp.root.is_dir() && std::fs::create_dir_all(&qp.data).is_ok() {
            let _ = write_json_atomic(&qp.claude_limits, l);
        }
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", claude::statusline_text(&input, limits.as_ref()));
    0
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    apply_language(None);
    let builder = tauri::Builder::default()
        .manage(DictationState::default())
        .manage(AgentStatusCache::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init());
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init());
    builder
        .invoke_handler(tauri::generate_handler![ui_language, forced_theme, demo_open, default_dir, snapshot, add_files, reorder, retry_item, job_report, create_job, read_prompt_file, save_prompt, append_prompt, translate_text, suggest_team, default_effort, set_default_effort, settings, save_settings, save_pasted, clear_events, dictate, dictation_info, dictation_download, dictation_start, dictation_stop, dictation_cancel, prompt_preview, open_prompt, add_attachments, remove_attachment, team_templates, save_team_template, delete_team_template, remove_item, orchestra_state, orchestra_approve, orchestra_reject, orchestra_preview, open_folder, job_snapshots, snapshot_changes, export_snapshot, restore_snapshot, models, agent_status, agent_action_plan, agent_action, capability_defaults, set_fields, refresh_quota, start_queue, stop_queue])
        .run(tauri::generate_context!())
        .expect("error while running Dawnrun");
}

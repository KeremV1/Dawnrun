//! Queue manifest (`.data/queue.json`).
//!
//! Every writer goes through [`update`]: cross-process exclusive file lock, read, change, atomic replace.

use crate::error::Error;
use crate::paths::QueuePaths;
use crate::prompt_meta::{self, PromptMeta};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use std::fs::{File, OpenOptions, TryLockError};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    #[default]
    Waiting,
    Running,
    Done,
    Failed,
}

impl<'de> Deserialize<'de> for State {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = Option::<String>::deserialize(d)?.unwrap_or_default();
        Ok(match s.trim().to_lowercase().as_str() {
            "running" => State::Running,
            "done" => State::Done,
            "failed" => State::Failed,
            _ => State::Waiting,
        })
    }
}

/// `null` (as older manifests store missing values) becomes the default.
fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Item {
    pub id: String,
    pub file: String,
    pub title: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cwd: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub state: State,
    pub thread: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub runs: u32,
    #[serde(deserialize_with = "null_default")]
    pub fails: u32,
    pub added: Option<String>,
    pub started: Option<String>,
    pub ended: Option<String>,
    pub result: Option<String>,
    /// Absolute paths, or names inside the job's attachment folder.
    #[serde(deserialize_with = "null_default")]
    pub attachments: Vec<String>,
    /// Teammates this job's agent can delegate to (None = works alone).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team: Option<crate::team::Team>,
    /// "codex" | "claude": the agent this job was handed over from when that agent's quota ran low.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handed_from: Option<String>,
    /// Settings of an `agent: orchestrator` job (an invalid block reads as not set).
    #[serde(default, deserialize_with = "crate::orchestrator::lenient", skip_serializing_if = "Option::is_none")]
    pub orchestra: Option<crate::orchestrator::Orchestra>,
}

impl Default for Item {
    fn default() -> Self {
        Item {
            id: String::new(),
            file: String::new(),
            title: String::new(),
            agent: None,
            model: None,
            effort: None,
            cwd: None,
            state: State::Waiting,
            thread: None,
            runs: 0,
            fails: 0,
            added: None,
            started: None,
            ended: None,
            result: None,
            attachments: Vec::new(),
            team: None,
            handed_from: None,
            orchestra: None,
        }
    }
}

impl Item {
    /// A new waiting item seeded from the prompt's metadata (`New-ManifestItem`).
    pub fn new(file: &str, meta: &PromptMeta) -> Item {
        Item {
            id: new_id(),
            file: file.to_string(),
            title: meta.title.clone(),
            agent: meta.agent.clone(),
            model: meta.model.clone(),
            effort: meta.effort.clone(),
            cwd: meta.cwd.clone(),
            added: Some(now_string()),
            orchestra: meta.orchestra.as_deref().and_then(|j| crate::orchestrator::Orchestra::from_json(j).ok()),
            ..Item::default()
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Manifest {
    pub version: u32,
    pub items: Vec<Item>,
}

impl Default for Manifest {
    fn default() -> Self {
        Manifest { version: 1, items: Vec::new() }
    }
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AddResult {
    pub added: Vec<String>,
    pub skipped: Vec<String>,
}

/// Fields the window may change on a job that is not running. `Some(None)` clears a value.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
pub struct ItemPatch {
    #[serde(default, deserialize_with = "double_option")]
    pub agent: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub model: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub effort: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub cwd: Option<Option<String>>,
    #[serde(default)]
    pub attachments: Option<Vec<String>>,
    /// `null` or no usable role = the job works alone again.
    #[serde(default, deserialize_with = "double_option")]
    pub team: Option<Option<crate::team::Team>>,
    /// Settings of an orchestrator job; `null` clears them. An invalid block is an error.
    #[serde(default, deserialize_with = "double_option")]
    pub orchestra: Option<Option<crate::orchestrator::Orchestra>>,
}

/// Distinguishes a missing field (`None`) from an explicit `null` (`Some(None)`).
fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

// ---------------------------------------------------------------- ids and time

pub fn now_string() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(nanos);
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    h.write_u32(std::process::id());
    format!("{:08x}", h.finish() & 0xffff_ffff)
}

// ---------------------------------------------------------------- read / write

/// Missing or corrupt manifest gives an empty one; items without an id are dropped.
pub fn read(qp: &QueuePaths) -> Manifest {
    let Ok(bytes) = std::fs::read(&qp.manifest) else {
        return Manifest::default();
    };
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return Manifest::default();
    };
    let raw_items = match v.get("items") {
        Some(serde_json::Value::Array(a)) => a.clone(),
        // Older manifests may hold a single-element array as a bare object.
        Some(o @ serde_json::Value::Object(_)) => vec![o.clone()],
        _ => Vec::new(),
    };
    let items = raw_items
        .into_iter()
        .filter_map(|x| serde_json::from_value::<Item>(x).ok())
        .filter(|it| !it.id.is_empty())
        .collect();
    Manifest { version: 1, items }
}

fn save(qp: &QueuePaths, m: &Manifest) -> Result<(), Error> {
    let json = serde_json::to_string_pretty(m)?;
    let mut tmp = qp.manifest.clone().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, json.as_bytes())?;
    std::fs::rename(&tmp, &qp.manifest)?;
    Ok(())
}

fn lock_path(qp: &QueuePaths) -> PathBuf {
    qp.data.join("queue.lock")
}

fn acquire_lock(qp: &QueuePaths) -> Result<File, Error> {
    std::fs::create_dir_all(&qp.data)?;
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(qp))?;
    let start = Instant::now();
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(TryLockError::WouldBlock) => {
                if start.elapsed() > Duration::from_secs(10) {
                    return Err(Error::LockTimeout);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(TryLockError::Error(e)) => return Err(Error::Io(e)),
        }
    }
}

/// Read, change, atomic write, under an exclusive cross-process lock.
/// The manifest is written even if `f` changed nothing.
pub fn update<R>(qp: &QueuePaths, f: impl FnOnce(&mut Manifest) -> R) -> Result<R, Error> {
    let lock = acquire_lock(qp)?;
    let result = (|| {
        let mut m = read(qp);
        let r = f(&mut m);
        save(qp, &m)?;
        Ok(r)
    })();
    let _ = lock.unlock();
    result
}

// ---------------------------------------------------------------- files

fn same_dir(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// A file name that is free in every queue folder: `notes.md` becomes `notes (2).md`.
fn unique_name(dirs: &[&Path], name: &str) -> String {
    let p = Path::new(name);
    let base = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut cand = name.to_string();
    let mut n = 2;
    while dirs.iter().any(|d| d.join(&cand).exists()) {
        cand = format!("{base} ({n}){ext}");
        n += 1;
    }
    cand
}

pub fn item_path(qp: &QueuePaths, item: &Item) -> Option<PathBuf> {
    [&qp.wait, &qp.run, &qp.done]
        .into_iter()
        .map(|d| d.join(&item.file))
        .find(|p| p.exists())
}

/// Moves the job's file to another queue folder and updates `item.file` if it had to be renamed.
pub fn move_item_file(qp: &QueuePaths, item: &mut Item, target_dir: &Path) -> std::io::Result<()> {
    let Some(src) = item_path(qp, item) else { return Ok(()) };
    if src.parent().is_some_and(|p| same_dir(p, target_dir)) {
        return Ok(());
    }
    let mut name = item.file.clone();
    if target_dir.join(&name).exists() {
        name = unique_name(&[target_dir], &name);
    }
    let dest = target_dir.join(&name);
    if std::fs::rename(&src, &dest).is_err() {
        std::fs::copy(&src, &dest)?;
        std::fs::remove_file(&src)?;
    }
    item.file = name;
    Ok(())
}

/// Jobs without a cwd get their own folder under `Projects`.
pub fn work_dir(qp: &QueuePaths, item: &Item) -> PathBuf {
    if let Some(c) = item.cwd.as_deref().filter(|c| !c.is_empty()) {
        return PathBuf::from(c);
    }
    let cleaned: String = item
        .title
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let mut slug = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if slug.chars().count() > 48 {
        slug = slug.chars().take(48).collect::<String>().trim().to_string();
    }
    if slug.is_empty() {
        slug = item.id.clone();
    }
    qp.work.join(slug)
}

// ---------------------------------------------------------------- operations

/// Copies prompt files into the waiting folder and appends them to the manifest.
pub fn add_files(qp: &QueuePaths, paths: &[PathBuf]) -> Result<AddResult, Error> {
    let dirs = [qp.wait.as_path(), qp.run.as_path(), qp.done.as_path()];
    update(qp, |m| -> Result<AddResult, Error> {
        let mut res = AddResult::default();
        for src in paths {
            let leaf = src
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !src.is_file() || !prompt_meta::is_prompt_file(src) {
                res.skipped.push(leaf);
                continue;
            }
            if src
                .parent()
                .is_some_and(|p| dirs.iter().any(|d| same_dir(p, d)))
            {
                res.skipped.push(leaf);
                continue;
            }
            let name = unique_name(&dirs, &leaf);
            let dest = qp.wait.join(&name);
            std::fs::copy(src, &dest)?;
            let meta = prompt_meta::read(&dest)?;
            m.items.push(Item::new(&name, &meta));
            res.added.push(name);
        }
        Ok(res)
    })?
}

/// Folders and manifest agree again: files dropped into the folders by hand join the queue,
/// jobs whose file is gone leave it.
pub fn sync(qp: &QueuePaths) -> Result<(), Error> {
    update(qp, |m| -> Result<(), Error> {
        let mut known: HashSet<String> = m.items.iter().map(|i| i.file.to_lowercase()).collect();
        for dir in [&qp.run, &qp.wait] {
            let Ok(rd) = std::fs::read_dir(dir) else { continue };
            let mut names: Vec<String> = rd
                .flatten()
                .filter(|e| e.path().is_file() && prompt_meta::is_prompt_file(&e.path()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !known.contains(&n.to_lowercase()))
                .collect();
            names.sort_by_key(|n| n.to_lowercase());
            for n in names {
                let meta = prompt_meta::read(&dir.join(&n))?;
                known.insert(n.to_lowercase());
                m.items.push(Item::new(&n, &meta));
            }
        }
        m.items.retain(|it| item_path(qp, it).is_some());
        Ok(())
    })?
}

/// Moves an item to `new_index` (clamped).
pub fn reorder(qp: &QueuePaths, id: &str, new_index: usize) -> Result<(), Error> {
    update(qp, |m| {
        let Some(pos) = m.items.iter().position(|i| i.id == id) else {
            return Err(Error::NotFound(id.to_string()));
        };
        let it = m.items.remove(pos);
        let idx = new_index.min(m.items.len());
        m.items.insert(idx, it);
        Ok(())
    })?
}

/// Puts a failed job back in the queue: waiting, failure count and last message cleared, file back in
/// `Waiting`. It resumes its conversation unless `fresh`, which forgets the conversation so the
/// job starts over with the (possibly edited) prompt. Only failed jobs can be retried.
pub fn retry(qp: &QueuePaths, id: &str, fresh: bool) -> Result<(), Error> {
    update(qp, |m| {
        let Some(it) = m.items.iter_mut().find(|i| i.id == id) else {
            return Err(Error::NotFound(id.to_string()));
        };
        if it.state != State::Failed {
            return Err(Error::Busy(crate::i18n::tf("error.job_not_failed", &[("id", id)])));
        }
        move_item_file(qp, it, &qp.wait)?;
        it.state = State::Waiting;
        it.fails = 0;
        it.result = None;
        it.ended = None;
        if fresh {
            it.thread = None;
        }
        Ok(())
    })?
}

/// Removes a waiting or failed job (queued copy and manifest entry). A running job is refused;
/// a finished one is left alone (`Ok(false)`).
pub fn remove(qp: &QueuePaths, id: &str) -> Result<bool, Error> {
    update(qp, |m| {
        let Some(pos) = m.items.iter().position(|i| i.id == id) else {
            return Err(Error::NotFound(id.to_string()));
        };
        match m.items[pos].state {
            State::Running => Err(Error::Busy(crate::i18n::tf("error.job_running", &[("id", id)]))),
            // A finished job only leaves the list: its file stays in "Done", its logs and
            // attachments stay too (the run summary reads them).
            State::Done => {
                m.items.remove(pos);
                Ok(true)
            }
            State::Waiting | State::Failed => {
                if let Some(p) = item_path(qp, &m.items[pos]) {
                    std::fs::remove_file(p)?;
                }
                crate::attachments::forget(qp, id);
                m.items.remove(pos);
                Ok(true)
            }
        }
    })?
}

/// A job written in the window ("＋ İş oluştur").
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct NewJob {
    pub title: String,
    pub prompt: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cwd: Option<String>,
    pub team: Option<crate::team::Team>,
    pub orchestra: Option<crate::orchestrator::Orchestra>,
}

fn file_safe(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { ' ' } else { c })
        .collect();
    let mut s = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 60 {
        s = s.chars().take(60).collect::<String>().trim().to_string();
    }
    let s = s.trim_end_matches('.').to_string();
    if s.is_empty() { crate::i18n::t("job.default_title") } else { s }
}

/// Front matter value on one line, quoted when needed.
fn fm_value(v: &str) -> String {
    let one = v.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.contains(':') || one.contains('#') || one.starts_with(['"', '\'', '-', '[', '{']) {
        format!("\"{}\"", one.replace('"', "'"))
    } else {
        one
    }
}

/// Writes the job as a Markdown prompt (settings in front matter) into the wait folder and queues it.
/// Returns the new job's id.
pub fn create(qp: &QueuePaths, job: &NewJob) -> Result<String, Error> {
    let prompt = job.prompt.trim();
    if prompt.is_empty() {
        return Err(Error::Busy(crate::i18n::t("job.prompt_empty")));
    }
    let title = job.title.trim();
    let default_title = crate::i18n::t("job.default_title");
    let title = if title.is_empty() {
        prompt.lines().find(|l| !l.trim().is_empty()).unwrap_or(&default_title).trim_start_matches('#').trim().chars().take(60).collect::<String>()
    } else {
        title.to_string()
    };
    let mut text = String::from("---\n");
    text.push_str(&format!("title: {}\n", fm_value(&title)));
    for (k, v) in [("agent", &job.agent), ("model", &job.model), ("effort", &job.effort), ("cwd", &job.cwd)] {
        if let Some(v) = v.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            text.push_str(&format!("{k}: {}\n", fm_value(v)));
        }
    }
    text.push_str("---\n\n");
    text.push_str(prompt);
    text.push('\n');
    let dirs = [qp.wait.as_path(), qp.run.as_path(), qp.done.as_path()];
    update(qp, |m| -> Result<String, Error> {
        let name = unique_name(&dirs, &format!("{}.md", file_safe(&title)));
        let dest = qp.wait.join(&name);
        std::fs::write(&dest, text.as_bytes())?;
        let meta = prompt_meta::read(&dest)?;
        let mut it = Item::new(&name, &meta);
        it.team = job.team.clone().filter(|t| !t.usable().is_empty());
        if crate::orchestrator::is_orchestrator(&it) {
            it.orchestra = Some(job.orchestra.clone().unwrap_or_default());
        }
        let id = it.id.clone();
        m.items.push(it);
        Ok(id)
    })?
}

/// Replaces the prompt text of a waiting or failed job, keeping the file's front matter.
/// Only Markdown and text prompts can be edited this way.
pub fn save_prompt(qp: &QueuePaths, id: &str, prompt: &str) -> Result<(), Error> {
    let (it, path, old, front) = editable_prompt(qp, id)?;
    backup_prompt(qp, &it, &path, &old)?;
    write_prompt(&path, &front, prompt)
}

/// Appends a block (e.g. translated extra instructions) below a waiting or failed job's prompt.
pub fn append_prompt(qp: &QueuePaths, id: &str, block: &str) -> Result<(), Error> {
    let (it, path, old, front) = editable_prompt(qp, id)?;
    backup_prompt(qp, &it, &path, &old)?;
    let body = &old[front.len()..];
    write_prompt(&path, &front, &crate::translate::append(body, block))
}

/// Where the first saved copy of a job's prompt is kept: `.data/backup/<id>-<file name>`.
pub fn prompt_backup_path(qp: &QueuePaths, it: &Item) -> PathBuf {
    let name = Path::new(&it.file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "prompt.md".into());
    qp.data.join("backup").join(format!("{}-{name}", it.id))
}

/// Before the first change, the prompt file as it was is copied aside (later changes keep that copy).
fn backup_prompt(qp: &QueuePaths, it: &Item, path: &Path, old: &str) -> Result<(), Error> {
    let b = prompt_backup_path(qp, it);
    if !b.exists() {
        if let Some(dir) = b.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if std::fs::copy(path, &b).is_err() {
            std::fs::write(&b, old.as_bytes())?;
        }
    }
    Ok(())
}

/// The job, its prompt file, the file's text (BOM removed) and its front matter ("" when none).
fn editable_prompt(qp: &QueuePaths, id: &str) -> Result<(Item, PathBuf, String, String), Error> {
    let m = read(qp);
    let it = m.items.iter().find(|i| i.id == id).ok_or_else(|| Error::NotFound(id.to_string()))?;
    if !matches!(it.state, State::Waiting | State::Failed) {
        return Err(Error::Busy(crate::i18n::tf("error.job_not_waiting", &[("id", id)])));
    }
    let path = item_path(qp, it).ok_or_else(|| Error::NotFound(it.file.clone()))?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if !matches!(ext.as_str(), "md" | "markdown" | "txt") {
        return Err(Error::Busy(crate::i18n::t("error.prompt_text_only")));
    }
    let old = String::from_utf8_lossy(&std::fs::read(&path)?).into_owned();
    let old = old.strip_prefix('\u{FEFF}').unwrap_or(&old).to_string();
    let front = regex::Regex::new(r"(?s)^---\r?\n.*?\r?\n---\r?\n?")
        .expect("static regex")
        .find(&old)
        .map(|m| m.as_str().to_string())
        .unwrap_or_default();
    Ok((it.clone(), path, old, front))
}

fn write_prompt(path: &Path, front: &str, prompt: &str) -> Result<(), Error> {
    let mut text = front.to_string();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(prompt.trim());
    text.push('\n');
    std::fs::write(path, text.as_bytes())?;
    Ok(())
}

pub fn set_fields(qp: &QueuePaths, id: &str, patch: ItemPatch) -> Result<(), Error> {
    update(qp, |m| {
        let Some(it) = m.items.iter_mut().find(|i| i.id == id) else {
            return Err(Error::NotFound(id.to_string()));
        };
        if it.state == State::Running {
            return Err(Error::Busy(crate::i18n::tf("error.job_running", &[("id", id)])));
        }
        if let Some(v) = patch.agent {
            it.agent = v;
        }
        if let Some(v) = patch.model {
            it.model = v;
        }
        if let Some(v) = patch.effort {
            it.effort = v;
        }
        if let Some(v) = patch.cwd {
            it.cwd = v;
        }
        if let Some(v) = patch.attachments {
            it.attachments = v;
        }
        if let Some(v) = patch.team {
            it.team = v.filter(|t| !t.usable().is_empty());
        }
        if let Some(v) = patch.orchestra {
            it.orchestra = v;
        }
        Ok(())
    })?
}

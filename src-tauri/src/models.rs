//! Model lists for the job panel — all live, all free (no model turn, no quota):
//! - Codex: `codex app-server` → `model/list`; cached in `.data/models.json`.
//! - Claude: `claude -p --input-format stream-json` → control request `initialize` → `models`
//!   (the list the SDK's `supportedModels()` returns); cached in `.data/models-claude.json`.
//! - Antigravity: `agy models` (one slug per model and effort), grouped into families
//!   (`gemini-4-neon` with its efforts); cached in `.data/models-antigravity.json`.
//!
//! New models appear on their own once the CLI knows them.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub efforts: Vec<String>,
    #[serde(default)]
    pub default_effort: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    /// Antigravity only: the quota pool the model draws from, "gemini" | "thirdParty" (Claude and GPT models).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ModelLists {
    pub codex: Vec<ModelInfo>,
    pub claude: Vec<ModelInfo>,
    pub antigravity: Vec<ModelInfo>,
    /// "live" | "cache" | "none"
    pub codex_source: String,
    pub claude_source: String,
    pub antigravity_source: String,
}

#[derive(Deserialize)]
struct CacheFile {
    models: Vec<ModelInfo>,
    /// Format of the cached names; an older cache is refreshed instead of trusted (offline it still serves).
    #[serde(default)]
    v: u32,
}
const CACHE_V: u32 = 2;

/// Cached list, refreshed live when older than 6 hours (or `force`); a failed refresh falls back to the cache.
fn cached_list(cache: &Path, agent: &str, force: bool, fetch: impl FnOnce() -> Option<Vec<ModelInfo>>) -> (Vec<ModelInfo>, String) {
    let age = std::fs::metadata(cache).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
    let read = || -> Option<CacheFile> {
        let text = std::fs::read_to_string(cache).ok()?;
        serde_json::from_str::<CacheFile>(text.trim_start_matches('\u{feff}')).ok()
    };
    let cached = || read().map(|c| c.models);
    let current = read().is_some_and(|c| c.v >= CACHE_V);
    if age.is_some_and(|a| a < Duration::from_secs(6 * 3600)) && !force && current {
        if let Some(m) = cached() {
            return (m, "cache".into());
        }
    }
    if let Some(live) = fetch() {
        let body = json!({ "agent": agent, "fetched": unix_now(), "v": CACHE_V, "models": live });
        let tmp = cache.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_string_pretty(&body).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, cache);
        }
        return (live, "live".into());
    }
    match cached() {
        Some(m) => (m, "cache".into()),
        None => (vec![], "none".into()),
    }
}

fn fetch_claude(exe: &Path) -> Option<Vec<ModelInfo>> {
    let mut cmd = Command::new(exe);
    cmd.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--no-session-persistence", "--strict-mcp-config"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let _ = writeln!(stdin, "{}", json!({"type": "control_request", "request_id": "dawnrun-models", "request": {"subtype": "initialize"}}));
    let deadline = SystemTime::now() + Duration::from_secs(40);
    let mut out = None;
    while let Ok(msg) = rx.recv_timeout(deadline.duration_since(SystemTime::now()).unwrap_or_default()) {
        if msg.get("type").and_then(Value::as_str) != Some("control_response") {
            continue;
        }
        let resp = msg.get("response").map(|r| r.get("response").unwrap_or(r));
        let Some(list) = resp.and_then(|r| r.get("models")).and_then(Value::as_array) else { break };
        // "default" is not a model of its own: it marks which model the account uses by default.
        let default_resolved = list
            .iter()
            .find(|m| m.get("value").and_then(Value::as_str) == Some("default"))
            .and_then(|m| m.get("resolvedModel"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut models: Vec<ModelInfo> = list
            .iter()
            .filter(|m| m.get("value").and_then(Value::as_str) != Some("default"))
            .filter_map(|m| {
                let id = m.get("value")?.as_str()?.to_string();
                let resolved = m.get("resolvedModel").and_then(Value::as_str).unwrap_or(&id).to_string();
                Some(ModelInfo {
                    name: claude_name(m.get("displayName").and_then(Value::as_str).unwrap_or(&id), &resolved),
                    description: m.get("description").and_then(Value::as_str).unwrap_or_default().to_string(),
                    efforts: m
                        .get("supportedEffortLevels")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(|e| e.as_str().map(str::to_string)).collect())
                        .unwrap_or_default(),
                    default_effort: None,
                    is_default: default_resolved.as_deref() == Some(resolved.as_str()),
                    group: None,
                    id,
                })
            })
            .collect();
        // Only the first model resolving to the default (the alias, e.g. "opus") carries the mark.
        let mut seen = false;
        for m in &mut models {
            if m.is_default {
                m.is_default = !seen;
                seen = true;
            }
        }
        out = Some(models).filter(|m| !m.is_empty());
        break;
    }
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    out
}

/// `find` locates the program (Settings path first); it only runs when the cache is stale.
/// The name a person knows a Claude model by: "Opus 5.5" from `claude-opus-5-5[1m]`. Some Claude Code
/// versions name models by context size ("Opus (1M context)"); the size is not part of the model's name.
fn claude_name(display: &str, resolved: &str) -> String {
    let id = resolved.split('[').next().unwrap_or(resolved);
    let parts: Vec<&str> = id.strip_prefix("claude-").unwrap_or("").split('-').collect();
    if let [family, major, rest @ ..] = parts.as_slice() {
        if !family.is_empty() && major.chars().all(|c| c.is_ascii_digit()) {
            let minor = rest.first().filter(|m| !m.is_empty() && m.len() <= 2 && m.chars().all(|c| c.is_ascii_digit()));
            let mut name = family[..1].to_uppercase() + &family[1..];
            name.push(' ');
            name.push_str(major);
            if let Some(minor) = minor {
                name.push('.');
                name.push_str(minor);
            }
            return name;
        }
    }
    match display.find(" (") {
        Some(i) if display.ends_with(')') && display[i..].to_lowercase().contains("context") => display[..i].to_string(),
        _ => display.to_string(),
    }
}

pub fn claude_models(cache: &Path, force: bool, find: impl FnOnce() -> Option<std::path::PathBuf>) -> (Vec<ModelInfo>, String) {
    cached_list(cache, "claude", force, || find().and_then(|exe| fetch_claude(&exe)))
}

fn fetch_codex(exe: &Path) -> Option<Vec<ModelInfo>> {
    let mut cmd = Command::new(exe);
    cmd.arg("app-server").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let mut send = |v: Value| writeln!(stdin, "{v}").ok();
    send(json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "dawnrun", "title": "Dawnrun", "version": env!("CARGO_PKG_VERSION")}}}));
    let deadline = SystemTime::now() + Duration::from_secs(20);
    let mut models = Vec::new();
    let mut next_id = 2;
    let result = loop {
        let left = deadline.duration_since(SystemTime::now()).unwrap_or_default();
        let Ok(msg) = rx.recv_timeout(left) else { break None };
        let id = msg.get("id").and_then(Value::as_i64);
        if id == Some(1) {
            send(json!({"method": "initialized"}));
            send(json!({"id": next_id, "method": "model/list", "params": {}}));
        } else if id == Some(next_id) {
            let r = msg.get("result")?;
            for m in r.get("data").and_then(Value::as_array).into_iter().flatten() {
                if m.get("hidden").and_then(Value::as_bool).unwrap_or(false) {
                    continue;
                }
                let efforts = m
                    .get("supportedReasoningEfforts")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|e| e.get("reasoningEffort").and_then(Value::as_str).map(str::to_string)).collect())
                    .unwrap_or_default();
                let id = m.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                models.push(ModelInfo {
                    name: m.get("displayName").and_then(Value::as_str).unwrap_or(&id).to_string(),
                    description: m.get("description").and_then(Value::as_str).unwrap_or_default().to_string(),
                    efforts,
                    default_effort: m.get("defaultReasoningEffort").and_then(Value::as_str).map(str::to_string),
                    is_default: m.get("isDefault").and_then(Value::as_bool).unwrap_or(false),
                    group: None,
                    id,
                });
            }
            match r.get("nextCursor").filter(|c| !c.is_null()).cloned() {
                Some(c) if next_id < 50 => {
                    next_id += 1;
                    send(json!({"id": next_id, "method": "model/list", "params": {"cursor": c}}));
                }
                _ => break Some(std::mem::take(&mut models)),
            }
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    result.filter(|m| !m.is_empty())
}

pub fn codex_models(cache: &Path, force: bool, find: impl FnOnce() -> Option<std::path::PathBuf>) -> (Vec<ModelInfo>, String) {
    cached_list(cache, "codex", force, || find().and_then(|exe| fetch_codex(&exe)))
}

/// `agy models` → families: Gemini first (agy's order), the Claude and GPT models after them.
fn fetch_antigravity(exe: &Path) -> Option<Vec<ModelInfo>> {
    use dawnrun_core::agents::antigravity::{list_models, pool_of, Pool};
    use dawnrun_core::defaults::{antigravity_default_family, antigravity_families};
    let fams = antigravity_families(&list_models(&dawnrun_core::agents::Launcher::exe(exe))?);
    let default = antigravity_default_family(&fams);
    let mut out: Vec<ModelInfo> = fams
        .into_iter()
        .map(|f| {
            let third = pool_of(Some(&f.id)) == Pool::ThirdParty;
            ModelInfo {
                is_default: default.as_deref() == Some(f.id.as_str()),
                // high when the family has it: agy's own default effort
                default_effort: f.efforts.iter().find(|e| *e == "high").or(f.efforts.last()).cloned(),
                description: String::new(),
                group: Some(if third { "thirdParty" } else { "gemini" }.into()),
                efforts: f.efforts,
                name: f.name,
                id: f.id,
            }
        })
        .collect();
    out.sort_by_key(|m| m.group.as_deref() == Some("thirdParty"));
    Some(out).filter(|m| !m.is_empty())
}

pub fn antigravity_models(cache: &Path, force: bool, find: impl FnOnce() -> Option<std::path::PathBuf>) -> (Vec<ModelInfo>, String) {
    cached_list(cache, "antigravity", force, || find().and_then(|exe| fetch_antigravity(&exe)))
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod name_tests {
    use super::claude_name;

    #[test]
    fn claude_models_are_named_by_family_and_version() {
        assert_eq!(claude_name("Opus (1M context)", "claude-opus-5-5[1m]"), "Opus 5.5");
        assert_eq!(claude_name("Sonnet", "claude-sonnet-5-5"), "Sonnet 5.5");
        assert_eq!(claude_name("Haiku", "claude-haiku-5-5-20261101"), "Haiku 5.5");
        assert_eq!(claude_name("Fable", "claude-fable-5-2"), "Fable 5.2");
        assert_eq!(claude_name("Opus (1M context)", "opus"), "Opus");
        assert_eq!(claude_name("Custom", "my-model"), "Custom");
    }
}

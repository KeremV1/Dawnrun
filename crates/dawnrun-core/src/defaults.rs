//! What a job or teammate runs on when it does not name a model or an effort.
//!
//! - Model: Claude → Opus (the `opus` alias, always its newest); Codex → the newest "sol" model of the
//!   cached live list (`.data/models.json`, newest first), else Codex's own default.
//! - Effort: the user's choice in Ayarlar (`.data/settings.json` → `defaultEffort`), medium when unset;
//!   Codex's own default is low, which is too little for real work.

use serde::{Deserialize, Serialize};

use crate::paths::QueuePaths;

pub const DEFAULT_EFFORT: &str = "medium";
pub const CLAUDE_DEFAULT_MODEL: &str = "opus";

const EFFORTS: [&str; 6] = ["low", "medium", "high", "xhigh", "max", "ultra"];

fn read_settings(qp: &QueuePaths) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read_to_string(&qp.settings)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// The effort a job or teammate runs with when it does not name one (Ayarlar; medium when unset).
pub fn default_effort(qp: &QueuePaths) -> String {
    read_settings(qp)
        .get("defaultEffort")
        .and_then(|v| v.as_str())
        .filter(|e| EFFORTS.contains(e))
        .unwrap_or(DEFAULT_EFFORT)
        .to_string()
}

/// Stores the default effort (other keys in the settings file are kept).
pub fn set_default_effort(qp: &QueuePaths, effort: &str) -> Result<(), crate::Error> {
    if !EFFORTS.contains(&effort) {
        return Err(crate::Error::Busy(crate::i18n::tf("error.unknown_effort", &[("effort", effort)])));
    }
    let mut m = read_settings(qp);
    m.insert("defaultEffort".into(), serde_json::Value::String(effort.into()));
    crate::agents::write_json_atomic(&qp.settings, &serde_json::Value::Object(m))?;
    Ok(())
}

// ---------------------------------------------------------------- typed settings

/// Per-agent quota and availability settings.
///
/// Acted on today: `enabled`, `min_left_5h`, `stop_left_weekly`.
/// `when_low` "handover" moves a low agent's waiting jobs to the first agent in `fallback_order` (the other
/// agent when empty) once its 5-hour quota left is at or below `handover_when_left` or it has to wait.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentSettings {
    pub enabled: bool,
    /// Wait while this much (%) or less of the 5-hour window is left.
    pub min_left_5h: f64,
    /// Stop the agent while this much (%) or less of the weekly quota is left.
    pub stop_left_weekly: f64,
    /// "wait" | "handover"
    pub when_low: String,
    pub handover_when_left: f64,
    pub fallback_order: Vec<String>,
    /// Full path of the agent program; empty = find it automatically.
    pub path: String,
}

impl Default for AgentSettings {
    fn default() -> Self {
        AgentSettings { enabled: true, min_left_5h: 10.0, stop_left_weekly: 5.0, when_low: "wait".into(), handover_when_left: 50.0, fallback_order: Vec::new(), path: String::new() }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq, Default)]
pub struct Agents {
    pub codex: AgentSettings,
    pub claude: AgentSettings,
}

/// Each agent starts from its defaults, so a partial entry such as `{"claude": {"minLeft5h": 20}}`
/// keeps the rest of that agent's defaults. Entries for other names are ignored.
impl<'de> Deserialize<'de> for Agents {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let v = serde_json::Value::deserialize(d)?;
        let mut out = Agents::default();
        let Some(map) = v.as_object() else { return Err(D::Error::custom("agents must be an object")) };
        for (slot, name) in [(&mut out.codex, "codex"), (&mut out.claude, "claude")] {
            if let Some(entry) = map.get(name) {
                let mut base = serde_json::to_value(&*slot).map_err(D::Error::custom)?;
                merge(&mut base, entry);
                *slot = serde_json::from_value(base).map_err(D::Error::custom)?;
            }
        }
        Ok(out)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct General {
    /// 1..=5 jobs at the same time.
    pub parallel: usize,
    pub keep_awake: bool,
    /// Look for a new version when the window starts.
    pub auto_update: bool,
}

impl Default for General {
    fn default() -> Self {
        General { parallel: 1, keep_awake: true, auto_update: true }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Appearance {
    /// "system" | "light" | "dark"
    pub theme: String,
    /// "system" | one of [`crate::i18n::LANGS`]
    pub language: String,
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance { theme: "system".into(), language: "system".into() }
    }
}

/// `role_block_used`, `role_fallback` and `max_parallel` apply to teammates; `fallback_lead_used` (100 = off) is
/// the quota point at which a team lead is asked to hand the job over.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TeamSettings {
    /// A teammate is refused while its agent has used this much (%) of a window.
    pub role_block_used: f64,
    /// "leadDoesIt" | "otherRole"
    pub role_fallback: String,
    pub fallback_lead_used: f64,
    /// 0 = no limit.
    pub max_parallel: usize,
}

impl Default for TeamSettings {
    fn default() -> Self {
        TeamSettings { role_block_used: 90.0, role_fallback: "leadDoesIt".into(), fallback_lead_used: 90.0, max_parallel: 0 }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct PlannerSettings {
    /// Below this much (%) of the planner's 5-hour window left, the other agent suggests instead.
    pub switch_below_left: f64,
}

impl Default for PlannerSettings {
    fn default() -> Self {
        PlannerSettings { switch_below_left: 25.0 }
    }
}

/// Offline dictation (Linux only; Windows and macOS use the system's dictation).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct DictationSettings {
    /// Whisper model: "base" (fast) | "small" (more accurate).
    pub model: String,
}

impl Default for DictationSettings {
    fn default() -> Self {
        DictationSettings { model: "base".into() }
    }
}

/// The whole settings file (`.data/settings.json`). Every key is optional; missing = today's behaviour.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub default_effort: String,
    pub general: General,
    pub appearance: Appearance,
    pub agents: Agents,
    pub team: TeamSettings,
    pub planner: PlannerSettings,
    pub dictation: DictationSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            default_effort: DEFAULT_EFFORT.into(),
            general: General::default(),
            appearance: Appearance::default(),
            agents: Agents::default(),
            team: TeamSettings::default(),
            planner: PlannerSettings::default(),
            dictation: DictationSettings::default(),
        }
    }
}

fn merge(base: &mut serde_json::Value, over: &serde_json::Value) {
    match (base, over) {
        (serde_json::Value::Object(b), serde_json::Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(slot) => merge(slot, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

impl Settings {
    /// Reads the settings file; missing, unreadable or invalid = defaults. Values are clamped.
    pub fn load(qp: &QueuePaths) -> Settings {
        let map = read_settings(qp);
        let mut s = serde_json::from_value::<Settings>(serde_json::Value::Object(map)).unwrap_or_default();
        s.clamp();
        s
    }

    /// Clamps the settings, merges them into the file (keys this version does not know survive) and
    /// writes atomically.
    pub fn save(qp: &QueuePaths, settings: &Settings) -> Result<(), crate::Error> {
        let mut s = settings.clone();
        s.clamp();
        let mut file = serde_json::Value::Object(read_settings(qp));
        merge(&mut file, &serde_json::to_value(&s).map_err(|e| crate::Error::Busy(e.to_string()))?);
        crate::agents::write_json_atomic(&qp.settings, &file)?;
        Ok(())
    }

    /// The per-agent settings by name ("codex", "claude").
    pub fn agent(&self, name: &str) -> Option<&AgentSettings> {
        match name.trim().to_ascii_lowercase().as_str() {
            "codex" => Some(&self.agents.codex),
            "claude" => Some(&self.agents.claude),
            _ => None,
        }
    }

    /// Puts every value into its allowed range; unknown choices fall back to the default.
    pub fn clamp(&mut self) {
        let d = Settings::default();
        if !EFFORTS.contains(&self.default_effort.as_str()) {
            self.default_effort = d.default_effort;
        }
        self.general.parallel = self.general.parallel.clamp(1, 5);
        if !["system", "light", "dark"].contains(&self.appearance.theme.as_str()) {
            self.appearance.theme = d.appearance.theme;
        }
        if self.appearance.language != "system" && !crate::i18n::LANGS.contains(&self.appearance.language.as_str()) {
            self.appearance.language = d.appearance.language;
        }
        for a in [&mut self.agents.codex, &mut self.agents.claude] {
            a.min_left_5h = clamp_f(a.min_left_5h, 0.0, 90.0, 10.0);
            a.stop_left_weekly = clamp_f(a.stop_left_weekly, 0.0, 50.0, 5.0);
            a.handover_when_left = clamp_f(a.handover_when_left, 0.0, 100.0, 50.0);
            if !["wait", "handover"].contains(&a.when_low.as_str()) {
                a.when_low = "wait".into();
            }
        }
        self.team.role_block_used = clamp_f(self.team.role_block_used, 50.0, 100.0, 90.0);
        self.team.fallback_lead_used = clamp_f(self.team.fallback_lead_used, 50.0, 100.0, 90.0);
        if !["leadDoesIt", "otherRole"].contains(&self.team.role_fallback.as_str()) {
            self.team.role_fallback = d.team.role_fallback;
        }
        if !["base", "small"].contains(&self.dictation.model.as_str()) {
            self.dictation.model = d.dictation.model;
        }
        self.planner.switch_below_left = clamp_f(self.planner.switch_below_left, 0.0, 90.0, 25.0);
    }
}

fn clamp_f(v: f64, lo: f64, hi: f64, default: f64) -> f64 {
    if v.is_nan() { default } else { v.clamp(lo, hi) }
}

/// The newest Sol model from a Codex model list (newest first).
pub fn codex_default_model<'a>(ids: impl IntoIterator<Item = &'a str>) -> Option<String> {
    ids.into_iter().find(|id| id.to_lowercase().contains("sol")).map(str::to_string)
}

/// Codex model ids from the cached live list (`{"models":[{"id":…}]}`), newest first.
pub fn cached_codex_ids(qp: &QueuePaths) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(&qp.models) else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')) else { return Vec::new() };
    v.get("models")
        .and_then(|m| m.as_array())
        .map(|a| a.iter().filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(str::to_string)).collect())
        .unwrap_or_default()
}

/// The model and effort to run with: the given ones, or the defaults above.
pub fn resolve(qp: &QueuePaths, agent_is_claude: bool, model: Option<&str>, effort: Option<&str>) -> (Option<String>, Option<String>) {
    let model = model.filter(|m| !m.trim().is_empty()).map(str::to_string).or_else(|| {
        if agent_is_claude {
            Some(CLAUDE_DEFAULT_MODEL.to_string())
        } else {
            let ids = cached_codex_ids(qp);
            codex_default_model(ids.iter().map(String::as_str))
        }
    });
    let effort = effort.filter(|e| !e.trim().is_empty()).map(str::to_string).or_else(|| Some(default_effort(qp)));
    (model, effort)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_opus_newest_sol_and_medium() {
        let t = tempfile::tempdir().unwrap();
        let qp = QueuePaths::new(t.path().join("q"));
        qp.init().unwrap();
        std::fs::write(&qp.models, r#"{"models":[{"id":"gpt-6.2-astra"},{"id":"gpt-6.2-sol"},{"id":"gpt-6.1-sol"}]}"#).unwrap();
        assert_eq!(resolve(&qp, true, None, None), (Some("opus".into()), Some("medium".into())));
        assert_eq!(resolve(&qp, false, None, Some("")), (Some("gpt-6.2-sol".into()), Some("medium".into())));
        assert_eq!(resolve(&qp, false, Some("gpt-6-luna"), Some("high")), (Some("gpt-6-luna".into()), Some("high".into())));
        std::fs::remove_file(&qp.models).unwrap();
        assert_eq!(resolve(&qp, false, None, None), (None, Some("medium".into())));
    }

    #[test]
    fn default_effort_comes_from_settings_and_keeps_other_keys() {
        let t = tempfile::tempdir().unwrap();
        let qp = QueuePaths::new(t.path().join("q"));
        qp.init().unwrap();
        assert_eq!(default_effort(&qp), "medium");
        std::fs::write(&qp.settings, r#"{"other": 1}"#).unwrap();
        set_default_effort(&qp, "high").unwrap();
        assert_eq!(default_effort(&qp), "high");
        assert_eq!(resolve(&qp, true, None, None).1.as_deref(), Some("high"));
        assert!(std::fs::read_to_string(&qp.settings).unwrap().contains("\"other\""));
        assert!(set_default_effort(&qp, "huge").is_err());
    }

    #[test]
    fn agent_path_defaults_to_automatic_and_roundtrips() {
        let t = tempfile::tempdir().unwrap();
        let qp = QueuePaths::new(t.path().join("q"));
        qp.init().unwrap();
        assert_eq!(Settings::load(&qp).agents.codex.path, "");
        std::fs::write(&qp.settings, r#"{"agents": {"claude": {"path": "/x/claude"}}}"#).unwrap();
        let s = Settings::load(&qp);
        assert_eq!(s.agents.claude.path, "/x/claude");
        assert_eq!(s.agents.claude.min_left_5h, 10.0);
        assert!(serde_json::to_string(&s.agents.codex).unwrap().contains(r#""path":"""#));
    }

    #[test]
    fn dictation_model_is_validated() {
        let t = tempfile::tempdir().unwrap();
        let qp = QueuePaths::new(t.path().join("q"));
        qp.init().unwrap();
        assert_eq!(Settings::load(&qp).dictation.model, "base");
        std::fs::write(&qp.settings, r#"{"dictation": {"model": "small"}}"#).unwrap();
        assert_eq!(Settings::load(&qp).dictation.model, "small");
        std::fs::write(&qp.settings, r#"{"dictation": {"model": "enormous"}}"#).unwrap();
        assert_eq!(Settings::load(&qp).dictation.model, "base");
    }
}

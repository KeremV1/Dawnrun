//! What a job or teammate runs on when it does not name a model or an effort.
//!
//! - Model: Claude → Opus (the `opus` alias, always its newest); Codex → the newest "sol" model of the
//!   cached live list (`.data/models.json`, newest first), else Codex's own default; Antigravity → the first
//!   Gemini family of its cached list (`.data/models-antigravity.json`), else agy's own default.
//! - Antigravity names a model and its effort in one slug (`gemini-4-neon-high`). Dawnrun shows the family
//!   (`gemini-4-neon`) and its efforts, and [`antigravity_slug`] joins them back.
//! - Effort: the user's choice in Ayarlar (`.data/settings.json` → `defaultEffort`), medium when unset;
//!   Codex's own default is low, which is too little for real work.

use serde::{Deserialize, Serialize};

use crate::paths::QueuePaths;
use crate::queue::Agent;

pub const DEFAULT_EFFORT: &str = "medium";
pub const CLAUDE_DEFAULT_MODEL: &str = "opus";

pub(crate) const EFFORTS: [&str; 6] = ["low", "medium", "high", "xhigh", "max", "ultra"];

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
/// `when_low` "handover" moves a low agent's waiting jobs to the first usable agent in `fallback_order` (then the
/// other agents in their usual order) once its 5-hour quota left is at or below `handover_when_left` or it has to wait.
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
    pub antigravity: AgentSettings,
}

impl Agents {
    pub fn get(&self, a: Agent) -> &AgentSettings {
        match a {
            Agent::Codex => &self.codex,
            Agent::Claude => &self.claude,
            Agent::Antigravity => &self.antigravity,
        }
    }
    pub fn get_mut(&mut self, a: Agent) -> &mut AgentSettings {
        match a {
            Agent::Codex => &mut self.codex,
            Agent::Claude => &mut self.claude,
            Agent::Antigravity => &mut self.antigravity,
        }
    }
}

/// Each agent starts from its defaults, so a partial entry such as `{"claude": {"minLeft5h": 20}}`
/// keeps the rest of that agent's defaults. Entries for other names are ignored.
impl<'de> Deserialize<'de> for Agents {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let v = serde_json::Value::deserialize(d)?;
        let mut out = Agents::default();
        let Some(map) = v.as_object() else { return Err(D::Error::custom("agents must be an object")) };
        for (slot, name) in [(&mut out.codex, "codex"), (&mut out.claude, "claude"), (&mut out.antigravity, "antigravity")] {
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
    /// Agents an orchestrator job may run at the same time: 1, 3, 6, 12, 18 or 24.
    pub orchestra_max_parallel: usize,
}

impl Default for TeamSettings {
    fn default() -> Self {
        TeamSettings { role_block_used: 90.0, role_fallback: "leadDoesIt".into(), fallback_lead_used: 90.0, max_parallel: 0, orchestra_max_parallel: crate::orchestrator::MAX_COUNT as usize }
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

/// First-run guide progress: the welcome screen and the three basic steps. All false for a new user; the window
/// marks them all done for someone who already has jobs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Guide {
    pub welcome_seen: bool,
    pub job_created: bool,
    pub started: bool,
    pub finished: bool,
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
    /// Preferred agent, model and effort per kind of work; see [`crate::capabilities`].
    pub capabilities: crate::capabilities::Profiles,
    /// Welcome screen and first-run guide progress.
    pub guide: Guide,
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
            capabilities: crate::capabilities::Profiles::default(),
            guide: Guide::default(),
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
        // the file keeps only the capability lists the user changed, replaced whole (a list set back to its
        // default leaves the file, and later versions' defaults reach the rest)
        if let (serde_json::Value::Object(f), Ok(caps)) = (&mut file, serde_json::to_value(s.capabilities.changed())) {
            f.insert("capabilities".into(), caps);
        }
        crate::agents::write_json_atomic(&qp.settings, &file)?;
        Ok(())
    }

    /// The per-agent settings by name ("codex", "claude", "antigravity").
    pub fn agent(&self, name: &str) -> Option<&AgentSettings> {
        Agent::parse(name).map(|a| self.agents.get(a))
    }

    /// Puts every value into its allowed range; unknown choices fall back to the default.
    pub fn clamp(&mut self) {
        let d = Settings::default();
        if !EFFORTS.contains(&self.default_effort.as_str()) {
            self.default_effort = d.default_effort;
        }
        self.general.parallel = self.general.parallel.clamp(1, 5);
        // only the offered values count: anything else snaps down to the nearest one
        self.team.orchestra_max_parallel = crate::orchestrator::PARALLEL_PRESETS.iter().rev().find(|p| **p <= self.team.orchestra_max_parallel).copied().unwrap_or(1);
        if !["system", "light", "dark"].contains(&self.appearance.theme.as_str()) {
            self.appearance.theme = d.appearance.theme;
        }
        if self.appearance.language != "system" && !crate::i18n::LANGS.contains(&self.appearance.language.as_str()) {
            self.appearance.language = d.appearance.language;
        }
        for a in [&mut self.agents.codex, &mut self.agents.claude, &mut self.agents.antigravity] {
            a.fallback_order.retain(|n| Agent::parse(n).is_some());
            a.fallback_order.dedup();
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
        self.capabilities.clamp();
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

/// The model and effort to run with: the given ones, or the defaults above. For Antigravity the model is
/// the full slug agy takes (family and effort joined, see [`antigravity_slug`]) and the effort the one it carries.
pub fn resolve(qp: &QueuePaths, agent: Agent, model: Option<&str>, effort: Option<&str>) -> (Option<String>, Option<String>) {
    let given = model.map(str::trim).filter(|m| !m.is_empty());
    let effort = effort.map(str::trim).filter(|e| !e.is_empty()).map(str::to_string).unwrap_or_else(|| default_effort(qp));
    match agent {
        Agent::Claude => (Some(given.unwrap_or(CLAUDE_DEFAULT_MODEL).to_string()), Some(effort)),
        Agent::Codex => {
            let model = given.map(str::to_string).or_else(|| {
                let ids = cached_codex_ids(qp);
                codex_default_model(ids.iter().map(String::as_str))
            });
            (model, Some(effort))
        }
        Agent::Antigravity => {
            let fams = cached_antigravity(qp);
            let Some(family) = given.map(str::to_string).or_else(|| antigravity_default_family(&fams)) else {
                // no list yet: agy's own default model and effort
                return (None, None);
            };
            let (slug, eff) = antigravity_slug(&fams, &family, Some(&effort));
            (Some(slug), eff)
        }
    }
}

// ---------------------------------------------------------------- Antigravity model families

/// Antigravity efforts, lowest first (the suffixes of its model slugs).
pub const AGY_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// One Antigravity model as Dawnrun shows it: the slug without its effort, and the efforts it comes in
/// (empty = the slug has no effort, e.g. the Orchestrator models).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AgyFamily {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub efforts: Vec<String>,
}

fn effort_rank(e: &str) -> Option<usize> {
    let e = if e == "ultra" { "max" } else { e };
    AGY_EFFORTS.iter().position(|x| *x == e)
}

/// `gemini-4-neon-high` → (`gemini-4-neon`, Some("high")).
fn split_effort(slug: &str) -> (&str, Option<&'static str>) {
    for e in AGY_EFFORTS {
        if let Some(base) = slug.strip_suffix(e).and_then(|b| b.strip_suffix('-')) {
            if !base.is_empty() {
                return (base, Some(e));
            }
        }
    }
    (slug, None)
}

/// Groups `agy models` lines (`slug`, `Display Name (High)`) into families, in the order agy lists them.
pub fn antigravity_families(models: &[(String, String)]) -> Vec<AgyFamily> {
    let mut out: Vec<AgyFamily> = Vec::new();
    for (slug, name) in models {
        let (base, eff) = split_effort(slug);
        let name = match eff {
            // "Gemini 4 Neon (High)" → "Gemini 4 Neon"
            Some(_) => name.rsplit_once(" (").map_or(name.as_str(), |(n, _)| n).trim().to_string(),
            None => name.trim().to_string(),
        };
        match out.iter_mut().find(|f| f.id == base) {
            Some(f) => {
                if let Some(e) = eff {
                    if !f.efforts.iter().any(|x| x == e) {
                        f.efforts.push(e.to_string());
                    }
                }
            }
            None => out.push(AgyFamily { id: base.to_string(), name, efforts: eff.map(|e| vec![e.to_string()]).unwrap_or_default() }),
        }
    }
    for f in &mut out {
        f.efforts.sort_by_key(|e| effort_rank(e));
    }
    out
}

/// The cached family list (`.data/models-antigravity.json`, written by the window); empty when there is none.
pub fn cached_antigravity(qp: &QueuePaths) -> Vec<AgyFamily> {
    let Ok(text) = std::fs::read_to_string(&qp.models_antigravity) else { return Vec::new() };
    serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}'))
        .ok()
        .and_then(|v| v.get("models").cloned())
        .and_then(|m| serde_json::from_value::<Vec<AgyFamily>>(m).ok())
        .unwrap_or_default()
}

/// The family a job without a model runs on: the first Gemini model agy lists (not an Orchestrator).
pub fn antigravity_default_family(fams: &[AgyFamily]) -> Option<String> {
    fams.iter().find(|f| f.id.starts_with("gemini-") && !f.id.contains("orchestrator") && !f.efforts.is_empty()).map(|f| f.id.clone())
}

/// The slug agy runs for `model` (a family or a full slug) at `effort`, and the effort it really has.
/// A missing effort becomes the nearest lower one the family has (else its lowest); a family without
/// efforts runs as it is. Without a list, `<family>-<effort>` (high when unknown) is the best guess.
pub fn antigravity_slug(fams: &[AgyFamily], model: &str, effort: Option<&str>) -> (String, Option<String>) {
    let model = model.trim();
    let (base, own) = split_effort(model);
    let family = fams.iter().find(|f| f.id == model).or_else(|| fams.iter().find(|f| f.id == base && own.is_some()));
    let Some(f) = family else {
        if own.is_some() {
            return (model.to_string(), own.map(str::to_string));
        }
        let e = effort.filter(|e| effort_rank(e).is_some()).map(|e| if e == "ultra" { "max" } else { e }).unwrap_or("high");
        return (format!("{model}-{e}"), Some(e.to_string()));
    };
    if f.efforts.is_empty() {
        return (f.id.clone(), None);
    }
    let want = effort.or(own).and_then(effort_rank).unwrap_or_else(|| effort_rank("high").unwrap_or(2));
    let pick = f
        .efforts
        .iter()
        .filter(|e| effort_rank(e).is_some_and(|r| r <= want))
        .max_by_key(|e| effort_rank(e))
        .or_else(|| f.efforts.first())
        .cloned()
        .unwrap_or_default();
    (format!("{}-{pick}", f.id), Some(pick))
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
        assert_eq!(resolve(&qp, Agent::Claude, None, None), (Some("opus".into()), Some("medium".into())));
        assert_eq!(resolve(&qp, Agent::Codex, None, Some("")), (Some("gpt-6.2-sol".into()), Some("medium".into())));
        assert_eq!(resolve(&qp, Agent::Codex, Some("gpt-6-luna"), Some("high")), (Some("gpt-6-luna".into()), Some("high".into())));
        std::fs::remove_file(&qp.models).unwrap();
        assert_eq!(resolve(&qp, Agent::Codex, None, None), (None, Some("medium".into())));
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
        assert_eq!(resolve(&qp, Agent::Claude, None, None).1.as_deref(), Some("high"));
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

    fn agy_list() -> Vec<(String, String)> {
        [
            ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
            ("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)"),
            ("gemini-4-neon-low", "Gemini 4 Neon (Low)"),
            ("gemini-4-carbon-medium", "Gemini 4 Carbon (Medium)"),
            ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
            ("claude-opus-5-5-high", "Claude Opus 5.5 (High)"),
            ("claude-opus-5-5-low", "Claude Opus 5.5 (Low)"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
    }

    #[test]
    fn antigravity_families_and_slugs() {
        let f = antigravity_families(&agy_list());
        let ids: Vec<&str> = f.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, ["gemini-4-neon", "gemini-4-carbon", "gemini-pro-orchestrator-neon", "claude-opus-5-5"]);
        assert_eq!(f[0].name, "Gemini 4 Neon");
        assert_eq!(f[0].efforts, ["low", "high", "xhigh"]);
        assert_eq!(f[2].name, "Orchestrator (Neon)");
        assert!(f[2].efforts.is_empty());
        let s = |m: &str, e: Option<&str>| antigravity_slug(&f, m, e);
        assert_eq!(s("gemini-4-neon", Some("high")), ("gemini-4-neon-high".into(), Some("high".into())));
        // medium is missing: the nearest lower one
        assert_eq!(s("gemini-4-neon", Some("medium")), ("gemini-4-neon-low".into(), Some("low".into())));
        assert_eq!(s("gemini-4-neon", Some("ultra")), ("gemini-4-neon-xhigh".into(), Some("xhigh".into())));
        // nothing low enough: the family's lowest
        assert_eq!(s("gemini-4-carbon", Some("low")), ("gemini-4-carbon-medium".into(), Some("medium".into())));
        assert_eq!(s("gemini-pro-orchestrator-neon", Some("high")), ("gemini-pro-orchestrator-neon".into(), None));
        // a full slug is understood too
        assert_eq!(s("claude-opus-5-5-high", Some("low")), ("claude-opus-5-5-low".into(), Some("low".into())));
        assert_eq!(s("claude-opus-5-5-high", None), ("claude-opus-5-5-high".into(), Some("high".into())));
        // no list
        assert_eq!(antigravity_slug(&[], "gemini-9-x", Some("low")), ("gemini-9-x-low".into(), Some("low".into())));
        assert_eq!(antigravity_slug(&[], "gemini-9-x", None), ("gemini-9-x-high".into(), Some("high".into())));
        assert_eq!(antigravity_default_family(&f).as_deref(), Some("gemini-4-neon"));
    }

    #[test]
    fn antigravity_resolve_uses_the_cached_list() {
        let t = tempfile::tempdir().unwrap();
        let qp = QueuePaths::new(t.path().join("q"));
        qp.init().unwrap();
        assert_eq!(resolve(&qp, Agent::Antigravity, None, None), (None, None));
        let body = serde_json::json!({"models": antigravity_families(&agy_list())});
        std::fs::write(&qp.models_antigravity, body.to_string()).unwrap();
        assert_eq!(resolve(&qp, Agent::Antigravity, None, Some("high")), (Some("gemini-4-neon-high".into()), Some("high".into())));
        assert_eq!(resolve(&qp, Agent::Antigravity, Some("claude-opus-5-5"), None), (Some("claude-opus-5-5-low".into()), Some("low".into())));
    }

    #[test]
    fn antigravity_settings_and_fallback_order() {
        let t = tempfile::tempdir().unwrap();
        let qp = QueuePaths::new(t.path().join("q"));
        qp.init().unwrap();
        let s = Settings::load(&qp);
        assert!(s.agents.antigravity.enabled);
        assert_eq!(s.agent("Antigravity").map(|a| a.min_left_5h), Some(10.0));
        std::fs::write(&qp.settings, r#"{"agents": {"antigravity": {"enabled": false, "fallbackOrder": ["claude", "bogus", "codex"]}}}"#).unwrap();
        let s = Settings::load(&qp);
        assert!(!s.agents.antigravity.enabled);
        assert_eq!(s.agents.antigravity.fallback_order, ["claude", "codex"]);
        assert!(s.agents.codex.enabled);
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

    #[test]
    fn guide_progress_is_saved_and_defaults_to_new_user() {
        let t = tempfile::tempdir().unwrap();
        let qp = QueuePaths::new(t.path().join("q"));
        qp.init().unwrap();
        assert_eq!(Settings::load(&qp).guide, Guide::default());
        let mut s = Settings::load(&qp);
        s.guide.welcome_seen = true;
        s.guide.job_created = true;
        Settings::save(&qp, &s).unwrap();
        let g = Settings::load(&qp).guide;
        assert!(g.welcome_seen && g.job_created && !g.started && !g.finished);
        let raw = std::fs::read_to_string(&qp.settings).unwrap();
        assert!(raw.contains("welcomeSeen") && raw.contains("jobCreated"));
    }
}

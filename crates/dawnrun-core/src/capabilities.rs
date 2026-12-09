//! Capability profiles: for each kind of work (lead, frontend, review, images …) an ordered list of
//! preferred picks (agent + model + effort), and the routing that turns a profile into a usable pick
//! given what is available right now (enabled, installed, signed in, quota left).
//!
//! Everything here is pure data; [`Availability::load`] and [`ModelLists::load`] are the only readers of files.

use std::collections::BTreeMap;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::agents::Limits;
use crate::defaults::{cached_antigravity, cached_codex_ids, Settings};
use crate::paths::QueuePaths;
use crate::queue::{decide, handover_order, left_5h, left_weekly, Agent, Decision, Lane};

// ---------------------------------------------------------------- capability, pick, tier

/// A kind of work a profile has a preference list for.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "camelCase")]
pub enum Capability {
    Lead,
    Architecture,
    Frontend,
    Backend,
    Testing,
    Review,
    Images,
    AudioVideo,
    Research,
    Docs,
}

impl Capability {
    pub const ALL: [Capability; 10] = [
        Capability::Lead,
        Capability::Architecture,
        Capability::Frontend,
        Capability::Backend,
        Capability::Testing,
        Capability::Review,
        Capability::Images,
        Capability::AudioVideo,
        Capability::Research,
        Capability::Docs,
    ];

    /// The settings key ("lead", "audioVideo" …).
    pub fn key(self) -> &'static str {
        match self {
            Capability::Lead => "lead",
            Capability::Architecture => "architecture",
            Capability::Frontend => "frontend",
            Capability::Backend => "backend",
            Capability::Testing => "testing",
            Capability::Review => "review",
            Capability::Images => "images",
            Capability::AudioVideo => "audioVideo",
            Capability::Research => "research",
            Capability::Docs => "docs",
        }
    }

    pub fn parse(key: &str) -> Option<Capability> {
        Capability::ALL.into_iter().find(|c| c.key() == key)
    }
}

/// One choice in a profile. `model` None = the agent's default model (Claude Opus, newest Codex Sol,
/// Antigravity's default Gemini). A model that is a bare family word ("terra", "carbon", "sonnet") is
/// completed to the newest matching id of the live list by [`Pick::resolve`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Pick {
    pub agent: Agent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl Pick {
    pub fn new(agent: Agent, model: Option<&str>, effort: Option<&str>) -> Pick {
        Pick { agent, model: model.map(str::to_string), effort: effort.map(str::to_string) }
    }

    pub fn tier(&self) -> Tier {
        tier_of_pick(self.agent, self.model.as_deref())
    }

    /// The quota lane this pick draws from.
    pub fn lane(&self) -> Lane {
        Lane::of(self.agent, self.model.as_deref())
    }

    /// Completes a family word to the newest id of the agent's list that contains it. A model that is
    /// already in the list, no model, or no list at all leaves the pick as it is.
    pub fn resolve(&self, models: &ModelLists) -> Pick {
        let Some(m) = self.model.as_deref() else { return self.clone() };
        let list = models.get(self.agent);
        if list.iter().any(|id| id == m) {
            return self.clone();
        }
        let word = m.to_lowercase();
        match list.iter().find(|id| id.to_lowercase().contains(&word)) {
            Some(id) => Pick { model: Some(id.clone()), ..self.clone() },
            // Claude takes its family words ("opus", "sonnet") as they are; for Codex and Antigravity a bare
            // family word ("terra", "hydrogen") that no known model completes is not a model name, so the
            // agent's own default runs instead of a launch that fails
            None if self.agent != Agent::Claude && !m.contains(['-', '.']) => Pick { model: None, ..self.clone() },
            None => self.clone(),
        }
    }
}

/// How strong a model is, whatever its maker calls it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "camelCase")]
pub enum Tier {
    Strong,
    Balanced,
    Fast,
}

/// The tier of a model id by name keywords. Unknown = Balanced.
///
/// | Tier | Claude / Codex / third-party models in Antigravity | Antigravity's Gemini models |
/// |---|---|---|
/// | Strong | `opus`, `sol`, `astra` | `neon`, `carbon`, `argon`, `pro` |
/// | Balanced | `sonnet`, `terra` | anything unknown (Gemini 4 has no middle model) |
/// | Fast | `haiku`, `luna`, `mini`, `nano` | `flash`, `hydrogen`, `lite` |
pub fn tier_of(agent: Agent, model: &str) -> Tier {
    let m = model.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| m.contains(w));
    let family = |m_has: &dyn Fn(&[&str]) -> bool| {
        if m_has(&["opus", "sol", "astra"]) {
            Some(Tier::Strong)
        } else if m_has(&["haiku", "luna", "mini", "nano"]) {
            Some(Tier::Fast)
        } else if m_has(&["sonnet", "terra"]) {
            Some(Tier::Balanced)
        } else {
            None
        }
    };
    match agent {
        Agent::Claude | Agent::Codex => family(&has).unwrap_or(Tier::Balanced),
        Agent::Antigravity => {
            // its Claude and GPT models go by their own family name
            if m.starts_with("claude-") || m.starts_with("gpt-") {
                return family(&has).unwrap_or(Tier::Balanced);
            }
            if has(&["neon", "carbon", "argon", "pro"]) {
                Tier::Strong
            } else if has(&["flash", "hydrogen", "lite"]) {
                Tier::Fast
            } else {
                Tier::Balanced
            }
        }
    }
}

/// The tier of the agent's own default model (Opus, Sol, Neon).
pub fn default_tier(_agent: Agent) -> Tier {
    Tier::Strong
}

/// [`tier_of`], where no model means the agent's default model.
pub fn tier_of_pick(agent: Agent, model: Option<&str>) -> Tier {
    match model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => tier_of(agent, m),
        None => default_tier(agent),
    }
}

// ---------------------------------------------------------------- model lists

/// Model ids per agent, newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelLists {
    pub codex: Vec<String>,
    pub claude: Vec<String>,
    pub antigravity: Vec<String>,
}

impl ModelLists {
    pub fn get(&self, a: Agent) -> &[String] {
        match a {
            Agent::Codex => &self.codex,
            Agent::Claude => &self.claude,
            Agent::Antigravity => &self.antigravity,
        }
    }

    /// Reads the cached lists (`.data/models*.json`); a missing or unreadable file is an empty list.
    pub fn load(qp: &QueuePaths) -> ModelLists {
        let claude_cache = qp.data.join("models-claude.json");
        let claude = std::fs::read_to_string(claude_cache)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(t.trim_start_matches('\u{feff}')).ok())
            .and_then(|v| v.get("models").and_then(|m| m.as_array()).cloned())
            .map(|a| a.iter().filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(str::to_string)).collect())
            .unwrap_or_default();
        ModelLists {
            codex: cached_codex_ids(qp),
            claude,
            antigravity: cached_antigravity(qp).into_iter().map(|f| f.id).collect(),
        }
    }
}

// ---------------------------------------------------------------- availability

fn lane_pos(l: Lane) -> usize {
    Lane::ALL.iter().position(|x| *x == l).unwrap_or(0)
}

/// What can run right now: per agent whether it is on, installed and signed in; per quota lane whether the
/// engine would start a job on it (the same gate as the queue: `minLeft5h`, `stopLeftWeekly`) and how much is left.
#[derive(Clone, Debug, PartialEq)]
pub struct Availability {
    ready: [bool; 3],
    lane_go: [bool; 4],
    left5: [Option<f64>; 4],
    left_week: [Option<f64>; 4],
    /// Each agent's `fallbackOrder` from Settings.
    fallback: [Vec<String>; 3],
}

impl Availability {
    /// Everything usable, nothing known about quota (for tests and a first start).
    pub fn all_usable() -> Availability {
        Availability {
            ready: [true; 3],
            lane_go: [true; 4],
            left5: [None; 4],
            left_week: [None; 4],
            fallback: Default::default(),
        }
    }

    /// From plain data: Settings (enabled flags, quota thresholds, fallback orders), the agents' status
    /// (`ready` = installed and signed in; an agent not listed counts as ready), and each lane's limits
    /// (a lane not listed, or with `None`, has no reading and goes).
    pub fn from_data(settings: &Settings, ready: &[(Agent, bool)], limits: &[(Lane, Option<Limits>)], now: DateTime<Local>) -> Availability {
        let mut av = Availability::all_usable();
        for a in Agent::ALL {
            let s = settings.agents.get(a);
            let status = ready.iter().find(|(x, _)| *x == a).is_none_or(|(_, r)| *r);
            av.ready[a.idx()] = s.enabled && status;
            av.fallback[a.idx()] = s.fallback_order.clone();
        }
        for lane in Lane::ALL {
            let s = settings.agents.get(lane.agent());
            let l = limits.iter().find(|(x, _)| *x == lane).and_then(|(_, l)| l.as_ref());
            // same wait point as the queue's first job on the lane
            let go = decide(l, s.min_left_5h, s.stop_left_weekly, now) == Decision::Go;
            av.lane_go[lane_pos(lane)] = go;
            av.left5[lane_pos(lane)] = l.map(|l| left_5h(l, now));
            av.left_week[lane_pos(lane)] = l.and_then(|l| l.weekly_used.map(|_| left_weekly(l, now)));
        }
        av
    }

    /// Reads Settings and the lanes' limit files. `ready` as in [`Availability::from_data`].
    pub fn load(qp: &QueuePaths, ready: &[(Agent, bool)]) -> Availability {
        let limits: Vec<(Lane, Option<Limits>)> = Lane::ALL.iter().map(|l| (*l, crate::team::limits_of(qp, *l))).collect();
        Availability::from_data(&Settings::load(qp), ready, &limits, Local::now())
    }

    /// The agent is on, installed, signed in and at least one of its lanes has quota to start on.
    pub fn usable(&self, a: Agent) -> bool {
        self.ready[a.idx()] && Lane::ALL.iter().any(|l| l.agent() == a && self.lane_go[lane_pos(*l)])
    }

    /// Like [`usable`](Self::usable) for the lane a model draws from (Antigravity's two pools differ).
    pub fn usable_for(&self, a: Agent, model: Option<&str>) -> bool {
        self.ready[a.idx()] && self.lane_go[lane_pos(Lane::of(a, model))]
    }

    /// Percent left of the model's lane: the smaller of the 5-hour and the weekly window. None = no reading.
    pub fn left(&self, a: Agent, model: Option<&str>) -> Option<f64> {
        let i = lane_pos(Lane::of(a, model));
        match (self.left5[i], self.left_week[i]) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        }
    }

    /// Percent of the 5-hour window left.
    pub fn left_5h(&self, a: Agent, model: Option<&str>) -> Option<f64> {
        self.left5[lane_pos(Lane::of(a, model))]
    }

    /// Percent of the weekly quota left.
    pub fn left_weekly(&self, a: Agent, model: Option<&str>) -> Option<f64> {
        self.left_week[lane_pos(Lane::of(a, model))]
    }

    /// How many agents are usable (the 3 → 2 → 1 scaling).
    pub fn usable_count(&self) -> usize {
        Agent::ALL.into_iter().filter(|a| self.usable(*a)).count()
    }

    /// A copy in which `a` is not usable.
    pub fn without(&self, a: Agent) -> Availability {
        let mut av = self.clone();
        av.ready[a.idx()] = false;
        av
    }

    /// A copy in which only the given agents are usable (for tests and "only my Claude subscription" runs).
    pub fn only(&self, keep: &[Agent]) -> Availability {
        let mut av = self.clone();
        for a in Agent::ALL {
            if !keep.contains(&a) {
                av.ready[a.idx()] = false;
            }
        }
        av
    }

    /// The agents to try after `from`, in that agent's handover order.
    fn order_after(&self, from: Agent) -> Vec<Agent> {
        handover_order(&self.fallback[from.idx()], from)
    }
}

// ---------------------------------------------------------------- profiles and routing

/// Per capability an ordered list of preferred picks. Serialized as `{"frontend": [{"agent": …}], …}`; the
/// settings file keeps only [`Profiles::changed`].
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(transparent)]
pub struct Profiles(pub BTreeMap<Capability, Vec<Pick>>);

fn pick(agent: Agent, model: Option<&str>, effort: Option<&str>) -> Pick {
    Pick::new(agent, model, effort)
}

impl Default for Profiles {
    fn default() -> Self {
        let opus = |e| pick(Agent::Claude, Some("opus"), e);
        let sonnet = pick(Agent::Claude, Some("sonnet"), None);
        let sol = |e| pick(Agent::Codex, None, e);
        let terra = pick(Agent::Codex, Some("terra"), None);
        let neon = pick(Agent::Antigravity, None, None);
        let fast_agy = pick(Agent::Antigravity, Some("hydrogen"), None);
        let h = Some("high");
        let mut m = BTreeMap::new();
        m.insert(Capability::Lead, vec![opus(h), sol(h), neon.clone()]);
        m.insert(Capability::Architecture, vec![opus(h), sol(h), neon.clone()]);
        m.insert(Capability::Frontend, vec![sol(None), opus(None), neon.clone()]);
        m.insert(Capability::Backend, vec![opus(None), neon.clone(), sol(None)]);
        for c in [Capability::Testing, Capability::Review, Capability::Docs] {
            m.insert(c, vec![sonnet.clone(), terra.clone(), fast_agy.clone()]);
        }
        m.insert(Capability::Images, vec![sol(None), neon.clone()]);
        m.insert(Capability::AudioVideo, vec![neon.clone()]);
        m.insert(Capability::Research, vec![neon, sonnet, terra]);
        Profiles(m)
    }
}

impl Profiles {
    /// Only the capabilities that differ from the defaults (what the settings file keeps), so a later
    /// version's better defaults still reach every capability the user never changed.
    pub fn changed(&self) -> BTreeMap<Capability, Vec<Pick>> {
        let d = Profiles::default();
        self.0.iter().filter(|(c, list)| d.0.get(c) != Some(*list)).map(|(c, l)| (*c, l.clone())).collect()
    }

    pub fn get(&self, c: Capability) -> &[Pick] {
        self.0.get(&c).map(Vec::as_slice).unwrap_or(&[])
    }

    /// The default list of one capability ("Back to default").
    pub fn default_for(c: Capability) -> Vec<Pick> {
        Profiles::default().0.remove(&c).unwrap_or_default()
    }

    /// Cleans user data: blank models and efforts become None, unknown efforts are dropped, an empty list
    /// goes back to the default, and every capability has a list.
    pub fn clamp(&mut self) {
        let d = Profiles::default();
        for c in Capability::ALL {
            let list = self.0.entry(c).or_default();
            for p in list.iter_mut() {
                p.model = p.model.take().map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
                p.effort = p.effort.take().map(|e| e.trim().to_string()).filter(|e| crate::defaults::EFFORTS.contains(&e.as_str()));
            }
            if list.is_empty() {
                *list = d.get(c).to_vec();
            }
        }
    }
}

/// Starts from the defaults; each capability the file names replaces that capability's list. Unknown
/// capability names and picks with an unknown agent are ignored; a list with no valid pick is ignored.
impl<'de> Deserialize<'de> for Profiles {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        let mut out = Profiles::default();
        let Some(map) = v.as_object() else { return Ok(out) };
        for (k, list) in map {
            let (Some(c), Some(arr)) = (Capability::parse(k), list.as_array()) else { continue };
            let picks: Vec<Pick> = arr.iter().filter_map(|p| serde_json::from_value::<Pick>(p.clone()).ok()).collect();
            if !picks.is_empty() {
                out.0.insert(c, picks);
            }
        }
        Ok(out)
    }
}

/// The newest model of `tier` the agent can run now, as a pick. With no list, the agent's default model if
/// that is the tier; otherwise None.
fn model_of_tier(a: Agent, tier: Tier, av: &Availability, models: &ModelLists) -> Option<Option<String>> {
    let list = models.get(a);
    if list.is_empty() {
        return (default_tier(a) == tier && av.usable_for(a, None)).then_some(None);
    }
    list.iter()
        .filter(|id| !id.to_lowercase().contains("orchestrator"))
        .find(|id| tier_of(a, id) == tier && av.usable_for(a, Some(id)))
        .map(|id| Some(id.clone()))
}

/// The same tier on another usable agent: agents in the original agent's fallback order, each with the
/// newest model of that tier. The effort stays when every agent takes it.
pub fn substitute(p: &Pick, av: &Availability, models: &ModelLists) -> Option<Pick> {
    let tier = p.tier();
    let effort = p.effort.clone().filter(|e| ["low", "medium", "high", "xhigh"].contains(&e.as_str()));
    av.order_after(p.agent).into_iter().filter(|a| av.usable(*a)).find_map(|a| {
        model_of_tier(a, tier, av, models).map(|model| Pick { agent: a, model, effort: effort.clone() })
    })
}

/// The first usable pick of the capability's list; when none is usable, a substitute of the first pick
/// (same tier, another agent). None when the profile is empty or nothing can run.
pub fn route(p: &Profiles, cap: Capability, av: &Availability, models: &ModelLists) -> Option<Pick> {
    let list = p.get(cap);
    for pk in list {
        let r = pk.resolve(models);
        if av.usable_for(r.agent, r.model.as_deref()) {
            return Some(r);
        }
    }
    let first = list.first()?.resolve(models);
    substitute(&first, av, models)
}

/// [`route`] for a reviewer: prefers an agent other than the one that did the work, falls back to the
/// same agent when nothing else is usable.
pub fn route_excluding(p: &Profiles, cap: Capability, av: &Availability, models: &ModelLists, avoid: Agent) -> Option<Pick> {
    route(p, cap, &av.without(avoid), models).or_else(|| route(p, cap, av, models))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(a: Agent, m: Option<&str>, e: Option<&str>) -> Pick {
        Pick::new(a, m, e)
    }

    fn lists() -> ModelLists {
        ModelLists {
            codex: vec!["gpt-6.2-sol".into(), "gpt-6.2-terra".into(), "gpt-6.2-luna".into(), "gpt-6.1-sol".into()],
            claude: vec!["opus".into(), "sonnet".into(), "haiku".into()],
            antigravity: vec!["gemini-4-neon".into(), "gemini-4-carbon".into(), "gemini-4-hydrogen".into(), "claude-sonnet-5".into(), "claude-opus-5-5".into()],
        }
    }

    #[test]
    fn tiers_by_keyword() {
        use Agent::*;
        use Tier::*;
        for (a, m, t) in [
            (Claude, "opus", Strong),
            (Claude, "claude-opus-5-5", Strong),
            (Claude, "sonnet", Balanced),
            (Claude, "haiku", Fast),
            (Codex, "gpt-6.2-sol", Strong),
            (Codex, "gpt-6.2-astra", Strong),
            (Codex, "gpt-6.2-terra", Balanced),
            (Codex, "gpt-6-luna", Fast),
            (Codex, "gpt-9-mystery", Balanced),
            (Antigravity, "gemini-4-neon", Strong),
            (Antigravity, "gemini-4-neon-high", Strong),
            (Antigravity, "gemini-4-argon", Strong),
            (Antigravity, "gemini-pro-orchestrator-neon", Strong),
            (Antigravity, "gemini-4-carbon", Strong),
            (Antigravity, "gemini-4-flash", Fast),
            (Antigravity, "gemini-4-hydrogen-low", Fast),
            (Antigravity, "gemini-4-new", Balanced),
            (Antigravity, "claude-opus-5-5-high", Strong),
            (Antigravity, "claude-sonnet-5", Balanced),
            (Antigravity, "claude-haiku-5", Fast),
            (Antigravity, "gpt-6.2-sol", Strong),
            (Antigravity, "gpt-6-luna", Fast),
        ] {
            assert_eq!(tier_of(a, m), t, "{a:?} {m}");
        }
        assert_eq!(tier_of(Claude, "OPUS"), Strong);
        for a in Agent::ALL {
            assert_eq!(tier_of_pick(a, None), Strong);
            assert_eq!(tier_of_pick(a, Some("  ")), Strong);
        }
    }

    #[test]
    fn capability_keys() {
        assert_eq!(Capability::ALL.len(), 10);
        assert_eq!(serde_json::to_string(&Capability::AudioVideo).unwrap(), "\"audioVideo\"");
        for cap in Capability::ALL {
            assert_eq!(Capability::parse(cap.key()), Some(cap));
            assert_eq!(serde_json::to_string(&cap).unwrap(), format!("\"{}\"", cap.key()));
        }
        assert_eq!(Capability::parse("bogus"), None);
    }

    #[test]
    fn defaults_follow_the_design() {
        let p = Profiles::default();
        assert_eq!(p.0.len(), 10);
        let agents = |cap| p.get(cap).iter().map(|x| x.agent).collect::<Vec<_>>();
        use Agent::*;
        assert_eq!(agents(Capability::Lead), [Claude, Codex, Antigravity]);
        assert_eq!(agents(Capability::Architecture), [Claude, Codex, Antigravity]);
        assert_eq!(agents(Capability::Frontend), [Codex, Claude, Antigravity]);
        assert_eq!(agents(Capability::Backend), [Claude, Antigravity, Codex]);
        for cap in [Capability::Testing, Capability::Review, Capability::Docs] {
            assert_eq!(agents(cap), [Claude, Codex, Antigravity]);
            // the lighter models: Sonnet, Terra and (Gemini 4 has no middle model) Hydrogen
            assert!(p.get(cap).iter().all(|x| x.tier() != Tier::Strong), "{cap:?}");
        }
        assert_eq!(agents(Capability::Images), [Codex, Antigravity]);
        assert_eq!(agents(Capability::AudioVideo), [Antigravity]);
        assert_eq!(agents(Capability::Research), [Antigravity, Claude, Codex]);
        assert_eq!(p.get(Capability::Lead)[0], c(Claude, Some("opus"), Some("high")));
        assert_eq!(p.get(Capability::Lead)[1], c(Codex, None, Some("high")));
        for cap in [Capability::Lead, Capability::Architecture, Capability::Frontend, Capability::Backend] {
            assert_eq!(p.get(cap)[0].tier(), Tier::Strong);
        }
    }

    #[test]
    fn resolve_completes_family_words() {
        let m = lists();
        assert_eq!(c(Agent::Codex, Some("terra"), None).resolve(&m).model.as_deref(), Some("gpt-6.2-terra"));
        assert_eq!(c(Agent::Antigravity, Some("carbon"), Some("low")).resolve(&m), c(Agent::Antigravity, Some("gemini-4-carbon"), Some("low")));
        assert_eq!(c(Agent::Claude, Some("sonnet"), None).resolve(&m).model.as_deref(), Some("sonnet"));
        assert_eq!(c(Agent::Codex, None, None).resolve(&m).model, None);
        // no model list (a new queue) or no match: a bare family word is not a model name, the agent's default runs
        assert_eq!(c(Agent::Codex, Some("terra"), None).resolve(&ModelLists::default()).model, None);
        assert_eq!(c(Agent::Antigravity, Some("hydrogen"), None).resolve(&ModelLists::default()).model, None);
        assert_eq!(c(Agent::Codex, Some("zzz"), None).resolve(&m).model, None);
        // Claude's family words are real aliases; full ids are kept as they are
        assert_eq!(c(Agent::Claude, Some("haiku"), None).resolve(&ModelLists::default()).model.as_deref(), Some("haiku"));
        assert_eq!(c(Agent::Codex, Some("gpt-7-nova"), None).resolve(&m).model.as_deref(), Some("gpt-7-nova"));
    }

    #[test]
    fn route_with_three_agents_takes_the_first_pick() {
        let p = Profiles::default();
        let av = Availability::all_usable();
        let m = lists();
        assert_eq!(route(&p, Capability::Lead, &av, &m), Some(c(Agent::Claude, Some("opus"), Some("high"))));
        assert_eq!(route(&p, Capability::Frontend, &av, &m).unwrap().agent, Agent::Codex);
        assert_eq!(route(&p, Capability::Review, &av, &m), Some(c(Agent::Claude, Some("sonnet"), None)));
        assert_eq!(route(&p, Capability::AudioVideo, &av, &m).unwrap().agent, Agent::Antigravity);
    }

    #[test]
    fn route_with_two_agents_skips_the_unusable_one() {
        let p = Profiles::default();
        let m = lists();
        let av = Availability::all_usable().without(Agent::Claude);
        assert_eq!(route(&p, Capability::Lead, &av, &m), Some(c(Agent::Codex, None, Some("high"))));
        assert_eq!(route(&p, Capability::Review, &av, &m).unwrap(), c(Agent::Codex, Some("gpt-6.2-terra"), None));
        let av = Availability::all_usable().without(Agent::Codex);
        assert_eq!(route(&p, Capability::Frontend, &av, &m).unwrap().agent, Agent::Claude);
    }

    #[test]
    fn route_with_one_agent_substitutes_by_tier() {
        let p = Profiles::default();
        let m = lists();
        // only Codex: Review (Balanced) -> terra
        let av = Availability::all_usable().only(&[Agent::Codex]);
        assert_eq!(route(&p, Capability::Review, &av, &m).unwrap(), c(Agent::Codex, Some("gpt-6.2-terra"), None));
        assert_eq!(route(&p, Capability::Lead, &av, &m).unwrap().agent, Agent::Codex);
        // only Claude: Images lists Codex, Antigravity -> Claude, Strong => opus (newest strong in the list)
        let av = Availability::all_usable().only(&[Agent::Claude]);
        assert_eq!(route(&p, Capability::Images, &av, &m).unwrap(), c(Agent::Claude, Some("opus"), None));
        // only Antigravity: Testing -> its listed fast model, Hydrogen
        let av = Availability::all_usable().only(&[Agent::Antigravity]);
        let r = route(&p, Capability::Testing, &av, &m).unwrap();
        assert_eq!((r.agent, r.model.as_deref()), (Agent::Antigravity, Some("gemini-4-hydrogen")));
        assert_eq!(usable_tier(&r), Tier::Fast);
    }

    fn usable_tier(p: &Pick) -> Tier {
        p.tier()
    }

    #[test]
    fn route_with_no_agent_is_none() {
        let p = Profiles::default();
        let av = Availability::all_usable().only(&[]);
        assert_eq!(av.usable_count(), 0);
        for cap in Capability::ALL {
            assert_eq!(route(&p, cap, &av, &lists()), None);
        }
    }

    #[test]
    fn substitute_keeps_the_tier_and_follows_fallback_order() {
        let m = lists();
        let av = Availability::all_usable();
        let strong = c(Agent::Claude, Some("opus"), Some("high"));
        // default order after Claude: Codex, Antigravity
        let s = substitute(&strong, &av, &m).unwrap();
        assert_eq!((s.agent, s.model.as_deref(), s.effort.as_deref()), (Agent::Codex, Some("gpt-6.2-sol"), Some("high")));
        // Claude's fallbackOrder prefers Antigravity
        let mut settings = Settings::default();
        settings.agents.claude.fallback_order = vec!["antigravity".into()];
        let av2 = Availability::from_data(&settings, &[], &[], Local::now());
        let s = substitute(&strong, &av2, &m).unwrap();
        assert_eq!((s.agent, s.model.as_deref()), (Agent::Antigravity, Some("gemini-4-neon")));
        // fast stays fast
        let fast = c(Agent::Claude, Some("haiku"), None);
        assert_eq!(substitute(&fast, &av, &m).unwrap(), c(Agent::Codex, Some("gpt-6.2-luna"), None));
        assert_eq!(substitute(&fast, &av.without(Agent::Codex), &m).unwrap(), c(Agent::Antigravity, Some("gemini-4-hydrogen"), None));
        // never the same agent
        assert_eq!(substitute(&strong, &av.only(&[Agent::Claude]), &m), None);
        // an effort not every agent takes is dropped
        let max = c(Agent::Claude, Some("opus"), Some("max"));
        assert_eq!(substitute(&max, &av, &m).unwrap().effort, None);
    }

    #[test]
    fn substitute_without_model_lists_uses_the_default_only_when_the_tier_fits() {
        let none = ModelLists::default();
        let av = Availability::all_usable();
        let strong = c(Agent::Claude, Some("opus"), None);
        assert_eq!(substitute(&strong, &av, &none).unwrap(), c(Agent::Codex, None, None));
        let balanced = c(Agent::Claude, Some("sonnet"), None);
        assert_eq!(substitute(&balanced, &av, &none), None);
    }

    #[test]
    fn antigravity_lanes_gate_third_party_models() {
        let mut settings = Settings::default();
        settings.agents.antigravity.stop_left_weekly = 5.0;
        let spent = Limits {
            primary_used: 99.0,
            primary_resets_at: Some(Local::now().timestamp() + 3600),
            weekly_used: None,
            weekly_resets_at: None,
            primary_window_mins: None,
            weekly_window_mins: None,
            source: "run".into(),
            at: String::new(),
        };
        let av = Availability::from_data(&settings, &[], &[(Lane::AntigravityThird, Some(spent))], Local::now());
        assert!(av.usable(Agent::Antigravity));
        assert!(av.usable_for(Agent::Antigravity, Some("gemini-4-neon")));
        assert!(!av.usable_for(Agent::Antigravity, Some("claude-opus-5-5")));
        assert!(av.left(Agent::Antigravity, Some("claude-opus-5-5")).unwrap() < 5.0);
        // routing a Strong substitute on Antigravity does not pick the spent third-party pool
        let m = ModelLists { antigravity: vec!["claude-opus-5-5".into(), "gemini-4-neon".into()], ..Default::default() };
        let s = substitute(&c(Agent::Claude, Some("opus"), None), &av.without(Agent::Codex), &m).unwrap();
        assert_eq!(s.model.as_deref(), Some("gemini-4-neon"));
    }

    #[test]
    fn availability_reads_the_queue_gate() {
        let mut settings = Settings::default();
        settings.agents.codex.enabled = false;
        let now = Local::now();
        let weekly_spent = Limits {
            primary_used: 10.0,
            primary_resets_at: Some(now.timestamp() + 3600),
            weekly_used: Some(97.0),
            weekly_resets_at: Some(now.timestamp() + 86_400),
            primary_window_mins: None,
            weekly_window_mins: None,
            source: "run".into(),
            at: String::new(),
        };
        let av = Availability::from_data(&settings, &[(Agent::Antigravity, false)], &[(Lane::Claude, Some(weekly_spent))], now);
        assert!(!av.usable(Agent::Codex), "disabled");
        assert!(!av.usable(Agent::Claude), "weekly stop");
        assert!(!av.usable(Agent::Antigravity), "not signed in");
        assert_eq!(av.usable_count(), 0);
        assert_eq!(av.left(Agent::Claude, None).map(|x| x.round()), Some(3.0));
        assert_eq!(av.left_5h(Agent::Claude, None).map(|x| x.round()), Some(90.0));
        assert_eq!(av.left_weekly(Agent::Claude, None).map(|x| x.round()), Some(3.0));
        assert_eq!(av.left(Agent::Codex, None), None);
    }

    #[test]
    fn reviewer_avoids_the_worker_agent() {
        let p = Profiles::default();
        let m = lists();
        let av = Availability::all_usable();
        let r = route_excluding(&p, Capability::Review, &av, &m, Agent::Claude).unwrap();
        assert_eq!(r.agent, Agent::Codex);
        let r = route_excluding(&p, Capability::Review, &av, &m, Agent::Codex).unwrap();
        assert_eq!(r.agent, Agent::Claude);
        // only one agent: the same agent reviews
        let one = av.only(&[Agent::Claude]);
        assert_eq!(route_excluding(&p, Capability::Review, &one, &m, Agent::Claude).unwrap().agent, Agent::Claude);
        // none: nothing
        assert_eq!(route_excluding(&p, Capability::Review, &av.only(&[]), &m, Agent::Claude), None);
    }

    #[test]
    fn settings_default_and_roundtrip() {
        let s = Settings::default();
        assert_eq!(s.capabilities, Profiles::default());
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains("\"audioVideo\""));
        let back: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(back, s);
        let mut custom = Settings::default();
        custom.capabilities.0.insert(Capability::Docs, vec![c(Agent::Codex, Some("gpt-6.2-luna"), Some("low"))]);
        let back: Settings = serde_json::from_str(&serde_json::to_string(&custom).unwrap()).unwrap();
        assert_eq!(back, custom);
    }

    #[test]
    fn partial_user_maps_merge_over_defaults() {
        let s: Settings = serde_json::from_str(
            r#"{"capabilities": {"docs": [{"agent": "codex", "model": "x", "effort": "low"}, {"agent": "bogus"}], "nonsense": [], "review": [], "lead": "bad"}}"#,
        )
        .unwrap();
        assert_eq!(s.capabilities.get(Capability::Docs), [c(Agent::Codex, Some("x"), Some("low"))]);
        assert_eq!(s.capabilities.get(Capability::Review), Profiles::default().get(Capability::Review));
        assert_eq!(s.capabilities.get(Capability::Lead), Profiles::default().get(Capability::Lead));
        assert_eq!(s.capabilities.0.len(), 10);
        let s: Settings = serde_json::from_str(r#"{"capabilities": 5}"#).unwrap();
        assert_eq!(s.capabilities, Profiles::default());
    }

    #[test]
    fn settings_file_load_save_and_clamp() {
        let t = tempfile::tempdir().unwrap();
        let qp = QueuePaths::new(t.path().join("q"));
        qp.init().unwrap();
        std::fs::write(&qp.settings, r#"{"capabilities": {"testing": [{"agent": "claude", "model": " ", "effort": "huge"}]}}"#).unwrap();
        let s = Settings::load(&qp);
        assert_eq!(s.capabilities.get(Capability::Testing), [c(Agent::Claude, None, None)]);
        assert_eq!(s.capabilities.get(Capability::Lead), Profiles::default().get(Capability::Lead));
        Settings::save(&qp, &s).unwrap();
        assert_eq!(Settings::load(&qp), s);
        // models loader: cached files
        std::fs::write(&qp.models, r#"{"models":[{"id":"gpt-6.2-sol"},{"id":"gpt-6-luna"}]}"#).unwrap();
        std::fs::write(qp.data.join("models-claude.json"), r#"{"models":[{"id":"opus"},{"id":"sonnet"}]}"#).unwrap();
        let m = ModelLists::load(&qp);
        assert_eq!(m.codex, ["gpt-6.2-sol", "gpt-6-luna"]);
        assert_eq!(m.claude, ["opus", "sonnet"]);
        assert!(m.antigravity.is_empty());
        let av = Availability::load(&qp, &[]);
        assert_eq!(av.usable_count(), 3);
    }

    #[test]
    fn only_changed_capabilities_are_kept() {
        let mut p = Profiles::default();
        assert!(p.changed().is_empty());
        p.0.insert(Capability::Frontend, vec![Pick::new(Agent::Claude, Some("sonnet"), None)]);
        assert_eq!(p.changed().keys().collect::<Vec<_>>(), vec![&Capability::Frontend]);
        let back: Profiles = serde_json::from_value(serde_json::to_value(p.changed()).unwrap()).unwrap();
        assert_eq!(back, p);
    }
}

//! The orchestrator: one job (`agent: orchestrator`) that a lead model plans, several workers carry out in
//! waves, and Dawnrun's own code schedules, isolates (git worktrees), merges, tests and has reviewed.
//!
//! - [`Orchestra`] is the job's configuration (lead, worker pool, plan approval, isolation, test command).
//! - [`plan`] is the lead's JSON plan, its validation and the prompts.
//! - [`schedule`] is the pure DAG/wave scheduler; [`routing`] picks an agent for a task.
//! - [`gitiso`] gives every writing task its own git worktree and merges them one by one.
//! - [`state`] is `orchestra.json`, which the window reads; [`run`] runs a job to the end.

pub mod gitiso;
pub mod plan;
pub mod routing;
pub mod run;
pub mod schedule;
pub mod state;

use serde::de::{Deserializer, Error as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::capabilities::{Capability, Pick};
use crate::manifest::Item;
use crate::queue::Agent;

pub use run::{approve_plan, cleanup_job, reject_plan, run_job, Env};
pub use state::{read_state, OrchestraState};

/// The `agent:` value of an orchestrator job.
pub const AGENT_NAME: &str = "orchestrator";

/// The job is an orchestrator job.
pub fn is_orchestrator(item: &Item) -> bool {
    item.agent.as_deref().is_some_and(is_orchestrator_name)
}

pub fn is_orchestrator_name(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(AGENT_NAME)
}

/// Tasks at the same time unless the user names a number: the plan's width decides, up to this many. Evidence
/// (09.12.2026 research): gains from parallel coding agents flatten at about 3-6 (Claude Code teams "start with
/// 3-5"; Codex caps subagents at 6 by default).
pub const AUTO_PARALLEL: u32 = 6;
/// The most copies of one worker a job may ask for.
pub const HARD_MAX: u32 = 24;

// ---------------------------------------------------------------- configuration

/// Who leads: Dawnrun picks from the "lead" capability, or the user names a pick.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Lead {
    #[default]
    Auto,
    Pick(Pick),
}

/// One line of the worker pool: a pick that may run `count` tasks at the same time (a swarm).
#[derive(Clone, Debug, PartialEq)]
pub struct Worker {
    pub pick: Pick,
    /// 0 = as many as the plan needs, up to [`AUTO_PARALLEL`].
    pub count: u32,
    /// What this worker is meant for (ranks it first for that capability).
    pub capability: Option<Capability>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Workers {
    #[default]
    Auto,
    List(Vec<Worker>),
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    #[default]
    Auto,
    Shared,
}

/// How the pool is meant. A block without it (written before 0.8) runs its worker counts as they are.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// A lead and different workers; independent tasks run side by side, worker counts do not matter.
    Orchestra,
    /// A lead and copies of one model; the plan is cut wide.
    Swarm,
}

/// The `orchestra` block of a job.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Orchestra {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    pub lead: Lead,
    pub workers: Workers,
    /// Pause after planning until the plan is approved (see [`approve_plan`]).
    pub approve_plan: bool,
    pub isolation: Isolation,
    /// A command that must pass in the finished result (the plan may name one too).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
}

impl Orchestra {
    pub fn is_swarm(&self) -> bool {
        self.mode == Some(Mode::Swarm)
    }

    /// How the lead should cut the plan.
    pub(crate) fn cut(&self) -> plan::Cut {
        match &self.workers {
            _ if !self.is_swarm() => plan::Cut::ByGoal,
            Workers::List(l) if l.iter().all(|w| w.count > 0) => plan::Cut::Wide,
            _ => plan::Cut::WideBySize,
        }
    }

    /// Parses and validates a JSON block (unknown agent names are rejected).
    pub fn from_json(text: &str) -> Result<Orchestra, String> {
        let mut o: Orchestra = serde_json::from_str(text.trim()).map_err(|e| e.to_string())?;
        o.test = o.test.take().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        Ok(o)
    }
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn pick_of(v: &Value) -> Result<Pick, String> {
    let name = text(v, "agent").ok_or("a pick needs an agent")?;
    let agent = Agent::parse(&name).ok_or_else(|| format!("unknown agent \"{name}\""))?;
    let effort = text(v, "effort").map(|e| e.to_lowercase()).filter(|e| crate::defaults::EFFORTS.contains(&e.as_str()));
    Ok(Pick { agent, model: text(v, "model"), effort })
}

pub(crate) fn pick_json(p: &Pick) -> Value {
    let mut v = json!({"agent": p.agent.key()});
    if let Some(m) = &p.model {
        v["model"] = json!(m);
    }
    if let Some(e) = &p.effort {
        v["effort"] = json!(e);
    }
    v
}

impl<'de> Deserialize<'de> for Lead {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match Value::deserialize(d)? {
            Value::Null => Ok(Lead::Auto),
            Value::String(s) if s.trim().eq_ignore_ascii_case("auto") => Ok(Lead::Auto),
            v @ Value::Object(_) => pick_of(&v).map(Lead::Pick).map_err(D::Error::custom),
            _ => Err(D::Error::custom("lead must be \"auto\" or {agent, model, effort}")),
        }
    }
}

impl Serialize for Lead {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Lead::Auto => s.serialize_str("auto"),
            Lead::Pick(p) => pick_json(p).serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Workers {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match Value::deserialize(d)? {
            Value::Null => Ok(Workers::Auto),
            Value::String(s) if s.trim().eq_ignore_ascii_case("auto") => Ok(Workers::Auto),
            Value::Array(items) => {
                let mut list = Vec::new();
                for v in &items {
                    let pick = pick_of(v).map_err(D::Error::custom)?;
                    let count = v.get("count").and_then(Value::as_u64).unwrap_or(1).min(HARD_MAX as u64) as u32;
                    let capability = match text(v, "capability") {
                        None => None,
                        Some(c) => Some(Capability::parse(&c).ok_or_else(|| D::Error::custom(format!("unknown capability \"{c}\"")))?),
                    };
                    list.push(Worker { pick, count, capability });
                }
                Ok(if list.is_empty() { Workers::Auto } else { Workers::List(list) })
            }
            _ => Err(D::Error::custom("workers must be \"auto\" or a list of {agent, model, effort, count, capability}")),
        }
    }
}

impl Serialize for Workers {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Workers::Auto => s.serialize_str("auto"),
            Workers::List(list) => {
                let items: Vec<Value> = list
                    .iter()
                    .map(|w| {
                        let mut v = pick_json(&w.pick);
                        v["count"] = json!(w.count);
                        if let Some(c) = w.capability {
                            v["capability"] = json!(c.key());
                        }
                        v
                    })
                    .collect();
                items.serialize(s)
            }
        }
    }
}

// ---------------------------------------------------------------- preview

/// One pick of the new-job panel with what would really run: the pick itself when it is usable, else its
/// substitute (same tier, another agent). `instead` None with `usable` false = nothing can stand in.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewEntry {
    pub pick: Pick,
    pub tier: crate::capabilities::Tier,
    pub usable: bool,
    pub instead: Option<Pick>,
}

/// What the new-job panel shows for an orchestra block: the lead (the automatic one is routed from the
/// "lead" capability) and one entry per worker line. No agent is called.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub lead: Option<PreviewEntry>,
    pub workers: Vec<PreviewEntry>,
    /// Who would do a task of each kind (the plan's approval view shows it).
    pub routes: Vec<PreviewRoute>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRoute {
    pub capability: Capability,
    pub pick: Pick,
    pub tier: crate::capabilities::Tier,
    /// The pick that was wanted when it cannot be used.
    pub substituted_from: Option<Pick>,
    pub by_lead: bool,
}

fn preview_entry(p: &Pick, av: &crate::capabilities::Availability, models: &crate::capabilities::ModelLists) -> PreviewEntry {
    let pick = p.resolve(models);
    let usable = av.usable_for(pick.agent, pick.model.as_deref());
    let instead = if usable { None } else { crate::capabilities::substitute(&pick, av, models) };
    PreviewEntry { tier: pick.tier(), pick, usable, instead }
}

pub fn preview(o: &Orchestra, av: &crate::capabilities::Availability, models: &crate::capabilities::ModelLists, profiles: &crate::capabilities::Profiles) -> Preview {
    let lead = match &o.lead {
        Lead::Pick(p) => Some(preview_entry(p, av, models)),
        Lead::Auto => crate::capabilities::route(profiles, Capability::Lead, av, models).map(|p| preview_entry(&p, av, models)),
    };
    let workers = match &o.workers {
        Workers::Auto => Vec::new(),
        Workers::List(list) => list.iter().map(|w| preview_entry(&w.pick, av, models)).collect(),
    };
    let lead_pick = lead.as_ref().map(|l| l.instead.clone().unwrap_or_else(|| l.pick.clone())).unwrap_or_else(|| Pick::new(Agent::Claude, Some("opus"), None).resolve(models));
    let layout = routing::Layout::new(o, lead_pick, models);
    let ctx = routing::Ctx { profiles, av, models };
    let routes = Capability::ALL
        .into_iter()
        .filter(|c| *c != Capability::Lead)
        .filter_map(|capability| match routing::assign(capability, &layout, &ctx, &|_| true) {
            routing::Assign::Run(c) => Some(PreviewRoute { capability, tier: c.pick.tier(), pick: c.pick, substituted_from: c.substituted_from, by_lead: c.by_lead }),
            routing::Assign::Wait => None,
        })
        .collect();
    Preview { lead, workers, routes }
}

/// For the manifest: an invalid block reads as "not set" instead of dropping the whole job.
pub(crate) fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Orchestra>, D::Error> {
    Ok(Option::<Value>::deserialize(d)?.and_then(|v| serde_json::from_value::<Orchestra>(v).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_auto_words() {
        let o = Orchestra::from_json("{}").unwrap();
        assert_eq!(o, Orchestra::default());
        let o = Orchestra::from_json(r#"{"lead":"auto","workers":"Auto","isolation":"shared","approvePlan":true,"test":"  npm test "}"#).unwrap();
        assert_eq!((o.isolation, o.approve_plan, o.test.as_deref()), (Isolation::Shared, true, Some("npm test")));
    }

    #[test]
    fn workers_and_lead_picks() {
        let o = Orchestra::from_json(
            r#"{"lead":{"agent":"codex","effort":"High"},"workers":[{"agent":"agy","model":"carbon","count":30},{"agent":"claude","model":"sonnet","count":0,"capability":"testing"}]}"#,
        )
        .unwrap();
        assert_eq!(o.lead, Lead::Pick(Pick::new(Agent::Codex, None, Some("high"))));
        let Workers::List(w) = &o.workers else { panic!() };
        assert_eq!((w[0].pick.agent, w[0].count), (Agent::Antigravity, 24));
        assert_eq!((w[1].count, w[1].capability), (0, Some(Capability::Testing)));
        // round trip
        assert_eq!(Orchestra::from_json(&serde_json::to_string(&o).unwrap()).unwrap(), o);
    }

    #[test]
    fn preview_names_the_substitute_of_an_unusable_pick() {
        use crate::capabilities::{Availability, ModelLists, Profiles};
        let models = ModelLists { codex: vec!["gpt-6.2-sol".into(), "gpt-6.2-terra".into()], claude: vec!["opus".into(), "sonnet".into()], antigravity: vec![] };
        let o = Orchestra::from_json(r#"{"workers":[{"agent":"codex","model":"terra","count":3},{"agent":"claude","model":"sonnet"}]}"#).unwrap();
        let all = preview(&o, &Availability::all_usable(), &models, &Profiles::default());
        assert!(all.lead.is_some() && all.workers.iter().all(|w| w.usable && w.instead.is_none()));
        let no_codex = preview(&o, &Availability::all_usable().without(Agent::Codex), &models, &Profiles::default());
        assert!(!no_codex.workers[0].usable);
        assert_eq!(no_codex.workers[0].instead.as_ref().map(|p| p.agent), Some(Agent::Claude));
        assert!(no_codex.workers[1].usable);
        // every kind of work has a route; with Codex off the Terra line is replaced by its stand-in
        assert_eq!(all.routes.len(), 9);
        let testing = no_codex.routes.iter().find(|r| r.capability == Capability::Testing).unwrap();
        assert_ne!(testing.pick.agent, Agent::Codex);
    }

    #[test]
    fn unknown_agent_or_capability_is_rejected() {
        assert!(Orchestra::from_json(r#"{"lead":{"agent":"gemini"}}"#).unwrap_err().contains("unknown agent"));
        assert!(Orchestra::from_json(r#"{"workers":[{"agent":"claude","capability":"magic"}]}"#).is_err());
        assert!(Orchestra::from_json(r#"{"workers":[{"count":2}]}"#).is_err());
        assert!(Orchestra::from_json(r#"{"isolation":"weird"}"#).is_err());
    }
}

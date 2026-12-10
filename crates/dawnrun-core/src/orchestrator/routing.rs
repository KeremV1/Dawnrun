//! Which agent runs which task. Pure functions over the capability profiles and what is available now.
//!
//! - Automatic pool: [`capabilities::route`] per task capability.
//! - User pool: the entry that suits the capability best (declared capability, then the profile order of that
//!   capability by agent and tier); an entry with no free slot is skipped; an unusable entry is replaced by a
//!   same-tier [`capabilities::substitute`].
//! - Nothing usable: the lead does the task.

use crate::capabilities::{route, substitute, Availability, Capability, ModelLists, Pick, Profiles, Tier};

use super::plan::PoolLine;
use super::{Mode, Orchestra, Worker, Workers, AUTO_PARALLEL};

/// A worker entry with its pick completed to a real model id.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub pick: Pick,
    pub count: u32,
    pub capability: Option<Capability>,
}

/// The slots tasks run in: the user's pool lines (or one automatic slot) and the lead's own slot.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub entries: Vec<Entry>,
    /// Automatic pool: `entries` is empty and slot 0 takes any task.
    pub auto: bool,
    pub lead: Pick,
    /// The workers have no counts of their own: this many tasks run at once, on whichever worker fits.
    pub shared_total: Option<u32>,
}

impl Layout {
    pub fn new(o: &Orchestra, lead: Pick, models: &ModelLists) -> Layout {
        match &o.workers {
            Workers::Auto => Layout { entries: Vec::new(), auto: true, lead, shared_total: None },
            Workers::List(list) => {
                let shared_total = (o.mode == Some(Mode::Orchestra) || list.iter().any(|w| w.count == 0)).then_some(AUTO_PARALLEL);
                let entry = |w: &Worker| Entry { pick: w.pick.resolve(models), count: shared_total.unwrap_or(w.count), capability: w.capability };
                Layout { entries: list.iter().map(entry).collect(), auto: false, lead, shared_total }
            }
        }
    }

    /// Slot number of the lead.
    pub fn lead_slot(&self) -> usize {
        if self.auto { 1 } else { self.entries.len() }
    }

    /// Slot capacities for the scheduler; `auto_cap` is the capacity of the automatic slot.
    pub fn caps(&self, auto_cap: usize) -> Vec<usize> {
        if self.auto {
            vec![auto_cap, 1]
        } else {
            self.entries.iter().map(|e| e.count as usize).chain([1]).collect()
        }
    }

    /// The pool's total size (None for an automatic pool).
    pub fn pool_total(&self) -> Option<u32> {
        (!self.auto).then(|| self.shared_total.unwrap_or_else(|| self.entries.iter().map(|e| e.count).sum()))
    }
}

pub struct Ctx<'a> {
    pub profiles: &'a Profiles,
    pub av: &'a Availability,
    pub models: &'a ModelLists,
}

impl Ctx<'_> {
    pub fn usable(&self, p: &Pick) -> bool {
        self.av.usable_for(p.agent, p.model.as_deref())
    }
}

/// What the scheduler is told for a ready task.
#[derive(Clone, Debug, PartialEq)]
pub enum Assign {
    Run(Choice),
    /// Every suitable slot is busy: try again when one frees up.
    Wait,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub slot: usize,
    pub pick: Pick,
    /// The pick that was wanted, when it could not be used.
    pub substituted_from: Option<Pick>,
    /// The lead does the task itself.
    pub by_lead: bool,
}

/// Pool entries, best first, for a task of this capability.
pub fn rank_pool(entries: &[Entry], cap: Capability, profiles: &Profiles, models: &ModelLists) -> Vec<usize> {
    let wanted: Vec<Pick> = profiles.get(cap).iter().map(|p| p.resolve(models)).collect();
    let score = |e: &Entry| -> usize {
        let base = if e.capability == Some(cap) {
            0
        } else {
            let by_tier = wanted.iter().position(|w| w.agent == e.pick.agent && w.tier() == e.pick.tier());
            let by_agent = wanted.iter().position(|w| w.agent == e.pick.agent);
            1 + by_tier.map(|i| i * 2).or(by_agent.map(|i| i * 2 + 1)).unwrap_or(100)
        };
        // an entry reserved for another kind of work comes last
        base + if e.capability.is_some_and(|c| c != cap) { 50 } else { 0 }
    };
    let mut idx: Vec<usize> = (0..entries.len()).collect();
    idx.sort_by_key(|i| (score(&entries[*i]), *i));
    idx
}

/// Picks the slot and agent for a ready task. `slot_free(i)` tells whether slot `i` has a free place.
pub fn assign(cap: Capability, layout: &Layout, ctx: &Ctx, slot_free: &dyn Fn(usize) -> bool) -> Assign {
    let lead = || assign_lead(layout, ctx, slot_free);
    if layout.auto {
        if !slot_free(0) {
            return Assign::Wait;
        }
        let first = ctx.profiles.get(cap).first().map(|p| p.resolve(ctx.models));
        return match route(ctx.profiles, cap, ctx.av, ctx.models) {
            Some(pick) => {
                let from = first.filter(|f| *f != pick);
                Assign::Run(Choice { slot: 0, pick, substituted_from: from, by_lead: false })
            }
            None => lead(),
        };
    }
    let mut busy = false;
    for i in rank_pool(&layout.entries, cap, ctx.profiles, ctx.models) {
        if !slot_free(i) {
            busy = true;
            continue;
        }
        let want = &layout.entries[i].pick;
        if ctx.usable(want) {
            return Assign::Run(Choice { slot: i, pick: want.clone(), substituted_from: None, by_lead: false });
        }
        if let Some(s) = substitute(want, ctx.av, ctx.models) {
            return Assign::Run(Choice { slot: i, pick: s, substituted_from: Some(want.clone()), by_lead: false });
        }
    }
    if busy {
        return Assign::Wait;
    }
    lead()
}

/// The lead does the task: its own pick; when that is not usable the same tier elsewhere; as a last resort the lead anyway.
pub fn assign_lead(layout: &Layout, ctx: &Ctx, slot_free: &dyn Fn(usize) -> bool) -> Assign {
    let slot = layout.lead_slot();
    if !slot_free(slot) {
        return Assign::Wait;
    }
    let (pick, from) = if ctx.usable(&layout.lead) {
        (layout.lead.clone(), None)
    } else {
        match substitute(&layout.lead, ctx.av, ctx.models) {
            Some(s) => (s, Some(layout.lead.clone())),
            None => (layout.lead.clone(), None),
        }
    };
    Assign::Run(Choice { slot, pick, substituted_from: from, by_lead: true })
}

/// The pick to use after `failed` hit its quota in the middle of a run: the same tier on another agent.
pub fn after_quota(failed: &Pick, ctx: &Ctx) -> Option<Pick> {
    substitute(failed, &ctx.av.without(failed.agent), ctx.models)
}

fn tier_word(t: Tier) -> &'static str {
    match t {
        Tier::Strong => "strong",
        Tier::Balanced => "balanced",
        Tier::Fast => "fast",
    }
}

/// "Claude · sonnet · balanced"
pub fn describe(p: &Pick) -> String {
    let mut s = p.agent.name().to_string();
    if let Some(m) = &p.model {
        s.push_str(&format!(" · {m}"));
    }
    s.push_str(&format!(" · {}", tier_word(p.tier())));
    s
}

/// The pool as the lead hears about it while planning.
pub fn pool_lines(layout: &Layout, ctx: &Ctx, auto_count: u32) -> Vec<PoolLine> {
    let caps = || Capability::ALL.into_iter().filter(|c| *c != Capability::Lead);
    if layout.auto {
        let mut lines: Vec<(Pick, Vec<Capability>)> = Vec::new();
        for c in caps() {
            let Some(p) = route(ctx.profiles, c, ctx.av, ctx.models) else { continue };
            match lines.iter_mut().find(|(x, _)| *x == p) {
                Some((_, v)) => v.push(c),
                None => lines.push((p, vec![c])),
            }
        }
        return lines.into_iter().map(|(p, good_for)| PoolLine { who: describe(&p), count: auto_count, good_for }).collect();
    }
    let ranked: Vec<(Capability, usize)> = caps().filter_map(|c| rank_pool(&layout.entries, c, ctx.profiles, ctx.models).first().map(|i| (c, *i))).collect();
    layout
        .entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let mut good_for: Vec<Capability> = ranked.iter().filter(|(_, b)| *b == i).map(|(c, _)| *c).collect();
            if let Some(c) = e.capability {
                good_for.retain(|x| *x != c);
                good_for.insert(0, c);
            }
            PoolLine { who: describe(&e.pick), count: e.count, good_for }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Agent;

    fn models() -> ModelLists {
        ModelLists {
            codex: vec!["gpt-6.2-sol".into(), "gpt-6.2-terra".into(), "gpt-6.2-luna".into()],
            claude: vec!["opus".into(), "sonnet".into(), "haiku".into()],
            antigravity: vec!["gemini-4-neon".into(), "gemini-4-carbon".into(), "gemini-4-hydrogen".into()],
        }
    }

    fn pk(a: Agent, m: Option<&str>) -> Pick {
        Pick::new(a, m, None)
    }

    fn run(layout: &Layout, cap: Capability, av: &Availability, free: &dyn Fn(usize) -> bool) -> Assign {
        let (p, m) = (Profiles::default(), models());
        assign(cap, layout, &Ctx { profiles: &p, av, models: &m }, free)
    }

    fn choice(a: Assign) -> Choice {
        match a {
            Assign::Run(c) => c,
            Assign::Wait => panic!("expected a choice"),
        }
    }

    fn auto_layout() -> Layout {
        Layout::new(&Orchestra::default(), pk(Agent::Claude, Some("opus")), &models())
    }

    #[test]
    fn auto_with_three_two_one_agents() {
        let all = |_: usize| true;
        let l = auto_layout();
        // three: Testing goes to Claude Sonnet (first of its list), Frontend to Codex Sol
        let av3 = Availability::all_usable();
        assert_eq!(choice(run(&l, Capability::Testing, &av3, &all)).pick.agent, Agent::Claude);
        assert_eq!(choice(run(&l, Capability::Frontend, &av3, &all)).pick.agent, Agent::Codex);
        // two (no Codex): Frontend falls to Claude Opus (its second pick), no substitution needed
        let av2 = av3.without(Agent::Codex);
        let c = choice(run(&l, Capability::Frontend, &av2, &all));
        assert_eq!((c.pick.agent, c.pick.model.as_deref()), (Agent::Claude, Some("opus")));
        // one (Claude only): Images (Codex, Antigravity) are substituted by a same-tier Claude model
        let av1 = av3.only(&[Agent::Claude]);
        let c = choice(run(&l, Capability::Images, &av1, &all));
        assert_eq!(c.pick.agent, Agent::Claude);
        assert_eq!(c.substituted_from.map(|p| p.agent), Some(Agent::Codex));
        let c = choice(run(&l, Capability::Docs, &av1, &all));
        assert_eq!((c.pick.agent, c.substituted_from), (Agent::Claude, None));
    }

    #[test]
    fn nothing_usable_means_the_lead_does_it() {
        let c = choice(run(&auto_layout(), Capability::Docs, &Availability::all_usable().only(&[]), &|_| true));
        assert!(c.by_lead);
        assert_eq!(c.slot, 1);
        // the lead's slot busy: wait
        assert_eq!(run(&auto_layout(), Capability::Docs, &Availability::all_usable().only(&[]), &|s| s != 1), Assign::Wait);
        // the automatic slot busy: wait
        assert_eq!(run(&auto_layout(), Capability::Docs, &Availability::all_usable(), &|s| s != 0), Assign::Wait);
    }

    #[test]
    fn lead_sol_with_a_terra_swarm() {
        let workers = Workers::List(vec![Worker { pick: pk(Agent::Codex, Some("terra")), count: 3, capability: None }]);
        let l = Layout::new(&Orchestra { workers, ..Orchestra::default() }, pk(Agent::Codex, None), &models());
        assert_eq!(l.entries[0].pick.model.as_deref(), Some("gpt-6.2-terra"));
        assert_eq!((l.caps(4), l.pool_total(), l.lead_slot()), (vec![3, 1], Some(3), 1));
        let av = Availability::all_usable();
        // every task goes to the Terra entry while it has room
        for cap in [Capability::Backend, Capability::Frontend, Capability::Testing] {
            let c = choice(run(&l, cap, &av, &|_| true));
            assert_eq!((c.slot, c.pick.model.as_deref(), c.by_lead), (0, Some("gpt-6.2-terra"), false));
        }
        // the entry is full: wait (do not hand a task to the lead while workers are just busy)
        assert_eq!(run(&l, Capability::Backend, &av, &|s| s != 0), Assign::Wait);
    }

    #[test]
    fn lead_opus_with_sonnet_pair_and_terra() {
        let workers = Workers::List(vec![
            Worker { pick: pk(Agent::Claude, Some("sonnet")), count: 2, capability: None },
            Worker { pick: pk(Agent::Codex, Some("terra")), count: 1, capability: Some(Capability::Frontend) },
        ]);
        let l = Layout::new(&Orchestra { workers, ..Orchestra::default() }, pk(Agent::Claude, Some("opus")), &models());
        let av = Availability::all_usable();
        // Frontend: the Terra entry is declared for it
        assert_eq!(choice(run(&l, Capability::Frontend, &av, &|_| true)).slot, 1);
        // Backend: the Terra entry is reserved for frontend, Sonnet (Claude is in Backend's list) wins
        assert_eq!(choice(run(&l, Capability::Backend, &av, &|_| true)).slot, 0);
        // Testing: Sonnet first
        assert_eq!(choice(run(&l, Capability::Testing, &av, &|_| true)).slot, 0);
        // Sonnet full, Terra free: a testing task takes the free entry instead of waiting
        assert_eq!(choice(run(&l, Capability::Testing, &av, &|s| s != 0)).slot, 1);
        let r = rank_pool(&l.entries, Capability::Frontend, &Profiles::default(), &models());
        assert_eq!(r, [1, 0]);
    }

    #[test]
    fn only_claude_available_substitutes_codex_entries_with_the_same_tier() {
        let workers = Workers::List(vec![
            Worker { pick: pk(Agent::Codex, Some("terra")), count: 2, capability: None },
            Worker { pick: pk(Agent::Codex, None), count: 1, capability: None },
        ]);
        let l = Layout::new(&Orchestra { workers, ..Orchestra::default() }, pk(Agent::Claude, Some("opus")), &models());
        let av = Availability::all_usable().only(&[Agent::Claude]);
        let terra = choice(run(&l, Capability::Testing, &av, &|_| true));
        assert_eq!((terra.pick.agent, terra.pick.model.as_deref(), terra.pick.tier()), (Agent::Claude, Some("sonnet"), Tier::Balanced));
        assert_eq!(terra.substituted_from.unwrap().model.as_deref(), Some("gpt-6.2-terra"));
        let sol = choice(run(&l, Capability::Frontend, &av, &|s| s != 0));
        assert_eq!((sol.pick.agent, sol.pick.tier(), sol.slot), (Agent::Claude, Tier::Strong, 1));
    }

    #[test]
    fn quota_hit_moves_to_another_agent_of_the_same_tier() {
        let (p, m) = (Profiles::default(), models());
        let av = Availability::all_usable();
        let next = after_quota(&Pick::new(Agent::Claude, Some("sonnet"), None), &Ctx { profiles: &p, av: &av, models: &m }).unwrap();
        assert_ne!(next.agent, Agent::Claude);
        assert_eq!(next.tier(), Tier::Balanced);
        let only_claude = Availability::all_usable().only(&[Agent::Claude]);
        assert!(after_quota(&Pick::new(Agent::Claude, None, None), &Ctx { profiles: &p, av: &only_claude, models: &m }).is_none());
    }

    #[test]
    fn pool_lines_tell_the_lead_what_each_worker_is_good_for() {
        let (p, m) = (Profiles::default(), models());
        let av = Availability::all_usable();
        let lines = pool_lines(&auto_layout(), &Ctx { profiles: &p, av: &av, models: &m }, 2);
        assert!(lines.iter().any(|l| l.who.starts_with("Claude") && l.good_for.contains(&Capability::Testing)));
        let workers = Workers::List(vec![Worker { pick: pk(Agent::Codex, Some("terra")), count: 3, capability: Some(Capability::Docs) }]);
        let l = Layout::new(&Orchestra { workers, ..Orchestra::default() }, pk(Agent::Codex, None), &m);
        let lines = pool_lines(&l, &Ctx { profiles: &p, av: &av, models: &m }, 2);
        assert_eq!((lines[0].count, lines[0].good_for[0]), (3, Capability::Docs));
        assert!(lines[0].who.contains("balanced"));
    }
}

//! "Suggest a team from the prompt": a model reads the job's prompt and the live model lists of both
//! the three agents and proposes a lead (agent, model, effort) plus teammates. This module holds the pure parts:
//! the request, parsing and checking the reply against the real model lists, and comparing two answers.

use serde::{Deserialize, Serialize};

use crate::i18n::{t, tf};
use crate::team::Role;

/// The prompt goes along up to this many characters (keeps the cost of a suggestion small).
pub const PROMPT_CHARS: usize = 30_000;

/// What the suggesting model knows about one model.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelBrief {
    pub id: String,
    pub name: String,
    pub description: String,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Lead {
    pub agent: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SuggestedRole {
    pub name: String,
    pub agent: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// One line: why this role, on this model.
    #[serde(default)]
    pub why: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub lead: Lead,
    #[serde(default)]
    pub roles: Vec<SuggestedRole>,
    /// One or two sentences on how the work splits.
    #[serde(default)]
    pub summary: String,
}

impl Suggestion {
    pub fn team_roles(&self) -> Vec<Role> {
        self.roles
            .iter()
            .map(|r| Role { name: r.name.clone(), agent: r.agent.clone(), model: r.model.clone(), effort: r.effort.clone() })
            .collect()
    }
}

/// What Dawnrun learned from real team runs; the suggesting model gets it as rules.
const LESSONS: &str = "\
- Codex (built-in image generation) and Antigravity's Gemini models (its generate_image tool) can generate images; \
Claude cannot. Any role that must create images, illustrations, icons or photos goes to a Codex or Gemini model.
- Gemini models can also understand audio and video files (they can watch and listen to attached media); Codex and \
Claude cannot.
- Antigravity's Claude and GPT models draw from a separate, small quota pool. Use them only when explicitly useful; \
prefer the Gemini models of Antigravity otherwise.
- Give heavy work (architecture, large UI builds, tricky code) to strong models. Small/fast models (names like \
Luna, Terra, Haiku) are fine for checks, reviews, copy edits and small, well-bounded tasks; on big tasks they tend to \
give up early.
- First find the job's stages and which parts are independent of each other. Teammates run in parallel, so the \
more independent work is split across roles (e.g. images, UI, content, data, tests), the faster the job finishes. \
Do not split work that edits the same files: teammates would overwrite each other.
- The lead plans, splits the work and integrates; it should be a strong model.
- One role per kind of work; usually 2–5 roles, never more than 6. Do not add a role for something the lead can do \
in a minute.
- A visual review role (screenshots, layout and contrast checks) is useful for UI work.
- Mixing agents is welcome when it helps; do not force it.
- Effort: never below \"medium\" for real work; \"high\" for the lead and hard roles. Use only effort values listed \
for that model.
- If the prompt or the user's note demands a specific agent or model for something, follow it.";

fn list_text(agent: &str, models: &[ModelBrief]) -> String {
    if models.is_empty() {
        return format!("{agent}: (not available — do not use)\n");
    }
    let mut s = format!("{agent}:\n");
    for m in models {
        let desc = m.description.trim();
        s.push_str(&format!(
            "- id \"{}\" ({}){}; efforts: {}{}\n",
            m.id,
            m.name,
            if desc.is_empty() { String::new() } else { format!(" — {desc}") },
            m.efforts.join(", "),
            m.default_effort.as_ref().map(|e| format!(" (default {e})")).unwrap_or_default()
        ));
    }
    s
}

/// The full request. `attachments`: file names the job carries (the model sees names only).
pub fn request(prompt: &str, attachments: &[String], codex: &[ModelBrief], claude: &[ModelBrief], antigravity: &[ModelBrief]) -> String {
    let total = prompt.chars().count();
    let mut p: String = prompt.trim().chars().take(PROMPT_CHARS).collect();
    if total > PROMPT_CHARS {
        p.push_str(&format!("\n[… prompt cut here; {total} characters in total]"));
    }
    let att = if attachments.is_empty() { "none".to_string() } else { attachments.join(", ") };
    format!(
        "You set up a team of AI coding agents for one job. A lead agent gets the job and delegates parts of it to \
teammates, who run in parallel in the same project folder. Read the job's prompt and propose the lead and the \
teammates, choosing agent, model and effort for each from the lists below.\n\n\
AVAILABLE MODELS (use these exact ids; Antigravity's models are families, pick one of the listed efforts)\n{}{}{}\n\
RULES\n{LESSONS}\n\n\
Reply with ONE JSON object and nothing else:\n\
{{\"lead\": {{\"agent\": \"claude|codex|antigravity\", \"model\": \"<id>\", \"effort\": \"<effort>\"}},\n \
\"roles\": [{{\"name\": \"<short role name in the prompt's language>\", \"agent\": \"claude|codex|antigravity\", \"model\": \"<id>\", \
\"effort\": \"<effort>\", \"why\": \"<one short line in {lang}>\"}}],\n \"summary\": \"<one or two sentences in {lang}>\"}}\n\
An empty \"roles\" list means the lead should work alone.\n\n\
ATTACHED FILES: {att}\n\n<<<PROMPT\n{p}\nPROMPT>>>",
        list_text("codex", codex),
        list_text("claude", claude),
        list_text("antigravity", antigravity),
        lang = crate::i18n::language_name(),
    )
}

/// Model id as written by the model → a real id of that agent (exact, or matching the display name).
fn real_model(v: Option<&str>, list: &[ModelBrief]) -> Option<String> {
    let v = v?.trim();
    list.iter()
        .find(|m| m.id.eq_ignore_ascii_case(v))
        .or_else(|| list.iter().find(|m| m.name.eq_ignore_ascii_case(v)))
        .map(|m| m.id.clone())
}

fn real_effort(v: Option<&str>, model: Option<&str>, list: &[ModelBrief]) -> Option<String> {
    let v = v?.trim().to_lowercase();
    let allowed = model.and_then(|id| list.iter().find(|m| m.id == id)).map(|m| &m.efforts);
    match allowed {
        Some(a) if a.contains(&v) => Some(v),
        Some(_) => None,
        None => (!v.is_empty()).then_some(v),
    }
}

/// Parses the reply (the JSON object may be wrapped in prose or a code fence) and keeps only what the
/// model lists allow: unknown models become the agent's default, efforts a model lacks are dropped.
pub fn parse(reply: &str, codex: &[ModelBrief], claude: &[ModelBrief], antigravity: &[ModelBrief]) -> Result<Suggestion, String> {
    let (Some(a), Some(b)) = (reply.find('{'), reply.rfind('}')) else {
        return Err(t("suggest.no_json"));
    };
    let raw: serde_json::Value = serde_json::from_str(&reply[a..=b]).map_err(|e| tf("suggest.bad_json", &[("error", &e.to_string())]))?;
    let list_of = |agent: &str| match agent {
        "codex" => codex,
        "antigravity" => antigravity,
        _ => claude,
    };
    let agent_of = |v: Option<&serde_json::Value>| {
        let a = v.and_then(|x| x.as_str()).unwrap_or("").trim().to_lowercase();
        match a.as_str() {
            "codex" | "claude" | "antigravity" => Some(a),
            _ => None,
        }
    };
    let s = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let lead_v = raw.get("lead").ok_or_else(|| t("suggest.no_lead"))?;
    let lead_agent = agent_of(lead_v.get("agent")).ok_or_else(|| t("suggest.bad_lead_agent"))?;
    let ll = list_of(&lead_agent);
    let lead_model = real_model(s(lead_v, "model").as_deref(), ll);
    let lead = Lead {
        effort: real_effort(s(lead_v, "effort").as_deref(), lead_model.as_deref(), ll),
        model: lead_model,
        agent: lead_agent,
    };
    let mut roles = Vec::new();
    for r in raw.get("roles").and_then(|x| x.as_array()).cloned().unwrap_or_default() {
        let Some(agent) = agent_of(r.get("agent")) else { continue };
        let name: String = s(&r, "name").unwrap_or_default().trim().chars().take(40).collect();
        if name.is_empty() || roles.iter().any(|x: &SuggestedRole| x.name == name) {
            continue;
        }
        let l = list_of(&agent);
        let model = real_model(s(&r, "model").as_deref(), l);
        let effort = real_effort(s(&r, "effort").as_deref(), model.as_deref(), l);
        roles.push(SuggestedRole { name, agent, model, effort, why: s(&r, "why").unwrap_or_default().trim().to_string() });
        if roles.len() == 6 {
            break;
        }
    }
    Ok(Suggestion { lead, roles, summary: s(&raw, "summary").unwrap_or_default().trim().to_string() })
}

/// Two suggestions agree when the lead and the set of (agent, model) teammates are the same
/// (role names and efforts may differ).
pub fn same(a: &Suggestion, b: &Suggestion) -> bool {
    let key = |s: &Suggestion| {
        let mut v: Vec<(String, Option<String>)> = s.roles.iter().map(|r| (r.agent.clone(), r.model.clone())).collect();
        v.sort();
        (s.lead.agent.clone(), s.lead.model.clone(), v)
    };
    key(a) == key(b)
}

/// The default suggesting model of an agent: one solid, mid-priced model (lists are newest first).
/// Claude: the newest Sonnet. Codex: the newest Sol. Antigravity: the first Gemini family (not an
/// Orchestrator), the same one jobs use by default.
pub fn default_planner<'a>(agent: &str, ids: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut ids = ids.into_iter();
    match agent {
        "antigravity" => ids.find(|id| id.starts_with("gemini-") && !id.contains("orchestrator")),
        "codex" => ids.find(|id| id.to_lowercase().contains("sol")),
        _ => ids.find(|id| id.to_lowercase().contains("sonnet")),
    }
    .map(str::to_string)
}

/// The effort to send: the wanted one when the model offers it, else "medium" when offered, else none.
pub fn planner_effort(model: &str, wanted: Option<&str>, list: &[ModelBrief]) -> Option<String> {
    let efforts = list.iter().find(|m| m.id == model).map(|m| m.efforts.clone()).unwrap_or_default();
    [wanted, Some("medium")].into_iter().flatten().find(|e| efforts.iter().any(|x| x == e)).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str, name: &str, efforts: &[&str]) -> ModelBrief {
        ModelBrief { id: id.into(), name: name.into(), description: String::new(), efforts: efforts.iter().map(|e| e.to_string()).collect(), default_effort: None }
    }
    fn lists() -> (Vec<ModelBrief>, Vec<ModelBrief>, Vec<ModelBrief>) {
        (
            vec![m("gpt-6.2-sol", "GPT-6.2-Sol", &["low", "medium", "high"]), m("gpt-6-luna", "GPT-6-Luna", &["low", "medium"])],
            vec![m("opus", "Opus 5.5", &["low", "medium", "high", "max"]), m("sonnet", "Sonnet 5.5", &["low", "medium", "high"])],
            vec![
                m("gemini-4-neon", "Gemini 4 Neon", &["low", "medium", "high"]),
                m("gemini-4-orchestrator-neon", "Orchestrator (Neon)", &[]),
                m("claude-sonnet-5-5", "Claude Sonnet 5.5", &["low", "medium", "high"]),
            ],
        )
    }

    #[test]
    fn request_lists_models_rules_and_cuts_long_prompts() {
        let (cx, cl, ag) = lists();
        let long = "a".repeat(PROMPT_CHARS + 10);
        let r = request(&long, &["palet.png".into()], &cx, &cl, &ag);
        assert!(r.contains("id \"gpt-6.2-sol\" (GPT-6.2-Sol); efforts: low, medium, high"));
        assert!(r.contains("id \"opus\" (Opus 5.5)"));
        assert!(r.contains("id \"gemini-4-neon\" (Gemini 4 Neon); efforts: low, medium, high"));
        assert!(r.contains("Antigravity's Gemini models (its generate_image tool) can generate images"));
        assert!(r.contains("understand audio and video"));
        assert!(r.contains("claude|codex|antigravity"));
        assert!(r.contains("ATTACHED FILES: palet.png"));
        assert!(r.contains(&format!("{} characters in total", PROMPT_CHARS + 10)));
        assert!(!r.contains(&"a".repeat(PROMPT_CHARS + 1)));
        let none = request("x", &[], &[], &cl, &[]);
        assert!(none.contains("codex: (not available") && none.contains("antigravity: (not available"));
    }

    #[test]
    fn parse_checks_models_and_efforts() {
        let (cx, cl, ag) = lists();
        let reply = r#"Here you go:
```json
{"lead": {"agent": "Claude", "model": "Opus 5.5", "effort": "high"},
 "roles": [
  {"name": "Görseller", "agent": "codex", "model": "gpt-6.2-sol", "effort": "ultra", "why": "görsel yalnız Codex'te"},
  {"name": "Denetim", "agent": "codex", "model": "gpt-9-nope", "effort": "medium", "why": "x"},
  {"name": "Görseller", "agent": "claude", "model": "sonnet", "effort": "medium"},
  {"name": "Bozuk", "agent": "unknown", "model": "x"}
 ],
 "summary": "Opus yönetir."}
```"#;
        let s = parse(reply, &cx, &cl, &ag).unwrap();
        assert_eq!(s.lead, Lead { agent: "claude".into(), model: Some("opus".into()), effort: Some("high".into()) });
        assert_eq!(s.roles.len(), 2);
        assert_eq!(s.roles[0].model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(s.roles[0].effort, None, "ultra is not offered by that model");
        assert_eq!(s.roles[1].model, None, "unknown model → agent default");
        assert_eq!(s.roles[1].effort.as_deref(), Some("medium"));
        assert_eq!(s.summary, "Opus yönetir.");
        assert_eq!(s.team_roles()[0].name, "Görseller");
    }

    #[test]
    fn parse_accepts_antigravity_families_and_names() {
        let (cx, cl, ag) = lists();
        let reply = r#"{"lead": {"agent": "antigravity", "model": "Gemini 4 Neon", "effort": "high"},
 "roles": [{"name": "Medya", "agent": "Antigravity", "model": "gemini-4-neon", "effort": "xhigh"},
           {"name": "Nope", "agent": "antigravity", "model": "gemini-9-x", "effort": "low"}]}"#;
        let s = parse(reply, &cx, &cl, &ag).unwrap();
        assert_eq!(s.lead, Lead { agent: "antigravity".into(), model: Some("gemini-4-neon".into()), effort: Some("high".into()) });
        assert_eq!(s.roles[0].model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(s.roles[0].effort, None);
        assert_eq!(s.roles[1].model, None);
    }

    #[test]
    fn parse_rejects_missing_lead_or_json() {
        let (cx, cl, ag) = lists();
        assert!(parse("no json here", &cx, &cl, &ag).is_err());
        assert!(parse(r#"{"roles": []}"#, &cx, &cl, &ag).is_err());
        assert!(parse(r#"{"lead": {"agent": "unknown"}}"#, &cx, &cl, &ag).is_err());
        let alone = parse(r#"{"lead": {"agent": "codex", "model": "gpt-6.2-sol", "effort": "high"}}"#, &cx, &cl, &ag).unwrap();
        assert!(alone.roles.is_empty());
    }

    #[test]
    fn same_ignores_names_and_efforts() {
        let (cx, cl, ag) = lists();
        let a = parse(r#"{"lead":{"agent":"claude","model":"opus"},"roles":[{"name":"A","agent":"codex","model":"gpt-6.2-sol"},{"name":"B","agent":"claude","model":"sonnet"}]}"#, &cx, &cl, &ag).unwrap();
        let b = parse(r#"{"lead":{"agent":"claude","model":"opus","effort":"high"},"roles":[{"name":"Y","agent":"claude","model":"sonnet","effort":"medium"},{"name":"X","agent":"codex","model":"gpt-6.2-sol"}]}"#, &cx, &cl, &ag).unwrap();
        assert!(same(&a, &b));
        let c = parse(r#"{"lead":{"agent":"codex","model":"gpt-6.2-sol"},"roles":[]}"#, &cx, &cl, &ag).unwrap();
        assert!(!same(&a, &c));
    }

    #[test]
    fn default_planners_are_newest_sol_and_sonnet() {
        assert_eq!(default_planner("codex", ["gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.1-sol"]), Some("gpt-6.2-sol".into()));
        assert_eq!(default_planner("codex", ["gpt-6-luna"]), None);
        assert_eq!(default_planner("claude", ["opus", "sonnet", "claude-sonnet-5"]), Some("sonnet".into()));
        assert_eq!(
            default_planner("antigravity", ["gemini-4-orchestrator-neon", "gemini-4-neon", "claude-sonnet-5-5"]),
            Some("gemini-4-neon".into())
        );
        assert_eq!(default_planner("antigravity", ["claude-sonnet-5-5"]), None);
    }

    #[test]
    fn planner_effort_falls_back_to_medium() {
        let (cx, _, _) = lists();
        assert_eq!(planner_effort("gpt-6.2-sol", Some("high"), &cx), Some("high".into()));
        assert_eq!(planner_effort("gpt-6-luna", Some("high"), &cx), Some("medium".into()));
        assert_eq!(planner_effort("gpt-6-luna", None, &cx), Some("medium".into()));
        assert_eq!(planner_effort("nope", Some("high"), &cx), None);
    }
}

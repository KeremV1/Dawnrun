//! The lead's plan: strict JSON, validated; plus the prompts the orchestrator sends.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capabilities::Capability;

/// Markers at the start of the orchestrator's prompts (the fake agents of the tests key on them).
pub const MARK_PLAN: &str = "DAWNRUN ORCHESTRATOR · PLAN";
pub const MARK_TASK: &str = "DAWNRUN ORCHESTRATOR · TASK";
pub const MARK_REVIEW: &str = "DAWNRUN ORCHESTRATOR · REVIEW";

/// Merge and review work grows with every task; plans past ~20 tasks stop paying off.
pub const MAX_TASKS: usize = 20;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Size {
    S,
    #[default]
    M,
    L,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlanTask {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub capability: Capability,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub size: Size,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub tasks: Vec<PlanTask>,
    /// A command that checks the finished result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
}

/// What the lead's message holds: the first JSON object in it (fences and chatter around it are ignored).
pub fn extract_json(text: &str) -> Option<Value> {
    for (i, _) in text.match_indices('{').take(20) {
        let mut it = serde_json::Deserializer::from_str(&text[i..]).into_iter::<Value>();
        if let Some(Ok(v)) = it.next() {
            if v.is_object() {
                return Some(v);
            }
        }
    }
    None
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && !id.starts_with(['-', '_'])
}

fn strings(v: &Value, key: &str, ctx: &str) -> Result<Vec<String>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| x.as_str().map(|s| s.trim().to_string()).ok_or_else(|| format!("{ctx}: \"{key}\" must be a list of strings")))
            .collect(),
        Some(_) => Err(format!("{ctx}: \"{key}\" must be a list of strings")),
    }
}

/// Parses the lead's answer into a validated plan. The error text is quoted back to the lead for a repair.
pub fn parse_plan(text: &str) -> Result<Plan, String> {
    let v = extract_json(text).ok_or("the answer holds no JSON object")?;
    let arr = v.get("tasks").and_then(Value::as_array).ok_or("the JSON has no \"tasks\" list")?;
    if arr.is_empty() {
        return Err("\"tasks\" is empty: a plan has at least one task".into());
    }
    if arr.len() > MAX_TASKS {
        return Err(format!("too many tasks ({}): at most {MAX_TASKS}", arr.len()));
    }
    let mut tasks = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, t) in arr.iter().enumerate() {
        let id = t.get("id").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let ctx = format!("task #{} (id \"{id}\")", i + 1);
        if !valid_id(id) {
            return Err(format!("{ctx}: the id must be 1-32 letters, digits, - or _ (not starting with - or _)"));
        }
        if !seen.insert(id.to_string()) {
            return Err(format!("{ctx}: duplicate id"));
        }
        let get = |k: &str| t.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
        let (title, prompt) = (get("title"), get("prompt"));
        if title.is_empty() || prompt.is_empty() {
            return Err(format!("{ctx}: \"title\" and \"prompt\" must not be empty"));
        }
        let cap = get("capability");
        let capability = Capability::parse(&cap).ok_or_else(|| {
            let known = Capability::ALL.iter().map(|c| c.key()).collect::<Vec<_>>().join(", ");
            format!("{ctx}: unknown capability \"{cap}\" (use one of: {known})")
        })?;
        let size = match t.get("size").and_then(Value::as_str).map(|s| s.trim().to_lowercase()).as_deref() {
            None | Some("") => Size::M,
            Some("s") => Size::S,
            Some("m") => Size::M,
            Some("l") => Size::L,
            Some(o) => return Err(format!("{ctx}: size must be \"s\", \"m\" or \"l\", not \"{o}\"")),
        };
        let depends_on = strings(t, "dependsOn", &ctx)?;
        let files = strings(t, "files", &ctx)?;
        tasks.push(PlanTask { id: id.to_string(), title, prompt, capability, depends_on, files, size });
    }
    let ids: BTreeSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    for t in &tasks {
        for d in &t.depends_on {
            if d == &t.id {
                return Err(format!("task \"{}\" depends on itself", t.id));
            }
            if !ids.contains(d.as_str()) {
                return Err(format!("task \"{}\" depends on \"{d}\", which is not a task", t.id));
            }
        }
    }
    if let Some(cycle) = find_cycle(&tasks) {
        return Err(format!("dependency cycle: {}", cycle.join(" -> ")));
    }
    let test = v.get("test").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    Ok(Plan { tasks, test })
}

/// Validates a plan that did not come through [`parse_plan`] (an edited plan from the window).
pub fn validate(plan: &Plan) -> Result<(), String> {
    parse_plan(&serde_json::to_string(plan).map_err(|e| e.to_string())?).map(|_| ())
}

/// A dependency cycle as a path of ids (first = last), or None.
pub fn find_cycle(tasks: &[PlanTask]) -> Option<Vec<String>> {
    let deps: BTreeMap<&str, Vec<&str>> = tasks.iter().map(|t| (t.id.as_str(), t.depends_on.iter().map(String::as_str).collect())).collect();
    // 0 = new, 1 = on the current path, 2 = finished
    let mut mark: BTreeMap<&str, u8> = BTreeMap::new();
    fn visit<'a>(n: &'a str, deps: &BTreeMap<&'a str, Vec<&'a str>>, mark: &mut BTreeMap<&'a str, u8>, path: &mut Vec<&'a str>) -> Option<Vec<String>> {
        match mark.get(n).copied().unwrap_or(0) {
            2 => return None,
            1 => {
                let start = path.iter().position(|p| *p == n).unwrap_or(0);
                let mut c: Vec<String> = path[start..].iter().map(|s| s.to_string()).collect();
                c.push(n.to_string());
                return Some(c);
            }
            _ => {}
        }
        mark.insert(n, 1);
        path.push(n);
        for d in deps.get(n).into_iter().flatten() {
            if let Some(c) = visit(d, deps, mark, path) {
                return Some(c);
            }
        }
        path.pop();
        mark.insert(n, 2);
        None
    }
    for t in tasks {
        if let Some(c) = visit(&t.id, &deps, &mut mark, &mut Vec::new()) {
            return Some(c);
        }
    }
    None
}

// ---------------------------------------------------------------- review answer

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Issue {
    pub title: String,
    pub prompt: String,
    pub capability: Capability,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Review {
    pub ok: bool,
    #[serde(default)]
    pub issues: Vec<Issue>,
}

/// Parses the reviewer's `{ok, issues:[{title, prompt, capability}]}`. A missing or unknown capability on an
/// issue becomes `backend`.
pub fn parse_review(text: &str) -> Result<Review, String> {
    let v = extract_json(text).ok_or("the answer holds no JSON object")?;
    let ok = v.get("ok").and_then(Value::as_bool).ok_or("the JSON has no boolean \"ok\"")?;
    let mut issues = Vec::new();
    for (i, x) in v.get("issues").and_then(Value::as_array).into_iter().flatten().enumerate() {
        let get = |k: &str| x.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
        let (title, prompt) = (get("title"), get("prompt"));
        if title.is_empty() || prompt.is_empty() {
            return Err(format!("issue #{}: \"title\" and \"prompt\" must not be empty", i + 1));
        }
        let capability = Capability::parse(&get("capability")).unwrap_or(Capability::Backend);
        issues.push(Issue { title, prompt, capability });
    }
    Ok(Review { ok: ok && issues.is_empty(), issues })
}

// ---------------------------------------------------------------- prompts

/// One line of the worker pool as the lead sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct PoolLine {
    /// "Claude · sonnet · balanced"
    pub who: String,
    pub count: u32,
    pub good_for: Vec<Capability>,
}

/// How the goal is cut into tasks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// As few tasks as the goal needs (different workers).
    ByGoal,
    /// A swarm of a given number of copies.
    Wide,
    /// A swarm whose size the lead chooses by the size of the goal.
    WideBySize,
}

/// `slots`: how many tasks can run at once.
pub fn planning_prompt(goal: &str, pool: &[PoolLine], slots: u32, cut: Cut, git: bool) -> String {
    let mut s = format!(
        "{MARK_PLAN}. You lead a team of AI coding agents (the workers) on the goal below. Nobody is watching: do not \
ask questions. Your job now is ONLY to plan: read the project as needed, but do not change any file.\n\nWorkers \
available (several tasks of the same worker may run at the same time):\n"
    );
    for p in pool {
        let caps = p.good_for.iter().map(|c| c.key()).collect::<Vec<_>>().join(", ");
        s.push_str(&format!("- {} ×{}{}\n", p.who, p.count, if caps.is_empty() { String::new() } else { format!(" — good for: {caps}") }));
    }
    let caps = Capability::ALL.iter().map(|c| c.key()).collect::<Vec<_>>().join(" | ");
    let slots = slots.clamp(1, super::HARD_MAX);
    let size_rule = match cut {
        Cut::WideBySize => format!(
            "- This is a swarm: copies of the same worker that work side by side to save time. You choose how many by the size \
of the goal: a small goal (one file or one topic) is ONE task; a medium goal gets 2-3 tasks side by side; a large, \
detailed goal 4-{slots} side by side. Tasks that run side by side own different files. When the parts need a common \
base first (a contract, shared styles, a data model), make that one small task and start the rest after it. Never add \
tasks only to use more copies."
        ),
        Cut::Wide => format!(
            "- This is a swarm: {slots} copies of the same worker, meant to save time. Look for parts that can be done \
side by side and give the copies about {slots} tasks at once that own different files. When the parts need a common \
base first (a contract, shared styles, a data model), make that one small task and start the rest after it. Do not \
make up work to keep everyone busy: a goal that cannot be split stays ONE task."
        ),
        Cut::ByGoal => format!(
            "- Size the plan to the goal, not to the team. A small goal (one file or one topic) is ONE task; a medium goal is \
2-4 tasks; a large goal 5-15 tasks, which run a few at a time ({slots} at once). Extra tasks cost quota and review \
time, and tightly coupled or step-by-step work gets worse when split: split only parts that can really run side by \
side without touching the same files."
        ),
    };
    s.push_str(&format!(
        "\nRules:\n\
- Split the goal into tasks. Every task is self-contained: the worker does not see this conversation or the other \
tasks, so the prompt names the goal, the files, the constraints and how to check the result.\n\
- Give each task the files it owns (\"files\"). Tasks that run at the same time must not own the same files{}.\n\
- \"dependsOn\" lists the ids of tasks that must finish first (their results are given to the dependent task). Keep \
the graph shallow: as much as possible in parallel.\n\
- \"capability\" is the kind of work: {caps}. Use review/research only for read-only tasks.\n\
- \"size\" is \"s\", \"m\" or \"l\" (how long one worker needs). Keep every task finishable in one run.\n\
- Image generation: at most 6-8 images per task; split a longer series over several tasks and say what must vary as well as what must match.\n\
{size_rule}\n\
- Put changes to shared files (registries, routers, settings, lock files, package manifests) into one task of their \
own, usually last, instead of letting parallel tasks touch them.\n\
- Optionally add \"test\": a shell command that checks the finished project.\n\n\
Answer with ONLY one JSON object, no other text:\n\
{{\"tasks\":[{{\"id\":\"t1\",\"title\":\"…\",\"prompt\":\"…\",\"capability\":\"backend\",\"dependsOn\":[],\"files\":[\"src/a.rs\"],\"size\":\"m\"}}],\"test\":\"…\"}}\n",
        if git { " (each task works in its own copy and the results are merged, so overlaps become conflicts)" } else { " (they share one folder)" }
    ));
    s.push_str(&format!("\nGOAL:\n{}\n", goal.trim()));
    s
}

pub fn repair_prompt(error: &str) -> String {
    format!(
        "{MARK_PLAN} · REPAIR. Your plan could not be used: {error}\nAnswer again with ONLY the corrected JSON object \
({{\"tasks\":[…],\"test\":\"…\"}}), no other text."
    )
}

pub fn review_prompt(goal: &str, summary: &str, diff: &str, round: u32) -> String {
    format!(
        "{MARK_REVIEW} (round {round}). You review the result of a team of agents; you did not do the work. Nobody is \
watching: do not ask questions. Read the changed files (the current folder holds the finished result) and check \
that the goal is met, the pieces fit together, nothing is broken or left half done. Do NOT change any file.\n\n\
GOAL:\n{}\n\nWhat the tasks reported:\n{}\n\nChanges:\n{}\n\n\
Answer with ONLY one JSON object: {{\"ok\":true|false,\"issues\":[{{\"title\":\"…\",\"prompt\":\"a self-contained task that fixes it\",\"capability\":\"backend\"}}]}}. \
Only real problems become issues; if everything is fine answer {{\"ok\":true,\"issues\":[]}}.\n",
        goal.trim(),
        summary.trim(),
        diff.trim()
    )
}

pub struct TaskPrompt<'a> {
    pub id: &'a str,
    pub capability: Capability,
    pub goal: &'a str,
    pub prompt: &'a str,
    pub files: &'a [String],
    /// (task id, its summary) of the tasks this one depends on.
    pub inputs: &'a [(String, String)],
    pub read_only: bool,
    /// Own isolated copy of the project (git) or the shared folder.
    pub isolated: bool,
    /// Extra text (conflict information, a note about earlier partial work).
    pub extra: &'a str,
}

pub fn task_prompt(p: &TaskPrompt) -> String {
    let mut s = format!(
        "{MARK_TASK} {} ({}). You are one worker in a team that an orchestrator coordinates; the lead split a bigger \
goal into tasks and gave you this one. Nobody is watching: do not ask questions, make reasonable assumptions. There \
is no time limit: finish the whole task. Work in the current working folder and do only this task. End with a short \
summary for the lead: what you did, which files changed, anything the others must know. If something truly blocks \
you, start your final message with \"❌ BLOCKED:\" and the reason.\n",
        p.id,
        p.capability.key()
    );
    if p.read_only {
        s.push_str("This is a READ-ONLY task: do not create, change or delete any file; answer with your findings.\n");
    } else if p.isolated {
        s.push_str("This folder is your own isolated copy of the project: change files freely, do not run git commands that switch branches or merge; Dawnrun commits and merges your work.\n");
    } else if !p.files.is_empty() {
        s.push_str("Other workers use this same folder at the same time: touch only the files you own.\n");
    }
    s.push_str(&format!("\nOverall goal (for context only):\n{}\n\nYOUR TASK:\n{}\n", p.goal.trim(), p.prompt.trim()));
    if !p.files.is_empty() {
        s.push_str("\nFiles you own:\n");
        for f in p.files {
            s.push_str(&format!("- {f}\n"));
        }
    }
    if !p.inputs.is_empty() {
        s.push_str("\nResults of the tasks yours builds on (already in the folder):\n");
        for (id, sum) in p.inputs {
            s.push_str(&format!("- {id}: {}\n", sum.trim()));
        }
    }
    if !p.extra.trim().is_empty() {
        s.push_str(&format!("\n{}\n", p.extra.trim()));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_json(tasks: &str) -> String {
        format!("Here is the plan:\n```json\n{{\"tasks\":[{tasks}],\"test\":\"npm test\"}}\n```\nbye")
    }

    fn t(id: &str, deps: &str) -> String {
        format!(r#"{{"id":"{id}","title":"T {id}","prompt":"do {id}","capability":"backend","dependsOn":[{deps}],"files":["{id}.txt"],"size":"s"}}"#)
    }

    #[test]
    fn parses_a_plan_out_of_chatter() {
        let p = parse_plan(&plan_json(&format!("{},{}", t("a", ""), t("b", r#""a""#)))).unwrap();
        assert_eq!(p.tasks.len(), 2);
        assert_eq!(p.tasks[1].depends_on, ["a"]);
        assert_eq!((p.tasks[0].size, p.tasks[0].capability), (Size::S, Capability::Backend));
        assert_eq!(p.test.as_deref(), Some("npm test"));
        assert!(validate(&p).is_ok());
    }

    #[test]
    fn single_task_plan_is_fine_and_defaults_apply() {
        let p = parse_plan(r#"{"tasks":[{"id":"only","title":"x","prompt":"y","capability":"docs"}]}"#).unwrap();
        assert_eq!((p.tasks[0].size, p.tasks[0].depends_on.len(), p.test), (Size::M, 0, None));
    }

    #[test]
    fn rejects_bad_plans_with_a_useful_message() {
        let err = |s: &str| parse_plan(s).unwrap_err();
        assert!(err("no json here").contains("no JSON"));
        assert!(err(r#"{"tasks":[]}"#).contains("empty"));
        assert!(err(&plan_json(&format!("{},{}", t("a", ""), t("a", "")))).contains("duplicate"));
        assert!(err(&plan_json(&t("a", r#""zzz""#))).contains("not a task"));
        assert!(err(&plan_json(&t("a", r#""a""#))).contains("itself"));
        assert!(err(&plan_json(&t("bad id", ""))).contains("id must be"));
        assert!(err(r#"{"tasks":[{"id":"a","title":"x","prompt":"y","capability":"magic"}]}"#).contains("unknown capability"));
        assert!(err(r#"{"tasks":[{"id":"a","title":"x","prompt":"y","capability":"docs","size":"xl"}]}"#).contains("size"));
        assert!(err(r#"{"tasks":[{"id":"a","title":"","prompt":"y","capability":"docs"}]}"#).contains("must not be empty"));
    }

    #[test]
    fn finds_cycles() {
        let e = parse_plan(&plan_json(&format!("{},{},{}", t("a", r#""c""#), t("b", r#""a""#), t("c", r#""b""#)))).unwrap_err();
        assert!(e.contains("cycle") && e.contains("a") && e.contains("->"), "{e}");
        // a diamond is not a cycle
        let ok = parse_plan(&plan_json(&format!("{},{},{},{}", t("a", ""), t("b", r#""a""#), t("c", r#""a""#), t("d", r#""b","c""#))));
        assert!(ok.is_ok());
    }

    #[test]
    fn review_answers() {
        let r = parse_review(r#"{"ok":false,"issues":[{"title":"x","prompt":"fix x","capability":"frontend"},{"title":"y","prompt":"fix y"}]}"#).unwrap();
        assert!(!r.ok);
        assert_eq!(r.issues[1].capability, Capability::Backend);
        // ok with issues is not ok
        assert!(!parse_review(r#"{"ok":true,"issues":[{"title":"x","prompt":"p"}]}"#).unwrap().ok);
        assert!(parse_review(r#"{"ok":true}"#).unwrap().ok);
        assert!(parse_review("fine").is_err());
    }

    #[test]
    fn prompts_carry_their_marks() {
        let pool = [PoolLine { who: "Claude · sonnet · balanced".into(), count: 2, good_for: vec![Capability::Testing] }];
        let p = planning_prompt("build it", &pool, 2, Cut::Wide, true);
        assert!(p.contains("This is a swarm: 2 copies") && !p.contains("Size the plan to the goal"));
        assert!(planning_prompt("build it", &pool, 3, Cut::ByGoal, true).contains("(3 at once)"));
        assert!(planning_prompt("build it", &pool, 6, Cut::WideBySize, true).contains("goal 4-6 side by side"));
        assert!(p.starts_with(MARK_PLAN) && p.contains("×2") && p.contains("GOAL:\nbuild it"));
        assert!(repair_prompt("boom").contains("boom"));
        let tp = task_prompt(&TaskPrompt { id: "t1", capability: Capability::Docs, goal: "g", prompt: "p", files: &[], inputs: &[], read_only: true, isolated: true, extra: "" });
        assert!(tp.starts_with(&format!("{MARK_TASK} t1")) && tp.contains("READ-ONLY"));
    }
}

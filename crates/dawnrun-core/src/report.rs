//! Run summary of a finished job, read back from its agent logs in `Logs`.
//!
//! Every agent run writes one JSONL log: the job's own agent `<id>-<stamp>.jsonl`, each team
//! role `<id>-<role slug>-<stamp>.jsonl`. From those the report takes wall time, tokens, the
//! Claude list-price cost and how far each agent's quota windows moved.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::i18n::{t, tf};
use crate::manifest::Item;
use crate::paths::QueuePaths;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Tokens {
    /// New (uncached) input tokens.
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        self.input + self.cached + self.output
    }
    fn add(&mut self, o: &Tokens) {
        self.input += o.input;
        self.cached += o.cached;
        self.output += o.output;
    }
}

/// One reading of a quota window: percent used and when the window resets (unix seconds).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Reading {
    pub percent: f64,
    pub resets_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Window {
    pub first: Option<Reading>,
    pub last: Option<Reading>,
}

impl Window {
    fn see(&mut self, r: Reading) {
        if self.first.is_none() {
            self.first = Some(r);
        }
        self.last = Some(r);
    }
    /// Percentage points used between the first and last reading; None when the window reset in between.
    pub fn used(&self) -> Option<f64> {
        let (a, b) = (self.first?, self.last?);
        if a.resets_at != b.resets_at && b.percent < a.percent {
            return None;
        }
        Some((b.percent - a.percent).max(0.0))
    }
    /// Folds in a window read later than this one.
    fn merge_later(&mut self, o: &Window) {
        if self.first.is_none() {
            self.first = o.first;
        }
        if o.last.is_some() {
            self.last = o.last;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RunStats {
    /// Team role name; None for the job's own (lead) agent.
    pub role: Option<String>,
    /// "codex" | "claude" | "antigravity".
    pub agent: String,
    pub model: Option<String>,
    pub started: Option<DateTime<Utc>>,
    pub ended: Option<DateTime<Utc>>,
    pub secs: u64,
    pub tokens: Tokens,
    /// Claude only: cost at API list price (a subscription is not billed per run).
    pub cost_usd: Option<f64>,
    pub five_hour: Window,
    pub week: Window,
    pub images: u32,
    /// The agent's last message, shortened.
    pub last_text: String,
    pub ok: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentTotals {
    pub agent: String,
    pub runs: u32,
    pub secs: u64,
    pub tokens: Tokens,
    pub cost_usd: Option<f64>,
    pub five_hour: Window,
    pub week: Window,
    pub images: u32,
}

/// What an orchestrator job did, from its `orchestra.json`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OrchestraSummary {
    pub tasks: u32,
    pub done: u32,
    pub failed: u32,
    pub merged: u32,
    pub waves: u32,
    pub repair_rounds: u32,
    pub branch: Option<String>,
    pub tests_ok: Option<bool>,
    pub review_ok: Option<bool>,
    /// "claude" | "codex" | "antigravity" that ran at least one task.
    pub agents: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JobReport {
    pub id: String,
    pub title: String,
    /// Job start to end (wall clock), seconds.
    pub wall_secs: Option<u64>,
    /// Time inside `wall_secs` with no agent working (waiting for a quota reset, mostly).
    pub idle_secs: u64,
    /// Sum of all agent run times, seconds (above wall time when runs overlapped).
    pub work_secs: u64,
    /// Most runs going at the same moment.
    pub peak_parallel: u32,
    pub runs: Vec<RunStats>,
    pub totals: Vec<AgentTotals>,
    /// Orchestrator jobs: the plan's outcome.
    pub orchestra: Option<OrchestraSummary>,
}

fn orchestra_summary(qp: &QueuePaths, item: &Item) -> Option<OrchestraSummary> {
    use crate::orchestrator::schedule::TaskStatus;
    if !crate::orchestrator::is_orchestrator(item) {
        return None;
    }
    let s = crate::orchestrator::read_state(qp, &item.id)?;
    let count = |f: &dyn Fn(&crate::orchestrator::state::TaskState) -> bool| s.tasks.iter().filter(|t| f(t)).count() as u32;
    let mut agents: Vec<String> = Vec::new();
    for a in s.tasks.iter().filter_map(|t| t.agent.clone()) {
        if !agents.contains(&a) {
            agents.push(a);
        }
    }
    Some(OrchestraSummary {
        tasks: s.tasks.len() as u32,
        done: count(&|t| t.status == TaskStatus::Done),
        failed: count(&|t| matches!(t.status, TaskStatus::Failed | TaskStatus::Skipped)),
        merged: count(&|t| t.merged),
        waves: s.tasks.iter().map(|t| t.wave + 1).max().unwrap_or(0),
        repair_rounds: s.repair_rounds,
        branch: s.branch.clone(),
        tests_ok: s.test.as_ref().map(|t| t.ok),
        review_ok: s.review.as_ref().filter(|r| !r.skipped).map(|r| r.ok),
        agents,
    })
}

fn parse_local(s: &str) -> Option<DateTime<Utc>> {
    let n = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok()?;
    Local.from_local_datetime(&n).single().map(|d| d.with_timezone(&Utc))
}

fn stamp_of(name: &str) -> Option<DateTime<Utc>> {
    let stem = name.strip_suffix(".jsonl")?;
    let s = stem.get(stem.len().checked_sub(15)?..)?;
    let n = NaiveDateTime::parse_from_str(s, "%Y%m%d-%H%M%S").ok()?;
    Local.from_local_datetime(&n).single().map(|d| d.with_timezone(&Utc))
}

/// Log files of a job: (path, role slug or "" for the lead).
fn job_logs(qp: &QueuePaths, id: &str) -> Vec<(PathBuf, String)> {
    let prefix = format!("{id}-");
    let mut out: Vec<(PathBuf, String)> = std::fs::read_dir(&qp.log)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let rest = name.strip_prefix(&prefix)?.strip_suffix(".jsonl")?;
            if rest.len() < 15 {
                return None;
            }
            let (head, stamp) = rest.split_at(rest.len() - 15);
            if NaiveDateTime::parse_from_str(stamp, "%Y%m%d-%H%M%S").is_err() {
                return None;
            }
            let slug = head.strip_suffix('-').unwrap_or(head).to_string();
            Some((e.path(), slug))
        })
        .collect();
    out.sort_by(|a, b| a.0.file_name().cmp(&b.0.file_name()));
    out
}

fn ms(v: &Value) -> Option<DateTime<Utc>> {
    v.as_i64().and_then(DateTime::from_timestamp_millis)
}

fn short(s: &str, n: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= n {
        flat
    } else {
        format!("{}…", flat.chars().take(n).collect::<String>())
    }
}

/// Reads one agent log.
pub fn read_log(path: &Path) -> Option<RunStats> {
    let f = std::fs::File::open(path).ok()?;
    let mut st = RunStats {
        role: None,
        agent: String::new(),
        model: None,
        started: None,
        ended: None,
        secs: 0,
        tokens: Tokens::default(),
        cost_usd: None,
        five_hour: Window::default(),
        week: Window::default(),
        images: 0,
        last_text: String::new(),
        ok: false,
    };
    // Codex token totals are per thread (they include earlier turns of a resumed thread).
    let mut codex_base: Option<Tokens> = None;
    let mut codex_total: Option<Tokens> = None;
    let mut first_ms: Option<DateTime<Utc>> = None;
    let mut last_ms: Option<DateTime<Utc>> = None;
    let mut times: Vec<DateTime<Utc>> = Vec::new();

    let reader = BufReader::new(f);
    for line in reader.split(b'\n').map_while(Result::ok) {
        let interesting = |pat: &[u8]| line.windows(pat.len()).any(|w| w == pat);
        let image_line = interesting(br#""type":"imageGeneration""#);
        if image_line && interesting(b"item/completed") {
            st.images += 1;
            continue;
        }
        // Antigravity: a finished generate_image step
        if interesting(br#""tool_name":"generate_image""#) && interesting(br#""state":"DONE""#) {
            st.images += 1;
            continue;
        }
        if line.len() > 400_000 {
            continue;
        }
        let keep = interesting(br#""dawnrun":"#)
            || interesting(b"tokenUsage/updated")
            || interesting(b"rateLimits/updated")
            || interesting(br#""type":"result""#)
            || interesting(b"rate_limit_event")
            || interesting(br#""agentMessage""#)
            || interesting(br#""type":"system""#)
            || interesting(br#""event":"init""#)
            || interesting(br#""event":"result""#);
        if !keep {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
        if let Some(t) = v.get("emittedAtMs").and_then(ms) {
            first_ms.get_or_insert(t);
            last_ms = Some(t);
        }
        if let Some(kind) = v.get("dawnrun").and_then(Value::as_str) {
            if let Some(t) = v.get("t").and_then(Value::as_str).and_then(|s| s.parse::<DateTime<Utc>>().ok()) {
                times.push(t);
            }
            if kind == "spawn" {
                // the Claude runner's note names no agent; Antigravity's does
                st.agent = v.get("agent").and_then(Value::as_str).unwrap_or("claude").into();
            } else if kind == "thread" && st.agent.is_empty() {
                st.agent = "codex".into();
            } else if kind == "exit" {
                st.ok = v.get("code").and_then(Value::as_i64) == Some(0);
            }
            continue;
        }
        match v.get("method").and_then(Value::as_str) {
            Some("thread/tokenUsage/updated") => {
                st.agent = "codex".into();
                let tu = &v["params"]["tokenUsage"];
                let tok = |o: &Value| {
                    let input = o["inputTokens"].as_u64().unwrap_or(0);
                    let cached = o["cachedInputTokens"].as_u64().unwrap_or(0);
                    Tokens { input: input.saturating_sub(cached), cached, output: o["outputTokens"].as_u64().unwrap_or(0) }
                };
                let total = tok(&tu["total"]);
                if codex_base.is_none() {
                    let last = tok(&tu["last"]);
                    codex_base = Some(Tokens {
                        input: total.input.saturating_sub(last.input),
                        cached: total.cached.saturating_sub(last.cached),
                        output: total.output.saturating_sub(last.output),
                    });
                }
                codex_total = Some(total);
                continue;
            }
            Some("account/rateLimits/updated") => {
                let rl = &v["params"]["rateLimits"];
                let read = |w: &Value| {
                    w["usedPercent"].as_f64().map(|p| Reading { percent: p, resets_at: w["resetsAt"].as_i64() })
                };
                if let Some(r) = read(&rl["primary"]) {
                    st.five_hour.see(r);
                }
                if let Some(r) = read(&rl["secondary"]) {
                    st.week.see(r);
                }
                continue;
            }
            Some("item/completed") => {
                let item = &v["params"]["item"];
                if item["type"] == "agentMessage" {
                    if let Some(t) = item["text"].as_str() {
                        st.last_text = short(t, 220);
                    }
                }
                continue;
            }
            _ => {}
        }
        match v.get("event").and_then(Value::as_str) {
            Some("init") => {
                st.agent = "antigravity".into();
                if st.model.is_none() {
                    st.model = v.pointer("/init/model").and_then(Value::as_str).map(String::from);
                }
                continue;
            }
            Some("result") => {
                st.agent = "antigravity".into();
                let u = &v["result"]["usage"];
                let t = Tokens {
                    input: u["input_tokens"].as_u64().unwrap_or(0),
                    cached: u["cache_read_tokens"].as_u64().unwrap_or(0),
                    output: u["output_tokens"].as_u64().unwrap_or(0) + u["thinking_tokens"].as_u64().unwrap_or(0),
                };
                st.tokens.add(&t);
                if let Some(r) = v["result"]["response"].as_str().filter(|r| !r.trim().is_empty()) {
                    st.last_text = short(r, 220);
                }
                continue;
            }
            _ => {}
        }
        match v.get("type").and_then(Value::as_str) {
            Some("system") => {
                if st.model.is_none() {
                    st.model = v.get("model").and_then(Value::as_str).map(String::from);
                }
            }
            Some("rate_limit_event") => {
                st.agent = "claude".into();
                let w = &v["rate_limit_info"]["unifiedWindows"];
                let read = |o: &Value| {
                    o["utilization"].as_f64().map(|u| Reading { percent: (u * 100.0).round(), resets_at: o["resetsAt"].as_i64() })
                };
                if let Some(r) = read(&w["five_hour"]) {
                    st.five_hour.see(r);
                }
                if let Some(r) = read(&w["seven_day"]) {
                    st.week.see(r);
                }
            }
            Some("result") => {
                st.agent = "claude".into();
                let u = &v["usage"];
                let t = Tokens {
                    input: u["input_tokens"].as_u64().unwrap_or(0) + u["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                    cached: u["cache_read_input_tokens"].as_u64().unwrap_or(0),
                    output: u["output_tokens"].as_u64().unwrap_or(0),
                };
                st.tokens.add(&t);
                if let Some(c) = v["total_cost_usd"].as_f64() {
                    st.cost_usd = Some(st.cost_usd.unwrap_or(0.0) + c);
                }
                if let Some(r) = v["result"].as_str() {
                    st.last_text = short(r, 220);
                }
            }
            _ => {}
        }
    }
    if let (Some(base), Some(total)) = (codex_base, codex_total) {
        st.tokens = Tokens {
            input: total.input.saturating_sub(base.input),
            cached: total.cached.saturating_sub(base.cached),
            output: total.output.saturating_sub(base.output),
        };
    }
    if st.agent.is_empty() {
        return None;
    }
    st.started = times.iter().min().copied().or(first_ms).or_else(|| path.file_name().and_then(|n| stamp_of(&n.to_string_lossy())));
    st.ended = times.iter().max().copied().or(last_ms);
    if let (Some(a), Some(b)) = (st.started, st.ended) {
        st.secs = (b - a).num_seconds().max(0) as u64;
    }
    Some(st)
}

/// Builds the report of a job from its manifest item and all its logs (a job stopped by a quota
/// limit and resumed later is one job: the pause shows up as `idle_secs`).
pub fn job_report(qp: &QueuePaths, item: &Item) -> JobReport {
    let ended = item.ended.as_deref().and_then(parse_local);
    let roles: BTreeMap<String, &crate::team::Role> = item
        .team
        .as_ref()
        .map(|t| t.roles.iter().map(|r| (crate::team::slug(r.name.trim()).to_lowercase(), r)).collect())
        .unwrap_or_default();

    let mut runs: Vec<RunStats> = Vec::new();
    for (path, slug) in job_logs(qp, &item.id) {
        let Some(mut st) = read_log(&path) else { continue };
        if slug.is_empty() {
            st.model = item.model.clone().or(st.model);
        } else if let Some(r) = roles.get(&slug.to_lowercase()) {
            st.role = Some(r.name.trim().to_string());
            st.model = r.model.clone().filter(|m| !m.is_empty()).or(st.model);
        } else {
            st.role = Some(slug.replace('-', " "));
        }
        runs.push(st);
    }
    runs.sort_by_key(|r| r.started);

    let mut totals: Vec<AgentTotals> = Vec::new();
    for r in &runs {
        let pos = match totals.iter().position(|t| t.agent == r.agent) {
            Some(p) => p,
            None => {
                totals.push(AgentTotals {
                    agent: r.agent.clone(),
                    runs: 0,
                    secs: 0,
                    tokens: Tokens::default(),
                    cost_usd: None,
                    five_hour: Window::default(),
                    week: Window::default(),
                    images: 0,
                });
                totals.len() - 1
            }
        };
        let t = &mut totals[pos];
        t.runs += 1;
        t.secs += r.secs;
        t.tokens.add(&r.tokens);
        t.images += r.images;
        if let Some(c) = r.cost_usd {
            t.cost_usd = Some(t.cost_usd.unwrap_or(0.0) + c);
        }
        // Runs are sorted by start, so a later run's last reading is the newest one.
        t.five_hour.merge_later(&r.five_hour);
        t.week.merge_later(&r.week);
    }

    let mut edges: Vec<(DateTime<Utc>, i32)> = Vec::new();
    for r in &runs {
        if let (Some(a), Some(b)) = (r.started, r.ended) {
            edges.push((a, 1));
            edges.push((b, -1));
        }
    }
    edges.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    // Peak parallelism, and how long at least one agent was working.
    let (mut cur, mut peak, mut busy, mut since) = (0i32, 0i32, 0i64, None::<DateTime<Utc>>);
    for (t, d) in edges {
        if cur == 0 && d > 0 {
            since = Some(t);
        }
        cur += d;
        if cur == 0 {
            if let Some(s) = since.take() {
                busy += (t - s).num_seconds();
            }
        }
        peak = peak.max(cur);
    }
    let first = runs.iter().filter_map(|r| r.started).min();
    let last = ended.or_else(|| runs.iter().filter_map(|r| r.ended).max());
    let wall = match (first, last) {
        (Some(a), Some(b)) => Some((b - a).num_seconds().max(0) as u64),
        _ => None,
    };

    JobReport {
        id: item.id.clone(),
        title: item.title.clone(),
        wall_secs: wall,
        idle_secs: wall.map(|w| w.saturating_sub(busy.max(0) as u64)).unwrap_or(0),
        work_secs: runs.iter().map(|r| r.secs).sum(),
        peak_parallel: peak.max(0) as u32,
        runs,
        totals,
        orchestra: orchestra_summary(qp, item),
    }
}

/// "1 h 5 min", "12 min", "40 s" (units follow the language).
pub fn duration_text(secs: u64) -> String {
    let (h, m) = (secs / 3600, (secs % 3600) / 60);
    if h > 0 {
        tf("report.dur_hm", &[("h", &h.to_string()), ("m", &m.to_string())])
    } else if m > 0 {
        tf("report.dur_m", &[("m", &m.to_string())])
    } else {
        tf("report.dur_s", &[("s", &secs.to_string())])
    }
}

/// "31.2M", "840K" (short scale; the decimal mark follows the language).
pub fn tokens_text(n: u64) -> String {
    if n >= 1_000_000 {
        let v = format!("{:.1}", n as f64 / 1e6).replace('.', &t("report.decimal_mark"));
        tf("report.tokens_m", &[("n", &v)])
    } else if n >= 1_000 {
        tf("report.tokens_k", &[("n", &(n / 1000).to_string())])
    } else {
        n.to_string()
    }
}

/// One line for the board when a job ends.
pub fn one_line(r: &JobReport) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(w) = r.wall_secs {
        if r.idle_secs >= 120 {
            parts.push(tf(
                "report.wall_idle",
                &[("total", &duration_text(w)), ("work", &duration_text(w - r.idle_secs)), ("idle", &duration_text(r.idle_secs))],
            ));
        } else {
            parts.push(duration_text(w));
        }
    }
    for tot in &r.totals {
        let name = crate::queue::Agent::parse(&tot.agent).unwrap_or(crate::queue::Agent::Codex).name();
        let mut s = tf("report.agent_runs", &[("agent", name), ("runs", &tot.runs.to_string()), ("time", &duration_text(tot.secs))]);
        if let Some(u) = tot.five_hour.used() {
            s.push_str(&tf("report.five_hour", &[("n", &(u.round() as i64).to_string())]));
        }
        parts.push(s);
    }
    let tok: u64 = r.totals.iter().map(|t| t.tokens.total()).sum();
    if tok > 0 {
        parts.push(tf("report.tokens", &[("n", &tokens_text(tok))]));
    }
    if r.peak_parallel > 1 {
        parts.push(tf("report.peak", &[("n", &r.peak_parallel.to_string())]));
    }
    if let Some(o) = &r.orchestra {
        parts.push(tf("report.orchestra", &[("done", &o.done.to_string()), ("tasks", &o.tasks.to_string()), ("waves", &o.waves.to_string())]));
    }
    tf("report.summary", &[("title", &r.title), ("parts", &parts.join(" · "))])
}

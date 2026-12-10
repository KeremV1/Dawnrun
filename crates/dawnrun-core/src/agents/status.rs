//! Is an agent installed, which version, signed in? Free checks only: `--version`, `login status` /
//! `auth status` / `usage --json`. Never a prompt, never a turn, no quota.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::locate::{custom_path_invalid, locate_cached, Source};
use super::{no_window, Launcher};
use crate::defaults::Settings;
use crate::i18n::t;
use crate::queue::Agent;

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);
/// `agy usage` asks the server; give it a little longer.
const USAGE_TIMEOUT: Duration = Duration::from_secs(20);

/// What the window shows for one agent.
#[derive(Serialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatus {
    pub installed: bool,
    pub path: Option<String>,
    /// "custom" | "path" | "installer" | "desktop" | "editor" | "none"
    pub source: String,
    /// "VS Code", "Cursor", ... when `source` is "editor".
    pub editor: Option<String>,
    pub version: Option<String>,
    /// None = could not tell.
    pub signed_in: Option<bool>,
    pub custom_path_invalid: bool,
    /// A short reason when something is wrong (in the interface language).
    pub detail: Option<String>,
    /// Subscription plan, lowercase: "free" | "plus" | "pro" | "max" | "team" | "business" | "enterprise" |
    /// "edu" | "api" (API billing) | another raw id. None = unknown.
    pub plan: Option<String>,
    /// Whether the plan can run jobs. None = unknown.
    pub plan_ok: Option<bool>,
}

/// The results of the free probes.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Probe {
    pub version: Option<String>,
    pub signed_in: Option<bool>,
    pub plan: Option<String>,
    pub plan_ok: Option<bool>,
}

struct Output {
    ok: bool,
    text: String,
}

/// Runs the launcher with `args`, hidden window, killed after `timeout`. None = could not start or timed out.
fn run(launcher: &Launcher, args: &[&str], timeout: Duration) -> Option<Output> {
    let mut cmd = Command::new(&launcher.program);
    cmd.args(&launcher.pre_args).args(args);
    for (k, v) in &launcher.env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    no_window(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let mut readers = Vec::new();
    if let Some(mut o) = child.stdout.take() {
        readers.push(std::thread::spawn(move || {
            let mut s = String::new();
            let _ = o.read_to_string(&mut s);
            s
        }));
    }
    if let Some(mut e) = child.stderr.take() {
        readers.push(std::thread::spawn(move || {
            let mut s = String::new();
            let _ = e.read_to_string(&mut s);
            s
        }));
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let status = status?;
    let text = readers.into_iter().filter_map(|r| r.join().ok()).collect::<Vec<_>>().join("\n");
    Some(Output { ok: status.success(), text })
}

/// The first version-looking token: "codex-cli 0.171.0-alpha.13.2" -> "0.171.0-alpha.13.2",
/// "2.1.332 (Claude Code)" -> "2.1.332".
pub fn parse_version(text: &str) -> Option<String> {
    text.split_whitespace()
        .map(|w| w.trim_start_matches('v'))
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.'))
        .map(str::to_string)
}

fn codex_signed_in(o: &Output) -> Option<bool> {
    let l = o.text.to_lowercase();
    if l.contains("not logged in") {
        Some(false)
    } else if o.ok && l.contains("logged in") {
        Some(true)
    } else {
        None
    }
}

/// `claude auth status` prints JSON with `loggedIn` (exit 1 when signed out).
fn claude_signed_in(o: &Output) -> Option<bool> {
    let start = o.text.find('{')?;
    let end = o.text.rfind('}')?;
    let v: serde_json::Value = serde_json::from_str(o.text.get(start..=end)?).ok()?;
    v.get("loggedIn")?.as_bool()
}

/// Plan from `claude auth status` JSON: (plan, planOk). Claude Code needs a paid plan (Pro, Max, Team,
/// Enterprise) or API billing; a Claude.ai account without one cannot run jobs.
/// `agy usage --json`: a SUCCESS answer means signed in with a plan that has quota; agy asking for a sign-in
/// means signed out. agy does not name the plan.
fn antigravity_signed_in(o: &Output) -> Option<bool> {
    let v = o.text.lines().find_map(|l| serde_json::from_str::<serde_json::Value>(l.trim()).ok());
    if v.as_ref().and_then(|v| v.get("status")).and_then(|s| s.as_str()) == Some("SUCCESS") {
        return Some(true);
    }
    let low = o.text.to_lowercase();
    if low.contains("authentication required") || low.contains("not signed in") || low.contains("sign in") || low.contains("login") {
        return Some(false);
    }
    None
}

fn claude_plan(o: &Output) -> (Option<String>, Option<bool>) {
    let parse = || -> Option<serde_json::Value> {
        let start = o.text.find('{')?;
        let end = o.text.rfind('}')?;
        serde_json::from_str(o.text.get(start..=end)?).ok()
    };
    let Some(v) = parse() else { return (None, None) };
    if v.get("loggedIn").and_then(|x| x.as_bool()) != Some(true) {
        return (None, None);
    }
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let method = text("authMethod");
    if method.as_deref().is_some_and(|m| m != "claude.ai") {
        return (Some("api".into()), Some(true));
    }
    let plan = text("subscriptionType").or_else(|| text("planTier"));
    match plan {
        Some(p) if p != "free" => (Some(p), Some(true)),
        // a Claude.ai login without a paid plan
        _ if method.is_some() => (Some("free".into()), Some(false)),
        _ => (None, None),
    }
}

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The plan of the ChatGPT login in `<home>/auth.json`, read from the id token's `chatgpt_plan_type` claim
/// (payload only, signature not checked). Nothing else leaves this function: no token, e-mail or
/// organisation. "api" for an API-key login.
fn codex_plan_in(home: &std::path::Path) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(home.join("auth.json")).ok()?).ok()?;
    let mode = v.get("auth_mode").and_then(|x| x.as_str()).unwrap_or("").to_lowercase();
    let jwt = v.pointer("/tokens/id_token").and_then(|x| x.as_str()).filter(|s| !s.is_empty());
    let Some(jwt) = jwt else {
        let key = v.get("OPENAI_API_KEY").and_then(|x| x.as_str()).is_some_and(|k| !k.is_empty());
        return (mode.contains("api") || key).then(|| "api".to_string());
    };
    if mode.contains("api") {
        return Some("api".into());
    }
    let payload: serde_json::Value = serde_json::from_slice(&b64url_decode(jwt.split('.').nth(1)?)?).ok()?;
    let p = payload.get("https://api.openai.com/auth")?.get("chatgpt_plan_type")?.as_str()?.trim().to_lowercase();
    (!p.is_empty()).then_some(p)
}

pub(crate) fn codex_plan() -> Option<String> {
    let home = std::env::var_os("CODEX_HOME").filter(|h| !h.is_empty()).map(std::path::PathBuf::from).or_else(|| super::home().map(|h| h.join(".codex")))?;
    codex_plan_in(&home)
}

/// Whether Claude Code has a login (one `auth status` call, no quota). None = it did not say.
pub fn claude_is_signed_in(launcher: &Launcher) -> Option<bool> {
    run(launcher, &["auth", "status"], LOGIN_TIMEOUT).and_then(|o| claude_signed_in(&o))
}

/// Plan check of Claude Code alone (one `auth status` call), for the engine: Some(false) = no usable plan.
pub fn claude_plan_ok(launcher: &Launcher) -> Option<bool> {
    run(launcher, &["auth", "status"], LOGIN_TIMEOUT).and_then(|o| claude_plan(&o).1)
}

/// Fallback for a CLI without `auth status`: the credentials file (Windows, Linux; on macOS the login
/// lives in the Keychain, so a missing file says nothing).
fn claude_credentials_hint() -> Option<bool> {
    if cfg!(target_os = "macos") {
        return None;
    }
    super::home().filter(|h| h.join(".claude").join(".credentials.json").is_file()).map(|_| true)
}

/// Version and login of the program started by `launcher`. The two probes run side by side.
pub fn probe(agent: Agent, launcher: &Launcher) -> Probe {
    std::thread::scope(|s| {
        let v = s.spawn(|| run(launcher, &["--version"], VERSION_TIMEOUT).filter(|o| o.ok).and_then(|o| parse_version(&o.text)));
        let login = s.spawn(|| match agent {
            Agent::Codex => {
                let signed_in = run(launcher, &["login", "status"], LOGIN_TIMEOUT).and_then(|o| codex_signed_in(&o));
                let plan = codex_plan();
                let plan_ok = plan.as_ref().map(|_| true);
                (signed_in, plan, plan_ok)
            }
            Agent::Claude => {
                let o = run(launcher, &["auth", "status"], LOGIN_TIMEOUT);
                let signed_in = o.as_ref().and_then(claude_signed_in).or_else(claude_credentials_hint);
                let (plan, plan_ok) = o.as_ref().map(claude_plan).unwrap_or((None, None));
                (signed_in, plan, plan_ok)
            }
            Agent::Antigravity => {
                // the plan only shows in agy's status line, so it is read there, side by side with the usage read;
                // never for a test's fake (a launcher with arguments)
                let real = launcher.pre_args.is_empty();
                let (signed_in, plan) = std::thread::scope(|s| {
                    let plan = s.spawn(|| if real { super::antigravity::read_plan(launcher) } else { None });
                    let signed_in = run(launcher, &["usage", "--json"], USAGE_TIMEOUT).and_then(|o| antigravity_signed_in(&o));
                    (signed_in, plan.join().ok().flatten())
                });
                let plan = plan.filter(|_| signed_in != Some(false));
                (signed_in, plan, signed_in.filter(|s| *s))
            }
        });
        let (signed_in, plan, plan_ok) = login.join().ok().unwrap_or((None, None, None));
        Probe { version: v.join().ok().flatten(), signed_in, plan, plan_ok }
    })
}

/// Full status of one agent for the given settings (blocking, a few seconds at most).
pub fn agent_status(agent: Agent, settings: &Settings, cache: Option<&std::path::Path>) -> AgentStatus {
    let invalid = custom_path_invalid(agent, settings);
    let Some(found) = locate_cached(agent, settings, cache) else {
        return AgentStatus {
            source: "none".into(),
            custom_path_invalid: invalid,
            detail: Some(t(if invalid { "status.custom_invalid" } else { "status.not_found" })),
            ..Default::default()
        };
    };
    let p = probe(agent, &Launcher::exe(&found.path));
    let detail = if p.version.is_none() {
        Some(t("status.version_failed"))
    } else if p.signed_in == Some(false) {
        Some(t("status.not_signed_in"))
    } else if p.plan_ok == Some(false) {
        Some(t("status.no_plan"))
    } else {
        None
    };
    AgentStatus {
        installed: true,
        path: Some(found.path.to_string_lossy().to_string()),
        source: found.source.key().into(),
        editor: match &found.source {
            Source::Editor(e) => Some(e.clone()),
            _ => None,
        },
        version: p.version,
        signed_in: p.signed_in,
        custom_path_invalid: false,
        detail,
        plan: p.plan,
        plan_ok: p.plan_ok,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn node_ok() -> bool {
        Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success())
    }

    fn fake(name: &str, logged_in: bool) -> Launcher {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("tests").join(name).canonicalize().unwrap();
        let p = p.to_string_lossy().trim_start_matches(r"\\?\").to_string();
        Launcher { program: "node".into(), pre_args: vec![p], env: vec![("FAKE_LOGGED_IN".into(), if logged_in { "1" } else { "0" }.into())] }
    }

    #[test]
    fn version_tokens() {
        assert_eq!(parse_version("codex-cli 0.171.0-alpha.13.2\n").as_deref(), Some("0.171.0-alpha.13.2"));
        assert_eq!(parse_version("2.1.332 (Claude Code)").as_deref(), Some("2.1.332"));
        assert_eq!(parse_version("nothing here"), None);
    }

    #[test]
    fn login_outputs() {
        let o = |ok, text: &str| Output { ok, text: text.into() };
        assert_eq!(codex_signed_in(&o(true, "Logged in using ChatGPT")), Some(true));
        assert_eq!(codex_signed_in(&o(false, "Not logged in")), Some(false));
        assert_eq!(codex_signed_in(&o(false, "boom")), None);
        assert_eq!(claude_signed_in(&o(true, "{\n \"loggedIn\": true, \"email\": \"x\"\n}")), Some(true));
        assert_eq!(claude_signed_in(&o(false, "{\"loggedIn\": false}")), Some(false));
        assert_eq!(claude_signed_in(&o(false, "unknown command")), None);
    }

    fn plan_of(json: &str) -> (Option<String>, Option<bool>) {
        claude_plan(&Output { ok: true, text: json.into() })
    }

    #[test]
    fn claude_plans() {
        let pro = r#"{"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "pro", "planTier": "pro"}"#;
        assert_eq!(plan_of(pro), (Some("pro".into()), Some(true)));
        assert_eq!(plan_of(r#"{"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "max"}"#), (Some("max".into()), Some(true)));
        assert_eq!(plan_of(r#"{"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": null}"#), (Some("free".into()), Some(false)));
        assert_eq!(plan_of(r#"{"loggedIn": true, "authMethod": "claude.ai"}"#), (Some("free".into()), Some(false)));
        assert_eq!(plan_of(r#"{"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "free"}"#), (Some("free".into()), Some(false)));
        assert_eq!(plan_of(r#"{"loggedIn": true, "authMethod": "console"}"#), (Some("api".into()), Some(true)));
        assert_eq!(plan_of(r#"{"loggedIn": true, "subscriptionType": "team"}"#), (Some("team".into()), Some(true)));
        assert_eq!(plan_of(r#"{"loggedIn": true}"#), (None, None));
        assert_eq!(plan_of(r#"{"loggedIn": false, "authMethod": "claude.ai"}"#), (None, None));
        assert_eq!(plan_of("nope"), (None, None));
    }

    fn b64(bytes: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut s = String::new();
        for ch in bytes.chunks(3) {
            let n = ch.iter().enumerate().fold(0u32, |a, (i, b)| a | (*b as u32) << (16 - 8 * i));
            for i in 0..=ch.len() {
                s.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        s
    }

    fn write_auth(dir: &std::path::Path, mode: &str, claims: Option<&str>, key: Option<&str>) {
        let tokens = claims.map(|c| format!(r#","tokens":{{"id_token":"{}.{}.sig","access_token":"x"}}"#, b64(br#"{"alg":"none"}"#), b64(c.as_bytes()))).unwrap_or_default();
        let key = key.map(|k| format!(r#","OPENAI_API_KEY":"{k}""#)).unwrap_or_default();
        std::fs::write(dir.join("auth.json"), format!(r#"{{"auth_mode":"{mode}"{key}{tokens}}}"#)).unwrap();
    }

    #[test]
    fn codex_plans_from_id_token() {
        let d = tempfile::tempdir().unwrap();
        let claims = |p: &str| format!(r#"{{"email":"secret@example.com","https://api.openai.com/auth":{{"chatgpt_plan_type":"{p}","chatgpt_account_id":"x"}}}}"#);
        write_auth(d.path(), "chatgpt", Some(&claims("free")), None);
        assert_eq!(codex_plan_in(d.path()).as_deref(), Some("free"));
        write_auth(d.path(), "chatgpt", Some(&claims("Plus")), None);
        assert_eq!(codex_plan_in(d.path()).as_deref(), Some("plus"));
        write_auth(d.path(), "apikey", None, Some("sk-test"));
        assert_eq!(codex_plan_in(d.path()).as_deref(), Some("api"));
        write_auth(d.path(), "chatgpt", Some(r#"{"email":"x"}"#), None);
        assert_eq!(codex_plan_in(d.path()), None);
        assert_eq!(codex_plan_in(&d.path().join("nowhere")), None);
        assert_eq!(b64url_decode(&b64(b"hello world!?")).unwrap(), b"hello world!?");
    }

    #[test]
    fn fake_agents_report_version_and_login() {
        if !node_ok() {
            println!("SKIP: node not found");
            return;
        }
        let p = probe(Agent::Codex, &fake("fake-app-server.mjs", true));
        assert_eq!((p.version.as_deref(), p.signed_in), (Some("0.130.0"), Some(true)));
        let p = probe(Agent::Codex, &fake("fake-app-server.mjs", false));
        assert_eq!(p.signed_in, Some(false));
        let p = probe(Agent::Claude, &fake("fake-claude.mjs", true));
        assert_eq!((p.version.as_deref(), p.signed_in), (Some("2.1.999"), Some(true)));
        let p = probe(Agent::Claude, &fake("fake-claude.mjs", false));
        assert_eq!(p.signed_in, Some(false));
    }

    #[test]
    fn missing_and_invalid_custom_path() {
        let mut s = Settings::default();
        s.agents.claude.path = "/definitely/not/here/claude".into();
        let st = agent_status(Agent::Claude, &s, None);
        assert!(!st.installed && st.custom_path_invalid && st.source == "none" && st.detail.is_some());
    }

    /// Real agents on this machine (free commands only): `cargo test -p dawnrun-core -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_real_statuses() {
        let s = Settings::default();
        for a in Agent::ALL {
            let st = agent_status(a, &s, None);
            println!("{}: installed={} signedIn={:?} plan={:?} planOk={:?}", a.name(), st.installed, st.signed_in, st.plan, st.plan_ok);
        }
    }
}

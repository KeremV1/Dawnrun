//! Is an agent installed, which version, signed in? Free checks only: `--version`, `login status` /
//! `auth status`. Never a prompt, never a turn, no quota.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::locate::{custom_path_invalid, locate, Source};
use super::{no_window, Launcher};
use crate::defaults::Settings;
use crate::i18n::t;
use crate::queue::Agent;

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);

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
}

/// The results of the free probes.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Probe {
    pub version: Option<String>,
    pub signed_in: Option<bool>,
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
        let signed_in = s.spawn(|| match agent {
            Agent::Codex => run(launcher, &["login", "status"], LOGIN_TIMEOUT).and_then(|o| codex_signed_in(&o)),
            Agent::Claude => run(launcher, &["auth", "status"], LOGIN_TIMEOUT).and_then(|o| claude_signed_in(&o)).or_else(claude_credentials_hint),
        });
        Probe { version: v.join().ok().flatten(), signed_in: signed_in.join().ok().flatten() }
    })
}

/// Full status of one agent for the given settings (blocking, a few seconds at most).
pub fn agent_status(agent: Agent, settings: &Settings) -> AgentStatus {
    let invalid = custom_path_invalid(agent, settings);
    let Some(found) = locate(agent, settings) else {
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

    #[test]
    fn fake_agents_report_version_and_login() {
        if !node_ok() {
            println!("SKIP: node not found");
            return;
        }
        let p = probe(Agent::Codex, &fake("fake-app-server.mjs", true));
        assert_eq!(p, Probe { version: Some("0.130.0".into()), signed_in: Some(true) });
        let p = probe(Agent::Codex, &fake("fake-app-server.mjs", false));
        assert_eq!(p.signed_in, Some(false));
        let p = probe(Agent::Claude, &fake("fake-claude.mjs", true));
        assert_eq!(p, Probe { version: Some("2.1.999".into()), signed_in: Some(true) });
        let p = probe(Agent::Claude, &fake("fake-claude.mjs", false));
        assert_eq!(p.signed_in, Some(false));
    }

    #[test]
    fn missing_and_invalid_custom_path() {
        let mut s = Settings::default();
        s.agents.claude.path = "/definitely/not/here/claude".into();
        let st = agent_status(Agent::Claude, &s);
        assert!(!st.installed && st.custom_path_invalid && st.source == "none" && st.detail.is_some());
    }

    /// Real agents on this machine (free commands only): `cargo test -p dawnrun-core -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_real_statuses() {
        let s = Settings::default();
        for a in [Agent::Codex, Agent::Claude] {
            println!("{}: {:?}", a.name(), agent_status(a, &s));
        }
    }
}

//! Install, update and sign in for the three agents, with the vendors' own commands.
//!
//! [`try_plan`] is a pure function: agent + action + operating system + what discovery found -> the command to
//! run ([`CommandPlan`]), or the reason there is nothing to run ([`Unavailable`]). [`run`] executes a plan through a
//! [`Spawner`] (tests use a fake; nothing here ever starts a real agent or installer in a test) and streams the
//! output lines to a callback. Sign-in plans open a visible terminal window: the agent asks for a browser
//! approval and may be interactive.
//!
//! Sources (checked 09.12.2026):
//! - Claude Code, <https://code.claude.com/docs/en/setup>: native installer `irm https://claude.ai/install.ps1 | iex`
//!   (Windows) / `curl -fsSL https://claude.ai/install.sh | bash` (macOS, Linux); `claude update`; Homebrew
//!   (`brew upgrade claude-code`), WinGet (`winget upgrade Anthropic.ClaudeCode`) and npm
//!   (`npm install -g @anthropic-ai/claude-code@latest`) installs update with their own manager;
//!   `claude auth login` (<https://code.claude.com/docs/en/cli-reference>).
//! - Codex CLI, <https://github.com/openai/codex>: `curl -fsSL https://chatgpt.com/codex/install.sh | sh`,
//!   `powershell -ExecutionPolicy ByPass -c "irm https://chatgpt.com/codex/install.ps1 | iex"`, npm
//!   `@openai/codex`, `brew install --cask codex`. The docs update with the same command as the install; no
//!   `codex update` is documented, so none is used. `codex login` is the sign-in command Dawnrun already probes.
//! - Antigravity CLI, <https://antigravity.google/docs/cli>: `install.sh` / `install.ps1` under
//!   `https://antigravity.google/cli/`. No update or login subcommand is documented: the installer is run again
//!   to update, and `agy` itself (first launch) is the sign-in. Unverified; see `antigravity-notes.md`.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::discover;
use super::locate::{Located, Source};
use crate::queue::Agent;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Install,
    Update,
    SignIn,
}

/// What discovery found, for the actions that depend on how the agent was installed.
#[derive(Clone, Debug, Default)]
pub struct Context {
    pub path: Option<PathBuf>,
    pub source: Option<Source>,
}

impl Context {
    pub fn from_located(found: Option<&Located>) -> Context {
        Context { path: found.map(|l| l.path.clone()), source: found.map(|l| l.source.clone()) }
    }
}

/// Why there is no command for an action.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Unavailable {
    /// Update / sign in need an installed program.
    NotInstalled,
    /// A Store or desktop app found: its own app store updates it.
    AppManaged,
    /// An editor extension found: the editor updates it.
    EditorManaged,
}

impl Unavailable {
    pub fn key(self) -> &'static str {
        match self {
            Unavailable::NotInstalled => "notInstalled",
            Unavailable::AppManaged => "appManaged",
            Unavailable::EditorManaged => "editorManaged",
        }
    }
    /// English fallback text (the window localizes by [`Unavailable::key`]).
    pub fn text(self) -> &'static str {
        match self {
            Unavailable::NotInstalled => "The agent is not installed.",
            Unavailable::AppManaged => "It is updated by its app store.",
            Unavailable::EditorManaged => "It is updated by the editor that installed it.",
        }
    }
}

/// A command to run.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommandPlan {
    pub program: String,
    pub args: Vec<String>,
    /// Runs in a new, visible terminal window (sign-in); then no output comes back and no exit code.
    pub visible_terminal: bool,
    /// Needs administrator rights. (None of today's commands do: everything installs per user.)
    pub admin: bool,
    /// Programs that must exist first (`npm`); [`run`] reports a missing one instead of starting.
    pub needs: Vec<String>,
    /// The command as one line of shell text, for the confirmation layer and the terminal window.
    pub command_line: String,
    /// One English sentence on what it does.
    pub description: String,
}

fn plan_of(program: &str, args: &[&str], needs: &[&str], command_line: String, description: &str) -> CommandPlan {
    CommandPlan {
        program: program.into(),
        args: args.iter().map(|s| s.to_string()).collect(),
        visible_terminal: false,
        admin: false,
        needs: needs.iter().map(|s| s.to_string()).collect(),
        command_line,
        description: description.into(),
    }
}

/// `powershell -c "<line>"`, hidden: used by the Windows install scripts.
fn powershell(line: &str, description: &str) -> CommandPlan {
    plan_of("powershell", &["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", line], &[], line.into(), description)
}

/// `sh -c "<line>"` for the macOS / Linux install scripts.
fn shell(line: &str, description: &str) -> CommandPlan {
    plan_of("sh", &["-c", line], &[], line.into(), description)
}

/// How an agent got onto the computer, judged from where its program lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Own,
    Npm,
    Brew,
    WinGet,
    Store,
    Editor,
}

fn method_of(ctx: &Context) -> Method {
    match &ctx.source {
        Some(Source::DesktopApp) => return Method::Store,
        Some(Source::Editor(_)) => return Method::Editor,
        _ => {}
    }
    let p = ctx.path.as_deref().map(|p| p.to_string_lossy().replace('\\', "/").to_lowercase()).unwrap_or_default();
    if p.contains("/windowsapps/") {
        Method::Store
    } else if p.contains("/node_modules/") || p.contains("/appdata/roaming/npm/") || p.contains("/.npm-global/") || p.contains("/.npm-packages/") || p.contains("/.nvm/") || p.contains("/.volta/") || p.contains("/.bun/") {
        Method::Npm
    } else if p.contains("/homebrew/") || p.contains("/caskroom/") || p.contains("/cellar/") || p.contains("/linuxbrew/") {
        Method::Brew
    } else if p.contains("/winget/") {
        Method::WinGet
    } else {
        Method::Own
    }
}

/// `'text'` for PowerShell (a quote inside is doubled).
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `'text'` for sh.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The line that runs the installed program with `args` in a terminal of `os`.
fn program_line(os: &str, ctx: &Context, fallback: &str, args: &str) -> String {
    let prog = ctx.path.as_ref().map(|p| p.to_string_lossy().to_string());
    match (os, prog) {
        ("windows", Some(p)) => format!("& {} {args}", ps_quote(&p)),
        ("windows", None) => format!("{fallback} {args}"),
        (_, Some(p)) => format!("{} {args}", sh_quote(&p)),
        (_, None) => format!("{fallback} {args}"),
    }
}

fn sign_in_plan(os: &str, ctx: &Context, name: &str, args: &str, description: &str) -> CommandPlan {
    let line = program_line(os, ctx, name, args).trim_end().to_string();
    let mut p = plan_of(name, &[], &[], line, description);
    p.program = ctx.path.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|| name.to_string());
    p.args = args.split_whitespace().map(String::from).collect();
    p.visible_terminal = true;
    p
}

fn npm_program(os: &str) -> &'static str {
    if os == "windows" { "npm.cmd" } else { "npm" }
}

/// The command for `action` on `agent` on `os` ("windows" | "macos" | "linux"), or why there is none.
pub fn try_plan(agent: Agent, action: Action, os: &str, ctx: &Context) -> Result<CommandPlan, Unavailable> {
    let win = os == "windows";
    let installed = ctx.path.is_some();
    let method = method_of(ctx);
    match action {
        Action::Install => Ok(match agent {
            Agent::Claude if win => powershell("irm https://claude.ai/install.ps1 | iex", "Installs Claude Code with Anthropic's own installer (per user, no administrator needed)."),
            Agent::Claude => shell("curl -fsSL https://claude.ai/install.sh | bash", "Installs Claude Code with Anthropic's own installer (per user, no administrator needed)."),
            Agent::Codex if win => powershell("irm https://chatgpt.com/codex/install.ps1 | iex", "Installs the Codex CLI with OpenAI's own installer (per user, no administrator needed)."),
            Agent::Codex => shell("curl -fsSL https://chatgpt.com/codex/install.sh | sh", "Installs the Codex CLI with OpenAI's own installer (per user, no administrator needed)."),
            Agent::Antigravity if win => powershell("irm https://antigravity.google/cli/install.ps1 | iex", "Installs the Antigravity CLI (agy) with Google's own installer (about 270 MB, shows no progress)."),
            Agent::Antigravity => shell("curl -fsSL https://antigravity.google/cli/install.sh | bash", "Installs the Antigravity CLI (agy) with Google's own installer (about 270 MB)."),
        }),
        Action::Update => {
            if !installed {
                return Err(Unavailable::NotInstalled);
            }
            match method {
                Method::Store => return Err(Unavailable::AppManaged),
                Method::Editor => return Err(Unavailable::EditorManaged),
                _ => {}
            }
            let (npm_pkg, brew_line, brew_args, winget): (&str, &str, &[&str], Option<&str>) = match agent {
                Agent::Claude => ("@anthropic-ai/claude-code@latest", "brew upgrade claude-code", &["upgrade", "claude-code"], Some("Anthropic.ClaudeCode")),
                Agent::Codex => ("@openai/codex@latest", "brew upgrade --cask codex", &["upgrade", "--cask", "codex"], None),
                Agent::Antigravity => ("", "", &[], None),
            };
            Ok(match (method, agent) {
                (Method::Npm, Agent::Claude | Agent::Codex) => plan_of(npm_program(os), &["install", "-g", npm_pkg], &["npm"], format!("npm install -g {npm_pkg}"), "Updates the global npm package to the latest version."),
                (Method::Brew, Agent::Claude | Agent::Codex) => plan_of("brew", brew_args, &["brew"], brew_line.into(), "Updates the Homebrew package."),
                (Method::WinGet, Agent::Claude) => {
                    let id = winget.unwrap_or_default();
                    plan_of("winget", &["upgrade", id], &["winget"], format!("winget upgrade {id}"), "Updates the WinGet package.")
                }
                (_, Agent::Claude) => {
                    let mut p = plan_of("claude", &["update"], &[], program_line(os, ctx, "claude", "update"), "Updates Claude Code to the latest version.");
                    p.program = ctx.path.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|| "claude".into());
                    p
                }
                // Codex and Antigravity: the installer is the documented way to update
                (_, Agent::Codex) => return try_plan(Agent::Codex, Action::Install, os, ctx).map(|mut p| {
                    p.description = "Updates the Codex CLI by running OpenAI's installer again.".into();
                    p
                }),
                (_, Agent::Antigravity) => return try_plan(Agent::Antigravity, Action::Install, os, ctx).map(|mut p| {
                    p.description = "Updates the Antigravity CLI by running Google's installer again.".into();
                    p
                }),
            })
        }
        Action::SignIn => {
            if !installed {
                return Err(Unavailable::NotInstalled);
            }
            Ok(match agent {
                Agent::Claude => sign_in_plan(os, ctx, "claude", "auth login", "Opens a terminal window; Claude Code asks you to approve the sign-in in your browser."),
                Agent::Codex => sign_in_plan(os, ctx, "codex", "login", "Opens a terminal window; Codex asks you to approve the sign-in in your browser."),
                Agent::Antigravity => sign_in_plan(os, ctx, "agy", "", "Opens a terminal window with Antigravity; follow its sign-in on first launch, then close it."),
            })
        }
    }
}

/// [`try_plan`] without the reason.
pub fn plan(agent: Agent, action: Action, os: &str, ctx: &Context) -> Option<CommandPlan> {
    try_plan(agent, action, os, ctx).ok()
}

// ---------------------------------------------------------------- running

/// Starts processes. Tests give a fake.
pub trait Spawner {
    /// Is `program` found on PATH?
    fn has_program(&self, program: &str) -> bool;
    /// Runs to the end; every stdout / stderr line goes to `on_line`. Returns the exit code (None = killed by a signal).
    fn run(&self, program: &str, args: &[String], on_line: &mut dyn FnMut(&str)) -> std::io::Result<Option<i32>>;
    /// Starts and does not wait (a terminal window).
    fn spawn_detached(&self, program: &str, args: &[String]) -> std::io::Result<()>;
}

/// The real thing.
pub struct SystemSpawner;

impl Spawner for SystemSpawner {
    fn has_program(&self, program: &str) -> bool {
        let Some(path) = std::env::var_os("PATH") else { return false };
        let exts: &[&str] = if cfg!(windows) { &["", ".exe", ".cmd", ".bat"] } else { &[""] };
        std::env::split_paths(&path).any(|d| exts.iter().any(|e| d.join(format!("{program}{e}")).is_file()))
    }

    fn run(&self, program: &str, args: &[String], on_line: &mut dyn FnMut(&str)) -> std::io::Result<Option<i32>> {
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        super::no_window(&mut cmd);
        let mut child = cmd.spawn()?;
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let mut readers = Vec::new();
        if let Some(o) = child.stdout.take() {
            readers.push(pump(o, tx.clone()));
        }
        if let Some(e) = child.stderr.take() {
            readers.push(pump(e, tx.clone()));
        }
        drop(tx);
        for line in rx {
            on_line(&line);
        }
        for r in readers {
            let _ = r.join();
        }
        Ok(child.wait()?.code())
    }

    fn spawn_detached(&self, program: &str, args: &[String]) -> std::io::Result<()> {
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        cmd.spawn().map(|_| ())
    }
}

/// Reads lines (any encoding, lossy) of a pipe on its own thread. `\r` also ends a line (progress bars).
fn pump<R: std::io::Read + Send + 'static>(r: R, tx: std::sync::mpsc::Sender<String>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(r);
        let mut buf = Vec::new();
        while reader.read_until(b'\n', &mut buf).unwrap_or(0) > 0 {
            let text = String::from_utf8_lossy(&buf).to_string();
            for part in text.split(['\n', '\r']).map(str::trim_end).filter(|l| !l.is_empty()) {
                if tx.send(part.to_string()).is_err() {
                    return;
                }
            }
            buf.clear();
        }
    })
}

/// The program and arguments that open `line` in a new terminal window of `os`; None when no terminal is found (Linux).
pub fn terminal_command(os: &str, line: &str, spawner: &dyn Spawner) -> Option<(String, Vec<String>)> {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    match os {
        "windows" => {
            let mut args = s(&["/c", "start", "", "powershell", "-NoExit", "-Command"]);
            args.push(line.to_string());
            Some(("cmd".into(), args))
        }
        "macos" => {
            let esc = line.replace('\\', "\\\\").replace('"', "\\\"");
            Some(("osascript".into(), vec!["-e".into(), "tell application \"Terminal\" to activate".into(), "-e".into(), format!("tell application \"Terminal\" to do script \"{esc}\"")]))
        }
        _ => {
            // keep the window open after the command so the user can read the result
            let wrapped = format!("{line}; printf '\\nPress Enter to close...'; read _");
            for (name, flag) in [("x-terminal-emulator", "-e"), ("gnome-terminal", "--"), ("konsole", "-e"), ("xfce4-terminal", "-x"), ("xterm", "-e")] {
                if spawner.has_program(name) {
                    return Some((name.into(), vec![flag.into(), "sh".into(), "-c".into(), wrapped]));
                }
            }
            None
        }
    }
}

/// How an action ended.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub ok: bool,
    /// Exit code; None for a terminal window (no code comes back) or when nothing started.
    pub code: Option<i32>,
    /// Machine-readable cause when not ok: "notInstalled" | "appManaged" | "editorManaged" | "missing:<program>" |
    /// "noTerminal" | "spawn" | "exit"; "terminal" when a terminal window was opened.
    pub reason: String,
    /// English text for the log; the window localizes by `reason`.
    pub message: String,
}

fn fail(reason: &str, message: impl Into<String>) -> Outcome {
    Outcome { ok: false, code: None, reason: reason.into(), message: message.into() }
}

/// Runs `action`. Output lines go to `on_line`. Never leaves the caller guessing: every path returns an [`Outcome`].
pub fn run(agent: Agent, action: Action, os: &str, ctx: &Context, spawner: &dyn Spawner, on_line: &mut dyn FnMut(&str)) -> Outcome {
    let p = match try_plan(agent, action, os, ctx) {
        Ok(p) => p,
        Err(u) => return fail(u.key(), u.text()),
    };
    if let Some(missing) = p.needs.iter().find(|n| !spawner.has_program(n)) {
        return fail(&format!("missing:{missing}"), format!("{missing} is needed for this and was not found."));
    }
    if p.visible_terminal {
        let Some((prog, args)) = terminal_command(os, &p.command_line, spawner) else {
            return fail("noTerminal", format!("No terminal program found. Run this yourself: {}", p.command_line));
        };
        return match spawner.spawn_detached(&prog, &args) {
            Ok(()) => Outcome { ok: true, code: None, reason: "terminal".into(), message: "A terminal window was opened.".into() },
            Err(e) => fail("spawn", format!("Could not open a terminal window: {e}")),
        };
    }
    match spawner.run(&p.program, &p.args, on_line) {
        Ok(Some(0)) => Outcome { ok: true, code: Some(0), reason: String::new(), message: String::new() },
        Ok(code) => Outcome { ok: false, code, reason: "exit".into(), message: format!("The command ended with {}.", code.map_or("an error".to_string(), |c| format!("exit code {c}"))) },
        Err(e) => fail("spawn", format!("Could not start {}: {e}", p.program)),
    }
}

/// After an action: the programs may have moved, so forget the failed scans and the remembered path of `agent`
/// (`cache` = the queue's `agent-paths.json`); the next lookup finds it again.
pub fn forget_found(agent: Agent, cache: Option<&Path>) {
    discover::forget_misses();
    if let Some(c) = cache {
        discover::cache_forget(c, agent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn ctx(path: &str, source: Source) -> Context {
        Context { path: Some(PathBuf::from(path)), source: Some(source) }
    }
    fn none() -> Context {
        Context::default()
    }

    #[derive(Default)]
    struct Fake {
        programs: Vec<&'static str>,
        lines: Vec<&'static str>,
        code: Option<i32>,
        fail_spawn: bool,
        ran: RefCell<Vec<(String, Vec<String>)>>,
        detached: RefCell<Vec<(String, Vec<String>)>>,
    }
    impl Spawner for Fake {
        fn has_program(&self, p: &str) -> bool {
            self.programs.contains(&p)
        }
        fn run(&self, program: &str, args: &[String], on_line: &mut dyn FnMut(&str)) -> std::io::Result<Option<i32>> {
            if self.fail_spawn {
                return Err(std::io::Error::other("nope"));
            }
            self.ran.borrow_mut().push((program.into(), args.to_vec()));
            self.lines.iter().for_each(|l| on_line(l));
            Ok(self.code)
        }
        fn spawn_detached(&self, program: &str, args: &[String]) -> std::io::Result<()> {
            if self.fail_spawn {
                return Err(std::io::Error::other("nope"));
            }
            self.detached.borrow_mut().push((program.into(), args.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn install_table() {
        let line = |a, os| plan(a, Action::Install, os, &none()).unwrap().command_line;
        assert_eq!(line(Agent::Claude, "windows"), "irm https://claude.ai/install.ps1 | iex");
        assert_eq!(line(Agent::Claude, "macos"), "curl -fsSL https://claude.ai/install.sh | bash");
        assert_eq!(line(Agent::Claude, "linux"), "curl -fsSL https://claude.ai/install.sh | bash");
        assert_eq!(line(Agent::Codex, "windows"), "irm https://chatgpt.com/codex/install.ps1 | iex");
        assert_eq!(line(Agent::Codex, "macos"), "curl -fsSL https://chatgpt.com/codex/install.sh | sh");
        assert_eq!(line(Agent::Codex, "linux"), "curl -fsSL https://chatgpt.com/codex/install.sh | sh");
        assert_eq!(line(Agent::Antigravity, "windows"), "irm https://antigravity.google/cli/install.ps1 | iex");
        assert_eq!(line(Agent::Antigravity, "linux"), "curl -fsSL https://antigravity.google/cli/install.sh | bash");
        let p = plan(Agent::Claude, Action::Install, "windows", &none()).unwrap();
        assert_eq!(p.program, "powershell");
        assert!(p.args.contains(&"Bypass".to_string()) && !p.visible_terminal && !p.admin && p.needs.is_empty());
        let p = plan(Agent::Codex, Action::Install, "linux", &none()).unwrap();
        assert_eq!((p.program.as_str(), p.args[0].as_str()), ("sh", "-c"));
    }

    #[test]
    fn update_follows_the_install_method() {
        let up = |a, os, c: &Context| try_plan(a, Action::Update, os, c);
        assert_eq!(up(Agent::Claude, "linux", &none()), Err(Unavailable::NotInstalled));
        let own = ctx("/home/u/.local/bin/claude", Source::Installer);
        let p = up(Agent::Claude, "linux", &own).unwrap();
        assert_eq!((p.program.as_str(), p.args.clone()), ("/home/u/.local/bin/claude", vec!["update".to_string()]));
        let npm = ctx("C:\\Users\\u\\AppData\\Roaming\\npm\\claude.cmd", Source::Path);
        let p = up(Agent::Claude, "windows", &npm).unwrap();
        assert_eq!((p.program.as_str(), p.needs.clone()), ("npm.cmd", vec!["npm".to_string()]));
        assert_eq!(p.command_line, "npm install -g @anthropic-ai/claude-code@latest");
        let brew = ctx("/opt/homebrew/bin/claude", Source::Path);
        assert_eq!(up(Agent::Claude, "macos", &brew).unwrap().command_line, "brew upgrade claude-code");
        let wg = ctx("C:\\Users\\u\\AppData\\Local\\Microsoft\\WinGet\\Links\\claude.exe", Source::Path);
        assert_eq!(up(Agent::Claude, "windows", &wg).unwrap().command_line, "winget upgrade Anthropic.ClaudeCode");
        assert_eq!(up(Agent::Claude, "macos", &ctx("/Applications/Claude.app/x", Source::DesktopApp)), Err(Unavailable::AppManaged));
        assert_eq!(up(Agent::Claude, "windows", &ctx("x", Source::Editor("VS Code".into()))), Err(Unavailable::EditorManaged));

        // Codex
        let store = ctx("C:\\Program Files\\WindowsApps\\OpenAI.Codex_1\\codex.exe", Source::Path);
        assert_eq!(up(Agent::Codex, "windows", &store), Err(Unavailable::AppManaged));
        assert_eq!(up(Agent::Codex, "windows", &ctx("x", Source::DesktopApp)), Err(Unavailable::AppManaged));
        let cnpm = ctx("/home/u/.nvm/versions/node/v22/bin/codex", Source::Installer);
        assert_eq!(up(Agent::Codex, "linux", &cnpm).unwrap().command_line, "npm install -g @openai/codex@latest");
        let cbrew = ctx("/opt/homebrew/bin/codex", Source::Path);
        assert_eq!(up(Agent::Codex, "macos", &cbrew).unwrap().command_line, "brew upgrade --cask codex");
        let cown = ctx("/home/u/.local/bin/codex", Source::Installer);
        let p = up(Agent::Codex, "linux", &cown).unwrap();
        assert_eq!(p.command_line, "curl -fsSL https://chatgpt.com/codex/install.sh | sh");
        assert!(p.description.contains("Updates"));

        // Antigravity: the installer again
        let agy = ctx("C:\\Users\\u\\AppData\\Local\\agy\\bin\\agy.exe", Source::Installer);
        assert_eq!(up(Agent::Antigravity, "windows", &agy).unwrap().command_line, "irm https://antigravity.google/cli/install.ps1 | iex");
        assert_eq!(up(Agent::Antigravity, "linux", &none()), Err(Unavailable::NotInstalled));
    }

    #[test]
    fn sign_in_opens_a_terminal_with_the_found_program() {
        let s = |a, os, c: &Context| try_plan(a, Action::SignIn, os, c);
        assert_eq!(s(Agent::Claude, "linux", &none()), Err(Unavailable::NotInstalled));
        let c = ctx("C:\\Users\\a & b\\.local\\bin\\claude.exe", Source::Installer);
        let p = s(Agent::Claude, "windows", &c).unwrap();
        assert!(p.visible_terminal);
        assert_eq!(p.command_line, "& 'C:\\Users\\a & b\\.local\\bin\\claude.exe' auth login");
        let p = s(Agent::Codex, "linux", &ctx("/usr/bin/codex", Source::Path)).unwrap();
        assert_eq!(p.command_line, "'/usr/bin/codex' login");
        let p = s(Agent::Antigravity, "macos", &ctx("/Users/u/.local/bin/agy", Source::Installer)).unwrap();
        assert_eq!(p.command_line.trim(), "'/Users/u/.local/bin/agy'");
        assert!(p.visible_terminal);
        assert_eq!(sh_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn plan_is_none_without_a_reason_to_run() {
        assert!(plan(Agent::Claude, Action::Update, "linux", &none()).is_none());
        assert!(plan(Agent::Claude, Action::Install, "linux", &none()).is_some());
    }

    #[test]
    fn terminal_wrappers() {
        let f = Fake { programs: vec!["konsole"], ..Default::default() };
        let (p, a) = terminal_command("windows", "& 'x' auth login", &f).unwrap();
        assert_eq!(p, "cmd");
        assert_eq!(a[..6], ["/c", "start", "", "powershell", "-NoExit", "-Command"]);
        let (p, a) = terminal_command("macos", "say \"hi\"", &f).unwrap();
        assert_eq!(p, "osascript");
        assert!(a[3].contains("do script \"say \\\"hi\\\"\""));
        let (p, a) = terminal_command("linux", "'x' login", &f).unwrap();
        assert_eq!((p.as_str(), a[0].as_str()), ("konsole", "-e"));
        assert!(terminal_command("linux", "x", &Fake::default()).is_none());
    }

    #[test]
    fn run_streams_lines_and_reports_exit_codes() {
        let f = Fake { lines: vec!["one", "two"], code: Some(0), ..Default::default() };
        let mut got = Vec::new();
        let o = run(Agent::Claude, Action::Install, "linux", &none(), &f, &mut |l| got.push(l.to_string()));
        assert_eq!(got, ["one", "two"]);
        assert!(o.ok && o.code == Some(0));
        assert_eq!(f.ran.borrow()[0].0, "sh");

        let f = Fake { code: Some(7), ..Default::default() };
        let o = run(Agent::Codex, Action::Install, "linux", &none(), &f, &mut |_| {});
        assert!(!o.ok);
        assert_eq!((o.code, o.reason.as_str()), (Some(7), "exit"));

        let f = Fake { fail_spawn: true, ..Default::default() };
        assert_eq!(run(Agent::Codex, Action::Install, "linux", &none(), &f, &mut |_| {}).reason, "spawn");
    }

    #[test]
    fn run_reports_preconditions() {
        let npm = ctx("/home/u/.npm-global/bin/codex", Source::Path);
        let f = Fake::default();
        let o = run(Agent::Codex, Action::Update, "linux", &npm, &f, &mut |_| {});
        assert_eq!(o.reason, "missing:npm");
        assert!(f.ran.borrow().is_empty());
        let f = Fake { programs: vec!["npm"], code: Some(0), ..Default::default() };
        assert!(run(Agent::Codex, Action::Update, "linux", &npm, &f, &mut |_| {}).ok);
        let o = run(Agent::Codex, Action::Update, "windows", &ctx("x", Source::DesktopApp), &f, &mut |_| {});
        assert_eq!(o.reason, "appManaged");
        assert_eq!(run(Agent::Codex, Action::SignIn, "linux", &none(), &f, &mut |_| {}).reason, "notInstalled");
    }

    #[test]
    fn sign_in_runs_in_a_terminal_not_in_the_background() {
        let c = ctx("/usr/bin/claude", Source::Path);
        let f = Fake { programs: vec!["gnome-terminal"], ..Default::default() };
        let o = run(Agent::Claude, Action::SignIn, "linux", &c, &f, &mut |_| {});
        assert!(o.ok && o.code.is_none() && o.reason == "terminal");
        assert!(f.ran.borrow().is_empty());
        assert_eq!(f.detached.borrow()[0].0, "gnome-terminal");
        let o = run(Agent::Claude, Action::SignIn, "linux", &c, &Fake::default(), &mut |_| {});
        assert_eq!(o.reason, "noTerminal");
        assert!(o.message.contains("'/usr/bin/claude' auth login"));
    }

    #[test]
    fn forgetting_clears_misses_and_the_cached_path() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("codex");
        std::fs::write(&exe, "x").unwrap();
        let cache = dir.path().join("agent-paths.json");
        let found = Located { path: exe, source: Source::Installer };
        discover::cache_put(&cache, Agent::Codex, &found);
        discover::cache_put(&cache, Agent::Claude, &found);
        assert!(discover::cache_get(&cache, Agent::Codex).is_some());
        forget_found(Agent::Codex, Some(&cache));
        assert!(discover::cache_get(&cache, Agent::Codex).is_none());
        assert!(discover::cache_get(&cache, Agent::Claude).is_some());
        forget_found(Agent::Codex, None); // no cache file given: nothing to do, no panic
    }

    #[test]
    fn system_spawner_streams_a_real_harmless_command() {
        // `cargo` is always there while tests run; --version prints one line and changes nothing.
        let mut lines = Vec::new();
        let code = SystemSpawner.run("cargo", &["--version".into()], &mut |l| lines.push(l.to_string())).unwrap();
        assert_eq!(code, Some(0));
        assert!(lines.iter().any(|l| l.starts_with("cargo")));
        assert!(SystemSpawner.has_program("cargo"));
        assert!(!SystemSpawner.has_program("definitely-not-a-program-xyz"));
    }
}

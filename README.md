<p align="center">
  <img src="assets/dawnrun-256.png" alt="Dawnrun logo" width="96">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/media/hero-light.png">
    <img src="docs/media/hero-dark.png" alt="Dawnrun main window with a running queue" width="100%">
  </picture>
</p>

<p align="center">
  <b>Queue prompts for AI coding agents and let them run overnight.</b><br>
  Quota-aware, parallel, and it keeps your PC awake. Works with Codex, Claude Code and Antigravity.
</p>

<p align="center">
  <a href="https://github.com/KeremV1/Dawnrun/releases/latest"><img alt="Download" src="https://img.shields.io/github/v/release/KeremV1/Dawnrun?label=download&style=flat-square&color=5B3FA8"></a>
  <img alt="Platforms" src="https://img.shields.io/badge/Windows%20%C2%B7%20macOS%20%C2%B7%20Linux-5A5F6E?style=flat-square">
  <img alt="Agents" src="https://img.shields.io/badge/agents-Codex%20%C2%B7%20Claude%20Code%20%C2%B7%20Antigravity-5B3FA8?style=flat-square">
  <img alt="Status" src="https://img.shields.io/badge/status-early%20preview-F0794A?style=flat-square">
  <a href="LICENSE"><img alt="MIT" src="https://img.shields.io/badge/license-MIT-4F46E5?style=flat-square"></a>
</p>

---

# Dawnrun

You have a list of things for your coding agent to do. You would rather not paste them in one by one and watch the usage meter. **Dawnrun** takes the list and works through it unattended.

You add jobs to a queue. A job is a prompt plus optional attachments. Dawnrun runs each one through the agent's **own official command-line tool, signed in with your own subscription**. It does not use API keys and never touches your credentials.

> **Early preview.** Dawnrun works and is used daily, but it is young. Please [open an issue](https://github.com/KeremV1/Dawnrun/issues) for bugs and ideas.

## Highlights

- **Any prompt, any attachment.** Prompts can be `.md`, `.txt`, `.docx` or `.pdf` files, or you can write them in the window, or dictate them: Windows and macOS use the system's voice typing, Linux uses offline Whisper (the model, about 140 MB, is downloaded once; audio never leaves your computer). Attach images, PDFs or any other file.
- **Quota-aware.** Dawnrun reads every agent's 5-hour and weekly limits live, at no cost. When quota runs low it waits, then resumes the **same conversation** after the reset. Optionally it hands waiting jobs to another agent instead, in the order you choose. Thresholds are set per agent in Settings.
- **Parallel.** Run 1 to 5 jobs at once. Only one job runs per folder at a time, so two agents never edit the same files.
- **Swarm and orchestration.** A lead model plans a job and Dawnrun runs the parts side by side: on copies of one model for speed (swarm), or on different models mixing Claude, Codex and Antigravity (orchestration). Then it merges, tests and reviews the result. See [Swarm and orchestration](#swarm-and-orchestration).
- **Teams.** A lead agent splits a job across teammates of any agent, in parallel. See [Teams](#teams).
- **Capabilities.** Tell Dawnrun which agent and model you prefer for each kind of work (frontend, backend, images, tests and more), with backups for when one runs out.
- **Set up from the window.** Install, update and sign in to each agent with one click; Dawnrun shows the exact official command first.
- **Version snapshots.** Your working folder is snapshotted before and after every job, so you can see what changed, export a version, or roll back. See [Version snapshots](#version-snapshots).
- **Keeps the computer awake** while the queue runs. The queue keeps going if you close the window.
- **Run summary per job:** duration, tokens, quota used, and a timeline of the lead and its teammates.
- **Seven languages and two themes.** English, Turkish, Russian, German, Spanish, French and Portuguese (Brazil). Language and theme follow your system unless you pick one in Settings.

## Download

Get the latest version from **[Releases](https://github.com/KeremV1/Dawnrun/releases/latest)**:

| System | Package |
| --- | --- |
| Windows 10/11 (x64) | Windows installer (primary platform, tested) |
| macOS 12 (Monterey) or later, Apple silicon or Intel | `.dmg` (less tested) |
| Linux | AppImage / `.deb` (built by CI, less tested) |

Node.js is **not** needed to run Dawnrun.

## Updates

Dawnrun checks GitHub Releases when it starts. If there is a newer version, an "Update" button appears in the top bar; it shows the release notes and installs the update, then restarts the app. Update packages are signed and verified before they are installed.

You can turn the check off, or run it by hand, in Settings → General → Updates. On Linux, in-app updates work for the AppImage; the `.deb` is updated by installing the new `.deb`.

## Requirements

You need at least one of these installed and signed in:

- **Codex**: the Codex CLI, the Codex desktop app, or the Codex extension for VS Code. Dawnrun talks to it through `codex app-server`.
- **Claude Code**: the `claude` command-line tool, the Claude Code extension for VS Code, or the Claude desktop app. Dawnrun runs it with `claude -p`.
- **Antigravity**: the Antigravity CLI (`agy`). The Antigravity desktop app does not include it; install it with Google's installer (see the [Antigravity docs](https://antigravity.google/docs/getting-started/?tab=cli)). Dawnrun runs it with `agy` in headless mode, unmodified, which Antigravity's terms allow for calling it from another tool.

### Finding the agents

Dawnrun looks for the agents automatically: terminal installs (on your `PATH`, or the native installer, including Antigravity's), the Codex app, the Claude desktop app, and the Codex and Claude Code extensions in VS Code, VS Code Insiders, Cursor, Windsurf and VSCodium. When several copies exist it uses the newest. If yours is somewhere else, set the path by hand in Settings → Agents.

It uses the login you already have. Signing in once, in the terminal, in the editor extension or in the app, is enough, because they share the same login. Settings shows what was found, its version, whether you are signed in and your plan, using free checks that never send a prompt. Codex works on every ChatGPT plan, Free included; Claude Code needs a Pro or Max plan (or API billing), and without one Dawnrun keeps Claude jobs waiting and says why. Antigravity works with the Google plan you are signed in with; the CLI shares the desktop app's login.

<p align="center">
  <img src="docs/media/agents.png" alt="Settings: each agent with its status, version, plan and path" width="80%">
</p>

You also need **Git** if you want [version snapshots](#version-snapshots).

## How it works

1. Add jobs in the window: a prompt, optional attachments, a working folder, and the agent, model and effort to use.
2. Press Start. Dawnrun checks the live quota and begins, or tells you when it will begin.
3. Each job runs as **one conversation in the agent's own history**, so you can open and read it later in the Codex app, in Claude Code or in Antigravity.
4. When the quota is low, Dawnrun pauses, waits for the reset, and continues the same conversation.
5. Finished jobs get a run summary and a version snapshot.

The queue lives in a `Dawnrun` folder in your home folder (`%USERPROFILE%\Dawnrun` on Windows, `~/Dawnrun` elsewhere):

| Folder | Meaning |
| --- | --- |
| `Waiting` | queued jobs |
| `Running` | running, or paused mid-job |
| `Done` | finished jobs |
| `Logs` | logs and run reports |
| `Projects` | working folders for jobs that have no folder of their own |

Queues created by Dawnrun 0.3 used Turkish folder names; they are renamed automatically on first start.

## Quota and handover

Dawnrun reads the 5-hour and weekly windows from Codex (its rate-limit read), from Claude Code (`/usage`) and from Antigravity (`agy usage`). None of these reads spends quota; only if the Codex or Claude read fails does a tiny fallback request run (at most every 10 minutes).

Antigravity has two pools: its Gemini models, and the Claude and GPT models it also offers, which share a separate, smaller pool. Dawnrun tracks them apart, so a job on one pool never waits for the other. Jobs handed over to Antigravity run on its default Gemini model.

- **Wait and resume.** Below your threshold, jobs wait. After the reset they continue in the same conversation, with the context they already had.
- **Hand over.** If you turn it on, a waiting job moves to another agent instead of waiting: the first one in your hand-over order that is on, installed and has quota. The new agent gets a hand-over note describing where the job stands.
- **Per-agent thresholds** are in Settings.

<p align="center">
  <img src="docs/media/settings.png" alt="Settings: quota thresholds and handover" width="80%">
</p>

## Teams

A job can have a team. The **lead** is Codex, Claude Code or Antigravity, with any model and effort. It delegates parts of the work to **teammates** of any agent, and they run in parallel. For example, a Claude lead can give images to a Codex or Gemini teammate.

- The lead gets three tools from Dawnrun's built-in MCP server: `delegate`, `wait` and `team`.
- Teammates are started and supervised by Dawnrun's engine, not by the lead. They **keep working when the lead stops**, for example when it hits its quota.
- Near the quota limit a **fallback lead** takes over, using a hand-over note.
- A **Suggest a team from the prompt** button proposes a team for a job.

<p align="center">
  <img src="docs/media/team.png" alt="Team panel: a lead and its teammates" width="80%">
</p>

## Swarm and orchestration

When you add a job, choose how it should be done:

| | What it is | Good for |
|---|---|---|
| **One model** | The model you pick does the whole job. | Most jobs |
| **Team** | A lead hands work to roles you define, each on its own model. | When you know who should do what |
| **Swarm** | A lead and several copies of one model, side by side. The lead picks the number by the size of the job, or you set it. | Speed; it uses more quota |
| **Orchestration** | A lead and different workers, each task on the model that suits it. | Large jobs that mix kinds of work |

Swarm and orchestration work the same way underneath:

- **The lead plans, Dawnrun runs.** The plan is a list of tasks with their kind of work, files and dependencies. Independent tasks run side by side, up to six at a time. In an orchestration you can review and edit the plan before it starts.
- **You choose, or leave it on Auto.** Auto picks the lead and the workers from your Capabilities.
- **Works with what you have.** Three subscriptions, two or one. A worker that cannot run, or runs out of quota mid-task, is replaced by a model of the same strength on another agent; the window shows this ahead of time.
- **Your branch stays yours.** In a git repository each writing task works in its own worktree and the results are merged into a new branch, `dawnrun/<job id>`. Your own branch and folder are never touched.
- **Checked before it is done.** An optional test command runs on the result, and an agent from another vendor reviews it, with up to two repair rounds.

<p align="center">
  <img src="docs/media/swarm.png" alt="New job as a swarm: a lead and copies of one model" width="80%">
</p>
<p align="center">
  <img src="docs/media/orchestrator-new.png" alt="New job as an orchestration: a lead and different workers" width="80%">
</p>
<p align="center">
  <img src="docs/media/orchestrator.png" alt="A running orchestrator job: waves of tasks on different agents" width="80%">
</p>

## Capabilities

Settings → Capabilities holds an ordered list of preferred agent, model and effort for each kind of work. The first one that is available is used; the others are backups. Swarm, orchestration and the team suggestions follow it.

<p align="center">
  <img src="docs/media/capabilities.png" alt="Settings: Capabilities tab" width="80%">
</p>

## Version snapshots

Dawnrun snapshots a job's working folder **before and after every job**. The snapshots live in a private git repository inside a `.dawnrun/` folder, so your own `.git` is never touched.

- See which files a job changed.
- **Export** any version to a separate folder.
- **Restore** a version. Restoring is itself reversible.

<p align="center">
  <img src="docs/media/snapshots.png" alt="Version snapshots of a job's folder" width="80%">
</p>

## Safety

Read this before you queue anything.

- Agents run **unattended with approvals turned off**, inside the folders you choose. They can edit and delete files there and run commands. Review what you queue, and point jobs at folders you are happy for an agent to change.
- Dawnrun only launches the official command-line tools under **your own login**. It does not read, store or send your credentials.
- Check the terms of your subscription plans. You are responsible for how you use them and for what the agents do.
- Dawnrun is an independent project. It is not affiliated with or endorsed by OpenAI, Anthropic or Google. "Codex", "Claude", "Antigravity" and "Gemini" are trademarks of their respective owners and are named here only to describe compatibility.

## Building from source

Requirements: Rust (stable; the MSVC toolchain plus Visual Studio Build Tools on Windows), Node.js 20+, and on Linux the Tauri 2 system packages (WebKitGTK 4.1).

```sh
npm ci
npm run tauri dev       # run in development mode
npm run tauri build     # build an installer for your system
```

Handy extras:

- `DAWNRUN_DEMO=1 npm run tauri dev` opens the app with sample data.
- `DAWNRUN_THEME=light|dark` forces a theme.
- `cargo test -p dawnrun-core`, `cargo clippy --workspace -- -D warnings` and `npm run typecheck` run the checks.

If the path of your checkout contains an `&`, npm's `.bin` shims break. The npm scripts call `node node_modules/...` directly for that reason, so use `npm run` and avoid `npx`.

## FAQ

**Does it use the API?** No. It drives the official CLIs under your own subscription login.

**Does it work with only one agent installed?** Yes. Handover and mixed teams need both.

**What happens if I close the window?** The queue keeps running. Reopen the window to see its state.

**Where are my conversations?** In each agent's own history, one conversation per job.

**Which languages does the interface support?** English, Turkish, Russian, German, Spanish, French and Portuguese (Brazil). By default the window follows your system language; you can change it in Settings → Appearance.

## Roadmap

- [ ] Wider testing on macOS and Linux
- [ ] Signed installers and auto-update

## Contributing

Issues and focused pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md). To report a security problem, see [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)

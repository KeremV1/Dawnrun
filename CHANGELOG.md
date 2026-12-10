# Changelog

All notable changes to Dawnrun are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.8.0]

### Added

- **Swarm** has its own button: one lead and several copies of one model working side by side. The lead chooses how
  many copies by the size of the job (up to 6), or you set the number.

### Changed

- New job: "How should it be done?" comes first (One model, Team, Swarm, Orchestration); the agent row only lists
  Claude, Codex and Antigravity.
- Orchestration: workers have no count any more, independent tasks run side by side by themselves. Plan approval,
  isolation and the test command moved under "Advanced".
- Settings -> Team: the two limits for agents and teammates at the same time are gone; Dawnrun decides.
- The progress card shows the name of the running job in full, and how many more are running.
- Queue rows name a swarm with its model, and an orchestration with its lead and number of workers.

### Fixed

- A "❌ BLOCKED" line anywhere in an agent's final message counts, not only at the start.
- A worker that finishes but reports a tool's quota error (HTTP 429, RESOURCE_EXHAUSTED) is treated as out of
  quota, so image tasks move off Antigravity when its image quota runs out.
- Orchestrator in a git repository: what a task had done is no longer lost when it is cut short by a quota limit,
  Stop or an error. It is kept on the task's own branch and the next try goes on from it.
- Claude: a run that fails with "Not logged in" although the login is fine (seen when several runs start together
  after a long wait) is tried again instead of failing the job.

## [0.7.0]

### Added

- **Orchestrator**: a fourth choice next to Claude, Codex and Antigravity when you add a job. A lead model plans the
  job, splits it into tasks and Dawnrun runs them in waves, each on the right agent and model for its kind of work
  (several copies of one worker at once for a swarm), then merges, tests and has another agent review the result,
  with up to two repair rounds.
  - Lead and workers are yours to pick (any mix of Claude, Codex and Antigravity models, each with a count), or
    "Auto" from the Capabilities tab.
  - It works with three agents, two or one. A worker that cannot run, or runs out of quota mid-task, is replaced
    by a model of the same strength on another agent ("instead: ..." shows ahead of time); with nothing left the
    lead does the task.
  - In a git repository every writing task works in its own worktree and the results are merged one by one into
    the branch `dawnrun/<job id>`, which is left for you; your own branch and folder are never touched. Outside git
    the workers share the folder and own separate files.
  - Optional plan approval: review the plan, edit task titles and prompts, remove tasks, then approve or reject.
  - The job panel shows the waves and task cards (agent, substitution, time, merged), the result branch with a copy
    button, and the test, review and repair outcome.
- Settings -> Team: "Orchestrator: agents at the same time" (1, 3, 6, 12, 18 or 24; default 6), with an explanation
  of what more agents cost (quota, merging, computer load).
- Settings has a new **Capabilities** tab: for each kind of work (lead, architecture, frontend, backend, testing,
  review, images, audio and video, research, docs) an ordered list of preferred agent, model and effort, with
  reorder, add, remove and "Back to default". Choices on an agent that is off or not ready show faded.
- **Install, Update and Sign in** buttons on the agent cards (first-run dialog and Settings -> Agents). Each one
  first shows the exact command it will run and runs only after you confirm; progress shows on the card. A Store or
  editor copy is not updated by Dawnrun; the card says who does.
- A **welcome screen** for new users and a short getting-started guide (a checklist and the empty-queue hints) that
  stays until you have created, started and finished a first job. Settings -> General -> "Show the guide again".
  Existing users never see them.
- Agents are found in many more places: npm, Scoop and winget folders, Microsoft Store packages, `Program Files`
  and common program folders on every fixed drive, Homebrew, nvm and fnm. Dawnrun remembers where each agent was
  found; a path set in Settings still wins.

### Changed

- New logo.

### Fixed

- A job, teammate or task whose final message starts with "❌" but does not say "BLOCKED" (for example
  "❌ No blockers, all tests pass") is no longer treated as blocked.
- Team role rows: the chosen agent shows its name and the other two their colour dot, so all three
  agents fit (the Antigravity button was cut off).

## [0.6.0]

### Added

- **Antigravity** as a third agent, on equal terms with Codex and Claude: run jobs on it, lead a team
  with it, or give it teammate roles. Dawnrun runs the Antigravity CLI (`agy`) in headless mode.
- Antigravity's quota is read for free (`agy usage`) and shown in the quota card: its Gemini models,
  and below them, smaller, its separate pool for Claude and GPT models.
- Antigravity's models in the job panel: Gemini models with their efforts, then the Claude and GPT
  models it offers.
- Hand-over order: when an agent runs low, its waiting jobs go to the first agent in your order that
  is on, installed and has quota.
- Antigravity's plan (Free, Google AI Pro, Google AI Ultra) is read on its own and shown next to its
  status, like Claude's and Codex's.

### Changed

- Quota waits are tracked per pool, so a job on Antigravity's Claude models never waits for its Gemini
  pool and the other way round.
- Translation into English and "Suggest a team" can use Antigravity too; the team suggester knows that
  Codex and Gemini can make images and that Gemini can watch video and listen to audio.
- Agents are listed as Claude, Codex, Antigravity everywhere.
- The progress card is narrower and its ring grows with the window; the quota card gets the room, with
  three equal columns. The events card lines up with the Antigravity column, or with the Stop buttons
  when the bottom bar fits on one line.
- Scrollbars show only when the pointer is over the list. An empty queue and an idle progress card no
  longer show hint text.

## [0.5.3]

### Added

- "Remove all finished" in the Remove job window: finished jobs leave the list in one click (their
  files stay in Done, logs and reports are kept).

### Changed

- macOS: while Dictation listens, the dictate button reads "Stop" and ends it (what was said stays in
  the text box). Dictation also ends after 30 seconds without new text.
- The dictate button shows no seconds counter while listening (Linux too); red "Stop" is enough.

## [0.5.1]

### Added

- "Clear" in the recent events card. Events older than a week are hidden on their own; the list
  keeps the last 100 (was 80). Job logs and run reports are not touched.

### Changed

- A new job starts with no agent chosen: you pick Codex, Claude or a team.
- The default model and effort appear once in their lists, marked "default".
- The team suggester line in Settings shows only after you change the suggester.
- Claude models are named by family and version ("Opus 5.5"), not by context size.

### Fixed

- macOS: the dictate button types into the text box (the caret stays there while Dictation starts).

## [0.5.0]

The first version delivered through the in-app update of 0.4.0.

### Added

- "Translate to English" in the new-job window. It uses whichever agent can run (Claude Haiku or a
  small Codex model) and skips agents that are off, signed out or without a plan.
- The plan name (Free, Plus, Pro, Max…) next to each agent in the quota card.

### Changed

- Quota rows are named after the window the agent reports (5-hour, weekly, monthly…), and a window
  the plan does not have is not shown. A single long window (some Free plans) also counts as the
  weekly one.
- Agent problems are a short status with a small (i) that explains what to do, instead of a hint
  text in the card. An agent whose sign-in could not be read shows "Installed", not "Ready".

### Fixed

- macOS: the window has the system's rounded corners, shadow and traffic lights.
- macOS: the dictate button works again after a dialog was closed (the web view becomes the first
  responder before Dictation starts).

## [0.4.0]

### Added

- In-app updates: Dawnrun checks GitHub Releases at start (can be turned off in Settings), shows the release notes and installs a signed update with one click.
- Finds the agents in more places: the Claude Code extension and the Claude desktop app, and the extensions of VS Code, VS Code Insiders, Cursor, Windsurf and VSCodium. The newest version wins.
- Agent status: where each agent was found, its version and whether you are signed in, from free checks only (no prompt, no quota).
- A path to an agent can be set by hand in Settings; a path that is not a file is reported instead of silently using another copy.
- The subscription plan of each agent (from the local login, no network). Claude jobs wait with a clear
  message when Claude Code is signed in without a paid plan; Codex works on every plan, Free included.
- The interface in seven languages: English, Turkish, Russian, German, Spanish, French and
  Portuguese (Brazil). Language and theme follow the system by default.
- The dictate button starts macOS Dictation on macOS.
- Offline dictation on Linux with Whisper (whisper.cpp). The Base or Small model is downloaded once
  on first use; recording and transcription stay on the computer.

### Changed

- Settings redesigned: aligned rows, segmented controls, switches, a themed language list, and the
  same size on every tab.
- Teammates stop getting tasks at 90% of their quota used by default (was 99%).
- The release workflow runs the full CI on Windows, macOS and Linux before it builds anything.
- The queue folders have English names (`Waiting`, `Running`, `Done`, `Logs`, `Projects`), and so
  do the files inside. Queues from 0.3 are moved over automatically on first start.
- The handover note of a switched lead is `.dawnrun/handover.md`.
- The macOS app is built without the Hardened Runtime (it is ad-hoc signed, not notarized), and
  the release checks that both macOS builds start on macOS 12 (Monterey).

## [0.3.0]

Rewritten in Rust with Tauri 2: one codebase for Windows, macOS and Linux.

### Added

- Desktop app (Tauri 2 shell, Rust engine in `dawnrun-core`, TypeScript UI) with light and dark themes.
- Two agents behind one queue: Codex (through `codex app-server`) and Claude Code (`claude -p`
  stream-json), each on your own subscription.
- Parallel jobs: several prompts run at the same time in independent slots.
- Live quota for both agents. When quota runs low the queue waits for the reset, or hands the job to
  the other agent.
- Keeps the computer awake while the queue runs.
- Teams: a lead agent delegates work to Codex and Claude teammates through Dawnrun's built-in MCP
  server. Teammates run inside the engine, so they survive if the lead stops. If the lead is
  switched, the replacement picks up from a handover note in `.dawnrun/devir.md`.
- Version snapshots of the work folder before and after each job.
- Attachments for prompts: images, PDF and docx files.
- Settings for quota thresholds and other behaviour.
- CI on Windows, macOS and Linux, and a release workflow that builds installers (NSIS and MSI,
  dmg, AppImage and deb).

### Notes

- The window text is Turkish for now; an English interface is on the roadmap.
- Installers are not code-signed yet.

[Unreleased]: https://github.com/KeremV1/Dawnrun/compare/v0.8.0...HEAD
[0.8.0]: https://github.com/KeremV1/Dawnrun/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/KeremV1/Dawnrun/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/KeremV1/Dawnrun/compare/v0.5.3...v0.6.0
[0.5.3]: https://github.com/KeremV1/Dawnrun/compare/v0.5.1...v0.5.3
[0.5.1]: https://github.com/KeremV1/Dawnrun/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/KeremV1/Dawnrun/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/KeremV1/Dawnrun/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/KeremV1/Dawnrun/releases/tag/v0.3.0

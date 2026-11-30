# Changelog

All notable changes to Dawnrun are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0]

### Added

- The interface in seven languages: English, Turkish, Russian, German, Spanish, French and
  Portuguese (Brazil). Language and theme follow the system by default.
- The dictate button starts macOS Dictation on macOS.
- Offline dictation on Linux with Whisper (whisper.cpp). The Base or Small model is downloaded once
  on first use; recording and transcription stay on the computer.

### Changed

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

[Unreleased]: https://github.com/KeremV1/Dawnrun/compare/v0.4.0...HEAD
[0.4.0]: https://github.com/KeremV1/Dawnrun/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/KeremV1/Dawnrun/releases/tag/v0.3.0

# Contributing to Dawnrun

Thanks for your interest! Bug reports and focused pull requests are welcome.

## Building

Prerequisites: Rust (stable; MSVC toolchain on Windows), Node.js 20 or newer and git. On Linux you also need the
[Tauri system dependencies](https://v2.tauri.app/start/prerequisites/#linux) (WebKitGTK and friends).

```
npm ci
npm run tauri dev
```

Handy environment variables for development:

- `DAWNRUN_DEMO=1` opens the app with sample data, so you do not need a real queue or agent.
- `DAWNRUN_THEME=light|dark` forces a theme.

The npm `.bin` shims break when the project path contains `&`, so the scripts call tools as
`node node_modules/...` instead. Do the same in new scripts and avoid `npx`.

## Before opening a pull request

Run what CI runs and make sure it passes:

```
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p dawnrun-core
npm run typecheck
```

Tests never call a real agent. The agent runners are tested against small Node scripts that stand in
for the CLIs (`tests/fake-app-server.mjs` for `codex app-server`, `tests/fake-claude.mjs` for
`claude -p`), so no account, network or quota is needed. Do not send real agent turns while testing:
a test message starts your usage window.

## Pull request expectations

- One focused change per PR, with a clear description of the problem it solves.
- Add or update tests for behaviour changes.
- For UI changes, attach screenshots in both light and dark themes.
- Keep the app light: no new heavy dependencies without discussion.
- Code, comments and commit messages are in English. The window text is Turkish for now; an English
  interface is planned.
- Keep commits small, with a short imperative subject.

## License

By contributing you agree that your contribution is licensed under the [MIT License](LICENSE).

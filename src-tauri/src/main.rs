// No console window (debug builds too): the helper modes (--run-queue, --mcp, --statusline) talk through
// pipes, which a windows-subsystem program still gets when its parent redirects them.
#![windows_subsystem = "windows"]

fn main() {
    // `dawnrun-app --run-queue --dir <queue> [--parallel N] [--agent claude|codex|antigravity] [--ids a,b]`
    // runs the queue engine without a window; the app starts itself this way so the queue
    // keeps going after the window is closed.
    let args: Vec<String> = std::env::args().skip(1).collect();
    // macOS/Linux: the shell's PATH, so the agents' CLIs and the tools they run are found (no-op on Windows)
    if args.first().map(String::as_str) != Some("--statusline") {
        dawnrun_core::agents::fix_path();
    }
    if args.first().map(String::as_str) == Some("--run-queue") {
        std::process::exit(dawnrun_app_lib::run_queue_cli(&args[1..]));
    }
    // `dawnrun-app --statusline [--dir <queue>]`: Claude Code's statusLine command. Reads the session JSON
    // on stdin, stores its rate limits for the window (free, live Claude quota) and prints a short line.
    // `dawnrun-app --mcp --dir <queue> --job <id>`: the team MCP server of a running job (stdio);
    // the queue engine hands this command to the job's agent.
    if args.first().map(String::as_str) == Some("--mcp") {
        std::process::exit(dawnrun_app_lib::mcp_cli(&args[1..]));
    }
    if args.first().map(String::as_str) == Some("--statusline") {
        std::process::exit(dawnrun_app_lib::statusline_cli(&args[1..]));
    }
    // `dawnrun-app --report <id> [--dir <queue>]`: a finished job's run summary as JSON.
    if args.first().map(String::as_str) == Some("--report") {
        std::process::exit(dawnrun_app_lib::report_cli(&args[1..]));
    }
    dawnrun_app_lib::run()
}

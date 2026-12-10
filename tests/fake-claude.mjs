#!/usr/bin/env node
// Fake `claude -p` for the Rust tests (crates/dawnrun-core/tests/claude_runner.rs); no real model, no quota.
// Scenario = first word of the prompt read from stdin:
//   happy · interrupt · limit_event · limit_text · fail · crash
// Probe mode (`-p .` and no stdin, as the quota probe does): emits one rate_limit_event, then waits forever.
// --resume ids starting with "bogus" fail the way the real CLI does (stderr + error_during_execution, no init).
// FAKE_RECORD=<file> appends {argv, stdin} as one JSON line; FAKE_PIDFILE=<file> gets the pid of a grandchild
// spawned by the `interrupt` scenario (to prove the whole process tree is killed).
import fs from 'node:fs';
import { spawn } from 'node:child_process';
import { orchestraReply } from './fake-orchestra.mjs';

const argv = process.argv.slice(2);
// Free status commands (no model): `--version`, `auth status` (FAKE_LOGGED_IN=0 -> signed out, exit 1; FAKE_PLAN=none -> no paid plan, default max).
if (argv[0] === '--version') { console.log('2.1.999 (Claude Code)'); process.exit(0); }
if (argv[0] === 'auth' && argv[1] === 'status') {
  const on = process.env.FAKE_LOGGED_IN !== '0';
  const plan = process.env.FAKE_PLAN === 'none' ? null : (process.env.FAKE_PLAN || 'max');
  console.log(JSON.stringify({ loggedIn: on, authMethod: on ? 'claude.ai' : 'none', subscriptionType: on ? plan : null }, null, 2));
  process.exit(on ? 0 : 1);
}
const out = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const later = (ms, fn) => setTimeout(fn, ms);
const sid = 'fake-session-1';
const limitEvent = (status = 'allowed') => ({
  type: 'rate_limit_event',
  rate_limit_info: {
    status, resetsAt: 1795891200, rateLimitType: 'five_hour',
    unifiedWindows: {
      five_hour: { utilization: 0.07, resetsAt: 1795891200, status },
      seven_day: { utilization: 0.673, resetsAt: 1795950000, status: 'allowed' },
    },
  },
});
const result = (o) => out({ type: 'result', subtype: 'success', is_error: false, result: '', session_id: sid, total_cost_usd: 0, ...o });

const pi = argv.indexOf('-p');
if (pi >= 0 && argv[pi + 1] === '.') {         // probe
  if (process.env.FAKE_RECORD) fs.appendFileSync(process.env.FAKE_RECORD, JSON.stringify({ argv, stdin: null }) + '\n');
  later(50, () => out(limitEvent()));
  setInterval(() => {}, 1000);                 // never finishes by itself: the probe must kill us
} else {
  let input = '';
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', (d) => { input += d; });
  process.stdin.on('end', () => {
    if (process.env.FAKE_RECORD) fs.appendFileSync(process.env.FAKE_RECORD, JSON.stringify({ argv, stdin: input }) + '\n');
    const ri = argv.indexOf('--resume');
    if (ri >= 0 && String(argv[ri + 1]).startsWith('bogus')) {
      process.stderr.write(`No conversation found with session ID: ${argv[ri + 1]}\n`);
      out({ type: 'result', subtype: 'error_during_execution', is_error: true, session_id: argv[ri + 1], errors: [`No conversation found with session ID: ${argv[ri + 1]}`] });
      return process.exit(1);
    }
    const id = ri >= 0 ? argv[ri + 1] : sid;
    // `/usage` as a stream-json message: a local command, no model turn (FAKE_NO_USAGE: an old CLI without it)
    if (/"content"\s*:\s*"\/usage"/.test(input)) {
      out({ type: 'system', subtype: 'init', session_id: id, model: 'fake', slash_commands: process.env.FAKE_NO_USAGE ? ['clear'] : ['clear', 'usage'] });
      if (process.env.FAKE_NO_USAGE) { result({ result: 'Unknown command: /usage' }); return process.exit(0); }
      out({ type: 'assistant', message: { content: [{ type: 'text', text: 'Current session: 80% used' }] }, usage_report: { session: { total_cost_usd: 0 }, rate_limits: { limits: [
        { kind: 'session', group: 'session', percent: 80, resets_at: '2026-11-30T10:10:00.383141+00:00', scope: null, severity: 'warning', is_active: true },
        { kind: 'weekly_sonnet', group: 'weekly', percent: 12, resets_at: '2026-12-06T11:00:00+00:00', scope: null, severity: 'normal', is_active: false },
        { kind: 'weekly_all', group: 'weekly', percent: 43, resets_at: '2026-12-06T11:00:00.383161+00:00', scope: null, severity: 'normal', is_active: false },
      ] } } });
      result({ result: '', num_turns: 0 });
      return process.exit(0);
    }
    out({ type: 'system', subtype: 'hook_started', hook_name: 'noise' });
    out({ type: 'system', subtype: 'hook_response', output: 'HOOK NOISE' });
    out({ type: 'system', subtype: 'init', session_id: id, model: 'fake' });
    const mark = input.match(/scenario:(\w+)/);
    let scenario = mark ? mark[1] : /^\s*Dawnrun: your previous turn/.test(input) ? (process.env.FAKE_RESUME || 'happy') : input.trim().split(/\s+/)[0];
    // "handoff": the first lead hands the job over; the agent that takes it over just finishes it
    if (scenario === 'handoff' && /DAWNRUN HANDOVER/.test(input)) scenario = 'happy';
    const block = (b) => out({ type: 'assistant', message: { content: [b] } });
    // the orchestrator's lead, workers and reviewer (FAKE_ORCHESTRA): see fake-orchestra.mjs
    const orch = orchestraReply(input, process.cwd());
    if (orch) {
      if (orch.quota) { later(20, () => { result({ is_error: true, result: "You've hit your session limit · resets 3:45pm" }); process.exit(1); }); return; }
      later(30, () => block({ type: 'text', text: orch.text }));
      later(50, () => { result({ result: orch.text }); process.exit(0); });
      return;
    }
    if (scenario === 'happy') {
      later(20, () => out(limitEvent()));
      later(40, () => block({ type: 'thinking', thinking: '...' }));
      later(60, () => block({ type: 'tool_use', name: 'Bash', input: { command: 'npm test' } }));
      later(80, () => out({ type: 'stream_event', event: 'STREAM NOISE' }));
      later(100, () => block({ type: 'tool_use', name: 'Edit', input: { file_path: 'src/a.js' } }));
      later(120, () => block({ type: 'tool_use', name: 'Grep', input: { pattern: 'foo' } }));
      later(140, () => block({ type: 'text', text: 'All done.' }));
      later(160, () => { result({ result: 'All done.' }); process.exit(0); });
    } else if (scenario === 'slow') {
      later(20, () => out(limitEvent()));
      later(660, () => block({ type: 'text', text: 'Slow done.' }));
      later(700, () => { result({ result: 'Slow done.' }); process.exit(0); });
    } else if (scenario === 'handoff') {
      later(20, () => block({ type: 'text', text: '⇄ HANDOFF\nWrote .dawnrun/handover.md.' }));
      later(40, () => { result({ result: '⇄ HANDOFF\nWrote .dawnrun/handover.md.' }); process.exit(0); });
    } else if (scenario === 'blocked') {
      later(20, () => block({ type: 'text', text: '❌ BLOCKED: no access' }));
      later(40, () => { result({ result: '❌ BLOCKED: no access' }); process.exit(0); });
    } else if (scenario === 'interrupt') {
      const g = spawn(process.execPath, ['-e', 'setInterval(()=>{},1000)'], { stdio: 'ignore' });
      if (process.env.FAKE_PIDFILE) fs.writeFileSync(process.env.FAKE_PIDFILE, String(g.pid));
      later(20, () => block({ type: 'text', text: 'working…' }));
      setInterval(() => {}, 1000);             // waits to be killed
    } else if (scenario === 'limit_event') {
      later(20, () => out(limitEvent('rejected')));
      later(40, () => { result({ subtype: 'error_during_execution', is_error: true, result: 'blocked' }); process.exit(1); });
    } else if (scenario === 'limit_text') {
      later(20, () => { result({ is_error: true, result: "You've hit your session limit · resets 3:45pm" }); process.exit(1); });
    } else if (scenario === 'fail') {
      later(20, () => { result({ subtype: 'error_max_turns', is_error: true, result: 'ran out of turns' }); process.exit(1); });
    } else if (scenario === 'signed_out') {     // FAKE_LOGIN_FAILS=<n>: the first n runs (counted in FAKE_RECORD) say it
      const n = fs.readFileSync(process.env.FAKE_RECORD, 'utf8').trim().split('\n').length;
      const bad = n <= Number(process.env.FAKE_LOGIN_FAILS || 99);
      later(20, () => { result(bad ? { is_error: true, result: 'Not logged in · Please run /login' } : { result: 'Back in.' }); process.exit(bad ? 1 : 0); });
    } else if (scenario === 'crash') {
      later(20, () => process.exit(9));
    }
  });
}

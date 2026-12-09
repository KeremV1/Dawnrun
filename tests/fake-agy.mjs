#!/usr/bin/env node
// Fake `agy` (Antigravity CLI) for the Rust tests (crates/dawnrun-core/tests/antigravity_runner.rs); no model, no quota.
// Free commands: `--version`, `models`, `usage --json` (FAKE_AGY_USAGE=fail: exit 1 with a stderr line).
// Run mode: one stream-json user line on stdin; the first word of the prompt picks the scenario:
//   QUOTA · FAIL · HANG (init, then waits to be killed) · NORESULT (exit 1, no result) · anything else = normal.
// `--conversation BAD` fails the way the real CLI does (stderr + result ERROR, no init).
// FAKE_RECORD=<file> appends {argv, stdin, cwd, mcp?, settings?} as one JSON line (run mode only).
import fs from 'node:fs';
import path from 'node:path';
import { orchestraReply } from './fake-orchestra.mjs';

const argv = process.argv.slice(2);
const out = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const later = (ms, fn) => setTimeout(fn, ms);

if (argv[0] === '--version') { console.log('1.5.25'); process.exit(0); }
if (argv[0] === 'models') {
  console.log('Fetching available models...');
  console.log('gemini-4-neon-high\tGemini 4 Neon (High)');
  console.log('gemini-4-neon-low\tGemini 4 Neon (Low)');
  console.log('claude-opus-5-5-high\tClaude Opus 5.5 (High)');
  process.exit(0);
}
if (argv[0] === 'usage') {
  if (process.env.FAKE_AGY_USAGE === 'fail') { process.stderr.write('error: usage unavailable\n'); process.exit(1); }
  console.log(JSON.stringify({
    conversation_id: '', status: 'SUCCESS',
    command: { name: 'usage', data: { groups: [
      { name: 'Gemini Models', description: 'Models within this group: gemini-4-neon-high, gemini-4-neon-low', buckets: [
        { id: 'gemini-weekly', window: 'weekly', remaining_fraction: 1, reset_time: '2026-12-13T16:25:13Z' },
        { id: 'gemini-5h', window: '5h', remaining_fraction: 1, reset_time: '2026-12-06T21:00:00Z' },
      ] },
      { name: 'Claude and GPT models', description: 'Models within this group: claude-opus-5-5-high', buckets: [
        { id: '3p-weekly', window: 'weekly', remaining_fraction: 0.2114, reset_time: '2026-12-11T19:28:50Z' },
        { id: '3p-5h', window: '5h', remaining_fraction: 1, reset_time: '1970-01-01T00:00:00Z' },
      ] },
    ] } },
  }));
  process.exit(0);
}

const flag = (k) => { const i = argv.indexOf(k); return i >= 0 ? argv[i + 1] : undefined; };
let input = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (d) => { input += d; });
process.stdin.on('end', () => {
  const rec = { argv, stdin: input, cwd: process.cwd() };
  argv.forEach((a, i) => {
    if (a === '--add-dir') {
      const f = path.join(argv[i + 1], '.agents', 'mcp_config.json');
      if (fs.existsSync(f)) rec.mcp = JSON.parse(fs.readFileSync(f, 'utf8'));
    }
    if (a === '--settings') rec.settings = argv[i + 1];
  });
  if (process.env.FAKE_RECORD) fs.appendFileSync(process.env.FAKE_RECORD, JSON.stringify(rec) + '\n');

  let text = '';
  try {
    text = JSON.parse(input).message.content[0].text;
  } catch (e) {
    process.stderr.write(`error: invalid input: ${e.message}\n`);
    return process.exit(1);
  }
  const resume = flag('--conversation');
  const resultEvt = (o) => out({ event: 'result', result: { conversation_id: resume || 'agy-conv-1', duration_seconds: 0.1, num_turns: 1, ...o } });
  if (resume === 'BAD') {
    process.stderr.write(`error: conversation "BAD" not found\n`);
    resultEvt({ conversation_id: '', status: 'ERROR', error: 'conversation "BAD" not found', finished_reason: 'error' });
    return process.exit(1);
  }
  const id = resume || 'agy-conv-1';
  const scenario = text.trim().split(/\s+/)[0];
  if (scenario === 'NORESULT') return process.exit(1);
  out({ event: 'init', conversation_id: id, init: { model: flag('--model') || 'gemini-4-neon-high', cwd: process.cwd(), tools: ['run_command'], permission_mode: 'request-review' } });
  const step = (o) => out({ event: 'step_update', step_update: { conversation_id: id, ...o } });
  // the orchestrator's lead, workers and reviewer (FAKE_ORCHESTRA): see fake-orchestra.mjs
  const orch = orchestraReply(text, process.cwd());
  if (orch) {
    if (orch.quota) later(20, () => { resultEvt({ status: 'ERROR', error: '5-hour usage limit reached', finished_reason: 'error' }); later(20, () => process.exit(1)); });
    else later(30, () => { resultEvt({ status: 'SUCCESS', response: orch.text }); later(20, () => process.exit(0)); });
    return;
  }
  if (scenario === 'HANG') { setInterval(() => {}, 1000); return; }
  if (scenario === 'QUOTA') {
    later(20, () => { resultEvt({ status: 'ERROR', error: '5-hour usage limit reached', finished_reason: 'error' }); later(20, () => process.exit(1)); });
  } else if (scenario === 'FAIL') {
    later(20, () => { resultEvt({ status: 'ERROR', error: 'boom', finished_reason: 'error' }); later(20, () => process.exit(1)); });
  } else {
    later(20, () => step({ step_index: 1, state: 'ACTIVE', step_type: 'user_input', text_delta: text }));
    later(40, () => step({ step_index: 2, state: 'ACTIVE', step_type: 'tool', tool_name: 'run_command', tool_info: { name: 'run_command', parameters: { CommandLine: 'npm test' } } }));
    later(60, () => step({ step_index: 2, state: 'DONE', step_type: 'tool', tool_name: 'run_command', tool_info: { name: 'run_command', parameters: { CommandLine: 'npm test' }, output: 'ok' } }));
    later(80, () => step({ step_index: 3, state: 'ACTIVE', step_type: 'agent_response', text_delta: 'Hello ' }));
    later(100, () => step({ step_index: 3, state: 'DONE', step_type: 'agent_response', text_delta: 'world' }));
    later(120, () => { resultEvt({ status: 'SUCCESS', response: 'Hello world' }); later(20, () => process.exit(0)); });
  }
});

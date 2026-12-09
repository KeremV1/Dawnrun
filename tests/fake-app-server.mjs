#!/usr/bin/env node
// Fake `codex app-server` for the Rust tests (crates/dawnrun-core/tests/codex_runner.rs). Never talks to a real model.
// Scenario comes from the prompt text of turn/start: one of
//   happy · interrupt · limit · limits (rateLimits notification, then completes) · fail · crash
// Thread ids starting with "bogus" fail thread/resume.
// FAKE_RECORD=<file> appends every message received from the client as one JSON line.
import fs from 'node:fs';
import { orchestraReply } from './fake-orchestra.mjs';

// Free status commands (no model): `--version`, `login status` (FAKE_LOGGED_IN=0 -> signed out, exit 1).
{
  const a = process.argv.slice(2);
  if (a[0] === '--version') { console.log('codex-cli 0.130.0'); process.exit(0); }
  if (a[0] === 'login' && a[1] === 'status') {
    const on = process.env.FAKE_LOGGED_IN !== '0';
    console.log(on ? 'Logged in using ChatGPT' : 'Not logged in');
    process.exit(on ? 0 : 1);
  }
}
const record = process.env.FAKE_RECORD;
const out = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const notify = (method, params) => out({ method, params });
const later = (ms, fn) => setTimeout(fn, ms);
let buf = '', threadId = 'fake-thread-1', turnId = 'fake-turn-1', reqId = 1000;
let threadCwd = null;  // the cwd the client gave thread/start or thread/resume (a real codex works there)

function onMessage(m) {
  if (record) fs.appendFileSync(record, JSON.stringify(m) + '\n');
  if (m.id == null) return;                 // notification or response to our request
  if (!m.method) return;                    // response to a server request (recorded above)
  const p = m.params || {};
  switch (m.method) {
    case 'initialize': return out({ id: m.id, result: { userAgent: 'fake' } });
    case 'thread/start': threadCwd = p.cwd || threadCwd; return out({ id: m.id, result: { thread: { id: threadId, path: 'fake.jsonl' } } });
    case 'thread/name/set': return out({ id: m.id, result: {} });
    case 'thread/resume':
      if (String(p.threadId).startsWith('bogus')) return out({ id: m.id, error: { code: -32600, message: `thread not found: ${p.threadId}` } });
      threadId = p.threadId; threadCwd = p.cwd || threadCwd;
      return out({ id: m.id, result: { thread: { id: threadId, path: 'fake.jsonl' } } });
    case 'turn/interrupt':
      out({ id: m.id, result: {} });
      return later(50, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'interrupted', error: null } }));
    case 'turn/start': {
      out({ id: m.id, result: { turn: { id: turnId, status: 'inProgress' } } });
      notify('turn/started', { threadId, turn: { id: turnId, status: 'inProgress' } });
      // the orchestrator's lead, workers and reviewer (FAKE_ORCHESTRA): see fake-orchestra.mjs
      const orch = orchestraReply(p.input?.[0]?.text || '', p.cwd || threadCwd || process.cwd());
      if (orch) {
        if (orch.quota) {
          later(20, () => notify('error', { threadId, turnId, willRetry: false, error: { message: "You've hit your usage limit.", codexErrorInfo: 'usageLimitExceeded' } }));
          later(40, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'failed', error: { message: "You've hit your usage limit." } } }));
        } else {
          later(30, () => notify('item/completed', { threadId, item: { type: 'agentMessage', text: orch.text } }));
          later(50, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'completed', error: null } }));
        }
        return;
      }
      const scenario = pickScenario(p.input?.[0]?.text || '');
      return run(scenario);
    }
    default: return out({ id: m.id, error: { code: -32601, message: `unknown method ${m.method}` } });
  }
}

// Scenario = first word of the text, or a "scenario:<name>" marker anywhere in it (the queue engine puts a header
// first). The engine's resume text ("Dawnrun: your previous turn…") defaults to happy.
function pickScenario(text) {
  const mark = text.match(/scenario:(\w+)/);
  // "handoff": the first lead hands the job over; the agent that takes it over just finishes it
  if (mark && mark[1] === 'handoff' && /DAWNRUN HANDOVER/.test(text)) return 'happy';
  if (mark) return mark[1];
  if (/^\s*Dawnrun: your previous turn/.test(text)) return process.env.FAKE_RESUME || 'happy';
  return text.trim().split(/\s+/)[0];
}

function run(scenario) {
  // Noise from another thread: must be filtered out by the client.
  notify('item/completed', { threadId: 'other-thread', item: { type: 'agentMessage', text: 'WRONG THREAD' } });
  if (scenario === 'happy') {
    later(20, () => notify('item/started', { threadId, item: { type: 'commandExecution', command: 'npm test' } }));
    later(40, () => out({ id: ++reqId, method: 'item/commandExecution/requestApproval', params: { threadId, itemId: 'x' } }));
    later(60, () => notify('item/agentMessage/delta', { threadId, delta: 'partial' }));
    later(80, () => notify('item/started', { threadId, item: { type: 'fileChange', changes: [{ path: 'src/a.js' }, { path: 'src/b.js' }, { path: 'c.js' }] } }));
    later(100, () => notify('item/completed', { threadId, item: { type: 'agentMessage', text: 'All done.' } }));
    later(120, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'completed', error: null } }));
  } else if (scenario === 'slow') {   // like happy, but takes ~700 ms (parallelism tests)
    later(20, () => notify('item/started', { threadId, item: { type: 'commandExecution', command: 'sleep' } }));
    later(660, () => notify('item/completed', { threadId, item: { type: 'agentMessage', text: 'Slow done.' } }));
    later(700, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'completed', error: null } }));
  } else if (scenario === 'handoff') {
    later(20, () => notify('item/completed', { threadId, item: { type: 'agentMessage', text: '⇄ HANDOFF\nWrote .dawnrun/handover.md.' } }));
    later(40, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'completed', error: null } }));
  } else if (scenario === 'blocked') {
    later(20, () => notify('item/completed', { threadId, item: { type: 'agentMessage', text: '❌ BLOCKED: no access' } }));
    later(40, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'completed', error: null } }));
  } else if (scenario === 'limits' || scenario === '.') {   // '.' = the small-model quota probe
    later(20, () => notify('account/rateLimits/updated', { rateLimits: { primary: { usedPercent: 12, resetsAt: 1795891200 }, secondary: { usedPercent: 34, resetsAt: 1795950000 } } }));
    later(40, () => notify('item/completed', { threadId, item: { type: 'agentMessage', text: 'ok' } }));
    later(60, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'completed', error: null } }));
  } else if (scenario === 'interrupt') {
    later(20, () => notify('item/started', { threadId, item: { type: 'reasoning' } }));
    // waits for turn/interrupt
  } else if (scenario === 'limit') {
    later(20, () => notify('error', { threadId, turnId, willRetry: false, error: { message: "You've hit your usage limit.", codexErrorInfo: 'usageLimitExceeded' } }));
    later(40, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'failed', error: { message: "You've hit your usage limit." } } }));
  } else if (scenario === 'fail') {
    later(20, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'failed', error: { message: 'stream disconnected' } } }));
  } else if (scenario === 'elicit') {   // two MCP tool approval requests: Dawnrun's own server and another one
    later(20, () => out({ id: 901, method: 'mcpServer/elicitation/request', params: { threadId, turnId, serverName: 'dawnrun', mode: 'form', message: 'Allow delegate?', requestedSchema: { type: 'object', properties: {} } } }));
    later(40, () => out({ id: 902, method: 'mcpServer/elicitation/request', params: { threadId, turnId, serverName: 'other', mode: 'form', message: 'Allow?', requestedSchema: { type: 'object', properties: {} } } }));
    later(80, () => notify('item/completed', { threadId, item: { type: 'agentMessage', text: 'Elicited.' } }));
    later(100, () => notify('turn/completed', { threadId, turn: { id: turnId, status: 'completed', error: null } }));
  } else if (scenario === 'crash') {
    later(20, () => process.exit(9));
  }
}

process.stdin.on('data', (d) => {
  buf += d;
  let k;
  while ((k = buf.indexOf('\n')) >= 0) {
    const line = buf.slice(0, k); buf = buf.slice(k + 1);
    try { onMessage(JSON.parse(line)); } catch { /* ignore */ }
  }
});
process.stdin.on('end', () => process.exit(0));

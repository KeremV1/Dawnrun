// Shared by the fake agents: how a fake lead, worker or reviewer answers the orchestrator's prompts.
// Active only when FAKE_ORCHESTRA=<json file> is set. The file:
//   { "plan": <object or text>, "repair": <text, optional>,
//     "review": <object or text, or a list answered one per round>,
//     "tasks": { "<task id>": { "write": { "<relative path>": "<content>" }, "reply": "<final message>", "mode": "quota"|"fail" } } }
// A prompt with the orchestrator's marker gets a reply; anything else returns null (the fake acts as before).
import fs from 'node:fs';
import path from 'node:path';

const text = (v) => (typeof v === 'string' ? v : JSON.stringify(v));

/** { text } to answer with, { quota: true } to hit a usage limit, { fail: true } to fail, or null. */
export function orchestraReply(prompt, cwd) {
  const file = process.env.FAKE_ORCHESTRA;
  if (!file) return null;
  const cfg = JSON.parse(fs.readFileSync(file, 'utf8'));
  const log = (what) => { if (cfg.log) fs.appendFileSync(cfg.log, `${what}\n`); };
  if (prompt.includes('DAWNRUN ORCHESTRATOR · PLAN · REPAIR')) { log('repair'); return { text: text(cfg.repair ?? cfg.plan) }; }
  if (prompt.includes('DAWNRUN ORCHESTRATOR · PLAN')) {
    log('plan');
    return { text: `Here is my plan.\n\`\`\`json\n${text(cfg.plan)}\n\`\`\`` };
  }
  if (prompt.includes('DAWNRUN ORCHESTRATOR · REVIEW')) {
    const round = Number((prompt.match(/\(round (\d+)\)/) || [])[1] || 1);
    log(`review ${round}`);
    const r = Array.isArray(cfg.review) ? cfg.review[Math.min(round, cfg.review.length) - 1] : cfg.review;
    return { text: text(r ?? { ok: true, issues: [] }) };
  }
  const m = prompt.match(/DAWNRUN ORCHESTRATOR · TASK ([\w-]+)/);
  if (m) {
    const spec = (cfg.tasks || {})[m[1]] || {};
    log(`task ${m[1]} @ ${path.basename(cwd)}`);
    if (spec.mode === 'quota') return { quota: true };
    if (spec.mode === 'fail') return { text: '❌ BLOCKED: cannot do it' };
    // mode "quota-once": the first agent that gets the task hits its limit, the next one does it
    if (spec.mode === 'quota-once') {
      const mark = `${file}.${m[1]}.hit`;
      if (!fs.existsSync(mark)) { fs.writeFileSync(mark, '1'); return { quota: true }; }
    }
    for (const [rel, content] of Object.entries(spec.write || {})) {
      const p = path.join(cwd, rel);
      fs.mkdirSync(path.dirname(p), { recursive: true });
      fs.writeFileSync(p, content);
    }
    return { text: spec.reply ?? `Done ${m[1]}.` };
  }
  return null;
}

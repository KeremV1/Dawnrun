// Dawnrun window. Data comes from the Rust side (`snapshot`); this file only renders and forwards actions.
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { getVersion } from '@tauri-apps/api/app';
import { open } from '@tauri-apps/plugin-dialog';
import { check, type Update } from '@tauri-apps/plugin-updater';
import { relaunch } from '@tauri-apps/plugin-process';
import { openUrl } from '@tauri-apps/plugin-opener';
import logoUrl from '../assets/dawnrun-256.png';
import { t, tp, setLang, lang, locale, resolveLang, LANGS, LANGUAGE_NAMES, type Lang, type MessageKey } from './i18n';

type Agent = 'codex' | 'claude' | 'antigravity';
type State = 'waiting' | 'running' | 'done' | 'failed';

interface Item {
  id: string; file: string; title: string; agent: string | null; model: string | null; effort: string | null; cwd: string | null;
  state: State; thread: string | null; runs: number; fails: number; added: string | null; started: string | null; ended: string | null;
  result: string | null; attachments: string[]; team?: Team | null; handed_from?: string | null; orchestra?: unknown | null; phase?: PhaseName | null;
  agentEffective: Agent; activity: string | null; workDir: string;
  tasks: { started: number; done: number; failed: number } | null;
}
interface QuotaWindow { left: number | null; resets: number | string | null }
interface AgentQuota { fiveHour: QuotaWindow; weekly: QuotaWindow; fiveHourMins?: number | null; weeklyMins?: number | null; readAt: number | null }
interface EventView { time: string; text: string; agent: Agent | null }
interface Snapshot {
  dir: string; demo: boolean; running: boolean; note: string | null; items: Item[];
  quota: { codex: AgentQuota | null; claude: AgentQuota | null; antigravity: AgentQuota | null; antigravityThird: AgentQuota | null }; events: EventView[];
}
interface AddResult { added: string[]; skipped: string[] }

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const AGENT_NAME: Record<Agent, string> = { codex: 'Codex', claude: 'Claude', antigravity: 'Antigravity' };
const AGENTS: Agent[] = ['claude', 'codex', 'antigravity'];
/** "↪ Codex'ten devralındı" for a job handed over from another agent, else ''. */
function handedText(from: string | null | undefined): string {
  if (from !== 'codex' && from !== 'claude' && from !== 'antigravity') return '';
  return t(`job.handedFrom.${from}` as MessageKey);
}
/** An agent switched off in Settings keeps its jobs waiting; its choices are shown, faded and not clickable. */
const isOn = (a: Agent) => settings.agents[a]?.enabled ?? true;
const OFF = (a: Agent) => t('agent.offTip', { agent: AGENT_NAME[a] });
const win = getCurrentWindow();
// macOS draws its own rounded window frame and traffic lights (tauri.macos.conf.json: Overlay title bar).
if (/Mac OS X|Macintosh/i.test(navigator.userAgent)) document.documentElement.dataset.os = 'mac';
let dir = '';
let snap: Snapshot | null = null;
let lastRowsKey = '';
let dragging = false;

function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls?: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}

// ---------------------------------------------------------------- theme
type ThemeChoice = 'system' | 'light' | 'dark';
const media = window.matchMedia('(prefers-color-scheme: light)');
function storedTheme(): ThemeChoice {
  try { return (localStorage.getItem('dawnrun.theme') as ThemeChoice) || 'system'; } catch { return 'system'; }
}
function applyTheme(choice: ThemeChoice) {
  const eff = choice === 'system' ? (media.matches ? 'light' : 'dark') : choice;
  document.documentElement.dataset.theme = eff;
  document.querySelectorAll<HTMLButtonElement>('[data-theme-choice]').forEach((b) =>
    b.setAttribute('aria-checked', String(b.dataset.themeChoice === choice)));
  try { localStorage.setItem('dawnrun.theme', choice); } catch { /* private mode */ }
}
media.addEventListener('change', () => { if (storedTheme() === 'system') applyTheme('system'); });
document.querySelectorAll<HTMLButtonElement>('[data-theme-choice]').forEach((b) =>
  b.addEventListener('click', () => applyTheme(b.dataset.themeChoice as ThemeChoice)));

// ---------------------------------------------------------------- time helpers
/** "%40" in Turkish, "40%" in English. */
const pctText = (n: number) => t('pct', { n });
function toDate(v: number | string | null): Date | null {
  if (v === null || v === undefined) return null;
  if (typeof v === 'number') return new Date(v * 1000);
  const d = new Date(v.replace(' ', 'T'));
  return Number.isNaN(d.getTime()) ? null : d;
}
function until(d: Date | null): string {
  if (!d) return '';
  const mins = Math.ceil((d.getTime() - Date.now()) / 60000);
  if (mins <= 0) return t('time.now');
  const h = Math.floor(mins / 60), m = mins % 60;
  if (h >= 24) return t('time.inDaysHours', { d: Math.floor(h / 24), h: h % 24 });
  return h ? t('time.inHoursMin', { h, m }) : t('time.inMin', { m });
}
const hhmm = (d: Date) => d.toLocaleTimeString(locale(), { hour: '2-digit', minute: '2-digit' });
const dayTime = (d: Date) => d.toLocaleString(locale(), { day: 'numeric', month: 'long', weekday: 'long', hour: '2-digit', minute: '2-digit' });

// ---------------------------------------------------------------- quota
function level(left: number) { return left <= 10 ? 'bad' : left <= 25 ? 'warn' : 'ok'; }
function quotaRow(label: string, w: QuotaWindow, long: boolean) {
  const row = el('div', 'qrow');
  row.append(el('span', 'label', label));
  const bar = el('div', 'bar'); const fill = el('i');
  const val = el('span', 'val', '—');
  let leftText = '';
  if (w.left !== null) {
    // Shown as used (like Claude Code and the agents' own pages); the colour still warns by what is left.
    const left = Math.max(0, Math.min(100, Math.round(w.left)));
    const used = 100 - left;
    fill.style.width = `${Math.max(used, used > 0 ? 2 : 0)}%`; fill.className = `bg-${level(left)}`;
    val.textContent = pctText(used); val.className = `val lvl-${level(left)}`;
    val.title = t('quota.usedLeft', { used, left });
    leftText = t('quota.leftPrefix', { left });
  }
  bar.append(fill); row.append(bar, val);
  // short line under the bar; the full reset time is in the tooltip
  const d = toDate(w.resets);
  if (d || leftText) {
    const when = d ? (long ? d.toLocaleDateString(locale(), { day: 'numeric', month: 'short' }) : hhmm(d)) : '';
    const sub = el('span', 'sub', `${leftText}${when ? t('quota.resets', { when }) : ''}`);
    if (d) sub.title = long ? t('quota.resetAt', { when: dayTime(d) }) : t('quota.resetAtIn', { when: hhmm(d), rel: until(d) });
    row.append(sub);
  }
  return row;
}
function renderQuota(host: HTMLElement, agent: Agent, q: AgentQuota | null, waiting: number, third?: AgentQuota | null) {
  host.replaceChildren();
  const head = el('div', 'agent-head');
  head.append(el('i', `dot ${agent}`), el('span', '', AGENT_NAME[agent]));
  if (waiting) head.append(el('span', 'badge idle', tp('quota.waiting', waiting)));
  host.append(head);
  host.classList.toggle('inactive', !isOn(agent));
  host.title = isOn(agent) ? '' : OFF(agent);
  head.insertBefore(statusWithInfo(agent), head.querySelector('.badge'));
  const plan = agentPlan(agent);
  if (plan && agentStatus?.[agent]?.installed) head.insertBefore(el('span', 'plan-tag', planName(plan)), head.querySelector('.badge'));
  const st = agentState(agent);
  // An agent that can't run has no quota to show; the (i) next to its status says what to do.
  if (!snap?.demo && (st === 'missing' || st === 'signedOut' || st === 'noPlan')) return;
  if (!q) { host.append(el('div', 'quota-empty', t('quota.notRead'))); return; }
  // One long window only (some plans): it is also stored as the weekly one, so show it once.
  const singleLong = (q.fiveHourMins ?? 0) >= 1440;
  if (!singleLong) host.append(quotaRow(windowLabel(q.fiveHourMins, 'quota.fiveHour'), q.fiveHour, false));
  if (q.weekly.left !== null || !q.fiveHourMins) host.append(quotaRow(windowLabel(q.weeklyMins, 'quota.weekly'), q.weekly, true));
  if (third) host.append(thirdPoolLine(third));
}
/** Antigravity's separate "Claude & GPT models" pool: a small caption and two thin bars; the caption only stands
 *  out when that pool runs low. */
function thirdPoolLine(q: AgentQuota) {
  const left = (w: QuotaWindow) => (w.left === null ? null : Math.max(0, Math.min(100, Math.round(w.left))));
  const lowest = Math.min(left(q.fiveHour) ?? 100, left(q.weekly) ?? 100);
  const box = el('div', `qthird${lowest <= 10 ? ' bad' : lowest <= 25 ? ' low' : ''}`);
  box.title = t('quota.thirdTip');
  box.append(el('span', 'cap-small', t('quota.group.third')));
  const mini = (label: string, w: QuotaWindow, long: boolean) => {
    const row = quotaRow(label, w, long);
    row.classList.add('mini');
    row.querySelector('.sub')?.remove();
    // the reset time stays in the tooltip
    const d = toDate(w.resets);
    if (d) row.title = long ? t('quota.resetAt', { when: dayTime(d) }) : t('quota.resetAtIn', { when: hhmm(d), rel: until(d) });
    return row;
  };
  box.append(mini(windowLabel(q.fiveHourMins, 'quota.fiveHour'), q.fiveHour, false), mini(windowLabel(q.weeklyMins, 'quota.weekly'), q.weekly, true));
  return box;
}

// ---------------------------------------------------------------- layout
/** While the bottom bar fits on one line and the job table keeps at least TABLE_MIN, the events card starts where the
 *  bar's right-hand group (Stop … Start) starts: `--ev-bar` is that group's width up to the bar's content edge.
 *  Otherwise it is 0 and the events card lines up with the Antigravity quota column (see `.main` in styles.css). */
const TABLE_MIN = 700;
function watchBottomBar() {
  const bar = document.querySelector<HTMLElement>('.bottombar');
  if (!bar) return;
  const update = () => {
    const groups = bar.querySelectorAll<HTMLElement>(':scope > .group');
    const right = groups[groups.length - 1];
    const oneLine = groups.length > 1 && right.offsetTop === groups[0].offsetTop;
    const pad = parseFloat(getComputedStyle(bar).paddingRight) || 0;
    let w = oneLine ? bar.getBoundingClientRect().right - pad - right.getBoundingClientRect().left : 0;
    const main = document.querySelector<HTMLElement>('.main');
    if (main) {
      const cs = getComputedStyle(main);
      const inner = main.clientWidth - (parseFloat(cs.paddingLeft) || 0) - (parseFloat(cs.paddingRight) || 0);
      if (inner - w - (parseFloat(cs.columnGap) || 0) < TABLE_MIN) w = 0;
    }
    document.documentElement.style.setProperty('--ev-bar', `${Math.max(0, Math.round(w))}px`);
  };
  new ResizeObserver(update).observe(bar);
  update();
}

// ---------------------------------------------------------------- agent status (installed / signed in)
interface AgentStatus {
  installed: boolean; path: string | null; source: 'custom' | 'path' | 'installer' | 'desktop' | 'editor' | 'none';
  editor: string | null; version: string | null; signedIn: boolean | null; customPathInvalid: boolean; detail: string | null;
  plan: string | null; planOk: boolean | null;
}
type AgentStatuses = Record<Agent, AgentStatus>;
type AgentState = 'off' | 'missing' | 'signedOut' | 'noPlan' | 'found' | 'ready' | 'checking';
// the manual install pages (Antigravity has none); the Install button runs the official installer instead
const INSTALL_URL: Partial<Record<Agent, string>> = { codex: 'https://github.com/openai/codex', claude: 'https://github.com/anthropics/claude-code' };
const PLANS_URL = 'https://claude.com/pricing';
const SIGN_IN: Record<Agent, string> = { codex: 'codex login', claude: 'claude', antigravity: 'agy' };
let agentStatus: AgentStatuses | null = null;
let agentChecking = false;
let agentCheckedAt = 0;
let redrawAgentTab: (() => void) | null = null;   // set while Settings is open
let setupBox: HTMLElement | null = null;           // the "Connect an agent" dialog, while open

/** `enabled` lets Settings pass its unsaved toggle. */
function agentState(a: Agent, enabled = isOn(a)): AgentState {
  if (!enabled) return 'off';
  const s = agentStatus?.[a];
  if (!s) return 'checking';
  if (!s.installed || s.customPathInvalid) return 'missing';
  if (s.signedIn === false) return 'signedOut';
  if (s.planOk === false) return 'noPlan';
  // Sign-in could not be read (older CLI, slow first start): installed, but not claimed to be ready.
  if (s.signedIn === null && s.planOk !== true) return 'found';
  return 'ready';
}
const isMissing = (a: Agent) => { const s = agentStatus?.[a]; return !!s && (!s.installed || s.customPathInvalid); };
/** A short reason the agent can't be used right now, or null. */
function agentProblem(a: Agent): string | null {
  const s = agentStatus?.[a];
  if (!s) return null;
  if (s.customPathInvalid) return t('agent.problem.badPath', { agent: AGENT_NAME[a] });
  if (!s.installed) return t('agent.problem.missing', { agent: AGENT_NAME[a] });
  if (s.signedIn === false) return t('agent.problem.signedOut', { agent: AGENT_NAME[a] });
  if (s.planOk === false) return t('agent.problem.noPlan', { agent: AGENT_NAME[a] });
  return null;
}
function statusChip(a: Agent, enabled = isOn(a)) {
  const st = agentState(a, enabled);
  const badPath = st === 'missing' && !!agentStatus?.[a].customPathInvalid;
  const text = agentChecking && st !== 'off' ? t('agent.st.checking') : badPath ? t('agent.st.badPath') : t(`agent.st.${st}` as MessageKey);
  const tone = st === 'ready' ? 'ok' : st === 'missing' ? 'bad' : st === 'signedOut' || st === 'noPlan' ? 'warn' : 'idle';
  const checking = agentChecking && st !== 'off';
  const c = el('span', `astat ${checking ? 'idle' : tone}`);
  if (checking) c.append(el('i', 'spin'));
  c.append(text);
  const tip = st === 'off' ? OFF(a) : agentStatus?.[a].detail ?? '';
  if (tip) c.title = tip;
  return c;
}
/** The status chip plus, when something needs doing, a small (i) that shows what (on hover, focus or click). */
function statusWithInfo(a: Agent, enabled = isOn(a)) {
  const wrap = el('span', 'astat-wrap');
  wrap.append(statusChip(a, enabled));
  const content = enabled && !agentChecking ? agentHint(a) : null;
  if (content) wrap.append(infoTip(content));
  return wrap;
}
let tipOpen: { pop: HTMLElement; btn: HTMLElement } | null = null;
function closeTip() { tipOpen?.pop.remove(); tipOpen?.btn.setAttribute('aria-expanded', 'false'); tipOpen = null; }
function infoTip(content: HTMLElement) {
  const btn = el('button', 'info-btn', 'i');
  btn.type = 'button';
  btn.setAttribute('aria-label', t('agent.info'));
  btn.setAttribute('aria-expanded', 'false');
  let hideTimer = 0;
  const show = () => {
    window.clearTimeout(hideTimer);
    if (tipOpen?.btn === btn) return;
    closeTip();
    const pop = el('div', 'info-pop');
    pop.setAttribute('role', 'tooltip');
    pop.append(content);
    document.body.append(pop);
    const r = btn.getBoundingClientRect();
    const w = pop.offsetWidth;
    pop.style.left = `${Math.max(8, Math.min(window.innerWidth - w - 8, r.left + r.width / 2 - w / 2))}px`;
    const below = r.bottom + 8;
    pop.style.top = `${below + pop.offsetHeight > window.innerHeight - 8 ? r.top - pop.offsetHeight - 8 : below}px`;
    pop.onmouseenter = () => window.clearTimeout(hideTimer);
    pop.onmouseleave = () => { hideTimer = window.setTimeout(closeTip, 180); };
    tipOpen = { pop, btn };
    btn.setAttribute('aria-expanded', 'true');
  };
  btn.onmouseenter = show;
  btn.onfocus = show;
  btn.onmouseleave = () => { hideTimer = window.setTimeout(() => { if (tipOpen?.btn === btn) closeTip(); }, 180); };
  btn.onclick = (e) => { e.stopPropagation(); if (tipOpen?.btn === btn) closeTip(); else show(); };
  return btn;
}
document.addEventListener('click', (e) => { if (tipOpen && !tipOpen.pop.contains(e.target as Node) && e.target !== tipOpen.btn) closeTip(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && tipOpen) closeTip(); });
window.addEventListener('blur', () => closeTip());
/** A row label from the window length the agent reports (Codex), else the usual name. */
function windowLabel(mins: number | null | undefined, fallback: MessageKey): string {
  if (!mins) return t(fallback);
  if (mins % 1440 === 0) {
    const d = mins / 1440;
    if (d === 7) return t('quota.weekly');
    if (d >= 28 && d <= 31) return t('quota.monthly');
    return t('quota.days', { n: d });
  }
  const h = Math.round(mins / 60);
  return h === 5 ? t('quota.fiveHour') : t('quota.hours', { n: h });
}
async function checkAgents(recheck: boolean, clearRuns = false): Promise<void> {
  if (!dir || agentChecking) return;
  if (clearRuns) for (const [k, r] of actionRuns) if (r.phase === 'done') actionRuns.delete(k);
  agentChecking = true; redrawAgentStatus();
  try { agentStatus = await invoke<AgentStatuses>('agent_status', { dir, recheck }); agentCheckedAt = Date.now(); }
  catch (e) { toast(String(e)); }
  finally { agentChecking = false; }
  redrawAgentStatus();
  // the "Connect an agent" dialog closes itself once something is found
  if (setupBox && $('dialog').contains(setupBox) && AGENTS.some((a) => agentStatus?.[a].installed)) closeDialog();
  void loadUpdatePlans();
}
function redrawAgentStatus() {
  if (snap) render(snap);
  redrawAgentTab?.();
  redrawCards?.();
  redrawActions();
}
function checkAgainButton(cls = 'link-btn') {
  const b = el('button', cls, agentChecking ? t('agent.checking') : t('agent.checkAgain'));
  b.disabled = agentChecking;
  b.onclick = () => void checkAgents(true, true);
  return b;
}
function installLink(a: Agent): HTMLElement | null {
  const url = INSTALL_URL[a];
  if (!url) return null;
  const link = el('button', 'link-btn', t('agent.installPage'));
  link.onclick = () => void openUrl(url).catch((e) => toast(String(e)));
  return link;
}
function signInCommand(a: Agent) {
  const cmd = el('div', 'agent-hint-cmd'); cmd.append(el('code', '', SIGN_IN[a]));
  if (a === 'claude') cmd.append(el('span', '', t('agent.hint.thenType')), el('code', '', '/login'));
  return cmd;
}
/** What to do when the agent can't run: install link, or the sign-in command. */
function agentHint(a: Agent, withCheck = true): HTMLElement | null {
  const st = agentState(a);
  if (st !== 'missing' && st !== 'signedOut' && st !== 'noPlan') return null;
  const box = el('div', 'agent-hint');
  const acts = el('div', 'agent-hint-acts');
  if (st === 'missing') {
    const bad = !!agentStatus?.[a].customPathInvalid;
    box.append(el('span', '', bad ? t('agent.hint.badPath', { agent: AGENT_NAME[a] }) : t('agent.hint.install', { agent: AGENT_NAME[a] })));
    const il = installLink(a); if (il) acts.append(il);
  } else if (st === 'noPlan') {
    box.append(el('span', '', t('agent.hint.noPlan', { agent: AGENT_NAME[a] })));
    const plans = el('button', 'link-btn', t('agent.seePlans'));
    plans.onclick = () => void openUrl(PLANS_URL).catch((e) => toast(String(e)));
    acts.append(plans);
  } else {
    box.append(el('span', '', t('agent.hint.signIn')), signInCommand(a));
  }
  if (withCheck) acts.append(checkAgainButton());
  if (acts.childElementCount) box.append(acts);
  return box;
}
/** "Free", "Plus", "Max", "API billing". */
function planName(plan: string): string {
  if (plan === 'api') return t('agent.plan.api');
  return plan === 'free' ? t('agent.plan.free') : plan.charAt(0).toUpperCase() + plan.slice(1);
}
/** The plan the agent reports (Antigravity's comes from its status line: "Google AI Pro"). */
function agentPlan(a: Agent): string | null {
  return agentStatus?.[a]?.plan ?? null;
}
/** "Pro plan", "Free plan", "API billing"; empty when the plan is unknown. */
function planLabel(a: Agent): string {
  const plan = agentPlan(a);
  if (!plan) return '';
  return plan === 'api' ? t('agent.plan.api') : t('agent.planLine', { plan: planName(plan) });
}
function sourceLabel(s: AgentStatus): string {
  switch (s.source) {
    case 'custom': return t('agent.src.custom');
    case 'path': return t('agent.src.path');
    case 'installer': return t('agent.src.installer');
    case 'desktop': return t('agent.src.desktop');
    case 'editor': return t('agent.src.editor', { editor: s.editor ?? '' }).trim();
    default: return '';
  }
}
const SETUP_SEEN = 'dawnrun.agentSetupSeen';

// ---------------------------------------------------------------- install / update / sign in
type ActionKind = 'install' | 'update' | 'signIn';
interface ActionPlan { available: boolean; reason: string | null; reasonText: string | null; description: string; command: string; visibleTerminal: boolean; admin: boolean; missing: string[] }
interface ActionRun { action: ActionKind; id: number | null; lines: string[]; phase: 'running' | 'done'; ok: boolean; reason: string; code: number | null; message: string; logOpen: boolean }
interface ActionDone { id: number; ok: boolean; code: number | null; reason: string; message: string }
interface ActionHost { host: HTMLElement; agent: Agent; withUpdate: boolean; enabled: boolean }
const actionRuns = new Map<Agent, ActionRun>();
const earlyActionEvents = new Map<number, { lines: string[]; done: ActionDone | null }>();   // events that beat the run id
const updatePlans = new Map<Agent, ActionPlan>();
const actionHosts = new Set<ActionHost>();
let redrawCards: (() => void) | null = null;   // set while the welcome or setup dialog is open

/** The localized line for a reason key of the install module (`missing:npm`, `exit` …). */
function reasonLine(reason: string, a: Agent, code: number | null, fallback?: string | null): string {
  const [key, ...rest] = reason.split(':');
  switch (key) {
    case 'notInstalled': return t('action.reason.notInstalled', { agent: AGENT_NAME[a] });
    case 'appManaged': return t('action.reason.appManaged');
    case 'editorManaged': return t('action.reason.editorManaged');
    case 'missing': return t('action.reason.missing', { prog: rest.join(':') });
    case 'noTerminal': return t('action.reason.noTerminal');
    case 'spawn': return t('action.reason.spawn');
    case 'exit': return t('action.reason.exit', { code: code ?? '?' });
    default: return fallback || t('action.reason.unknown');
  }
}
async function loadUpdatePlans() {
  if (!agentStatus) return;
  const status = agentStatus;
  await Promise.all(AGENTS.map(async (a) => {
    if (!status[a].installed) { updatePlans.delete(a); return; }
    try { updatePlans.set(a, await invoke<ActionPlan>('agent_action_plan', { dir, agent: a, action: 'update' })); } catch { updatePlans.delete(a); }
  }));
  redrawActions();
}

/** The area of an agent card with its Install / Sign in / Update buttons, or the progress of a running action. */
function agentActions(a: Agent, withUpdate: boolean, enabled = isOn(a)): HTMLElement {
  const rec: ActionHost = { host: el('div', 'agent-actions'), agent: a, withUpdate, enabled };
  actionHosts.add(rec);
  fillActions(rec);
  return rec.host;
}
function redrawActions() {
  for (const r of [...actionHosts]) {
    if (!r.host.isConnected) { actionHosts.delete(r); continue; }
    fillActions(r);
  }
}
function logParts(run: ActionRun): Node[] {
  if (run.phase === 'done' && !run.lines.length) return [];
  const tog = el('button', 'link-btn', run.logOpen ? t('action.hideLog') : t('action.showLog'));
  tog.onclick = () => { run.logOpen = !run.logOpen; redrawActions(); };
  const out: Node[] = [tog];
  if (run.logOpen) {
    const pre = el('pre', 'act-log', run.lines.length ? run.lines.join('\n') : t('action.noOutput'));
    out.push(pre);
    requestAnimationFrame(() => { pre.scrollTop = pre.scrollHeight; });
  }
  return out;
}
function fillActions({ host, agent: a, withUpdate, enabled }: ActionHost) {
  host.replaceChildren();
  const name = AGENT_NAME[a];
  const run = actionRuns.get(a);
  if (run?.phase === 'running') {
    const label = el('div', 'act-label'); label.append(el('i', 'spin'), el('span', '', t(`action.running.${run.action}` as MessageKey, { agent: name })));
    const bar = el('div', 'bar indet'); bar.append(el('i'));
    host.append(label, bar);
    const last = run.lines[run.lines.length - 1];
    if (last) { const l = el('div', 'act-last ellipsis', last); l.title = last; host.append(l); }
    host.append(...logParts(run));
    return;
  }
  if (run?.phase === 'done') {
    if (run.reason === 'terminal') {
      host.append(el('div', 'act-note', t('action.terminalOpened', { agent: name })), checkAgainButton('btn-sm'));
      return;
    }
    const why = reasonLine(run.reason, a, run.code, run.message);
    const err = el('div', 'act-error'); err.append(el('strong', '', t(`action.failed.${run.action}` as MessageKey)), `: ${why}`);
    host.append(err);
    if (run.message && run.message !== why) { const m = el('div', 'act-last ellipsis', run.message); m.title = run.message; host.append(m); }
    const dismiss = el('button', 'link-btn', t('action.dismiss')); dismiss.onclick = () => { actionRuns.delete(a); redrawActions(); };
    host.append(...logParts(run), dismiss);
  }
  const st = agentState(a, enabled);
  if (st === 'off' || st === 'checking') return;
  const row = el('div', 'act-btns');
  const button = (action: ActionKind, primary: boolean) => {
    const b = el('button', `btn-sm${primary ? ' primary' : ''}`, t(`action.${action}` as MessageKey));
    b.onclick = () => void startAgentAction(a, action);
    return b;
  };
  if (st === 'missing') row.append(button('install', true));
  else {
    if (st === 'signedOut') row.append(button('signIn', true));
    if (withUpdate) {
      const plan = updatePlans.get(a);
      if (plan && !plan.available) row.append(el('span', 'muted small', reasonLine(plan.reason ?? '', a, null, plan.reasonText)));
      else row.append(button('update', false));
    }
  }
  if (row.childElementCount) host.append(row);
}

// a second themed layer above the dialog, so Settings or the welcome screen stay open under the confirmation
function closeConfirm() { $('confirm').hidden = true; }
function openConfirm(title: string, sub: string, body: Node[], actions: HTMLButtonElement[]) {
  const dlg = $('confirm'); dlg.replaceChildren();
  const box = el('div', 'box');
  box.append(el('h3', '', title), el('div', 'sub', sub), ...body);
  const act = el('div', 'actions');
  const cancel = el('button', '', t('common.cancel')); cancel.onclick = closeConfirm;
  act.append(cancel, ...actions); box.append(act);
  dlg.append(box); dlg.hidden = false;
  dlg.onclick = (e) => { if (e.target === dlg) closeConfirm(); };
  return box;
}
async function startAgentAction(a: Agent, action: ActionKind) {
  if (actionRuns.get(a)?.phase === 'running') return;
  let plan: ActionPlan;
  try { plan = await invoke<ActionPlan>('agent_action_plan', { dir, agent: a, action }); }
  catch (e) { toast(String(e)); return; }
  if (!plan.available) { toast(reasonLine(plan.reason ?? '', a, null, plan.reasonText)); return; }
  const name = AGENT_NAME[a];
  const body: Node[] = [el('p', 'confirm-desc', t(`action.desc.${action}` as MessageKey, { agent: name })), el('div', 'confirm-label', t('action.command')), el('pre', 'confirm-cmd', plan.command)];
  const notes = [plan.visibleTerminal ? t('action.note.terminal') : t('action.note.quiet'), plan.admin ? t('action.note.admin') : ''].filter(Boolean);
  for (const n of notes) body.push(el('div', 'act-note', n));
  if (plan.missing.length) body.push(el('div', 'act-note warn', t('action.note.missing', { list: plan.missing.join(', ') })));
  const go = el('button', 'primary', t(`action.${action}` as MessageKey));
  go.disabled = plan.missing.length > 0;
  go.onclick = () => { closeConfirm(); void runAgentAction(a, action); };
  openConfirm(t(`action.title.${action}` as MessageKey, { agent: name }), t('action.sub'), body, [go]);
}
async function runAgentAction(a: Agent, action: ActionKind) {
  const run: ActionRun = { action, id: null, lines: [], phase: 'running', ok: false, reason: '', code: null, message: '', logOpen: false };
  actionRuns.set(a, run); redrawActions();
  try {
    const id = await invoke<number>('agent_action', { dir, agent: a, action });
    run.id = id;
    const early = earlyActionEvents.get(id);
    if (early) { earlyActionEvents.delete(id); run.lines.push(...early.lines); if (early.done) finishRun(a, run, early.done); else redrawActions(); }
  } catch (e) {
    if (snap?.demo) { simulateRun(a, run); return; }
    actionRuns.delete(a); redrawActions(); toast(String(e));
  }
}
/** Demo mode runs nothing: a few made-up output lines, then the end. */
function simulateRun(a: Agent, run: ActionRun) {
  const lines = ['Downloading the installer', 'Unpacking files', 'Linking the program'];
  lines.forEach((l, i) => window.setTimeout(() => { run.lines.push(l); redrawActions(); }, 900 * (i + 1)));
  window.setTimeout(() => {
    finishRun(a, run, { id: -1, ok: true, code: 0, reason: run.action === 'signIn' ? 'terminal' : '', message: '' });
    toast(t('action.demo'));
  }, 900 * (lines.length + 1));
}
function runByActionId(id: number): [Agent, ActionRun] | null {
  for (const [a, r] of actionRuns) if (r.id === id) return [a, r];
  return null;
}
function onActionProgress(e: { id: number; line: string }) {
  const found = runByActionId(e.id);
  if (!found) { const b = earlyActionEvents.get(e.id) ?? { lines: [], done: null }; b.lines.push(e.line); earlyActionEvents.set(e.id, b); return; }
  const lines = found[1].lines;
  lines.push(e.line); if (lines.length > 400) lines.shift();
  redrawActions();
}
function onActionDone(e: ActionDone) {
  const found = runByActionId(e.id);
  if (!found) { const b = earlyActionEvents.get(e.id) ?? { lines: [], done: null }; b.done = e; earlyActionEvents.set(e.id, b); return; }
  finishRun(found[0], found[1], e);
}
function finishRun(a: Agent, run: ActionRun, e: ActionDone) {
  run.phase = 'done'; run.ok = e.ok; run.reason = e.reason; run.code = e.code; run.message = e.message;
  if (e.reason === 'terminal') { redrawActions(); return; }   // sign-in runs in its own window: the user presses "Check again"
  if (e.ok) {
    actionRuns.delete(a);
    if (run.action !== 'signIn') toast(t(run.action === 'update' ? 'action.done.update' : 'action.done.install', { agent: AGENT_NAME[a] }));
    redrawActions();
    void checkAgents(true);
    return;
  }
  toast(`${t(`action.failed.${run.action}` as MessageKey)}: ${reasonLine(e.reason, a, e.code, e.message)}`);
  redrawActions();
}

// ---------------------------------------------------------------- connect agents: setup dialog, welcome screen
function setupCard(a: Agent): HTMLElement {
  const c = el('div', `agent-card ${a}`);
  const head = el('div', 'setup-head'); head.append(el('i', `dot ${a}`), el('strong', '', AGENT_NAME[a]), statusChip(a), el('span', 'grow'));
  const il = agentState(a) === 'missing' ? installLink(a) : null;
  if (il) head.append(il);
  c.append(head, agentActions(a, false));
  return c;
}
/** First run with no agent found: one themed dialog that says how to get one. Shown once. */
function maybeShowSetup() {
  if (snap?.demo || !agentStatus || !AGENTS.every(isMissing)) return;
  try { if (localStorage.getItem(SETUP_SEEN)) return; } catch { /* private mode */ }
  if (!$('dialog').hidden) return;
  const dismiss = () => { try { localStorage.setItem(SETUP_SEEN, '1'); } catch { /* private mode */ } closeDialog(); };
  const cards = el('div', 'setup-cards');
  const draw = () => cards.replaceChildren(...AGENTS.map(setupCard));
  draw(); redrawCards = draw;
  const again = el('button', 'primary', t('agent.checkAgain'));
  again.onclick = async () => {
    again.disabled = true; again.textContent = t('agent.checking');
    await checkAgents(true, true);
    if (setupBox && $('dialog').contains(setupBox)) { again.disabled = false; again.textContent = t('agent.checkAgain'); toast(t('agent.setup.stillNone')); }
  };
  const box = openDialog(t('agent.setup.title'), t('agent.setup.sub'), [cards, el('p', 'muted small', t('agent.setup.note'))], [again]);
  setupBox = box;
  const later = box.querySelector<HTMLButtonElement>('.actions button');
  if (later) { later.textContent = t('agent.setup.later'); later.onclick = dismiss; }
  onDialogClose = () => { setupBox = null; redrawCards = null; };
}
/** The welcome screen: what Dawnrun does, the three agents with their buttons, "Get started". Once per new user. */
function maybeShowWelcome(force = false): boolean {
  if (!force && (snap?.demo || settings.guide.welcomeSeen)) return false;
  if (!$('dialog').hidden) return false;
  const lines = el('ul', 'welcome-list');
  (['welcome.line1', 'welcome.line2', 'welcome.line3'] as MessageKey[]).forEach((k, i) => {
    const li = el('li'); li.append(el('span', 'n', String(i + 1)), el('span', '', t(k))); lines.append(li);
  });
  const cards = el('div', 'setup-cards');
  const draw = () => cards.replaceChildren(...AGENTS.map(setupCard));
  draw(); redrawCards = draw;
  const go = el('button', 'primary', t('welcome.go'));
  go.onclick = closeDialog;
  const box = openDialog(t('welcome.title'), t('welcome.sub'), [lines, el('h4', 'set-group', t('welcome.agents')), cards, el('p', 'muted small welcome-note', t('welcome.note'))], [go]);
  box.classList.add('welcome');
  const skip = box.querySelector<HTMLButtonElement>('.actions button');
  if (skip) skip.textContent = t('welcome.skip');
  onDialogClose = () => { redrawCards = null; markWelcomeSeen(); };
  return true;
}

// ---------------------------------------------------------------- first-run guide
const guideActive = () => !(settings.guide.jobCreated && settings.guide.started && settings.guide.finished);
async function persistGuide() {
  if (snap?.demo || !dir) return;
  try { await invoke('save_settings', { dir, settings }); } catch { /* the guide just shows once more */ }
}
function markWelcomeSeen() {
  if (settings.guide.welcomeSeen) return;
  settings.guide.welcomeSeen = true; void persistGuide();
}
/** A basic step is done: jobCreated | started | finished. */
function markGuide(step: 'jobCreated' | 'started' | 'finished') {
  if (settings.guide[step]) return;
  settings.guide[step] = true; void persistGuide();
  lastRowsKey = ''; if (snap) renderRows(snap.items);
}
/** Someone who already has jobs or events (or saw the old setup dialog) is no new user: the guide counts as done. */
function initGuide(demoDialog: string | null) {
  if (snap?.demo) {
    const done = { welcomeSeen: true, jobCreated: true, started: true, finished: true };
    if (demoDialog === 'welcome') settings.guide = { ...done, welcomeSeen: false };
    else if (demoDialog !== 'guide') settings.guide = done;
    return;
  }
  if (settings.guide.welcomeSeen) return;
  let seenSetup = false;
  try { seenSetup = !!localStorage.getItem(SETUP_SEEN); } catch { /* private mode */ }
  if (seenSetup || (snap && (snap.items.length > 0 || snap.events.length > 0))) {
    settings.guide = { welcomeSeen: true, jobCreated: true, started: true, finished: true };
    void persistGuide();
  }
}
function guideCard(): HTMLElement {
  const g = settings.guide;
  const card = el('div', 'guide-card');
  card.append(el('strong', '', t('guide.title')));
  const steps = el('div', 'guide-steps');
  const list: [boolean, MessageKey][] = [[g.jobCreated, 'guide.step.job'], [g.started, 'guide.step.start'], [g.finished, 'guide.step.finish']];
  for (const [ok, key] of list) {
    const s = el('span', `guide-step${ok ? ' done' : ''}`);
    s.append(el('i', 'guide-tick', ok ? '✓' : ''), t(key)); steps.append(s);
  }
  const hide = el('button', 'link-btn', t('guide.hide'));
  hide.onclick = () => { settings.guide = { ...g, welcomeSeen: true, jobCreated: true, started: true, finished: true }; void persistGuide(); lastRowsKey = ''; if (snap) renderRows(snap.items); };
  card.append(steps, hide);
  return card;
}
function emptyHints(): HTMLElement {
  const box = el('div', 'empty');
  box.append(el('strong', '', t('rows.empty.title')), el('br'), t('rows.empty.hint'), el('br'), t('rows.empty.hint2'));
  return box;
}

// ---------------------------------------------------------------- rows
function modelChip(it: Item) {
  const a = it.agentEffective;
  // no model chosen = the default one (Claude Opus, Codex's newest Sol), shown as such
  const id = it.model ?? defaultModel(a)?.id ?? null;
  const known = id ? models?.[a]?.find((m) => m.id === id) : undefined;
  const name = known?.name ?? id ?? t('model.default');
  const effort = it.effort ?? defaultEffort;
  if (isOrch(it)) {
    const cfg = orchOf(it.orchestra);
    const lead = cfg.lead === 'auto' ? t('orch.autoShort') : capModelName(cfg.lead.agent, cfg.lead.model);
    const c = el('span', 'chip orch');
    // one model in many copies is a swarm; a mixed pool shows its lead and how many workers it has
    const pool = cfg.workers === 'auto' ? null : cfg.workers;
    const label = cfg.mode === 'swarm' && pool
      ? pool[0].count ? t('orch.chipSwarm', { name: capModelName(pool[0].agent, pool[0].model), n: pool[0].count }) : `${t('mode.swarm')} · ${capModelName(pool[0].agent, pool[0].model)}`
      : pool && pool.length
        ? tp('orch.chipPool', pool.length, { name: lead })
        : t('orch.chip', { name: lead });
    c.append(el('i', 'dot orch'), el('span', '', label));
    c.title = [t(cfg.mode === 'swarm' ? 'mode.swarm' : 'orch.name'), `${t('orch.lead')}: ${cfg.lead === 'auto' ? t('orch.autoCaps') : pickName(cfg.lead)}`,
      ...(cfg.workers === 'auto' ? [`${t('orch.workers')}: ${t('orch.autoCaps')}`] : cfg.workers.map((w) => `${pickName(w)}${cfg.mode === 'swarm' && w.count ? ` ×${w.count}` : ''}`))].join('\n');
    return c;
  }
  const roles = it.team?.roles ?? [];
  if (roles.length) {
    // a team job: say so first, then who leads
    const c = el('span', 'chip team');
    c.append(el('i', 'dot team'), el('span', '', t('chip.team', { name, n: roles.length })));
    c.title = [
      t('chip.teamJob'),
      t('chip.lead', { agent: AGENT_NAME[a], name, effort: EFFORT_NAME[effort] ?? effort }),
      ...roles.map((r) => `${r.name}: ${pickLine(r.agent, r.model ?? defaultModel(r.agent)?.id ?? null, r.effort ?? defaultEffort)}`),
    ].join('\n');
    return c;
  }
  const c = el('span', `chip ${a}${isOn(a) ? '' : ' inactive'}`);
  const plain = noEffort(a, modelEfforts(a, id));   // a family without efforts shows just its name
  c.append(el('i', `dot ${a}`), el('span', '', plain ? name : `${name} · ${EFFORT_NAME[effort] ?? effort}`));
  c.title = `${t('chip.tip', { agent: AGENT_NAME[a], model: it.model ?? t('common.withDefault', { v: name }), effort: it.effort ?? t('common.withDefault', { v: effort }) })}${isOn(a) ? '' : `\n${OFF(a)}`}`;
  return c;
}
function stateBadge(it: Item) {
  const b = el('span');
  const mk = (cls: string, text: string) => { b.className = `badge ${cls}`; b.append(el('span', '', text)); b.title = text; };
  if (isOrch(it) && it.phase === 'awaitingApproval' && it.state !== 'done' && it.state !== 'failed') {
    // a button of its own: the plan waits for the user
    const btn = el('button', 'badge warn plan-badge'); btn.append(el('span', '', `📋 ${t('orch.planReady')}`)); btn.title = t('orch.planReadyTip');
    btn.onpointerdown = (e) => e.stopPropagation();
    btn.onclick = (e) => { e.stopPropagation(); void openPlanFor(it); };
    return btn;
  }
  switch (it.state) {
    case 'done': mk('ok', t('job.status.done')); break;
    case 'failed': mk('bad', it.result ? t('job.status.failedWith', { result: it.result }) : t('job.status.failed')); break;
    case 'running': mk('run', `▶  ${it.activity ?? (isOrch(it) && it.phase ? phaseText(it.phase) : t('job.status.running'))}`); break;
    default: mk('idle', !isOn(it.agentEffective) ? t('job.status.agentOff', { agent: AGENT_NAME[it.agentEffective] }) : it.thread ? t('job.status.partial') : t('job.status.waiting'));
  }
  return b;
}
function progressBar(it: Item) {
  const bar = el('div', 'bar'); const f = el('i');
  const tk = it.tasks;
  if (it.state === 'done') { f.style.width = '100%'; f.className = 'bg-ok'; }
  else if (it.state === 'failed') { f.style.width = '100%'; f.className = 'bg-bad'; }
  else if (it.state === 'running' && tk && tk.started > 0) {
    // a team job: the bar fills as the tasks the lead handed out end (the lead may add more later)
    const ended = tk.done + tk.failed;
    const pct = Math.round((ended / tk.started) * 100);
    bar.classList.add('running', 'tasks');
    f.style.width = `${Math.max(pct, 4)}%`;
    const wrap = el('div', 'bar-wrap'); wrap.append(bar, el('span', 'bar-label', `${ended}/${tk.started}`));
    wrap.title = t('job.tasksTip', { started: tk.started, done: tk.done, failed: tk.failed ? t('job.tasksFailed', { n: tk.failed }) : '', running: tk.started - ended, pct });
    bar.append(f); return wrap;
  }
  else if (it.state === 'running') { bar.classList.add('running'); f.style.width = '100%'; }
  bar.append(f); return bar;
}
function renderRows(items: Item[]) {
  const key = JSON.stringify([models ? 1 : 0, settings.guide, items.map((i) => [i.id, i.state, i.agent, i.model, i.effort, i.activity, i.runs, i.title, i.attachments.length, i.team?.roles.length ?? 0, i.tasks?.started ?? 0, i.tasks?.done ?? 0, i.tasks?.failed ?? 0, i.handed_from ?? '', i.phase ?? ''])]);
  if (key === lastRowsKey || dragging) return;
  lastRowsKey = key;
  const host = $('rows');
  host.replaceChildren();
  // The first-run guide: steps on top and, for an empty queue, the hints; both go once the basic steps are done.
  const guide = guideActive();
  if (guide) host.append(guideCard());
  if (!items.length) { if (guide) host.append(emptyHints()); return; }
  items.forEach((it, i) => {
    const row = el('div', `row row-grid${it.state === 'running' ? ' current' : ''}${it.state === 'waiting' ? '' : ' locked'}`);
    row.dataset.id = it.id;
    const order = el('div', 'order'); order.append(el('span', 'grip'), el('span', 'num', String(i + 1).padStart(2, '0')));
    const job = el('div', 'job');
    const title = el('span', 'job-title clamp2', it.title); title.title = it.title;
    const subText = [
      handedText(it.handed_from), it.team?.roles.length ? tp('job.teamRoles', it.team.roles.length) : '', it.attachments.length ? tp('job.attachments', it.attachments.length) : '', it.file,
    ].filter(Boolean).join(' · ');
    const sub = el('span', 'job-sub ellipsis', subText); sub.title = subText;
    job.append(title, sub);
    row.append(order, job, modelChip(it), progressBar(it), el('span', 'runs', it.runs ? String(it.runs) : '—'), stateBadge(it), el('span', 'chev', '›'));
    row.addEventListener('pointerdown', (e) => startDrag(e, row, it));
    host.append(row);
  });
}

// Reorder by pointer drag (HTML5 drag and drop is taken by the OS file drop in the webview).
function startDrag(e: PointerEvent, row: HTMLElement, it: Item) {
  if (e.button !== 0) return;
  const startY = e.clientY;
  let ghost: HTMLElement | null = null;
  let target: { row: HTMLElement; after: boolean } | null = null;
  const rows = () => [...document.querySelectorAll<HTMLElement>('#rows .row')];
  const clear = () => rows().forEach((r) => r.classList.remove('drop-before', 'drop-after'));
  const move = (ev: PointerEvent) => {
    if (!ghost) {
      if (Math.abs(ev.clientY - startY) < 6 || it.state !== 'waiting') return;
      dragging = true; row.classList.add('dragging');
      ghost = el('div', 'ghost', it.title); document.body.append(ghost);
    }
    ghost.style.left = `${ev.clientX + 14}px`; ghost.style.top = `${ev.clientY - 14}px`;
    clear(); target = null;
    for (const r of rows()) {
      const b = r.getBoundingClientRect();
      if (ev.clientY >= b.top && ev.clientY < b.bottom && r !== row) {
        const after = ev.clientY > b.top + b.height / 2;
        r.classList.add(after ? 'drop-after' : 'drop-before'); target = { row: r, after }; break;
      }
    }
  };
  const up = async () => {
    window.removeEventListener('pointermove', move); window.removeEventListener('pointerup', up);
    if (!ghost) { openDrawer(it); return; }
    ghost.remove(); row.classList.remove('dragging'); clear();
    if (target) {
      const ids = rows().map((r) => r.dataset.id!).filter((id) => id !== it.id);
      let idx = ids.indexOf(target.row.dataset.id!) + (target.after ? 1 : 0);
      if (idx < 0) idx = ids.length;
      try { await invoke('reorder', { dir, id: it.id, index: idx }); } catch (err) { toast(String(err)); }
    }
    dragging = false; lastRowsKey = ''; await refresh();
  };
  window.addEventListener('pointermove', move); window.addEventListener('pointerup', up);
}

// ---------------------------------------------------------------- events
function renderEvents(events: EventView[]) {
  const host = $('events');
  host.replaceChildren();
  if (!events.length) { host.append(el('p', 'muted small', t('events.none'))); return; }
  [...events].reverse().slice(0, 60).forEach((e) => {
    const row = el('div', `ev${e.agent ? ' ' + e.agent : ''}`);
    row.append(el('i', `dot${e.agent ? ' ' + e.agent : ''}`), el('time', '', e.time), el('p', '', e.text));
    if (e.agent) row.title = AGENT_NAME[e.agent];
    host.append(row);
  });
}

// ---------------------------------------------------------------- drawer
interface ModelInfo { id: string; name: string; description: string; efforts: string[]; defaultEffort: string | null; isDefault: boolean; group?: 'gemini' | 'thirdParty' }
type ListSource = 'live' | 'cache' | 'none';
interface ModelLists { codex: ModelInfo[]; claude: ModelInfo[]; antigravity: ModelInfo[]; codexSource: ListSource; claudeSource: ListSource; antigravitySource: ListSource }
interface Patch { agent?: string | null; model?: string | null; effort?: string | null; cwd?: string | null; team?: Team | null; orchestra?: OrchConfig | null }
interface Role { name: string; agent: Agent; model: string | null; effort: string | null }
interface Team { roles: Role[] }
interface Template { name: string; roles: Role[] }
let templates: Template[] | null = null;
let models: ModelLists | null = null;
let modelsLoading: Promise<void> | null = null;
let drawerId: string | null = null;
const demoPatches = new Map<string, Patch>();   // demo mode: choices live only in the window

function loadModels(force = false): Promise<void> {
  if (models && !force) return Promise.resolve();
  if (!modelsLoading || force) {
    modelsLoading = invoke<ModelLists>('models', { dir, force })
      .then((m) => { models = m; if (snap) renderRows(snap.items); })
      .catch((e) => toast(t('model.readFailed', { err: String(e) })))
      .finally(() => { modelsLoading = null; if (drawerId || composerOpen) reopenDrawer(); });
  }
  return modelsLoading ?? Promise.resolve();
}
// getters: the names follow the current language and are only read after it is set
const EFFORT_NAME: Record<string, string> = {
  get low() { return t('effort.low'); }, get medium() { return t('effort.medium'); }, get high() { return t('effort.high'); },
  get xhigh() { return t('effort.xhigh'); }, get max() { return t('effort.max'); }, get ultra() { return t('effort.ultra'); },
};

function applyDemoPatch(it: Item): Item {
  const p = demoPatches.get(it.id);
  if (!p) return it;
  const out = { ...it, ...p } as Item;
  out.agentEffective = (out.agent ?? 'codex') as Agent;
  return out;
}
async function savePatch(it: Item, patch: Patch) {
  if (snap?.demo) {
    demoPatches.set(it.id, { ...demoPatches.get(it.id), ...patch });
  } else {
    try { await invoke('set_fields', { dir, id: it.id, patch }); } catch (e) { toast(String(e)); return; }
  }
  lastRowsKey = ''; await refresh(); reopenDrawer();
}
function reopenDrawer() {
  if (composerOpen) { if (!$('drawer').hidden) openComposer(); return; }
  const it = snap?.items.find((i) => i.id === drawerId);
  if (it && !$('drawer').hidden) openDrawer(it);
}
/** Drawer action bar: ↑/↓ for a waiting job, "Yeniden dene" / "Baştan başlat" for a failed one. */
function drawerActions(it: Item): HTMLElement | null {
  const items = snap?.items ?? [];
  const pos = items.findIndex((i) => i.id === it.id);
  const bar = el('div', 'drawer-actions');
  const after = async (p: Promise<unknown>, done?: string) => {
    try { await p; if (done) toast(done); } catch (e) { toast(String(e)); return; }
    lastRowsKey = ''; await refresh(); reopenDrawer();
  };
  if (it.state === 'waiting') {
    const up = el('button', '', t('drawer.up')); up.title = t('drawer.upTip');
    const down = el('button', '', t('drawer.down')); down.title = t('drawer.downTip');
    up.disabled = pos <= 0; down.disabled = pos < 0 || pos >= items.length - 1;
    up.onclick = () => void after(invoke('reorder', { dir, id: it.id, index: pos - 1 }));
    down.onclick = () => void after(invoke('reorder', { dir, id: it.id, index: pos + 1 }));
    bar.append(up, down, el('span', 'muted small', t('drawer.position', { n: pos + 1 })));
    return bar;
  }
  if (it.state === 'failed') {
    const again = el('button', 'primary', t('drawer.retry'));
    again.title = it.thread ? t('drawer.retryTipThread') : t('drawer.retryTip');
    again.onclick = () => void after(invoke('retry_item', { dir, id: it.id, fresh: false }),
      snap?.running ? t('drawer.retriedRunning') : t('drawer.retried'));
    bar.append(again);
    if (it.thread) {
      const fresh = el('button', '', t('drawer.fresh'));
      fresh.title = t('drawer.freshTip');
      fresh.onclick = () => void after(invoke('retry_item', { dir, id: it.id, fresh: true }),
        t('drawer.freshToast'));
      bar.append(fresh);
    }
    return bar;
  }
  return null;
}

function closeDrawer() { $('drawer').hidden = true; $('scrim').hidden = true; drawerId = null; composerOpen = false; }

interface PromptPreview { text: string; path: string; chars: number; truncated: boolean }

/** PROMPT section: the text the agent gets (front matter removed), filled in when it has been read. */
function promptSection(it: Item) {
  const sec = el('section', 'pick prompt');
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', t('common.prompt')));
  const info = el('span', 'muted small', t('common.reading'));
  const expand = el('button', 'link-btn', t('common.expand')); expand.hidden = true;
  const ext = el('button', 'link-btn', t('prompt.openFile'));
  ext.title = t('prompt.openFileTip');
  ext.onclick = () => invoke('open_prompt', { dir, id: it.id }).catch((e) => toast(String(e)));
  const editable = it.state === 'waiting' || it.state === 'failed';   // changes would not reach a running agent
  if (!editable) ext.hidden = true;
  h.append(info, expand, ext);
  const box = el('pre', 'prompt-text');
  // actions under the text: edit in place, or add notes below it (translated into English)
  const acts = el('div', 'opts prompt-acts'); acts.hidden = true;
  const edit = el('button', '', t('prompt.edit')); edit.title = t('prompt.editTip');
  const add = el('button', '', t('prompt.add')); add.title = t('prompt.addTip');
  acts.append(edit, add);
  sec.append(h, box, acts);
  expand.onclick = () => { const open = box.classList.toggle('open'); expand.textContent = open ? t('common.collapse') : t('common.expand'); };
  let full = '';
  edit.onclick = () => {
    const ta = el('textarea', 'prompt-edit'); ta.value = full; ta.spellcheck = false;
    const bar = el('div', 'opts');
    const save = el('button', 'primary', t('common.save'));
    const cancel = el('button', '', t('common.cancel'));
    const mic = dictateButton(ta);
    const tr = el('button', '', t('prompt.translate'));
    tr.title = t('prompt.translateTip');
    const undo = el('button', 'link-btn', t('prompt.undoTranslation')); undo.hidden = true;
    const note = el('span', 'muted small tr-note');
    bar.append(save, cancel, mic, tr, undo, note);
    box.replaceWith(ta); sec.append(bar); acts.hidden = true; expand.hidden = true;
    ta.focus();
    let before = '';
    tr.onclick = async () => {
      if (!ta.value.trim()) { toast(t('prompt.nothingToTranslate')); return; }
      tr.disabled = true; save.disabled = true; ta.readOnly = true; note.textContent = t('prompt.translating');
      try {
        const r = await invoke<{ text: string; by: string }>('translate_text', { dir, id: it.id, text: ta.value, mode: 'whole' });
        before = ta.value; ta.value = r.text; undo.hidden = false;
        note.textContent = t('prompt.translatedBy', { by: r.by });
      } catch (e) { note.textContent = ''; toast(String(e)); }
      finally { tr.disabled = false; save.disabled = false; ta.readOnly = false; }
    };
    undo.onclick = () => { ta.value = before; undo.hidden = true; note.textContent = t('prompt.translationUndone'); };
    cancel.onclick = () => reopenDrawer();
    save.onclick = async () => {
      if (!ta.value.trim()) { toast(t('prompt.empty')); return; }
      try { await invoke('save_prompt', { dir, id: it.id, text: ta.value }); } catch (e) { toast(String(e)); return; }
      toast(t('prompt.saved')); reopenDrawer();
    };
  };
  add.onclick = () => {
    acts.hidden = true;
    const box2 = el('div', 'prompt-add');
    box2.append(el('div', 'cap', t('prompt.extraCap')));
    box2.append(el('p', 'muted small', t('prompt.extraHint')));
    const ta = el('textarea', 'prompt-edit add'); ta.placeholder = t('prompt.extraPlaceholder');
    const bar = el('div', 'opts');
    const go = el('button', 'primary', t('prompt.translateShow'));
    const raw = el('button', '', t('prompt.addRaw')); raw.title = t('prompt.addRawTip');
    const cancel = el('button', '', t('common.cancel'));
    const note = el('span', 'muted small tr-note');
    bar.append(go, raw, cancel, dictateButton(ta), note);
    box2.append(ta, bar);
    sec.append(box2);
    ta.focus();
    cancel.onclick = () => reopenDrawer();
    const append = async (text: string) => {
      try { await invoke('append_prompt', { dir, id: it.id, text }); } catch (e) { toast(String(e)); return; }
      toast(t('prompt.appended')); reopenDrawer();
    };
    raw.onclick = () => { if (ta.value.trim()) void append(ta.value); else toast(t('prompt.writeFirst')); };
    go.onclick = async () => {
      if (!ta.value.trim()) { toast(t('prompt.writeFirst')); ta.focus(); return; }
      go.disabled = true; raw.disabled = true; ta.readOnly = true; note.textContent = t('prompt.translating');
      let r: { text: string; by: string };
      try { r = await invoke<{ text: string; by: string }>('translate_text', { dir, id: it.id, text: ta.value, mode: 'addition' }); }
      catch (e) { note.textContent = t('prompt.translateFailed'); toast(String(e)); go.disabled = false; raw.disabled = false; ta.readOnly = false; return; }
      // show what the agent will get; it can still be corrected before adding
      const out = el('textarea', 'prompt-edit add'); out.value = r.text; out.spellcheck = false;
      const outCap = el('div', 'pick-head'); outCap.append(el('span', 'cap', t('prompt.toAgentCap')), el('span', 'muted small', t('prompt.translatedEditable', { by: r.by })));
      const bar2 = el('div', 'opts');
      const ok = el('button', 'primary', t('prompt.appendBtn'));
      const back = el('button', '', t('prompt.back'));
      bar2.append(ok, back);
      bar.hidden = true; ta.readOnly = true;
      box2.append(outCap, out, bar2);
      out.focus();
      ok.onclick = () => { if (out.value.trim()) void append(out.value); };
      back.onclick = () => { outCap.remove(); out.remove(); bar2.remove(); bar.hidden = false; ta.readOnly = false; go.disabled = false; raw.disabled = false; note.textContent = ''; ta.focus(); };
    };
  };
  invoke<PromptPreview>('prompt_preview', { dir, id: it.id })
    .then((p) => {
      if (drawerId !== it.id) return;
      full = p.text;
      const canEdit = editable && /\.(md|markdown|txt)$/i.test(p.path);
      acts.hidden = !canEdit;
      edit.hidden = p.truncated;   // the whole text is needed to edit; adding below works on any length
      box.textContent = p.text || t('prompt.emptyBox');
      if (p.truncated) box.append(el('span', 'muted', `\n\n${t('prompt.truncated', { chars: p.chars.toLocaleString(locale()) })}`));
      info.textContent = t('prompt.chars', { chars: p.chars.toLocaleString(locale()) });
      if (p.path) info.title = p.path;
      requestAnimationFrame(() => { expand.hidden = box.scrollHeight <= box.clientHeight + 2; });
    })
    .catch((e) => { info.textContent = t('common.unreadable'); box.textContent = String(e); box.classList.add('bad'); });
  return sec;
}

/** EKİP section: the job's agent leads; each role is a teammate with its own agent, model and effort. */
interface SuggestedRole extends Role { why: string }
interface Pick3 { agent: Agent; model: string | null; effort: string | null }
interface Suggestion { lead: Pick3; roles: SuggestedRole[]; summary: string }
interface TeamPick { suggestion: Suggestion; by: Pick3 }
interface TeamAdvice { primary: TeamPick | null; alternative: TeamPick | null; same: boolean; errors: string[] }
/** Where the suggestion comes from and what applying it does (a queued job, or the new-job draft). */
interface SuggestCtx { key: string; args: () => Record<string, unknown> | null; apply: (s: Suggestion) => void }
const advice = new Map<string, TeamAdvice | 'busy'>();   // survives the panel's re-renders
function readPref<T extends object>(key: string, fallback: T): T {
  try { const v = localStorage.getItem(key); return v ? { ...fallback, ...JSON.parse(v) } as T : fallback; } catch { return fallback; }
}
function writePref(key: string, v: unknown) { try { localStorage.setItem(key, JSON.stringify(v)); } catch { /* private mode */ } }
/** Who suggests (⚙). model null = that agent's default planner (Claude: newest Sonnet, Codex: newest Sol). */
let planner: Pick3 = readPref<Pick3>('dawnrun.planner', { agent: 'claude', model: null, effort: 'medium' });
let secondOpinion = readPref('dawnrun.secondOpinion2', { on: false }).on;
let plannerOpen = false;

function modelLabel(agent: Agent, id: string | null) {
  if (!id) return t('model.default');
  return models?.[agent]?.find((m) => m.id === id)?.name ?? id;
}
function pickLine(agent: Agent, model: string | null, effort: string | null) {
  const shown = effort && !noEffort(agent, modelEfforts(agent, model));
  return `${AGENT_NAME[agent]} · ${modelLabel(agent, model)}${shown ? ' · ' + (EFFORT_NAME[effort!] ?? effort) : ''}`;
}
/** Same rule as the backend: Claude's newest Sonnet, Codex's newest Sol, Antigravity's default family (lists are newest first). */
function defaultPlanner(agent: Agent): string | null {
  if (agent === 'antigravity') return models?.antigravity?.find((m) => m.isDefault)?.id ?? null;
  const key = agent === 'codex' ? 'sol' : 'sonnet';
  return models?.[agent]?.find((m) => m.id.toLowerCase().includes(key))?.id ?? null;
}
/** The "other" agent: Codex and Claude pair up (as the backend's second opinion does); Antigravity pairs with Claude. */
/** The second opinion's agent, as the backend picks it: the first usable agent in Claude → Codex → Antigravity
 *  order other than `a` (any other one when none looks usable yet). Also a new teammate's default agent. */
const SECOND_ORDER: Agent[] = ['claude', 'codex', 'antigravity'];
const otherAgent = (a: Agent): Agent => {
  const others = SECOND_ORDER.filter((x) => x !== a);
  return others.find((x) => agentState(x) === 'ready' || agentState(x) === 'found') ?? others[0];
};
/** What runs when no model is chosen (same rule as the engine): Claude Opus, Codex's newest Sol, Antigravity's first Gemini family. */
function defaultModel(agent: Agent): ModelInfo | undefined {
  const list = models?.[agent] ?? [];
  if (agent === 'antigravity') return list.find((m) => m.isDefault);
  return agent === 'claude'
    ? list.find((m) => m.id === 'opus') ?? list.find((m) => m.isDefault)
    : list.find((m) => m.id.toLowerCase().includes('sol')) ?? list.find((m) => m.isDefault);
}
/** An Antigravity family without efforts (e.g. the orchestrator) has no effort to choose. */
const noEffort = (agent: Agent, efforts: string[]) => agent === 'antigravity' && !!models && !efforts.length;
const THIRD_GROUP = () => t('model.group.third');
/** The effort the engine uses when none is chosen (Ayarlar; medium until it is read). */
let defaultEffort = 'medium';
/** The suggestion card being edited ("<job id or draft>:p|a"), if any. */
let cardEditing: string | null = null;
/** Jobs switched to "Ekip" that have no roles yet, and roles kept when a job is switched back to one agent. */
const teamMode = new Set<string>();
const teamStash = new Map<string, Role[]>();
/** Efforts a model offers (its agent's default model when `model` is null). */
function modelEfforts(agent: Agent, model: string | null): string[] {
  const list = models?.[agent] ?? [];
  return (list.find((m) => m.id === model) ?? defaultModel(agent))?.efforts ?? [];
}

/** Agent switch (Claude · Codex · Antigravity). An agent switched off in Ayarlar is shown, disabled.
 *  `compact` (team role rows): only the chosen agent shows its name, the others their dot (name on hover). */
function agentSeg(cur: Agent, pick: (a: Agent) => void, compact = false) {
  const seg = el('div', `seg${compact ? ' compact' : ''}`);
  for (const a of AGENTS) {
    const b = el('button', `seg-btn ${a}${cur === a ? ' on' : ''}${isOn(a) ? '' : ' inactive'}`);
    b.append(el('i', `dot ${a}`), el('span', 'seg-name', AGENT_NAME[a]));
    if (compact) b.title = AGENT_NAME[a];
    if (!isOn(a) && cur !== a) { b.disabled = true; b.title = OFF(a); } else b.onclick = () => { if (cur !== a) pick(a); };
    seg.append(b);
  }
  return seg;
}
/** A select whose empty value is "the default": it shows the default's name and a small "varsayılan" tag. */
function withDefTag(s: HTMLSelectElement) {
  const w = el('div', 'sel-wrap'); const tag = el('span', 'def-tag', t('common.defaultTag'));
  const sync = () => { const def = s.value === ''; tag.hidden = !def; s.classList.toggle('has-tag', def); };
  s.addEventListener('change', sync); sync();
  w.append(s, tag); return w;
}
function modelSelect(agent: Agent, value: string | null, onChange: (m: string | null) => void) {
  const list = models?.[agent] ?? [];
  const s = el('select', 'role-select'); s.title = t('common.model');
  const fallback = defaultModel(agent);
  // The default model is listed once, where it belongs; its value '' means "follow the default".
  const inList = !!fallback && list.some((m) => m.id === fallback.id);
  if (!inList) s.append(new Option(fallback ? fallback.name : t('model.defaultOpt'), ''));
  const opt = (m: ModelInfo) => new Option(m.name, inList && m.id === fallback!.id ? '' : m.id);
  const third = agent === 'antigravity' ? list.filter((m) => m.group === 'thirdParty') : [];
  for (const m of list) if (!third.includes(m)) s.append(opt(m));
  if (third.length) { const g = document.createElement('optgroup'); g.label = THIRD_GROUP(); for (const m of third) g.append(opt(m)); s.append(g); }
  if (value && !list.some((m) => m.id === value)) s.append(new Option(value, value));
  s.value = value && !(inList && value === fallback!.id) ? value : '';
  s.onchange = () => onChange(s.value || null);
  return withDefTag(s);
}
function effortSelect(efforts: string[], value: string | null, onChange: (e: string | null) => void, agent?: Agent) {
  const s = el('select', 'role-select'); s.title = t('common.effort');
  if (agent && noEffort(agent, efforts)) {
    s.append(new Option(t('effort.none'), '')); s.disabled = true; s.title = t('effort.noneTip');
    return s;
  }
  const inList = efforts.includes(defaultEffort);
  if (!inList) s.append(new Option(EFFORT_NAME[defaultEffort] ?? defaultEffort, ''));
  for (const e of efforts) s.append(new Option(EFFORT_NAME[e] ?? e, inList && e === defaultEffort ? '' : e));
  if (value && !efforts.includes(value)) s.append(new Option(value, value));
  s.value = value && !(inList && value === defaultEffort) ? value : '';
  s.onchange = () => onChange(s.value || null);
  return withDefTag(s);
}
/** The lead's name cell and lock: same box as a role's name, but fixed. */
function leadName(label: string) {
  const n = el('span', 'role-name fixed', label); n.title = t('team.leadTip');
  return n;
}
function leadLock() {
  const l = el('span', 'lock', '🔒'); l.title = t('team.lockTip');
  return l;
}

/** One editable line: name (roles), agent, model, effort, remove (roles). Edits `x` in place, then calls
 *  `changed` (default: redraw the panel). Used by suggestion cards and by the lead row of EKİP. */
function editRow(x: Pick3 & { name?: string }, label: string, remove: (() => void) | null, changed: () => void = reopenDrawer) {
  const row = el('div', `role ${x.agent} sg-edit`);
  if (remove) {
    const name = el('input', 'role-name'); name.value = x.name ?? label; name.maxLength = 40; name.title = t('team.roleName');
    name.onchange = () => { const v = name.value.trim(); if (v) x.name = v; else name.value = x.name ?? ''; };
    row.append(name);
  } else row.append(leadName(label));
  const agents = agentSeg(x.agent, (a) => { x.agent = a; x.model = null; if (x.effort && !modelEfforts(a, null).includes(x.effort)) x.effort = null; changed(); }, true);
  const model = modelSelect(x.agent, x.model, (m) => { x.model = m; if (x.effort && !modelEfforts(x.agent, x.model).includes(x.effort)) x.effort = null; changed(); });
  const effort = effortSelect(modelEfforts(x.agent, x.model), x.effort, (e) => { x.effort = e; if (changed !== reopenDrawer) changed(); }, x.agent);
  row.append(agents, model, effort);
  if (remove) { const del = el('button', 'icon-btn', '✕'); del.title = t('team.removeFromSuggestion'); del.onclick = remove; row.append(del); }
  else row.append(leadLock());
  return row;
}

/** ⚙ settings: which model suggests, at which effort; the second opinion follows from it. */
function plannerSettings() {
  const box = el('div', 'planner');
  const row = el('div', 'opts');
  const model = el('select', 'role-select'); model.title = t('planner.modelTip');
  for (const a of ['claude', 'codex', 'antigravity'] as Agent[]) {
    const g = document.createElement('optgroup'); g.label = AGENT_NAME[a];
    const def = defaultPlanner(a);
    g.append(new Option(t('planner.defaultOpt', { agent: AGENT_NAME[a], model: def ? modelLabel(a, def) : t('common.defaultTag') }), `${a}|`));
    for (const m of models?.[a] ?? []) if (m.id !== def) g.append(new Option(`${AGENT_NAME[a]} · ${m.name}${m.group === 'thirdParty' ? ' ✦' : ''}`, `${a}|${m.id}`));
    model.append(g);
  }
  model.value = `${planner.agent}|${planner.model ?? ''}`;
  const cur = planner.model ?? defaultPlanner(planner.agent);
  const efforts = models?.[planner.agent]?.find((m) => m.id === cur)?.efforts ?? [];
  const effort = el('select', 'role-select'); effort.title = t('common.effort');
  for (const e of efforts) effort.append(new Option(EFFORT_NAME[e] ?? e, e));
  if (!efforts.length) effort.append(new Option(t('planner.effortUsual'), ''));
  effort.value = planner.effort && efforts.includes(planner.effort) ? planner.effort : (efforts.includes('medium') ? 'medium' : efforts[0] ?? '');
  model.onchange = () => {
    const [a, m] = model.value.split('|') as [Agent, string];
    planner = { agent: a, model: m || null, effort: planner.effort ?? 'medium' };
    writePref('dawnrun.planner', planner); reopenDrawer();
  };
  effort.onchange = () => { planner = { ...planner, effort: effort.value || null }; writePref('dawnrun.planner', planner); };
  const reset = el('button', 'link-btn', t('planner.reset'));
  reset.onclick = () => { planner = { agent: 'claude', model: null, effort: 'medium' }; writePref('dawnrun.planner', planner); reopenDrawer(); };
  row.append(model, effort, reset);
  const other = otherAgent(planner.agent);
  box.append(el('div', 'cap', t('planner.cap')), row,
    el('p', 'muted small', t('planner.secondNote', { pick: pickLine(other, defaultPlanner(other), 'medium') })));
  return box;
}

/** "✨ Prompttan ekip öner": button, ⚙ settings, second-opinion switch and the suggestion cards. */
function suggestBlock(ctx: SuggestCtx) {
  const wrap = el('div', 'suggest');
  const bar = el('div', 'opts');
  const go = el('button', 'suggest-btn', t('suggest.go'));
  go.title = t('suggest.goTip', { pick: pickLine(planner.agent, planner.model ?? defaultPlanner(planner.agent), planner.effort) });
  const gear = el('button', `gear${plannerOpen ? ' on' : ''}`, '⚙'); gear.title = t('planner.gearTip');
  gear.onclick = () => { plannerOpen = !plannerOpen; reopenDrawer(); };
  const second = el('button', `toggle${secondOpinion ? ' on' : ''}`);
  second.setAttribute('aria-pressed', String(secondOpinion));
  second.append(el('i', 'box', secondOpinion ? '✓' : ''), el('span', '', t('suggest.second')));
  const other = otherAgent(planner.agent);
  second.title = t('suggest.secondTip', { pick: pickLine(other, defaultPlanner(other), 'medium') });
  second.onclick = () => { secondOpinion = !secondOpinion; writePref('dawnrun.secondOpinion2', { on: secondOpinion }); reopenDrawer(); };
  bar.append(go, gear, second);
  wrap.append(bar);
  if (plannerOpen) wrap.append(plannerSettings());
  const state = advice.get(ctx.key);
  if (state === 'busy') {
    go.disabled = true; go.textContent = t('suggest.busy');
    wrap.append(el('p', 'muted small', t('suggest.busyNote')));
  } else if (state) {
    const card = (p: TeamPick, label: string, slot: string) => {
      const editing = cardEditing === `${ctx.key}:${slot}`;
      const c = el('div', `suggest-card${editing ? ' editing' : ''}`);
      const head = el('div', 'pick-head'); head.append(el('span', 'cap', label), el('span', 'muted small', t('suggest.by', { pick: pickLine(p.by.agent, p.by.model, p.by.effort) })));
      c.append(head);
      const s = p.suggestion;   // edits change the stored suggestion in place, so applying it takes them
      if (editing) {
        // one effort for everyone (e.g. bring all "High" down to "Medium"); each model keeps only efforts it offers
        const all = el('div', 'opts sg-all');
        const pickAll = el('select', 'role-select'); pickAll.title = t('suggest.allEffortsTip');
        pickAll.append(new Option(t('suggest.allEfforts'), ''));
        for (const e of ['low', 'medium', 'high', 'xhigh', 'max']) pickAll.append(new Option(EFFORT_NAME[e] ?? e, e));
        pickAll.onchange = () => {
          const e = pickAll.value; if (!e) return;
          const fit = (x: Pick3) => { const ef = modelEfforts(x.agent, x.model); x.effort = !ef.length || ef.includes(e) ? e : x.effort; };
          fit(s.lead); s.roles.forEach(fit); reopenDrawer();
        };
        all.append(el('span', 'muted small', t('suggest.sameForAll')), pickAll);
        c.append(all);
        c.append(editRow(s.lead, t('team.lead'), null));
        s.roles.forEach((r, i) => c.append(editRow(r, r.name, () => { s.roles.splice(i, 1); reopenDrawer(); })));
      } else {
        const lead = el('div', `sg-row lead ${s.lead.agent}`); lead.append(el('i', `dot ${s.lead.agent}`), el('b', '', t('team.lead')), el('span', '', pickLine(s.lead.agent, s.lead.model, s.lead.effort)));
        c.append(lead);
        if (!s.roles.length) c.append(el('p', 'muted small', t('suggest.noTeam')));
        for (const r of s.roles) {
          const row = el('div', `sg-row ${r.agent}`);
          row.append(el('i', `dot ${r.agent}`), el('b', '', r.name), el('span', '', pickLine(r.agent, r.model, r.effort)));
          if (r.why) row.append(el('span', 'muted small sg-why', r.why));
          c.append(row);
        }
      }
      if (s.summary) c.append(el('p', 'muted small', s.summary));
      const acts = el('div', 'opts');
      const use = el('button', 'primary', t('suggest.use'));
      use.onclick = () => { advice.delete(ctx.key); cardEditing = null; ctx.apply(s); };
      const edit = el('button', '', editing ? t('suggest.doneEditing') : t('suggest.edit'));
      edit.title = t('suggest.editTip');
      edit.onclick = () => { cardEditing = editing ? null : `${ctx.key}:${slot}`; reopenDrawer(); };
      acts.append(use, edit);
      c.append(acts);
      return c;
    };
    if (state.primary) wrap.append(card(state.primary, state.alternative ? t('suggest.cap1') : t('suggest.cap'), 'p'));
    if (state.alternative) wrap.append(card(state.alternative, t('suggest.cap2'), 'a'));
    if (state.alternative) wrap.append(el('p', `small ${state.same ? 'good' : 'muted'}`, state.same ? t('suggest.same') : t('suggest.differ')));
    if (state.errors.length) wrap.append(el('p', 'muted small', state.errors.join(' · ')));
    const close = el('button', 'link-btn', t('suggest.close')); close.onclick = () => { advice.delete(ctx.key); reopenDrawer(); };
    wrap.append(close);
  }
  go.onclick = async () => {
    const args = ctx.args(); if (!args) return;
    advice.set(ctx.key, 'busy'); reopenDrawer();
    try { advice.set(ctx.key, await invoke<TeamAdvice>('suggest_team', { dir, ...args, second: secondOpinion, planner })); }
    catch (e) { advice.delete(ctx.key); toast(String(e)); }
    reopenDrawer();
  };
  return wrap;
}

/** The lead of a team job: its agent, model and effort (the job's own fields), shown inside EKİP. */
interface LeadCtx { value: Pick3; save: (p: Pick3) => void }

function teamSection(it: Item, editable: boolean, saveRoles?: (roles: Role[]) => void, suggest?: SuggestCtx, lead?: LeadCtx) {
  const roles: Role[] = (it.team?.roles ?? []).map((r) => ({ ...r }));
  const sec = el('section', 'pick team');
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', t('team.cap')));
  h.append(el('span', 'muted small', roles.length
    ? t('team.leads', { agent: AGENT_NAME[it.agentEffective] })
    : t('team.none')));
  sec.append(h);
  if (lead) {
    // what will run, in one line: the guarantee the user asked for
    const v = lead.value;
    const leadName = pickLine(v.agent, v.model ?? defaultModel(v.agent)?.id ?? null, v.effort ?? defaultEffort);
    const sum = el('div', `team-sum ${roles.length ? 'ok' : 'warn'}`);
    sum.append(roles.length
      ? el('span', '', tp('team.summaryOk', roles.length, { lead: leadName }))
      : el('span', '', t('team.summaryNone')));
    sec.append(sum);
  }
  if (editable && suggest) sec.append(suggestBlock(suggest));
  if (lead) {
    const x: Pick3 = { ...lead.value };
    const row = editRow(x, t('team.lead'), null, () => lead.save(x));
    row.classList.add('lead-row');
    row.title = t('team.leadTip');
    if (!editable) row.querySelectorAll<HTMLSelectElement | HTMLButtonElement>('select, button').forEach((n) => (n.disabled = true));
    sec.append(row);
  }
  const save = (next: Role[]) => saveRoles ? saveRoles(next) : savePatch(it, { team: next.length ? { roles: next } : null });

  const list = el('div', 'role-list');
  roles.forEach((r, i) => {
    const row = el('div', `role ${r.agent}`);
    const name = el('input', 'role-name'); name.value = r.name; name.placeholder = t('team.roleName'); name.maxLength = 40;
    name.title = t('team.roleNameTip');
    name.onchange = () => { const v = name.value.trim(); if (v && v !== r.name) { roles[i] = { ...r, name: v }; void save(roles); } else name.value = r.name; };
    name.onkeydown = (e) => { if (e.key === 'Enter') name.blur(); };
    const agents = agentSeg(r.agent, (a) => { roles[i] = { ...r, agent: a, model: null, effort: null }; void save(roles); }, true);
    const list2 = models?.[r.agent] ?? [];
    const model = modelSelect(r.agent, r.model, (m) => {
      const info = list2.find((x) => x.id === m);
      roles[i] = { ...r, model: m, effort: r.effort && info?.efforts.includes(r.effort) ? r.effort : null }; void save(roles);
    });
    const effort = effortSelect(modelEfforts(r.agent, r.model), r.effort, (e) => { roles[i] = { ...r, effort: e }; void save(roles); }, r.agent);
    const x = el('button', 'icon-btn', '✕'); x.title = t('team.removeRole');
    x.onclick = () => { roles.splice(i, 1); void save(roles); };
    row.append(name, agents, model, effort, x);
    if (!editable) row.querySelectorAll<HTMLInputElement | HTMLSelectElement | HTMLButtonElement>('input, select, button').forEach((n) => (n.disabled = true));
    list.append(row);
  });
  if (roles.length) sec.append(list);

  if (editable) {
    const bar = el('div', 'opts');
    const add = el('button', '', t('team.addRole'));
    add.onclick = () => {
      // Mixing agents is the point: a new teammate is the other agent by default.
      const other: Agent = otherAgent(it.agentEffective);
      let n = roles.length + 1; while (roles.some((r) => r.name === t('team.defaultRole', { n }))) n++;
      void save([...roles, { name: t('team.defaultRole', { n }), agent: other, model: null, effort: null }]);
    };
    bar.append(add);
    if (roles.length) {
      const keep = el('button', '', t('team.saveTemplate'));
      keep.onclick = () => showSaveTemplate(roles);
      bar.append(keep);
    }
    sec.append(bar);
    // saved templates: click puts that team on this job
    const tpl = el('div', 'tpl-list');
    const fill = () => {
      tpl.replaceChildren();
      if (!templates?.length) return;
      tpl.append(el('span', 'muted small', t('team.templates')));
      for (const tm of templates) {
        const chip = el('span', 'tpl');
        const use = el('button', 'tpl-use', tm.name);
        use.title = tm.roles.map((r) => `${r.name} · ${AGENT_NAME[r.agent] ?? r.agent}${r.model ? ' · ' + r.model : ''}`).join('\n');
        use.onclick = () => void save(tm.roles.map((r) => ({ ...r })));
        const del = el('button', 'tpl-del', '✕'); del.title = t('team.deleteTemplate', { name: tm.name });
        del.onclick = async () => {
          try { templates = await invoke<Template[]>('delete_team_template', { dir, name: tm.name }); } catch (e) { toast(String(e)); return; }
          fill();
        };
        chip.append(use, del); tpl.append(chip);
      }
    };
    fill();
    sec.append(tpl);
    if (templates === null) void invoke<Template[]>('team_templates', { dir }).then((t) => { templates = t; fill(); }).catch(() => {});
  }
  return sec;
}

function showSaveTemplate(roles: Role[]) {
  const input = el('input', 'dlg-input'); input.placeholder = t('team.templateName'); input.maxLength = 40;
  const ok = el('button', 'primary', t('common.save'));
  ok.onclick = async () => {
    const name = input.value.trim();
    if (!name) { input.focus(); return; }
    try { templates = await invoke<Template[]>('save_team_template', { dir, name, roles }); } catch (e) { toast(String(e)); return; }
    closeDialog(); toast(t('team.templateSaved', { name })); reopenDrawer();
  };
  input.onkeydown = (e) => { if (e.key === 'Enter') ok.click(); };
  openDialog(t('team.saveTemplateTitle'), t('team.saveTemplateSub'), [input], [ok]);
  input.focus();
}

/** EKLER section: the job's attachments with remove buttons, "Ek ekle…" and a drop hint. */
function attachmentSection(it: Item, editable: boolean) {
  const sec = el('section', 'pick attachments');
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', t('att.cap')));
  h.append(el('span', 'muted small', editable ? t('att.hint') : t('att.hintLocked')));
  const list = el('div', 'att-list');
  for (const name of it.attachments) {
    const row = el('div', 'att');
    const ext = name.includes('.') ? (name.split('.').pop() ?? '').slice(0, 4).toUpperCase() : t('att.fileExt');
    row.append(el('span', 'att-ext', ext), el('span', 'att-name ellipsis', name));
    if (editable) {
      const x = el('button', 'icon-btn', '✕'); x.title = t('att.remove');
      x.onclick = async () => {
        try { await invoke('remove_attachment', { dir, id: it.id, name }); } catch (e) { toast(String(e)); return; }
        lastRowsKey = ''; await refresh(); reopenDrawer();
      };
      row.append(x);
    }
    list.append(row);
  }
  sec.append(h);
  if (it.attachments.length) sec.append(list);
  else if (!editable) sec.append(el('p', 'muted small', t('att.none')));
  if (editable) {
    sec.append(dropZone(t('att.dropHint'), async () => {
      const picked = await open({ multiple: true, title: t('att.pickTitle', { title: it.title }) });
      await attachPaths(it, Array.isArray(picked) ? picked : picked ? [picked] : []);
    }));
  }
  return sec;
}

// ---------------------------------------------------------------- version snapshots
interface Snap { commit: string; parent: string; jobId: string; kind: string; at: string; title: string; files: number }
interface Change { status: string; path: string }
const SNAP_LABEL: Record<string, string> = {
  get before() { return t('snap.kind.before'); }, get after() { return t('snap.kind.after'); }, get 'before-restore'() { return t('snap.kind.beforeRestore'); },
};

function snapshotSection(it: Item) {
  const sec = el('section', 'pick snaps');
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', t('snap.cap')), el('span', 'muted small', t('snap.hint')));
  const list = el('div', 'att-list');
  sec.append(h, list);
  invoke<Snap[]>('job_snapshots', { dir, id: it.id }).then((snaps) => {
    if (drawerId !== it.id) return;
    if (!snaps.length) { list.append(el('p', 'muted small', t('snap.none'))); return; }
    for (const s of snaps) {
      const row = el('div', 'snap');
      const line = el('div', 'snap-line');
      const when = el('span', 'muted small', s.at.slice(11, 16)); when.title = s.at;
      line.append(el('strong', 'snap-kind', SNAP_LABEL[s.kind] ?? s.kind), when, el('span', 'muted small grow', tp('snap.filesChanged', s.files)));
      const changed = el('div', 'snap-changes'); changed.hidden = true;
      const show = el('button', 'link-btn', t('snap.changes'));
      show.onclick = () => {
        changed.hidden = !changed.hidden;
        if (changed.hidden || changed.childElementCount) return;
        changed.append(el('span', 'muted small', t('common.reading')));
        invoke<Change[]>('snapshot_changes', { dir, id: it.id, from: s.parent, to: s.commit }).then((cs) => {
          changed.replaceChildren();
          if (!cs.length) changed.append(el('span', 'muted small', t('snap.noChange')));
          for (const c of cs) {
            const r = el('div', 'snap-file');
            r.append(el('span', `snap-st ${c.status === 'A' ? 'ok' : c.status === 'D' ? 'bad' : 'acc'}`, c.status), el('code', 'ellipsis', c.path));
            changed.append(r);
          }
        }).catch((e) => { changed.replaceChildren(el('span', 'muted small', String(e))); });
      };
      const out = el('button', 'link-btn', t('snap.export'));
      out.onclick = () => {
        out.disabled = true;
        invoke<string>('export_snapshot', { dir, id: it.id, commit: s.commit }).then((p) => toast(t('snap.exported', { path: p }))).catch((e) => toast(String(e))).finally(() => (out.disabled = false));
      };
      const back = el('button', 'link-btn', t('snap.restore'));
      if (it.state === 'running') { back.disabled = true; back.title = t('snap.restoreBusy'); }
      back.onclick = () => {
        const ok = el('button', 'primary', t('snap.restore'));
        ok.onclick = async () => {
          try { await invoke('restore_snapshot', { dir, id: it.id, commit: s.commit }); } catch (e) { closeDialog(); toast(String(e)); return; }
          closeDialog(); toast(t('snap.restored')); reopenDrawer();
        };
        openDialog(t('snap.restore'), t('snap.restoreBody', { kind: SNAP_LABEL[s.kind] ?? s.kind, at: s.at.slice(0, 16), prev: SNAP_LABEL['before-restore'] }), [], [ok]);
      };
      const acts = el('div', 'snap-acts'); acts.append(show, out, back);
      row.append(line, acts, changed); list.append(row);
    }
  }).catch((e) => { if (drawerId === it.id) list.append(el('p', 'muted small', String(e))); });
  return sec;
}

// ---------------------------------------------------------------- run summary
interface Tokens { input: number; cached: number; output: number }
interface Reading { percent: number; resets_at: number | null }
interface Window2 { first: Reading | null; last: Reading | null }
interface RunStats {
  role: string | null; agent: Agent; model: string | null; started: string | null; ended: string | null; secs: number;
  tokens: Tokens; cost_usd: number | null; five_hour: Window2; week: Window2; images: number; last_text: string; ok: boolean;
}
interface AgentTotals { agent: Agent; runs: number; secs: number; tokens: Tokens; cost_usd: number | null; five_hour: Window2; week: Window2; images: number }
interface JobReport { id: string; title: string; wall_secs: number | null; idle_secs: number; work_secs: number; peak_parallel: number; runs: RunStats[]; totals: AgentTotals[]; orchestra?: OrchSummary | null }

function dur(secs: number): string {
  const h = Math.floor(secs / 3600), m = Math.floor((secs % 3600) / 60);
  return h ? t('time.hm', { h, m }) : m ? t('time.m', { m }) : t('time.s', { s: secs });
}
function tok(n: number): string {
  return n >= 1e6 ? t('unit.million', { n: (n / 1e6).toLocaleString(locale(), { maximumFractionDigits: 1 }) }) : n >= 1000 ? t('unit.thousand', { n: Math.round(n / 1000) }) : String(n);
}
const tokTotal = (t: Tokens) => t.input + t.cached + t.output;
/** Percentage points a quota window moved; null when it reset in between or was not seen. */
function moved(w: Window2): number | null {
  if (!w.first || !w.last) return null;
  if (w.first.resets_at !== w.last.resets_at && w.last.percent < w.first.percent) return null;
  return Math.max(0, Math.round(w.last.percent - w.first.percent));
}

/** ÖZET section: how long the job took, what each agent used, and a timeline of the runs. */
function reportSection(it: Item) {
  const sec = el('section', 'pick report');
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', t('report.cap')), el('span', 'muted small', t('report.reading')));
  sec.append(h);
  invoke<JobReport>('job_report', { dir, id: it.id }).then((r) => {
    if (drawerId !== it.id) return;
    h.lastElementChild!.textContent = t('report.hint');
    const tiles = el('div', 'tiles');
    const tile = (label: string, value: string, sub?: string) => {
      const t = el('div', 'tile'); t.append(el('span', 'cap', label), el('strong', '', value)); if (sub) t.append(el('span', 'muted small', sub)); tiles.append(t);
    };
    const total = r.totals.reduce((s, t) => s + tokTotal(t.tokens), 0);
    const t0 = r.runs.find((x) => x.started)?.started;
    const span = t0 && it.ended ? `${hhmm(new Date(t0))} → ${it.ended.slice(11, 16)}` : undefined;
    tile(t('report.total'), r.wall_secs !== null ? dur(r.wall_secs) : '—',
      r.idle_secs >= 120 && r.wall_secs !== null ? t('report.workAndIdle', { work: dur(r.wall_secs - r.idle_secs), idle: dur(r.idle_secs) }) : span);
    tile(t('report.agentWork'), dur(r.work_secs), r.wall_secs ? t('report.timesWall', { x: (r.work_secs / Math.max(1, r.wall_secs)).toLocaleString(locale(), { maximumFractionDigits: 1 }) }) : undefined);
    tile(t('report.parallel'), r.peak_parallel > 1 ? tp('report.nAgents', r.peak_parallel) : t('report.oneAgent'), t('report.peak'));
    tile(t('report.tokens'), tok(total), t('report.incCache'));
    sec.append(tiles);
    if (r.orchestra) sec.append(orchReport(r.orchestra, orchOf(it.orchestra).mode === 'swarm'));

    for (const tt of r.totals) {
      const row = el('div', `agent-sum ${tt.agent}`);
      const head = el('div', 'agent-sum-head'); head.append(el('i', `dot ${tt.agent}`), el('strong', '', AGENT_NAME[tt.agent]), el('span', 'muted small', tp('report.runsDur', tt.runs, { dur: dur(tt.secs) })));
      const parts: string[] = [t('report.tokenLine', { total: tok(tokTotal(tt.tokens)), fresh: tok(tt.tokens.input), cached: tok(tt.tokens.cached), output: tok(tt.tokens.output) })];
      const five = moved(tt.five_hour), week = moved(tt.week);
      if (five !== null) parts.push(t('report.fiveMoved', { n: five, a: pctText(Math.round(tt.five_hour.first!.percent)), b: pctText(Math.round(tt.five_hour.last!.percent)) }));
      else if (tt.five_hour.first) parts.push(t('report.fiveReset'));
      if (week !== null) parts.push(t('report.weekMoved', { n: week }));
      if (tt.images) parts.push(tp('report.imagesMade', tt.images));
      if (tt.cost_usd !== null) parts.push(t('report.cost', { cost: `$${tt.cost_usd.toFixed(2)}` }));
      const ul = el('ul', 'agent-sum-list'); for (const p of parts) ul.append(el('li', '', p));
      row.append(head, ul); sec.append(row);
    }

    // timeline: one bar per run on the job's clock
    const runs = r.runs.filter((x) => x.started && x.ended);
    if (runs.length) {
      const t0 = Math.min(...runs.map((x) => Date.parse(x.started!))), t1 = Math.max(...runs.map((x) => Date.parse(x.ended!)));
      const span = Math.max(1, t1 - t0);
      const tl = el('div', 'timeline');
      for (const x of runs) {
        const line = el('div', 'tl-row');
        const name = el('span', 'tl-name ellipsis', x.role ?? t('team.lead')); name.title = x.role ?? t('report.leadTip');
        const track = el('div', 'tl-track');
        const bar = el('i', `tl-bar ${x.agent}${x.ok && !x.last_text.startsWith('❌') ? '' : ' fail'}`);
        bar.style.left = `${((Date.parse(x.started!) - t0) / span) * 100}%`;
        bar.style.width = `${Math.max(0.8, ((Date.parse(x.ended!) - Date.parse(x.started!)) / span) * 100)}%`;
        bar.title = `${x.role ?? t('team.lead')} · ${AGENT_NAME[x.agent]}${x.model ? ' · ' + x.model : ''}\n${t('report.barTip', { start: hhmm(new Date(x.started!)), end: hhmm(new Date(x.ended!)), dur: dur(x.secs), tokens: tok(tokTotal(x.tokens)) })}${x.images ? ` · ${tp('report.imagesCount', x.images)}` : ''}\n\n${x.last_text}`;
        track.append(bar);
        line.append(name, track, el('span', 'tl-dur', dur(x.secs)));
        tl.append(line);
      }
      const axis = el('div', 'tl-axis'); axis.append(el('span', '', hhmm(new Date(t0))), el('span', '', hhmm(new Date(t1))));
      sec.append(el('span', 'cap tl-cap', t('report.timeline')), tl, axis);
    }
  }).catch((e) => { h.lastElementChild!.textContent = t('report.unreadable', { err: String(e) }); });
  return sec;
}

// ---------------------------------------------------------------- orchestrator
type Tier = 'strong' | 'balanced' | 'fast';
interface OrchPick { agent: Agent; model: string | null; effort: string | null }
interface OrchWorker extends OrchPick { count: number; capability: CapKey | null }
interface OrchConfig { mode: 'orchestra' | 'swarm'; lead: 'auto' | OrchPick; workers: 'auto' | OrchWorker[]; approvePlan: boolean; isolation: 'auto' | 'shared'; test: string | null }
/** The most copies of a swarm's model the window offers; 0 = the lead decides by the size of the job. */
const MAX_COPIES = 12;
/** The ⓘ text for the limit: short, plain lines. */
function parallelInfo(): HTMLElement {
  const box = el('div', 'parallel-info');
  const ul = el('ul', '');
  for (const k of ['orch.par.1', 'orch.par.2', 'orch.par.3', 'orch.par.4', 'orch.par.5'] as MessageKey[]) ul.append(el('li', '', t(k)));
  box.append(el('strong', '', t('orch.par.title')), ul);
  return box;
}
const WORK_KEYS: CapKey[] = ['architecture', 'frontend', 'backend', 'testing', 'review', 'images', 'audioVideo', 'research', 'docs'];
const isOrch = (it: Item) => it.agent === 'orchestrator';
const newOrch = (mode: OrchConfig['mode'] = 'orchestra', lead: OrchConfig['lead'] = 'auto'): OrchConfig =>
  ({ mode, lead, workers: mode === 'swarm' ? [newSwarmWorker()] : 'auto', approvePlan: false, isolation: 'auto', test: null });
/** A swarm is one model in several copies. */
const newSwarmWorker = (): OrchWorker => ({ agent: firstUsable(), model: null, effort: null, count: 0, capability: null });
const firstUsable = (): Agent => AGENTS.find((a) => capUsable(settings, a)) ?? 'claude';

/** The block as the Rust side writes it (model/effort may be missing) made into a complete config. */
function orchOf(raw: unknown): OrchConfig {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const r = (raw && typeof raw === 'object' ? raw : {}) as Record<string, any>;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const pick = (v: any): OrchPick => ({ agent: AGENTS.includes(v?.agent) ? v.agent : 'claude', model: v?.model ?? null, effort: v?.effort ?? null });
  // a block from before 0.8 has no mode: copies of one model were a swarm
  const only = Array.isArray(r.workers) && r.workers.length === 1 ? r.workers[0] : null;
  const mode = r.mode === 'swarm' || (r.mode !== 'orchestra' && only && Number(only.count) > 1 && !only.capability) ? 'swarm' : 'orchestra';
  return {
    mode,
    lead: r.lead && typeof r.lead === 'object' ? pick(r.lead) : 'auto',
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    workers: Array.isArray(r.workers) && r.workers.length ? r.workers.map((w: any) => ({ ...pick(w), count: Math.max(0, Number(w.count ?? 1) || 0), capability: w.capability ?? null })) : 'auto',
    approvePlan: !!r.approvePlan,
    isolation: r.isolation === 'shared' ? 'shared' : 'auto',
    test: typeof r.test === 'string' && r.test.trim() ? r.test : null,
  };
}

interface PreviewPick { agent: Agent; model?: string | null; effort?: string | null }
interface PreviewEntry { pick: PreviewPick; tier: Tier; usable: boolean; instead: PreviewPick | null }
interface PreviewRoute { capability: CapKey; pick: PreviewPick; tier: Tier; substitutedFrom: PreviewPick | null; byLead: boolean }
interface OrchPreview { lead: PreviewEntry | null; workers: PreviewEntry[]; routes: PreviewRoute[] }
const previewCache = new Map<string, { at: number; p: Promise<OrchPreview | null> }>();
/** What would run for this pool (no agent is called); answers are reused for 20 seconds. */
function orchPreview(cfg: OrchConfig): Promise<OrchPreview | null> {
  const key = JSON.stringify([cfg.lead, cfg.workers]);
  const hit = previewCache.get(key);
  if (hit && Date.now() - hit.at < 20000) return hit.p;
  const p = invoke<OrchPreview>('orchestra_preview', { dir, orchestra: cfg }).catch(() => null);
  previewCache.set(key, { at: Date.now(), p });
  return p;
}
/** "Codex · Terra · High" with family words completed ("terra" -> the newest Terra). */
function pickName(p: PreviewPick): string {
  const effort = p.effort && !noEffort(p.agent, modelEfforts(p.agent, p.model ?? null)) ? EFFORT_NAME[p.effort] ?? p.effort : '';
  return [AGENT_NAME[p.agent], capModelName(p.agent, p.model ?? null), effort].filter(Boolean).join(' · ');
}

/** The settings of an orchestration or a swarm in the new-job panel and in a job's panel. `persist` saves the config after a change. */
function orchEditor(cfg: OrchConfig, editable: boolean, persist: () => void): HTMLElement {
  const host = el('div', 'orch-editor');
  let paints: ((p: OrchPreview) => void)[] = [];
  let advanced = cfg.approvePlan || cfg.isolation !== 'auto' || !!cfg.test;
  const commit = () => { persist(); draw(); };
  const fixEffort = (x: OrchPick) => { if (x.effort && !modelEfforts(x.agent, x.model).includes(x.effort)) x.effort = null; };

  /** One pick (agent, model, effort) with its tier and "instead" line. */
  const pickRow = (x: OrchPick, extra: HTMLElement[], remove: (() => void) | null) => {
    const row = el('div', `orch-row ${x.agent}`);
    const line = el('div', 'orch-line');
    line.append(
      agentSeg(x.agent, (a) => { x.agent = a; x.model = null; fixEffort(x); commit(); }, true),
      modelSelect(x.agent, x.model, (m) => { x.model = m; fixEffort(x); commit(); }),
      effortSelect(modelEfforts(x.agent, x.model), x.effort, (e) => { x.effort = e; persist(); }, x.agent),
      ...extra,
    );
    if (remove) { const del = el('button', 'icon-btn', '✕'); del.title = t('orch.removeWorker'); del.onclick = remove; line.append(del); }
    const meta = el('div', 'orch-meta small muted');
    row.append(line, meta);
    const paint = (e: PreviewEntry | null | undefined) => {
      meta.replaceChildren();
      row.classList.toggle('faded', !!e && !e.usable);
      if (!e) return;
      meta.append(el('span', `tier ${e.tier}`, t(`orch.tier.${e.tier}` as MessageKey)));
      if (!e.usable) meta.append(el('span', 'instead', e.instead ? t('orch.instead', { who: pickName(e.instead) }) : t('orch.noInstead')));
    };
    return { row, paint };
  };

  const leadBlock = () => {
    const lead = cfg.lead === 'auto' ? null : cfg.lead;
    const sec = optionRow(t('orch.lead'), t('orch.leadHint'), (o) => {
      o.append(opt(t('orch.autoCaps'), !lead, null, () => { if (lead) { cfg.lead = 'auto'; commit(); } }, t('orch.autoLeadTip')));
      o.append(opt(t('orch.pickOne'), !!lead, null, () => { if (!lead) { cfg.lead = { agent: firstUsable(), model: null, effort: null }; commit(); } }));
    });
    if (lead) {
      const r = pickRow(lead, [], null);
      sec.append(r.row);
      paints.push((p) => r.paint(p.lead));
    } else {
      const line = el('div', 'orch-meta small muted');
      sec.append(line);
      paints.push((p) => { line.textContent = p.lead ? t('orch.nowLead', { who: pickName(p.lead.instead ?? p.lead.pick) }) : ''; });
    }
    return sec;
  };

  const workersBlock = () => {
    const list = cfg.workers === 'auto' ? null : cfg.workers;
    const sec = optionRow(t('orch.workers'), t('orch.workersHint'), (o) => {
      o.append(opt(t('orch.autoCaps'), !list, null, () => { if (list) { cfg.workers = 'auto'; commit(); } }, t('orch.autoWorkersTip')));
      o.append(opt(t('orch.pickWorkers'), !!list, null, () => { if (!list) { cfg.workers = [{ agent: firstUsable(), model: null, effort: null, count: 1, capability: null }]; commit(); } }));
    });
    if (!list) { sec.append(el('p', 'pick-desc', t('orch.autoWorkersDesc'))); return sec; }
    const rows = el('div', 'orch-rows');
    list.forEach((w, i) => {
      const cap = el('select', 'role-select'); cap.title = t('orch.capTip');
      cap.append(new Option(t('orch.anyWork'), ''));
      for (const k of WORK_KEYS) cap.append(new Option(t(`caps.${k}` as MessageKey), k));
      cap.value = w.capability ?? '';
      cap.onchange = () => { w.capability = (cap.value || null) as CapKey | null; persist(); };
      const r = pickRow(w, [cap], () => { list.splice(i, 1); if (!list.length) cfg.workers = 'auto'; commit(); });
      rows.append(r.row);
      paints.push((p) => r.paint(p.workers[i]));
    });
    const add = el('button', 'btn-sm', t('orch.addWorker'));
    add.onclick = () => { list.push({ agent: firstUsable(), model: null, effort: null, count: 1, capability: null }); commit(); };
    const foot = el('div', 'orch-foot'); foot.append(add);
    sec.append(rows, foot);
    return sec;
  };

  /** A swarm: one model and how many copies of it work at the same time. */
  const swarmBlock = () => {
    if (cfg.workers === 'auto') cfg.workers = [newSwarmWorker()];
    const w = cfg.workers[0];
    const sec = el('section', 'pick');
    const h = el('div', 'pick-head'); h.append(el('span', 'cap', t('swarm.model')), el('span', 'muted small', t('swarm.modelHint')));
    const r = pickRow(w, [], null);
    paints.push((p) => r.paint(p.workers[0]));
    sec.append(h, r.row);
    const copies = optionRow(t('swarm.copies'), w.count ? tp('orch.poolTotal', w.count) : t('swarm.autoHint'), (o) => {
      o.append(opt(t('swarm.auto'), !w.count, null, () => { if (w.count) { w.count = 0; commit(); } }));
      o.append(opt(t('swarm.pick'), !!w.count, null, () => { if (!w.count) { w.count = 3; commit(); } }));
      if (!w.count) return;
      const stepper = el('div', 'stepper');
      const dec = el('button', '', '−'); dec.title = t('orch.fewer'); dec.disabled = w.count <= 1;
      const inc = el('button', '', '+'); inc.title = t('orch.more'); inc.disabled = w.count >= MAX_COPIES;
      const num = el('span', 'count', `×${w.count}`); num.title = t('orch.countTip');
      dec.onclick = () => { w.count -= 1; commit(); };
      inc.onclick = () => { w.count += 1; commit(); };
      stepper.append(dec, num, inc);
      o.append(stepper, infoTip(parallelInfo()));
    });
    if (w.count > 6) copies.append(el('div', 'muted small parallel-warn', t('orch.par.warn')));
    const box = el('div', 'orch-options'); box.append(sec, copies);
    return box;
  };

  const optionsBlock = () => {
    const box = el('details', 'orch-advanced'); box.open = advanced;
    box.ontoggle = () => { advanced = box.open; };
    const sec = el('div', 'orch-options');
    box.append(el('summary', '', t('orch.advanced')), sec);
    const ap = el('div', 'orch-opt');
    const text = el('div', 'set-text'); text.append(el('div', 'set-label', t('orch.approve')), el('div', 'set-desc', t('orch.approveHint')));
    ap.append(text, toggle(cfg.approvePlan, t('orch.approve'), (v) => { cfg.approvePlan = v; commit(); }));
    sec.append(ap);
    sec.append(optionRow(t('orch.isolation'), t('orch.isolationHint'), (o) => {
      o.append(opt(t('orch.iso.auto'), cfg.isolation === 'auto', null, () => { cfg.isolation = 'auto'; commit(); }, t('orch.iso.autoTip')));
      o.append(opt(t('orch.iso.shared'), cfg.isolation === 'shared', null, () => { cfg.isolation = 'shared'; commit(); }, t('orch.iso.sharedTip')));
    }));
    sec.append(optionRow(t('orch.test'), t('orch.testHint'), (o) => {
      const input = el('input', 'dlg-input orch-test'); input.placeholder = t('orch.testPh'); input.value = cfg.test ?? ''; input.maxLength = 300;
      input.onchange = () => { cfg.test = input.value.trim() || null; persist(); };
      o.append(input);
    }));
    return box;
  };

  function draw() {
    paints = [];
    host.replaceChildren(...(cfg.mode === 'swarm' ? [leadBlock(), swarmBlock()] : [leadBlock(), workersBlock(), optionsBlock()]));
    if (!editable) host.querySelectorAll<HTMLButtonElement | HTMLSelectElement | HTMLInputElement>('button, select, input').forEach((n) => (n.disabled = true));
    void orchPreview(cfg).then((p) => { if (p) paints.forEach((f) => f(p)); });
  }
  draw();
  return host;
}

// ---- state of a running job
type TaskStatusName = 'pending' | 'running' | 'done' | 'failed' | 'skipped';
type PhaseName = 'planning' | 'awaitingApproval' | 'running' | 'verifying' | 'done' | 'failed' | 'stopped' | 'rejected';
interface OrchTask {
  id: string; title: string; capability: CapKey | null; dependsOn: string[]; files: string[]; size: 's' | 'm' | 'l';
  kind: 'plan' | 'retry' | 'repair' | 'conflict'; status: TaskStatusName; wave: number; agent: string | null; model: string | null; effort: string | null;
  substitutedFrom: PreviewPick | null; reason: string | null; started: string | null; finished: string | null; branch: string | null;
  merged: boolean; summary: string; attempts: number; prompt: string;
}
interface OrchPlanTask { id: string; title: string; prompt: string; capability: CapKey; dependsOn: string[]; files: string[]; size: 's' | 'm' | 'l' }
interface OrchPlan { tasks: OrchPlanTask[]; test?: string | null }
interface OrchState {
  jobId: string; title: string; phase: PhaseName; lead: PreviewPick | null; isolation: string; branch: string | null; plan: OrchPlan | null;
  tasks: OrchTask[]; repairRounds: number; review: { round: number; reviewer: PreviewPick | null; ok: boolean; issues: string[]; skipped?: boolean } | null;
  test: { command: string; ok: boolean; round: number; output: string } | null; summary: string; error: string | null; note: string | null;
}
const PHASE_LIVE: PhaseName[] = ['planning', 'running', 'verifying'];
const PHASE_BADGE: Record<PhaseName, string> = { planning: 'run', awaitingApproval: 'warn', running: 'run', verifying: 'run', done: 'ok', failed: 'bad', stopped: 'idle', rejected: 'bad' };
/** Tasks whose summary is open; it survives the section's redraws. */
const orchOpen = new Set<string>();
const parseLocal = (s: string | null) => (s ? new Date(s.replace(' ', 'T')) : null);
const phaseText = (p: PhaseName) => t(`orch.phase.${p}` as MessageKey);

function copyButton(value: string): HTMLButtonElement {
  const b = el('button', 'btn-sm', t('orch.copy')); b.title = t('orch.copyTip');
  b.onclick = () => { void navigator.clipboard.writeText(value).then(() => toast(t('orch.copied', { v: value })), () => toast(t('orch.copyFailed'))); };
  return b;
}

function taskCard(tk: OrchTask): HTMLElement {
  const card = el('div', `otask ${tk.status}${tk.agent ? ' ' + tk.agent : ''}${orchOpen.has(tk.id) ? ' open' : ''}`);
  const top = el('div', 'otask-top');
  const sdot = el('i', `sdot ${tk.status}`); sdot.title = t(`orch.status.${tk.status}` as MessageKey);
  const title = el('span', 'otask-title ellipsis', tk.title); title.title = tk.title;
  top.append(sdot, title);
  if (tk.kind !== 'plan') top.append(el('span', 'tag', t(`orch.kind.${tk.kind}` as MessageKey)));
  if (tk.capability) top.append(el('span', 'tag soft', t(`caps.${tk.capability}` as MessageKey)));
  const who = el('span', `chip ${tk.agent ?? ''}`);
  if (tk.agent) {
    const a = tk.agent as Agent;
    who.append(el('i', `dot ${a}`), el('span', '', pickName({ agent: a, model: tk.model, effort: tk.effort }).replace(`${AGENT_NAME[a]} · `, '')));
    who.title = pickName({ agent: a, model: tk.model, effort: tk.effort });
  } else { who.className = 'muted small'; who.textContent = t('orch.notAssigned'); }
  top.append(who);
  const s = parseLocal(tk.started), e = parseLocal(tk.finished);
  if (s && !Number.isNaN(s.getTime())) top.append(el('span', 'otask-dur muted small', dur(Math.max(0, Math.round(((e ?? new Date()).getTime() - s.getTime()) / 1000)))));
  if (tk.attempts > 1) top.append(el('span', 'muted small', t('orch.tries', { n: tk.attempts })));
  if (tk.merged) { const m = el('span', 'merged', '✓'); m.title = t('orch.mergedTip'); top.append(m); }
  card.append(top);
  if (tk.substitutedFrom) {
    const n = el('div', 'otask-note small muted', `↪ ${t('orch.insteadOf', { who: pickName(tk.substitutedFrom) })}${tk.reason ? ` · ${tk.reason}` : ''}`);
    card.append(n);
  }
  const detail = el('div', 'otask-detail small');
  detail.append(el('p', '', tk.summary || t('orch.noSummary')));
  if (tk.files.length) detail.append(el('p', 'muted', `${t('orch.files')}: ${tk.files.join(', ')}`));
  if (tk.branch) detail.append(el('code', 'path', tk.branch));
  card.append(detail);
  top.classList.add('clickable');
  top.onclick = () => { if (orchOpen.has(tk.id)) orchOpen.delete(tk.id); else orchOpen.add(tk.id); card.classList.toggle('open'); };
  return card;
}

function paintOrchRun(sec: HTMLElement, it: Item, st: OrchState | null) {
  sec.replaceChildren();
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', t(orchOf(it.orchestra).mode === 'swarm' ? 'mode.swarm' : 'orch.run.cap')));
  if (st) { const b = el('span', `badge ${PHASE_BADGE[st.phase]}`); b.append(el('span', '', phaseText(st.phase))); h.append(b); }
  sec.append(h);
  sec.dataset.live = st && PHASE_LIVE.includes(st.phase) ? '1' : '';
  if (!st) { sec.append(el('p', 'pick-desc', t('orch.noState'))); return; }
  const unfinished = st.tasks.filter((x) => x.status === 'pending' || x.status === 'running');
  const waves = st.tasks.reduce((n, x) => Math.max(n, x.wave + 1), 0);
  const cur = unfinished.length ? Math.min(...unfinished.map((x) => x.wave)) + 1 : waves;
  const desc: Partial<Record<PhaseName, string>> = {
    planning: t('orch.desc.planning', { who: st.lead ? pickName(st.lead) : '…' }),
    awaitingApproval: t('orch.desc.awaiting'),
    running: waves ? t('orch.desc.running', { wave: cur, waves, done: st.tasks.filter((x) => x.status === 'done').length, total: st.tasks.length }) : t('orch.desc.planning', { who: st.lead ? pickName(st.lead) : '…' }),
    verifying: t('orch.desc.verifying'),
  };
  if (desc[st.phase]) sec.append(el('p', 'pick-desc', desc[st.phase]));
  if (st.phase === 'awaitingApproval' && st.plan) {
    const go = el('button', 'primary', t('orch.planReady')); go.title = t('orch.planReadyTip');
    go.onclick = () => showPlan(it, st);
    sec.append(go);
  }
  const facts = el('div', 'orch-facts');
  const fact = (label: string, value: Node | string) => { const f = el('div', 'field'); f.append(el('span', '', label), typeof value === 'string' ? el('code', '', value) : value); facts.append(f); };
  if (st.lead) fact(t('orch.lead'), pickName(st.lead));
  fact(t('orch.isolation'), t(st.isolation === 'git' ? 'orch.how.git' : 'orch.how.shared'));
  if (st.branch) { const w = el('span', 'branch-line'); w.append(el('code', '', st.branch), copyButton(st.branch)); fact(t('orch.branch'), w); }
  sec.append(facts);

  const byWave = new Map<number, OrchTask[]>();
  for (const tk of st.tasks) byWave.set(tk.wave, [...(byWave.get(tk.wave) ?? []), tk]);
  for (const [w, list] of [...byWave.entries()].sort((a, b) => a[0] - b[0])) {
    const wh = el('div', 'wave-head');
    wh.append(el('strong', '', t('orch.wave', { n: w + 1 })), el('span', 'muted small', t('orch.waveCount', { done: list.filter((x) => x.status === 'done').length, total: list.length })));
    sec.append(wh);
    const cards = el('div', 'otasks');
    for (const tk of list) cards.append(taskCard(tk));
    sec.append(cards);
  }

  if (st.test || st.review || st.repairRounds) {
    const v = el('div', 'orch-verify');
    if (st.test) {
      const line = el('div', `vline ${st.test.ok ? 'ok' : 'bad'}`, `${st.test.ok ? '✓' : '✕'} ${t('orch.testLine', { cmd: st.test.command, result: t(st.test.ok ? 'orch.pass' : 'orch.fail') })}`);
      v.append(line);
      if (!st.test.ok && st.test.output) v.append(el('pre', 'orch-out', st.test.output));
    }
    if (st.review) {
      const rv = st.review;
      if (rv.skipped) v.append(el('div', 'vline bad', `– ${t('orch.review.skipped')}`));
      else v.append(el('div', `vline ${rv.ok ? 'ok' : 'bad'}`, `${rv.ok ? '✓' : '✕'} ${t('orch.reviewLine', { who: rv.reviewer ? pickName(rv.reviewer) : '—', result: rv.ok ? t('orch.review.ok') : tp('orch.review.issues', rv.issues.length) })}`));
      if (!rv.ok && rv.issues.length) { const ul = el('ul', 'agent-sum-list'); for (const i of rv.issues) ul.append(el('li', '', i)); v.append(ul); }
    }
    if (st.repairRounds) v.append(el('div', 'vline muted', t('orch.repairs', { n: st.repairRounds })));
    sec.append(v);
  }
  const msg = st.error || st.summary;
  if (msg) {
    const box = el('div', `result ${st.error || st.phase === 'failed' || st.phase === 'rejected' ? 'bad' : 'ok'}`);
    box.append(el('p', '', msg)); sec.append(box);
  }
}

/** The live section of an orchestrator job's panel: loads the state now and again whenever it is polled. */
function orchRunSection(it: Item): HTMLElement {
  const sec = el('section', 'pick orch-run'); sec.dataset.id = it.id;
  void refreshOrchRun(sec, it);
  return sec;
}
async function refreshOrchRun(sec: HTMLElement, it: Item) {
  let st: OrchState | null = null;
  try { st = await invoke<OrchState | null>('orchestra_state', { dir, id: it.id }); } catch (e) { if (!sec.dataset.sig) sec.append(el('p', 'pick-desc', t('orch.readFailed', { err: String(e) }))); return; }
  // running tasks show their time, so a live section is drawn again every 10 s even when nothing else changed
  const sig = JSON.stringify(st) + (st && PHASE_LIVE.includes(st.phase) ? Math.floor(Date.now() / 10000) : '');
  if (sig === sec.dataset.sig) return;
  sec.dataset.sig = sig;
  paintOrchRun(sec, it, st);
}
function pollOrchestra() {
  const sec = document.querySelector<HTMLElement>('.drawer .orch-run');
  if (!sec || $('drawer').hidden) return;
  const it = snap?.items.find((i) => i.id === sec.dataset.id);
  if (it && (sec.dataset.live === '1' || !sec.dataset.sig)) void refreshOrchRun(sec, it);
}

// ---- plan approval
const SIZE_NAME = { s: 'S', m: 'M', l: 'L' } as const;
function showPlan(it: Item, st: OrchState) {
  const plan: OrchPlan = JSON.parse(JSON.stringify(st.plan ?? { tasks: [] }));
  const original = JSON.stringify(plan);
  let routes: PreviewRoute[] = [];
  const body = el('div', 'plan-body');
  const errBox = el('div', 'plan-error', ''); errBox.hidden = true;
  const list = el('div', 'plan-list');
  const reason = el('input', 'dlg-input plan-reason'); reason.placeholder = t('orch.plan.reasonPh'); reason.maxLength = 300;
  const waveOf = (id: string, seen = new Set<string>()): number => {
    const tk = plan.tasks.find((x) => x.id === id);
    if (!tk || seen.has(id)) return 0;
    seen.add(id);
    return tk.dependsOn.length ? 1 + Math.max(...tk.dependsOn.map((d) => waveOf(d, new Set(seen)))) : 0;
  };
  const draw = () => {
    list.replaceChildren();
    for (const tk of plan.tasks) {
      const card = el('div', 'ptask');
      const top = el('div', 'ptask-top');
      top.append(el('code', 'ptask-id', tk.id), el('span', 'tag soft', t(`caps.${tk.capability}` as MessageKey)), el('span', 'tag', SIZE_NAME[tk.size]), el('span', 'muted small', t('orch.wave', { n: waveOf(tk.id) + 1 })));
      const r = routes.find((x) => x.capability === tk.capability);
      if (r) {
        const to = el('span', `chip ${r.pick.agent}`);
        to.append(el('i', `dot ${r.pick.agent}`), el('span', '', `${t('orch.goesTo')} ${pickName(r.pick).replace(`${AGENT_NAME[r.pick.agent]} · `, '')}`));
        to.title = r.byLead ? t('orch.byLead') : r.substitutedFrom ? t('orch.insteadOf', { who: pickName(r.substitutedFrom) }) : pickName(r.pick);
        top.append(to);
      }
      const del = el('button', 'icon-btn', '✕'); del.title = t('orch.plan.remove'); del.disabled = plan.tasks.length <= 1;
      del.onclick = () => { plan.tasks = plan.tasks.filter((x) => x !== tk); plan.tasks.forEach((x) => { x.dependsOn = x.dependsOn.filter((d) => d !== tk.id); }); draw(); };
      top.append(del);
      const title = el('input', 'role-name plan-title'); title.value = tk.title; title.maxLength = 120; title.title = t('orch.plan.titleTip');
      title.oninput = () => { tk.title = title.value; };
      card.append(top, title);
      if (tk.dependsOn.length) card.append(el('div', 'muted small', t('orch.plan.after', { ids: tk.dependsOn.join(', ') })));
      if (tk.files.length) card.append(el('div', 'muted small', `${t('orch.files')}: ${tk.files.join(', ')}`));
      const det = document.createElement('details');
      det.append(el('summary', 'small', t('orch.plan.prompt')));
      const ta = el('textarea', 'prompt-edit'); ta.value = tk.prompt; ta.spellcheck = false;
      ta.oninput = () => { tk.prompt = ta.value; };
      det.append(ta); card.append(det);
      list.append(card);
    }
  };
  draw();
  const test = el('input', 'dlg-input'); test.placeholder = t('orch.testPh'); test.value = plan.test ?? '';
  test.oninput = () => { plan.test = test.value.trim() || null; };
  const testRow = el('div', 'plan-test'); testRow.append(el('span', 'cap', t('orch.plan.test')), test);
  body.append(errBox, list, testRow, el('div', 'muted small plan-reject-label', t('orch.plan.rejectLabel')), reason);

  const fail = (e: unknown) => { errBox.textContent = String(e); errBox.hidden = false; errBox.scrollIntoView({ block: 'nearest' }); };
  const finish = async (msg: string) => { closeDialog(); toast(msg); lastRowsKey = ''; await refresh(); reopenDrawer(); };
  const approve = el('button', 'primary', t('orch.plan.approve'));
  approve.onclick = async () => {
    errBox.hidden = true; approve.disabled = true;
    try { await invoke('orchestra_approve', { dir, id: it.id, plan: JSON.stringify(plan) === original ? null : plan }); await finish(t('orch.plan.approved')); }
    catch (e) { fail(e); approve.disabled = false; }
  };
  const reject = el('button', '', t('orch.plan.reject'));
  reject.onclick = async () => {
    errBox.hidden = true;
    try { await invoke('orchestra_reject', { dir, id: it.id, reason: reason.value.trim() || null }); await finish(t('orch.plan.rejected')); }
    catch (e) { fail(e); }
  };
  const box = openDialog(t('orch.plan.title'), t('orch.plan.sub', { n: plan.tasks.length, title: it.title }), [body], [reject, approve]);
  box.classList.add('wide');
  void orchPreview(orchOf(it.orchestra)).then((p) => { if (p && !$('dialog').hidden) { routes = p.routes; draw(); } });
}

/** The row's "Plan ready — review" button: opens the approval view. */
async function openPlanFor(it: Item) {
  try {
    const st = await invoke<OrchState | null>('orchestra_state', { dir, id: it.id });
    if (st?.plan) showPlan(it, st); else toast(t('orch.noState'));
  } catch (e) { toast(String(e)); }
}

/** A report line for a finished orchestrator job. */
interface OrchSummary { tasks: number; done: number; failed: number; merged: number; waves: number; repair_rounds: number; branch: string | null; tests_ok: boolean | null; review_ok: boolean | null; agents: Agent[] }
function orchReport(o: OrchSummary, swarm: boolean): HTMLElement {
  const row = el('div', 'agent-sum orch');
  const head = el('div', 'agent-sum-head'); head.append(el('i', 'dot orch'), el('strong', '', t(swarm ? 'mode.swarm' : 'orch.name')));
  const ul = el('ul', 'agent-sum-list');
  const parts = [t('orch.report.tasks', { done: o.done, tasks: o.tasks, waves: o.waves, merged: o.merged })];
  if (o.failed) parts.push(tp('orch.report.failed', o.failed));
  if (o.repair_rounds) parts.push(t('orch.repairs', { n: o.repair_rounds }));
  if (o.tests_ok !== null) parts.push(t('orch.report.tests', { result: t(o.tests_ok ? 'orch.pass' : 'orch.fail') }));
  if (o.review_ok !== null) parts.push(t('orch.report.review', { result: o.review_ok ? t('orch.review.ok') : t('orch.review.failed') }));
  for (const p of parts) ul.append(el('li', '', p));
  row.append(head, ul);
  if (o.branch) { const b = el('div', 'branch-line'); b.append(el('code', '', o.branch), copyButton(o.branch)); row.append(b); }
  return row;
}

// ---------------------------------------------------------------- dictation, composer
/** 🎤 button. Windows and macOS: puts the cursor in the box and starts the system's dictation (Win+H, Dictation).
 *  Linux: records, transcribes offline with Whisper and types the text at the cursor. */
const IS_WINDOWS = /Windows/i.test(navigator.userAgent);
const IS_MAC = /Mac OS X|Macintosh/i.test(navigator.userAgent);
interface DictationInfo { engine: 'system' | 'whisper'; model: 'base' | 'small'; downloaded: boolean; sizeMb: number }
let dictation: DictationInfo = { engine: 'system', model: 'base', downloaded: false, sizeMb: 0 };
async function loadDictationInfo() {
  try { dictation = await invoke<DictationInfo>('dictation_info', { dir }); } catch { /* keep the system dictation */ }
}
const DICTATION_MAX_SECONDS = 300;

/** Types `text` at the cursor (a space before it when the text before is not whitespace) and tells drafts to save. */
function insertAtCursor(target: HTMLTextAreaElement | HTMLInputElement, text: string) {
  target.focus();
  const start = target.selectionStart ?? target.value.length;
  const end = target.selectionEnd ?? start;
  const before = target.value.slice(0, start);
  const lead = before && !/\s$/.test(before) ? ' ' : '';
  target.setRangeText(lead + text, start, end, 'end');
  target.dispatchEvent(new Event('input', { bubbles: true }));
}

/** Themed dialog asking for the one-time Whisper model download; resolves true once the model is on disk. */
function ensureDictationModel(): Promise<boolean> {
  if (dictation.downloaded) return Promise.resolve(true);
  return new Promise((resolve) => {
    const go = el('button', 'primary', t('dictate.download'));
    const bar = el('div', 'bar dl-bar'); const fill = el('i'); fill.style.width = '0%'; bar.append(fill); bar.hidden = true;
    const status = el('p', 'muted small');
    openDialog(t('dictate.dlTitle'), t('dictate.dlSub', { mb: String(dictation.sizeMb) }), [bar, status], [go]);
    let closed = false;
    onDialogClose = () => { closed = true; resolve(dictation.downloaded); };
    go.onclick = async () => {
      go.disabled = true; bar.hidden = false; status.textContent = t('dictate.downloading', { done: '0', total: String(dictation.sizeMb) });
      const unlisten = await listen<{ done: number; total: number }>('dictation-progress', (e) => {
        const { done, total } = e.payload;
        const mb = (n: number) => String(Math.round(n / 1e6));
        fill.style.width = total ? `${Math.min(100, (done / total) * 100)}%` : '0%';
        status.textContent = t('dictate.downloading', { done: mb(done), total: total ? mb(total) : String(dictation.sizeMb) });
      });
      try {
        await invoke('dictation_download', { dir });
        dictation.downloaded = true;
        if (!closed) closeDialog();
      } catch (e) { go.disabled = false; bar.hidden = true; status.textContent = ''; toast(String(e)); }
      finally { unlisten(); }
    };
  });
}

function dictateButton(target: HTMLTextAreaElement | HTMLInputElement) {
  const b = el('button', 'mic', t('dictate.btn'));
  const whisper = dictation.engine === 'whisper';
  b.title = whisper ? t('dictate.tipWhisper') : IS_MAC ? t('dictate.tipMac') : t('dictate.tipWin');
  b.hidden = !whisper && !IS_WINDOWS && !IS_MAC;
  if (!whisper) {
    // Keep the caret in the text box: a click would move focus to the button, and system dictation
    // (macOS especially) would then start with nothing to type into.
    b.onmousedown = (e) => e.preventDefault();
    const start = async () => {
      if (document.activeElement !== target) target.focus();
      // let WebKit settle the focused text field before the system starts listening
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      try { await invoke('dictate'); return true; } catch (e) { toast(String(e)); return false; }
    };
    // Windows voice typing toggles with Win+H itself and stops on silence: one press starts or stops it.
    if (!IS_MAC) { b.onclick = () => void start(); return b; }
    // macOS: the button becomes "Stop" while Dictation listens. macOS ends Dictation, keeping what was said,
    // when the text box loses focus, so Stop (or 30 s without new text) takes the focus away for a moment.
    const QUIET_MS = 30_000;
    let listening = false;
    let quiet = 0;
    const onText = () => { if (listening) { window.clearTimeout(quiet); quiet = window.setTimeout(stop, QUIET_MS); } };
    const onBlur = () => { if (listening) reset(); };
    const reset = () => {
      listening = false; window.clearTimeout(quiet);
      b.classList.remove('recording'); b.textContent = t('dictate.btn');
      target.removeEventListener('input', onText); target.removeEventListener('compositionupdate', onText);
      target.removeEventListener('blur', onBlur);
    };
    function stop() {
      if (!listening) return;
      reset();
      target.blur();
      window.setTimeout(() => target.focus(), 120);
    }
    b.onclick = async () => {
      if (listening) { stop(); return; }
      if (!(await start())) return;
      listening = true; b.classList.add('recording'); b.textContent = t('dictate.stopShort');
      target.addEventListener('input', onText); target.addEventListener('compositionupdate', onText);
      target.addEventListener('blur', onBlur);
      onText();
    };
    return b;
  }
  let phase: 'idle' | 'recording' | 'busy' = 'idle';
  let timer = 0;
  const idle = () => { phase = 'idle'; window.clearInterval(timer); b.disabled = false; b.classList.remove('recording'); b.textContent = t('dictate.btn'); };
  const stop = async () => {
    window.clearInterval(timer);
    phase = 'busy'; b.disabled = true; b.classList.remove('recording'); b.textContent = t('dictate.transcribing');
    try {
      const text = (await invoke<string>('dictation_stop', { dir })).trim();
      if (text) insertAtCursor(target, text); else toast(t('dictate.empty'));
    } catch (e) { toast(String(e)); }
    idle();
  };
  b.onclick = async () => {
    if (phase === 'busy') return;
    if (phase === 'recording') { await stop(); return; }
    phase = 'busy';
    if (!(await ensureDictationModel())) { idle(); return; }
    try { await invoke('dictation_start'); } catch (e) { toast(String(e)); idle(); return; }
    phase = 'recording'; b.classList.add('recording');
    const t0 = Date.now();
    const tick = () => {
      const sec = Math.floor((Date.now() - t0) / 1000);
      if (!b.isConnected) { invoke('dictation_cancel').catch(() => {}); idle(); return; }
      b.textContent = t('dictate.stopShort');
      if (sec >= DICTATION_MAX_SECONDS) void stop();
    };
    tick(); timer = window.setInterval(tick, 500);
  };
  return b;
}

interface Draft { title: string; prompt: string; agent: Agent; model: string | null; effort: string | null; cwd: string | null; roles: Role[]; attachments: string[]; team: boolean; chosen: boolean; orch: boolean; orchestra: OrchConfig }
/** `chosen`: the user picked Codex, Claude or a team; nothing is picked for them. */
function emptyDraft(): Draft { return { title: '', prompt: '', agent: 'claude', model: null, effort: null, cwd: null, roles: [], attachments: [], team: false, chosen: false, orch: false, orchestra: newOrch() }; }
let draft: Draft = (() => {
  try { const d = { ...emptyDraft(), ...JSON.parse(localStorage.getItem('dawnrun.draft') ?? '{}') } as Draft; if (d.roles.length) d.team = true; if (d.orch) { d.team = false; d.chosen = true; } if (d.team) d.chosen = true; d.orchestra = orchOf(d.orchestra); return d; } catch { return emptyDraft(); }
})();
let composerOpen = false;
function keepDraft() { try { localStorage.setItem('dawnrun.draft', JSON.stringify(draft)); } catch { /* private mode */ } }
/** Joins path parts with the separator the queue folder already uses (\ on Windows, / elsewhere). */
const joinPath = (dir: string, ...parts: string[]) => { const sep = dir.includes('\\') ? '\\' : '/'; return [dir.replace(/[\\/]+$/, ''), ...parts].join(sep); };
const baseName = (p: string) => p.split(/[\\/]/).pop() ?? p;

/** Dropped or picked files: with an empty prompt, the first text prompt file (.md/.txt/.docx) fills it;
 *  everything else becomes an attachment of the draft. */
async function addDraftFiles(paths: string[]) {
  let rest = paths;
  let filled = '';
  if (!draft.prompt.trim()) {
    const textFile = paths.find((p) => /\.(md|markdown|txt|docx)$/i.test(p));
    if (textFile) {
      try {
        const [title, prompt] = await invoke<[string, string]>('read_prompt_file', { path: textFile });
        if (prompt) { draft.prompt = prompt; if (!draft.title.trim()) draft.title = title; rest = paths.filter((p) => p !== textFile); filled = baseName(textFile); }
      } catch { /* not readable as text: it stays an attachment */ }
    }
  }
  const fresh = rest.filter((p) => !draft.attachments.includes(p));
  draft.attachments.push(...fresh); keepDraft();
  const parts = [filled ? t('draft.filled', { name: filled }) : '', fresh.length ? tp('draft.filesAttached', fresh.length) : ''].filter(Boolean);
  if (parts.length) toast(parts.join(' · '));
  if (composerOpen) openComposer();
}

/** A visible drop area; the whole panel takes drops, this just says so. */
function dropZone(text: string, onPick: () => void) {
  const z = el('div', 'dropzone');
  const b = el('button', '', t('dz.pick')); b.onclick = onPick;
  z.append(el('span', 'dz-icon', '⤓'), el('span', 'dz-text', text), b);
  return z;
}

/** "＋ İş oluştur": write a job in the window — prompt, dictation, attachments, agent, team, folder. */
function openComposer() {
  composerOpen = true; drawerId = null;
  const d = $('drawer');
  const keepScroll = d.querySelector('.body')?.scrollTop ?? 0;
  d.replaceChildren();
  const head = el('header', 'drawer-head');
  const top = el('div', 'drawer-top');
  const close = el('button', 'icon-btn', '✕'); close.title = t('composer.closeTip'); close.onclick = closeDrawer;
  top.append(el('h2', '', t('composer.title')), close);
  head.append(top, el('span', 'muted small', t('composer.sub')));

  const body = el('div', 'body');
  const title = el('input', 'dlg-input title-input'); title.placeholder = t('composer.titlePh'); title.value = draft.title; title.maxLength = 90;
  title.oninput = () => { draft.title = title.value; keepDraft(); };
  body.append(title);

  // prompt
  const ps = el('section', 'pick');
  const ph = el('div', 'pick-head'); ph.append(el('span', 'cap', t('common.prompt')));
  const count = el('span', 'muted small'); ph.append(count);
  const ta = el('textarea', 'prompt-edit big'); ta.value = draft.prompt; ta.spellcheck = false;
  ta.placeholder = t('composer.promptPh');
  const upd = () => { count.textContent = t('composer.chars', { n: ta.value.length.toLocaleString(locale()) }); };
  ta.oninput = () => { draft.prompt = ta.value; keepDraft(); upd(); }; upd();
  ta.onpaste = async (e) => {
    const files = [...(e.clipboardData?.files ?? [])].filter((f) => f.type.startsWith('image/'));
    if (!files.length) return;
    e.preventDefault();
    const saved: string[] = [];
    for (const f of files) {
      try { saved.push(await invoke<string>('save_pasted', { dir, name: f.name || 'image.png', data: [...new Uint8Array(await f.arrayBuffer())] })); } catch (err) { toast(String(err)); }
    }
    void addDraftFiles(saved);
  };
  const tools = el('div', 'opts');
  const fromFile = el('button', 'from-file'); fromFile.title = t('composer.fromFileTip');
  fromFile.append(el('span', '', t('composer.fromFile')), el('span', 'exts', 'md · txt · docx · pdf'));
  fromFile.onclick = async () => {
    const picked = await open({ multiple: true, title: t('composer.pickTitle'), filters: [{ name: t('dialog.promptFilter'), extensions: PROMPT_EXTS }] });
    await addPaths(Array.isArray(picked) ? picked : picked ? [picked] : []);
  };
  // Translate the prompt into English with whichever agent can run (Claude Haiku or a small Codex model).
  const trBtn = el('button', '', t('prompt.translate')); trBtn.title = t('prompt.translateTip');
  const trUndo = el('button', 'link-btn', t('prompt.undoTranslation')); trUndo.hidden = true;
  const trNote = el('span', 'muted small tr-note');
  let beforeTr = '';
  trBtn.onclick = async () => {
    if (!ta.value.trim()) { toast(t('prompt.nothingToTranslate')); return; }
    trBtn.disabled = true; ta.readOnly = true; trNote.textContent = t('prompt.translating');
    try {
      const r = await invoke<{ text: string; by: string }>('translate_text', { dir, id: null, text: ta.value, mode: 'whole' });
      beforeTr = ta.value; ta.value = r.text; ta.dispatchEvent(new Event('input')); trUndo.hidden = false;
      trNote.textContent = t('prompt.translatedBy', { by: r.by });
    } catch (e) { trNote.textContent = ''; toast(String(e)); }
    finally { trBtn.disabled = false; ta.readOnly = false; }
  };
  trUndo.onclick = () => { ta.value = beforeTr; ta.dispatchEvent(new Event('input')); trUndo.hidden = true; trNote.textContent = t('prompt.translationUndone'); };
  tools.append(dictateButton(ta), trBtn, trUndo, fromFile, trNote);
  ps.append(ph, ta, tools);
  body.append(ps);

  // attachments
  const as = el('section', 'pick attachments');
  const ah = el('div', 'pick-head'); ah.append(el('span', 'cap', t('att.cap')), el('span', 'muted small', t('composer.attHint')));
  as.append(ah);
  if (draft.attachments.length) {
    const list = el('div', 'att-list');
    for (const p of draft.attachments) {
      const row = el('div', 'att');
      const name = baseName(p);
      row.append(el('span', 'att-ext', name.includes('.') ? (name.split('.').pop() ?? '').slice(0, 4).toUpperCase() : t('att.fileExt')), el('span', 'att-name ellipsis', name));
      row.title = p;
      const x = el('button', 'icon-btn', '✕'); x.title = t('att.remove');
      x.onclick = () => { draft.attachments = draft.attachments.filter((a) => a !== p); keepDraft(); openComposer(); };
      row.append(x); list.append(row);
    }
    as.append(list);
  }
  as.append(dropZone(t('composer.dropHint'), async () => {
    const picked = await open({ multiple: true, title: t('composer.attPickTitle') });
    await addDraftFiles(Array.isArray(picked) ? picked : picked ? [picked] : []);
  }));
  body.append(as);

  // how: one model (agent, model, effort here), a team, a swarm or an orchestration
  const list = models?.[draft.agent] ?? [];
  const mode: JobMode = draft.orch ? draft.orchestra.mode : draft.team ? 'team' : 'solo';
  body.append(modeRow(mode, (m) => {
    draft.team = m === 'team'; draft.orch = m === 'swarm' || m === 'orchestra'; draft.chosen = m !== 'solo';
    if ((m === 'swarm' || m === 'orchestra') && draft.orchestra.mode !== m) draft.orchestra = newOrch(m, draft.orchestra.lead);
    keepDraft(); openComposer();
  }));
  if (mode === 'solo') body.append(optionRow(t('agent.cap'), t('agent.hintSolo'), (o) => {
    for (const a of AGENTS) {
      o.append(agentOpt(a, draft.chosen && draft.agent === a, () => {
        if (draft.chosen && draft.agent === a) return;
        if (draft.agent !== a) { draft.model = null; draft.effort = null; }
        draft.agent = a; draft.chosen = true; keepDraft(); openComposer();
      }));
    }
    if (!draft.chosen) return;
    const model = modelSelect(draft.agent, draft.model, (m) => {
      draft.model = m; const info = list.find((x) => x.id === m); if (draft.effort && !info?.efforts.includes(draft.effort)) draft.effort = null; keepDraft(); openComposer();
    });
    const effort = effortSelect(modelEfforts(draft.agent, draft.model), draft.effort, (e) => { draft.effort = e; keepDraft(); }, draft.agent);
    o.append(model, effort);
  }));

  if (draft.orch) body.append(orchEditor(draft.orchestra, true, keepDraft));

  // team (same editor as a job's panel, kept in the draft)
  if (draft.team) {
    const fake = { team: draft.roles.length ? { roles: draft.roles } : null, agentEffective: draft.agent } as Item;
    body.append(teamSection(fake, true, (roles) => { draft.roles = roles; keepDraft(); openComposer(); }, {
      key: 'draft',
      args: () => {
        if (!draft.prompt.trim()) { toast(t('composer.writePrompt')); return null; }
        return { id: null, prompt: draft.prompt, attachments: draft.attachments.map(baseName) };
      },
      apply: (s) => {
        draft.agent = s.lead.agent; draft.model = s.lead.model; draft.effort = s.lead.effort; draft.team = true;
        draft.roles = s.roles.map(({ name, agent, model, effort }) => ({ name, agent, model, effort }));
        keepDraft(); openComposer(); toast(t('composer.teamSaved'));
      },
    }, {
      value: { agent: draft.agent, model: draft.model, effort: draft.effort },
      save: (p) => { draft.agent = p.agent; draft.model = p.model; draft.effort = p.effort; keepDraft(); openComposer(); },
    }));
  }

  // working folder
  body.append(optionRow(t('folder.cap'), draft.cwd ? t('folder.chosen') : t('folder.default'), (o) => {
    o.classList.add('folder');
    o.append(el('code', 'path', draft.cwd ?? joinPath(dir, 'Projects', '…')));
    const pick = el('button', '', t('common.choose'));
    pick.onclick = async () => { const folder = await open({ directory: true, title: t('folder.pickTitle') }); if (typeof folder === 'string') { draft.cwd = folder; keepDraft(); openComposer(); } };
    o.append(pick);
    if (draft.cwd) { const reset = el('button', '', t('common.default')); reset.onclick = () => { draft.cwd = null; keepDraft(); openComposer(); }; o.append(reset); }
  }));

  // actions
  const foot = el('footer', 'drawer-foot');
  const clear = el('button', '', t('composer.clear')); clear.title = t('composer.clearTip');
  clear.onclick = () => { draft = emptyDraft(); keepDraft(); openComposer(); };
  const add = el('button', 'primary', t('composer.addToQueue'));
  add.onclick = async () => {
    if (!draft.prompt.trim()) { toast(t('composer.writePrompt')); ta.focus(); return; }
    if (!draft.chosen) { toast(t('composer.pickAgent')); return; }
    if (snap?.demo) { toast(t('demo.noCreate')); return; }
    add.disabled = true;
    try {
      const job = draft.orch
        ? { title: draft.title, prompt: draft.prompt, agent: 'orchestrator', model: null, effort: null, cwd: draft.cwd, team: null, orchestra: draft.orchestra }
        : { title: draft.title, prompt: draft.prompt, agent: draft.agent, model: draft.model, effort: draft.effort, cwd: draft.cwd, team: draft.team && draft.roles.length ? { roles: draft.roles } : null };
      await invoke<string>('create_job', { dir, job, attachments: draft.attachments });
    } catch (e) { toast(String(e)); add.disabled = false; return; }
    markGuide('jobCreated');
    const name = draft.title.trim() || t('composer.title');
    draft = emptyDraft(); keepDraft(); closeDrawer();
    toast(t('composer.added', { name })); lastRowsKey = ''; await refresh();
  };
  foot.append(clear, el('span', 'grow'), add);

  d.append(head, body, foot);
  d.hidden = false; $('scrim').hidden = false;
  body.scrollTop = keepScroll;
  if (!models) void loadModels();
  if (!keepScroll) ta.focus();
}

/** How a job is done: one model, a team with roles, copies of one model, or a lead with different workers. */
type JobMode = 'solo' | 'team' | 'swarm' | 'orchestra';
function modeRow(current: JobMode, onPick: (m: JobMode) => void): HTMLElement {
  const modes: [JobMode, MessageKey, MessageKey, string][] = [
    ['solo', 'mode.solo', 'mode.soloHint', ''], ['team', 'agent.team', 'agent.hintTeam', 'team'],
    ['swarm', 'mode.swarm', 'mode.swarmHint', 'orch'], ['orchestra', 'orch.run.cap', 'agent.hintOrch', 'orch'],
  ];
  const row = optionRow(t('mode.cap'), t(modes.find((m) => m[0] === current)![2]), (o) => {
    for (const [m, name, hint, dot] of modes) {
      const b = opt(t(name), m === current, null, () => { if (m !== current) onPick(m); }, t(hint));
      b.classList.add(m === 'team' ? 'team-opt' : 'orch-opt');
      if (dot) b.prepend(el('i', `dot ${dot}`));
      o.append(b);
    }
  });
  row.classList.add('mode-row');
  return row;
}
function optionRow(label: string, hint: string | null, build: (host: HTMLElement) => void) {
  const sec = el('section', 'pick');
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', label));
  if (hint) h.append(el('span', 'muted small', hint));
  const opts = el('div', 'opts'); build(opts);
  sec.append(h, opts); return sec;
}
/** An agent choice; an agent switched off in Ayarlar is shown with "kapalı" and cannot be picked. */
function agentOpt(a: Agent, selected: boolean, onPick: () => void) {
  const b = opt(AGENT_NAME[a], selected, a, onPick);
  if (!isOn(a) && !selected) { b.classList.add('inactive'); b.onclick = null; b.title = OFF(a); b.append(el('span', 'soon', t('agent.off'))); return b; }
  const problem = isOn(a) ? agentProblem(a) : null;
  if (problem) { b.title = problem; b.append(el('span', 'soon', t(({ signedOut: 'agent.st.signedOut', noPlan: 'agent.st.noPlan' } as Partial<Record<AgentState, MessageKey>>)[agentState(a)] ?? 'agent.st.missing'))); }
  return b;
}
function opt(text: string, selected: boolean, agent: Agent | null, onPick: () => void, title?: string) {
  const b = el('button', `opt${selected ? ' on' : ''}${agent ? ' ' + agent : ''}`);
  if (agent) b.append(el('i', `dot ${agent}`));
  b.append(el('span', '', text));
  if (title) b.title = title;
  b.onclick = onPick; return b;
}

function openDrawer(it: Item) {
  drawerId = it.id; composerOpen = false;
  const d = $('drawer');
  d.replaceChildren();
  const editable = it.state === 'waiting' || it.state === 'failed';
  const agent = it.agentEffective;

  // header: title on its own, facts under it, last message in its own box
  const head = el('header', 'drawer-head');
  const top = el('div', 'drawer-top');
  const close = el('button', 'icon-btn', '✕'); close.title = t('common.closeEsc'); close.onclick = closeDrawer;
  top.append(el('h2', '', it.title), close);
  const meta = el('div', 'drawer-meta');
  meta.append(stateBadge(it), modelChip(it), el('span', 'muted small', [it.file, it.runs ? `${tp('drawer.attempts', it.runs)}${it.fails ? ` · ${tp('drawer.failures', it.fails)}` : ''}` : ''].filter(Boolean).join(' · ')));
  const handed = handedText(it.handed_from);
  if (handed) { const h = el('span', 'muted small', handed); h.title = t('drawer.handedTip'); meta.append(h); }
  head.append(top, meta);
  const actions = drawerActions(it);
  if (actions) head.append(actions);
  if (it.result) {
    const box = el('div', `result ${it.state === 'failed' ? 'bad' : 'ok'}`);
    box.append(el('span', 'cap', it.state === 'failed' ? t('drawer.whyStopped') : t('drawer.lastMessage')), el('p', '', it.result));
    head.append(box);
  }

  const body = el('div', 'body');
  if (!editable) body.append(el('div', 'note', it.state === 'running' ? t('drawer.lockedRunning') : t('drawer.lockedDone')));
  const finished = it.state === 'done' || it.state === 'failed';
  if (finished) body.append(reportSection(it), snapshotSection(it));
  body.append(promptSection(it), attachmentSection(it, editable));
  if (!finished && it.state === 'waiting') body.append(snapshotSection(it));

  // agent: Codex or Claude alone, or a team (its lead is chosen inside EKİP)
  const inOrch = isOrch(it);
  const inTeam = !inOrch && (!!it.team?.roles.length || teamMode.has(it.id));
  if (inOrch) body.prepend(orchRunSection(it));
  const mode: JobMode = inOrch ? orchOf(it.orchestra).mode : inTeam ? 'team' : 'solo';
  body.append(modeRow(mode, (m) => {
    if (!editable) return;
    teamMode.delete(it.id);
    if (it.team?.roles.length) teamStash.set(it.id, it.team.roles.map((r) => ({ ...r })));   // back if "Team" is picked again
    if (m === 'swarm' || m === 'orchestra') {
      void savePatch(it, { agent: 'orchestrator', model: null, effort: null, team: null, orchestra: newOrch(m, inOrch ? orchOf(it.orchestra).lead : 'auto') });
    } else if (m === 'team') {
      teamMode.add(it.id);
      const back = teamStash.get(it.id);
      if (inOrch) void savePatch(it, { agent: firstUsable(), model: null, effort: null, team: back?.length ? { roles: back } : null, orchestra: null });
      else if (back?.length) void savePatch(it, { team: { roles: back } });
      else reopenDrawer();
    } else if (inOrch) {
      void savePatch(it, { agent: firstUsable(), model: null, effort: null, team: null, orchestra: null });
    } else if (it.team?.roles.length) {
      void savePatch(it, { team: null });
    } else reopenDrawer();
  }));
  if (mode === 'solo') body.append(optionRow(t('agent.cap'), t('agent.hintSolo'), (o) => {
    for (const a of AGENTS) {
      o.append(agentOpt(a, agent === a, () => { if (editable && agent !== a) void savePatch(it, { agent: a, model: null, effort: null }); }));
    }
  }));

  if (inOrch) {
    const cfg = orchOf(it.orchestra);
    body.append(orchEditor(cfg, editable, () => void savePatch(it, { orchestra: cfg })));
  } else if (!inTeam) {
    // model
    const list = models?.[agent] ?? [];
    const current = list.find((m) => m.id === it.model) ?? null;
    const fallback = defaultModel(agent) ?? null;
    const src = models ? models[`${agent}Source` as const] : null;
    const modelHint = !models ? t('model.loading')
      : src === 'none' ? (agentProblem(agent) ?? t('model.listFailed', { agent: AGENT_NAME[agent] }))
      : `${tp('model.listInfo', list.length, { agent: AGENT_NAME[agent] })}${src === 'live' ? t('model.justUpdated') : ''}`;
    const modelSec = optionRow(t('model.cap'), modelHint, (o) => {
      o.append(opt(fallback ? t('common.defaultNamed', { name: fallback.name }) : t('common.default'), !it.model, null, () => { if (editable && it.model) void savePatch(it, { model: null, effort: null }); },
        t('model.defaultTip')));
      let thirdShown = false;
      for (const m of list) {
        // Antigravity also runs Claude and GPT models: they sit under their own heading, after the Gemini ones
        if (agent === 'antigravity' && m.group === 'thirdParty' && !thirdShown) { thirdShown = true; o.append(el('div', 'model-group', THIRD_GROUP())); }
        o.append(opt(m.name, it.model === m.id, agent, () => {
          if (!editable || it.model === m.id) return;
          const effort = it.effort && m.efforts.includes(it.effort) ? it.effort : null;
          void savePatch(it, { model: m.id, effort });
        }, m.description));
      }
      if (it.model && !current && models) o.append(opt(t('common.fromFile', { v: it.model }), true, agent, () => {}, t('model.notInList')));
    });
    // ↻ fetches both lists live again (new models show up here)
    const reload = el('button', 'link-btn', t('model.reload'));
    reload.title = t('model.reloadTip');
    reload.onclick = () => { reload.textContent = t('common.reading'); void loadModels(true); };
    modelSec.querySelector('.pick-head')?.append(reload);
    body.append(modelSec);
    const desc = current?.description || (it.model ? '' : fallback ? t('model.defaultDesc', { name: fallback.name, desc: fallback.description }) : '');
    if (desc) body.append(el('p', 'pick-desc', desc));

    // effort
    const efforts = current?.efforts ?? fallback?.efforts ?? [];
    const defEffort = efforts.includes(defaultEffort) || !efforts.length ? defaultEffort : current?.defaultEffort ?? null;
    if (noEffort(agent, efforts)) body.append(optionRow(t('effort.cap'), t('effort.noneTip'), (o) => { o.append(el('span', 'muted small', t('effort.none'))); }));
    else body.append(optionRow(t('effort.cap'), t('effort.hint'), (o) => {
      o.append(opt(defEffort ? t('common.defaultNamed', { name: EFFORT_NAME[defEffort] ?? defEffort }) : t('common.default'), !it.effort, null, () => { if (editable && it.effort) void savePatch(it, { effort: null }); }));
      for (const e of efforts) o.append(opt(EFFORT_NAME[e] ?? e, it.effort === e, agent, () => { if (editable && it.effort !== e) void savePatch(it, { effort: e }); }, e));
      if (it.effort && !efforts.includes(it.effort)) o.append(opt(t('common.fromFile', { v: it.effort }), true, agent, () => {}));
    }));
  } else {
    body.append(teamSection(it, editable, undefined, {
      key: it.id,
      args: () => ({ id: it.id, prompt: null, attachments: [] }),
      apply: (s) => {
        const roles = s.roles.map(({ name, agent, model, effort }) => ({ name, agent, model, effort }));
        teamMode.add(it.id);
        void savePatch(it, { agent: s.lead.agent, model: s.lead.model, effort: s.lead.effort, team: roles.length ? { roles } : null })
          .then(() => toast(roles.length ? t('team.savedRun') : t('team.savedNoRoles')));
      },
    }, {
      value: { agent, model: it.model, effort: it.effort },
      save: (p) => void savePatch(it, { agent: p.agent, model: p.model, effort: p.effort }),
    }));
  }

  // working folder
  body.append(optionRow(t('folder.cap'), it.cwd ? t('folder.chosen') : t('folder.default'), (o) => {
    o.classList.add('folder');
    o.append(el('code', 'path', it.cwd ?? it.workDir));
    const pick = el('button', '', t('common.choose'));
    pick.onclick = async () => {
      if (!editable) return;
      const folder = await open({ directory: true, title: t('folder.pickTitle') });
      if (typeof folder === 'string') void savePatch(it, { cwd: folder });
    };
    o.append(pick);
    if (it.cwd) { const reset = el('button', '', t('common.default')); reset.onclick = () => { if (editable) void savePatch(it, { cwd: null }); }; o.append(reset); }
  }));

  // facts
  const facts = el('section', 'facts');
  const fact = (label: string, value: string) => { const f = el('div', 'field'); f.append(el('span', '', label), el('code', '', value)); facts.append(f); };
  fact(t('fact.file'), it.file);
  if (it.thread) fact(t('fact.thread'), it.thread);
  if (it.added) fact(t('fact.added'), it.added);
  body.append(facts);

  if (!editable) body.querySelectorAll<HTMLButtonElement>('.opts button').forEach((b) => (b.disabled = true));
  d.append(head, body);
  d.hidden = false; $('scrim').hidden = false;
  if (!models) void loadModels();
}

// ---------------------------------------------------------------- dialogs, toast
let toastTimer = 0;
function toast(text: string) {
  const t = $('toast'); t.textContent = text; t.hidden = false;
  clearTimeout(toastTimer); toastTimer = window.setTimeout(() => (t.hidden = true), 3800);
}
/** Runs once when the dialog closes (Vazgeç, Esc, click outside, or after an action). */
let onDialogClose: (() => void) | null = null;
function closeDialog() { $('dialog').hidden = true; const f = onDialogClose; onDialogClose = null; f?.(); }

/** Themed dialog: title, subtitle, body nodes, actions. Returns the box for extra wiring. */
function openDialog(title: string, sub: string, body: Node[], actions: HTMLButtonElement[]) {
  const dlg = $('dialog'); dlg.replaceChildren(); onDialogClose = null;
  const box = el('div', 'box');
  box.append(el('h3', '', title), el('div', 'sub', sub), ...body);
  const act = el('div', 'actions');
  const cancel = el('button', '', t('common.cancel')); cancel.onclick = closeDialog;
  act.append(cancel, ...actions); box.append(act);
  dlg.append(box); dlg.hidden = false;
  dlg.onclick = (e) => { if (e.target === dlg) closeDialog(); };
  return box;
}
function facts(rows: [string, string, string?][]) {
  const list = el('div', 'list');
  for (const [k, v, cls] of rows) {
    const li = el('div', 'li'); const key = el('span', 'muted', k); key.style.width = '130px'; key.style.flex = 'none';
    li.append(key, el('span', `grow${cls ? ' ' + cls : ''}`, v)); list.append(li);
  }
  return list;
}
function quotaFact(a: Agent): [string, string, string?] {
  const q = snap?.quota[a];
  if (!q || q.fiveHour.left === null) return [t('quota.of', { agent: AGENT_NAME[a] }), t('quota.unreadable')];
  const left = Math.round(q.fiveHour.left), wk = q.weekly.left === null ? null : Math.round(q.weekly.left);
  const d = toDate(q.fiveHour.resets);
  const text = `${t('quota.fiveFull', { p: pctText(100 - left) })}${wk !== null ? t('quota.weekFull', { p: pctText(100 - wk) }) : ''}${left <= 10 && d ? t('quota.renewsAt', { t: hhmm(d) }) : ''}`;
  return [t('quota.of', { agent: AGENT_NAME[a] }), text, left <= 10 || (wk !== null && wk <= 5) ? 'lvl-warn' : undefined];
}
async function startQueue(parallel: number, agent: Agent | null, ids: string[]) {
  closeDialog();
  try {
    await invoke('start_queue', { dir, parallel, agent, ids });
    markGuide('started');
    toast(t('queue.started'));
    window.setTimeout(refresh, 1500);
  } catch (e) { toast(String(e)); }
}

// ---------------------------------------------------------------- updates
/** The update found by the last check (null: none, or not checked yet). */
let pendingUpdate: Update | null = null;
let appVersion = '';
let updateBusy = false;   // a check or an install is running
let updateMsg = '';       // result line of "Check now" in Settings
let redrawSettings: (() => void) | null = null;
const megabytes = (n: number) => `${(n / (1024 * 1024)).toFixed(1)} MB`;
const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

function showUpdatePill() {
  const b = $('update-pill');
  b.hidden = !pendingUpdate;
  if (pendingUpdate) { b.textContent = t('update.pill', { version: pendingUpdate.version }); b.title = t('update.pill.tip'); }
}
/** Asks the release feed for a newer version; the pill appears when there is one. Throws when the feed cannot be read. */
async function checkForUpdate(): Promise<Update | null> {
  pendingUpdate = await check();
  showUpdatePill();
  return pendingUpdate;
}
/** The engine (`--run-queue`) is a separate process of the same exe, so the window can restart; the installer may still stop it. */
function showUpdate() {
  const u = pendingUpdate; if (!u) return;
  const notes = el('div', 'update-notes', (u.body ?? '').trim() || t('update.noNotes'));
  const body: Node[] = [el('div', 'update-head', t('update.notes')), notes];
  if (snap?.running) body.push(el('div', 'note update-warn', t('update.runningWarn')));
  const progress = el('div', 'update-progress'); progress.hidden = true;
  const bar = el('div', 'bar'); const fill = el('i'); fill.style.width = '0%'; bar.append(fill);
  const label = el('div', 'muted small', ''); progress.append(bar, label); body.push(progress);
  const go = el('button', 'primary', t('update.install'));
  const box = openDialog(t('update.title', { version: u.version }), t('update.sub', { current: appVersion || u.currentVersion }), body, [go]);
  const later = box.querySelector<HTMLButtonElement>('.actions button');
  if (later) later.textContent = t('update.later');
  go.onclick = async () => {
    if (updateBusy) return;
    updateBusy = true; go.disabled = true; if (later) later.disabled = true;
    progress.hidden = false; label.textContent = t('update.downloading');
    let total = 0, done = 0;
    try {
      await u.downloadAndInstall((ev) => {
        if (ev.event === 'Started') total = ev.data.contentLength ?? 0;
        else if (ev.event === 'Progress') {
          done += ev.data.chunkLength;
          if (total) { fill.style.width = `${Math.min(100, (done / total) * 100)}%`; label.textContent = t('update.downloadingOf', { done: megabytes(done), total: megabytes(total) }); }
          else label.textContent = t('update.downloadingDone', { done: megabytes(done) });
        } else { fill.style.width = '100%'; label.textContent = t('update.installing'); }
      });
      label.textContent = t('update.restarting');
      await relaunch();
    } catch (e) {
      updateBusy = false; go.disabled = false; if (later) later.disabled = false; fill.style.width = '0%';
      label.textContent = t('update.failed', { error: errText(e) });
    }
  };
}
/** Settings, General, "Check now": the result goes on the line under the version. */
async function checkNow() {
  if (updateBusy) return;
  updateBusy = true; updateMsg = t('settings.update.checking'); redrawSettings?.();
  try {
    const u = await checkForUpdate();
    updateMsg = u ? t('settings.update.available', { version: u.version }) : t('settings.update.upToDate');
  } catch (e) { updateMsg = t('settings.update.error', { error: errText(e) }); }
  updateBusy = false; redrawSettings?.();
}
/** Once, a few seconds after start: silent when offline or when there is no release yet. */
function scheduleUpdateCheck() {
  if (import.meta.env.DEV || snap?.demo || !settings.general.autoUpdate) return;
  window.setTimeout(() => { if (!updateBusy) void checkForUpdate().catch(() => { /* offline, or no release yet */ }); }, 5000);
}

// ---------------------------------------------------------------- settings
interface AgentSettings { enabled: boolean; path: string; minLeft5h: number; stopLeftWeekly: number; whenLow: 'wait' | 'handover'; handoverWhenLeft: number; fallbackOrder: Agent[] }
interface Settings {
  general: { parallel: number; keepAwake: boolean; autoUpdate: boolean };
  dictation: { model: 'base' | 'small' };
  appearance: { theme: ThemeChoice; language: 'system' | Lang };
  agents: Record<Agent, AgentSettings>;
  team: { roleBlockUsed: number; roleFallback: 'leadDoesIt' | 'otherRole'; fallbackLeadUsed: number; };
  planner: { switchBelowLeft: number };
  capabilities: Partial<Record<CapKey, CapPick[]>>;
  guide: { welcomeSeen: boolean; jobCreated: boolean; started: boolean; finished: boolean };
}
type CapKey = 'lead' | 'architecture' | 'frontend' | 'backend' | 'testing' | 'review' | 'images' | 'audioVideo' | 'research' | 'docs';
const CAP_KEYS: CapKey[] = ['lead', 'architecture', 'frontend', 'backend', 'testing', 'review', 'images', 'audioVideo', 'research', 'docs'];
/** One choice of a capability: model null = the agent's default, effort null = the default effort. A model may be a family word ("sonnet"). */
interface CapPick { agent: Agent; model?: string | null; effort?: string | null }
/** The built-in lists, from the backend ("Back to default"). */
let capDefaults: Partial<Record<CapKey, CapPick[]>> = {};
const agentDefaults = (enabled: boolean): AgentSettings => ({ enabled, path: '', minLeft5h: 10, stopLeftWeekly: 5, whenLow: 'wait', handoverWhenLeft: 50, fallbackOrder: [] });
function defaultSettings(): Settings {
  return {
    general: { parallel: 1, keepAwake: true, autoUpdate: true },
    dictation: { model: 'base' },
    appearance: { theme: storedTheme(), language: 'system' },
    agents: { codex: agentDefaults(true), claude: agentDefaults(true), antigravity: agentDefaults(true) },
    team: { roleBlockUsed: 90, roleFallback: 'leadDoesIt', fallbackLeadUsed: 90 },
    planner: { switchBelowLeft: 25 },
    capabilities: {},
    guide: { welcomeSeen: false, jobCreated: false, started: false, finished: false },
  };
}
/** Fills what an older or partial settings file leaves out. */
function mergeSettings(x: Partial<Settings> | null | undefined): Settings {
  const d = defaultSettings();
  if (!x) return d;
  const agents = { ...d.agents };
  for (const a of AGENTS) agents[a] = { ...d.agents[a], ...(x.agents?.[a] ?? {}) };
  return {
    general: { ...d.general, ...(x.general ?? {}) }, dictation: { ...d.dictation, ...(x.dictation ?? {}) }, appearance: { ...d.appearance, ...(x.appearance ?? {}) },
    agents, team: { ...d.team, ...(x.team ?? {}) }, planner: { ...d.planner, ...(x.planner ?? {}) },
    capabilities: { ...(x.capabilities ?? {}) }, guide: { ...d.guide, ...(x.guide ?? {}) },
  };
}
let settings: Settings = defaultSettings();
let settingsTab = 'general';
let openLangDemo = false; // demo mode only: settings:look:open

/** A bordered number field with its unit inside. With a placeholder, 0 shows as an empty field (e.g. "No limit"). */
function numBox(value: number, min: number, max: number, onChange: (v: number) => void, disabled = false, unit = '%', placeholder = '') {
  const w = el('span', `num-field${disabled ? ' off' : ''}`);
  const i = el('input', 'num-input'); i.type = 'number'; i.min = String(min); i.max = String(max); i.step = '1';
  i.value = placeholder && value === 0 ? '' : String(value); i.disabled = disabled;
  if (placeholder) i.placeholder = placeholder;
  i.onchange = () => {
    if (placeholder && i.value.trim() === '') { onChange(0); return; }
    const v = Math.max(min, Math.min(max, Math.round(Number(i.value) || 0)));
    i.value = placeholder && v === 0 ? '' : String(v); onChange(v);
  };
  w.append(i); if (unit) w.append(el('span', 'unit', unit));
  return w;
}
/** One settings row: label with a short line under it on the left, the control on the right. `stack` puts the control under the label. */
function setLine(label: string, desc: string, control: HTMLElement, stack = false) {
  const li = el('div', `set-row${stack ? ' stack' : ''}`);
  const text = el('div', 'set-text'); text.append(el('div', 'set-label', label));
  if (desc) text.append(el('div', 'set-desc', desc));
  li.append(text, control);
  return li;
}
/** One segmented control: a single bordered container with equal segments. */
function choice<T extends string>(items: [T, string][], cur: T, onPick: (v: T) => void, fill = false) {
  const o = el('div', `segc${fill ? ' fill' : ''}`); o.setAttribute('role', 'radiogroup');
  for (const [v, text] of items) {
    const b = el('button', cur === v ? 'on' : '', text); b.setAttribute('role', 'radio'); b.setAttribute('aria-checked', String(cur === v));
    b.onclick = () => { if (cur !== v) onPick(v); };
    o.append(b);
  }
  return o;
}
/** A themed dropdown (replaces a native <select>): the list is a popover on <body>, so no dialog clips it. */
function dropdown<T extends string>(items: [T, string][], cur: T, onPick: (v: T) => void, label = '') {
  const btn = el('button', 'dd'); btn.type = 'button';
  btn.setAttribute('aria-haspopup', 'listbox'); btn.setAttribute('aria-expanded', 'false'); if (label) btn.setAttribute('aria-label', label);
  const text = el('span', 'dd-text'); btn.append(text, el('i', 'dd-chev'));
  const nameOf = (v: T) => items.find(([k]) => k === v)?.[1] ?? '';
  text.textContent = nameOf(cur);
  let pop: HTMLElement | null = null;
  let active = 0;
  let gone: MutationObserver | null = null;
  const close = (refocus = false) => {
    if (!pop) return;
    pop.remove(); pop = null; btn.setAttribute('aria-expanded', 'false');
    window.removeEventListener('keydown', onKey, true); window.removeEventListener('mousedown', onOutside, true);
    window.removeEventListener('blur', onBlur); window.removeEventListener('resize', onBlur); window.removeEventListener('scroll', onScroll, true);
    gone?.disconnect(); gone = null;
    if (refocus) btn.focus();
  };
  const onBlur = () => close();
  const onScroll = (e: Event) => { if (!pop?.contains(e.target as Node)) close(); };
  const onOutside = (e: MouseEvent) => { if (!pop?.contains(e.target as Node) && !btn.contains(e.target as Node)) close(); };
  const options = () => [...(pop?.querySelectorAll<HTMLElement>('[role=option]') ?? [])];
  const mark = (i: number) => {
    const o = options(); if (!o.length) return;
    active = (i + o.length) % o.length;
    o.forEach((n, k) => n.classList.toggle('act', k === active));
    pop?.setAttribute('aria-activedescendant', o[active].id); o[active].scrollIntoView({ block: 'nearest' });
  };
  const pick = (v: T) => { cur = v; text.textContent = nameOf(v); close(true); onPick(v); };
  function onKey(e: KeyboardEvent) {
    if (!pop) return;
    if (e.key === 'Escape') { e.stopImmediatePropagation(); e.preventDefault(); close(true); }
    else if (e.key === 'Tab') close();
    else if (e.key === 'ArrowDown') { e.preventDefault(); mark(active + 1); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); mark(active - 1); }
    else if (e.key === 'Home') { e.preventDefault(); mark(0); }
    else if (e.key === 'End') { e.preventDefault(); mark(-1); }
    else if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); e.stopImmediatePropagation(); pick(items[active][0]); }
  }
  const open = () => {
    if (pop) return;
    const p = el('div', 'dd-pop'); p.setAttribute('role', 'listbox'); p.tabIndex = -1;
    if (label) p.setAttribute('aria-label', label);
    const uid = Math.random().toString(36).slice(2, 7);
    items.forEach(([v, name], i) => {
      const o = el('div', 'dd-opt'); o.setAttribute('role', 'option'); o.id = `dd-${uid}-${i}`; o.setAttribute('aria-selected', String(v === cur));
      o.append(el('span', 'dd-name', name), el('i', 'dd-check'));
      o.onmouseenter = () => mark(i);
      o.onclick = () => pick(v);
      p.append(o);
    });
    document.body.append(p); pop = p; btn.setAttribute('aria-expanded', 'true');
    const r = btn.getBoundingClientRect();
    p.style.minWidth = `${r.width}px`;
    const h = Math.min(p.scrollHeight, 320);
    const below = window.innerHeight - r.bottom - 8, above = r.top - 8;
    const up = below < h && above > below;
    p.style.maxHeight = `${Math.min(320, Math.max(96, up ? above : below))}px`;
    const ph = Math.min(h, parseFloat(p.style.maxHeight));
    p.style.top = `${up ? r.top - ph - 4 : r.bottom + 4}px`;
    p.style.left = `${Math.max(8, Math.min(r.left, window.innerWidth - p.offsetWidth - 8))}px`;
    if (up) p.classList.add('up');
    mark(Math.max(0, items.findIndex(([v]) => v === cur)));
    window.addEventListener('keydown', onKey, true); window.addEventListener('mousedown', onOutside, true);
    window.addEventListener('blur', onBlur); window.addEventListener('resize', onBlur); window.addEventListener('scroll', onScroll, true);
    // closing the dialog (or redrawing the tab) removes the button: drop the popover with it
    gone = new MutationObserver(() => { if (!btn.isConnected) close(); }); gone.observe(document.body, { childList: true, subtree: true });
  };
  btn.onclick = () => (pop ? close() : open());
  btn.onkeydown = (e) => { if (!pop && ['Enter', ' ', 'ArrowDown'].includes(e.key)) { e.preventDefault(); open(); } };
  btn.onkeyup = (e) => { if (e.key === ' ') e.preventDefault(); };
  return Object.assign(btn, { openList: open });
}
/** An on/off switch; the label is for screen readers only. */
function toggle(on: boolean, label: string, onFlip: (v: boolean) => void, disabled = false) {
  const b = el('button', `switch${on ? ' on' : ''}`);
  b.setAttribute('role', 'switch'); b.setAttribute('aria-checked', String(on)); b.setAttribute('aria-label', label);
  b.disabled = disabled; b.onclick = () => onFlip(!on);
  return b;
}
/** Read-only path field with a "Change…" button and, for a custom path, "Use automatic". */
function pathRow(shown: string, changeLabel: string, onChange: () => void, onAuto?: () => void) {
  const row = el('div', 'path-row');
  const code = el('code', 'path', shown || '—'); if (shown) code.title = shown;
  const change = el('button', 'btn-sm', changeLabel); change.onclick = onChange;
  row.append(code, change);
  if (onAuto) { const auto = el('button', 'link-btn', t('agent.path.auto')); auto.onclick = onAuto; row.append(auto); }
  return row;
}


// ---------------------------------------------------------------- capability profiles (Settings -> Capabilities)
const capList = (st: Settings, k: CapKey): CapPick[] => st.capabilities[k] ?? capDefaults[k] ?? [];
/** The pick being added: capability and its draft. */
let capAdding: { key: CapKey; pick: Pick3 } | null = null;
/** "Opus 5.5", from an id or a family word ("sonnet", "terra"); no model = the agent's default. */
function capModelName(agent: Agent, model: string | null | undefined): string {
  if (!model) return defaultModel(agent)?.name ?? t('model.default');
  const list = models?.[agent] ?? [];
  const w = model.toLowerCase();
  return (list.find((m) => m.id === model) ?? list.find((m) => m.id.toLowerCase().includes(w)))?.name ?? model;
}
const capUsable = (st: Settings, a: Agent) => !['off', 'missing', 'signedOut', 'noPlan'].includes(agentState(a, st.agents[a].enabled));
function capRow(st: Settings, k: CapKey, redraw: () => void): HTMLElement {
  const list = capList(st, k);
  const row = el('div', 'cap-row');
  const head = el('div', 'cap-head');
  const text = el('div', 'set-text');
  text.append(el('div', 'set-label', t(`caps.${k}` as MessageKey)), el('div', 'set-desc', t(`caps.${k}.desc` as MessageKey)));
  head.append(text);
  const def = capDefaults[k];
  if (def && JSON.stringify(def) !== JSON.stringify(list)) {
    const reset = el('button', 'link-btn', t('caps.reset'));
    reset.onclick = () => { st.capabilities[k] = JSON.parse(JSON.stringify(def)); if (capAdding?.key === k) capAdding = null; redraw(); };
    head.append(reset);
  }
  row.append(head);
  const chips = el('div', 'cap-chips');
  const set = (next: CapPick[]) => { st.capabilities[k] = next; redraw(); };
  list.forEach((p, i) => {
    const usable = capUsable(st, p.agent);
    const chip = el('div', `cap-chip ${p.agent}${usable ? '' : ' faded'}`);
    const effort = p.effort && !noEffort(p.agent, modelEfforts(p.agent, p.model ?? null)) ? EFFORT_NAME[p.effort] ?? p.effort : '';
    const label = [capModelName(p.agent, p.model), effort].filter(Boolean).join(' · ');
    chip.title = usable ? `${AGENT_NAME[p.agent]} · ${label}` : t('caps.unavailable', { agent: AGENT_NAME[p.agent] });
    chip.append(el('span', 'cap-n', String(i + 1)), el('i', `dot ${p.agent}`), el('span', 'cap-name', label));
    const up = el('button', 'icon-btn', '↑'); up.title = t('caps.moveUp'); up.disabled = i === 0;
    up.onclick = () => { const n = [...list]; [n[i - 1], n[i]] = [n[i], n[i - 1]]; set(n); };
    const down = el('button', 'icon-btn', '↓'); down.title = t('caps.moveDown'); down.disabled = i === list.length - 1;
    down.onclick = () => { const n = [...list]; [n[i + 1], n[i]] = [n[i], n[i + 1]]; set(n); };
    const del = el('button', 'icon-btn', '✕'); del.title = list.length === 1 ? t('caps.needOne') : t('caps.remove'); del.disabled = list.length === 1;
    del.onclick = () => set(list.filter((_, j) => j !== i));
    chip.append(up, down, del);
    chips.append(chip);
  });
  const adding = capAdding?.key === k ? capAdding : null;
  if (!adding) {
    const add = el('button', 'btn-sm', t('caps.add'));
    add.onclick = () => {
      const first = AGENTS.find((a) => capUsable(st, a)) ?? AGENTS[0];
      capAdding = { key: k, pick: { agent: first, model: null, effort: null } }; redraw();
    };
    chips.append(add);
  }
  row.append(chips);
  if (adding) {
    const d = adding.pick;
    const box = el('div', 'cap-add');
    const fixEffort = () => { if (d.effort && !modelEfforts(d.agent, d.model).includes(d.effort)) d.effort = null; };
    box.append(
      agentSeg(d.agent, (a) => { d.agent = a; d.model = null; fixEffort(); redraw(); }, true),
      modelSelect(d.agent, d.model, (m) => { d.model = m; fixEffort(); redraw(); }),
      effortSelect(modelEfforts(d.agent, d.model), d.effort, (e) => { d.effort = e; }, d.agent),
    );
    const ok = el('button', 'btn-sm primary', t('caps.addConfirm'));
    ok.onclick = () => {
      if (list.some((p) => p.agent === d.agent && (p.model ?? null) === d.model && (p.effort ?? null) === d.effort)) { toast(t('caps.exists')); return; }
      capAdding = null; set([...list, { agent: d.agent, model: d.model, effort: d.effort }]);
    };
    const cancel = el('button', 'btn-sm', t('common.cancel')); cancel.onclick = () => { capAdding = null; redraw(); };
    box.append(ok, cancel);
    row.append(box);
  }
  return row;
}

/** Ayarlar: general defaults, agents, capability profiles, quota thresholds and handover, team, appearance. */
function showSettings() {
  let pick = defaultEffort;
  let resetGuide = false;
  capAdding = null;
  const st: Settings = JSON.parse(JSON.stringify(settings));
  const tabs: [string, string][] = [['general', t('settings.tab.general')], ['agents', t('settings.tab.agents')], ['capabilities', t('settings.tab.capabilities')], ['quota', t('settings.tab.quota')], ['team', t('settings.tab.team')], ['look', t('settings.tab.look')]];
  const bar = el('div', 'tabs');
  const pane = el('div', 'set-pane');
  redrawSettings = () => { if (!$('dialog').hidden && pane.isConnected) draw(); };
  const draw = () => {
    bar.replaceChildren(...tabs.map(([k, label]) => { const b = el('button', settingsTab === k ? 'on' : '', label); b.onclick = () => { settingsTab = k; draw(); }; return b; }));
    pane.replaceChildren();
    const group = (title: string) => {
      const x = el('section', 'set-sec'); x.append(el('h4', 'set-group', title));
      const rows = el('div', 'set-rows'); x.append(rows); pane.append(x); return rows;
    };
    const plain = () => { const rows = el('div', 'set-rows'); pane.append(rows); return rows; };
    if (settingsTab === 'general') {
      const r = plain();
      r.append(setLine(t('settings.effort.label'), t('settings.effort.desc'),
        choice(['low', 'medium', 'high', 'xhigh', 'max'].map((v) => [v, EFFORT_NAME[v] ?? v] as [string, string]), pick, (v) => { pick = v; draw(); })));
      r.append(setLine(t('settings.parallel.label'), t('settings.parallel.desc'),
        choice([1, 2, 3, 4, 5].map((n) => [String(n), String(n)] as [string, string]), String(st.general.parallel), (v) => { st.general.parallel = Number(v); draw(); })));
      r.append(setLine(t('settings.awake.label'), t('settings.awake.desc'),
        toggle(st.general.keepAwake, t('settings.awake.label'), (v) => { st.general.keepAwake = v; draw(); })));
      r.append(setLine(t('settings.update.label'), t('settings.update.desc'),
        toggle(st.general.autoUpdate, t('settings.update.label'), (v) => { st.general.autoUpdate = v; draw(); })));
      const chk = el('button', 'btn-sm', t('settings.update.check')); chk.disabled = updateBusy; chk.onclick = () => void checkNow();
      const actions = el('span', 'update-actions');
      if (pendingUpdate) {
        const openBtn = el('button', 'btn-sm', t('update.pill', { version: pendingUpdate.version })); openBtn.onclick = () => { closeDialog(); showUpdate(); };
        actions.append(openBtn);
      }
      actions.append(chk);
      r.append(setLine(t('settings.update.version', { v: appVersion || '…' }), updateMsg || t('settings.update.versionDesc'), actions));
      if (dictation.engine === 'whisper') {
        r.append(setLine(t('settings.dictation.label'), t('settings.dictation.desc'),
          choice([['base', t('settings.dictation.base')], ['small', t('settings.dictation.small')]] as ['base' | 'small', string][], st.dictation.model, (v) => { st.dictation.model = v; draw(); })));
      }
      const folder = joinPath(dir, 'Projects');
      const pr = pathRow(folder, t('common.open'), () => invoke('open_folder', { path: folder }).catch((x) => toast(String(x))));
      pr.classList.add('narrow');
      r.append(setLine(t('settings.projects.label'), t('settings.projects.desc'), pr));
      const again = el('button', 'btn-sm', resetGuide ? t('settings.guide.queued') : t('settings.guide.again')); again.disabled = resetGuide;
      again.onclick = () => { st.guide = { welcomeSeen: false, jobCreated: false, started: false, finished: false }; resetGuide = true; draw(); };
      r.append(setLine(t('settings.guide.label'), t('settings.guide.desc'), again));
    } else if (settingsTab === 'agents') {
      const head = el('div', 'tab-head'); head.append(el('span', 'muted', t('settings.agents.intro')), checkAgainButton('btn-sm'));
      pane.append(head);
      for (const ag of AGENTS) {
        const c = st.agents[ag];
        const s = agentStatus?.[ag];
        const card = el('div', `acard ${ag}${c.enabled ? '' : ' off'}`);
        const line = el('div', 'acard-head');
        line.append(el('i', `dot ${ag}`), el('strong', 'acard-name', AGENT_NAME[ag]), statusWithInfo(ag, c.enabled), el('span', 'grow'),
          toggle(c.enabled, `${AGENT_NAME[ag]} · ${t('settings.agents.enabled')}`, (v) => { c.enabled = v; draw(); }));
        card.append(line);
        const info = s?.installed ? [s.version ? t('agent.version', { v: s.version }) : '', sourceLabel(s), planLabel(ag)].filter(Boolean).join(' · ') : '';
        if (info) card.append(el('div', 'muted small', info));
        card.append(agentActions(ag, true, c.enabled));
        const shown = c.path || s?.path || '';
        card.append(pathRow(shown, t('common.change'), async () => {
          const f = await open({ multiple: false, directory: false, title: t('agent.path.pickTitle', { agent: AGENT_NAME[ag] }) });
          if (typeof f === 'string') { c.path = f; draw(); }
        }, c.path ? () => { c.path = ''; draw(); } : undefined));
        if (c.path !== (settings.agents[ag].path ?? '')) card.append(el('div', 'muted small', t('agent.path.unsaved')));
        pane.append(card);
      }
    } else if (settingsTab === 'capabilities') {
      const head = el('div', 'tab-head'); head.append(el('span', 'muted', t('caps.intro'))); pane.append(head);
      for (const k of CAP_KEYS) pane.append(capRow(st, k, draw));
    } else if (settingsTab === 'quota') {
      const head = el('div', 'tab-head'); head.append(el('span', 'muted', t('settings.quota.intro'))); pane.append(head);
      const grid = el('div', 'qgrid'); pane.append(grid);
      for (const ag of AGENTS) {
        const c = st.agents[ag];
        const card = el('div', `qcard ${ag}${c.enabled ? '' : ' off'}`);
        const h = el('div', 'acard-head'); h.append(el('i', `dot ${ag}`), el('strong', 'acard-name', AGENT_NAME[ag]));
        if (!c.enabled) h.append(el('span', 'muted small', t('agent.off')));
        card.append(h);
        const rows = el('div', 'set-rows'); card.append(rows);
        rows.append(setLine(t('settings.quota.newJob'), '', numBox(c.minLeft5h, 0, 90, (v) => (c.minLeft5h = v))));
        rows.append(setLine(t('settings.quota.weekly'), '', numBox(c.stopLeftWeekly, 0, 50, (v) => (c.stopLeftWeekly = v))));
        rows.append(setLine(t('settings.quota.whenLow'), '',
          choice([['wait', t('settings.quota.wait')], ['handover', t('settings.quota.handover')]] as ['wait' | 'handover', string][], c.whenLow, (v) => {
            c.whenLow = v;
            // the fallback starts as the other agents in the usual order; the list below reorders them
            c.fallbackOrder = v === 'handover' ? AGENTS.filter((x) => x !== ag) : [];
            draw();
          }, true), true));
        if (c.whenLow === 'handover') {
          const others = AGENTS.filter((x) => x !== ag);
          const order = [...c.fallbackOrder.filter((x) => others.includes(x)), ...others.filter((x) => !c.fallbackOrder.includes(x))];
          const list = el('div', 'order-list');
          order.forEach((x, i) => {
            const item = el('div', 'order-item');
            const move = (d: number) => {
              const next = [...order]; [next[i], next[i + d]] = [next[i + d], next[i]];
              c.fallbackOrder = next; draw();
            };
            const up = el('button', 'icon-btn', '↑'); up.title = t('settings.quota.orderUp'); up.disabled = i === 0; up.onclick = () => move(-1);
            const down = el('button', 'icon-btn', '↓'); down.title = t('settings.quota.orderDown'); down.disabled = i === order.length - 1; down.onclick = () => move(1);
            item.append(el('i', `dot ${x}`), el('span', 'grow', `${i + 1}. ${AGENT_NAME[x]}`), up, down);
            list.append(item);
          });
          rows.append(setLine(t('settings.quota.order'), t('settings.quota.orderDesc'), list, true));
        }
        rows.append(setLine(t('settings.quota.handoverAt'), '', numBox(c.handoverWhenLeft, 0, 100, (v) => (c.handoverWhenLeft = v), c.whenLow !== 'handover')));
        grid.append(card);
      }
    } else if (settingsTab === 'team') {
      const tm = group(t('settings.team.members'));
      tm.append(setLine(t('settings.team.limit'), t('settings.team.limitDesc'), numBox(st.team.roleBlockUsed, 50, 100, (v) => (st.team.roleBlockUsed = v))));
      tm.append(setLine(t('settings.team.out'), t('settings.team.outDesc'),
        choice([['leadDoesIt', t('settings.team.leadDoes')], ['otherRole', t('settings.team.otherRole')]] as ['leadDoesIt' | 'otherRole', string][], st.team.roleFallback, (v) => { st.team.roleFallback = v; draw(); })));
      const l = group(t('settings.team.leadCap'));
      const leadOn = st.team.fallbackLeadUsed < 100;
      l.append(setLine(t('settings.team.backup'), t('settings.team.backupDesc'),
        toggle(leadOn, t('settings.team.backup'), (v) => { st.team.fallbackLeadUsed = v ? 90 : 100; draw(); })));
      l.append(setLine(t('settings.team.backupAt'), t('settings.team.backupAtDesc'),
        numBox(st.team.fallbackLeadUsed, 50, 99, (v) => (st.team.fallbackLeadUsed = v), !leadOn)));
      const p = group(t('settings.team.plannerCap'));
      p.append(setLine(t('settings.team.switch'), t('settings.team.switchDesc'), numBox(st.planner.switchBelowLeft, 0, 90, (v) => (st.planner.switchBelowLeft = v))));
      const customPlanner = planner.agent !== 'claude' || planner.model !== null || (planner.effort ?? 'medium') !== 'medium';
      if (customPlanner) p.append(el('div', 'set-note', t('settings.team.current', { pick: pickLine(planner.agent, planner.model ?? defaultPlanner(planner.agent), planner.effort) })));
    } else {
      const r = plain();
      r.append(setLine(t('settings.theme.label'), t('settings.theme.desc'),
        choice([['system', t('settings.theme.system')], ['light', t('settings.theme.light')], ['dark', t('settings.theme.dark')]] as [ThemeChoice, string][], st.appearance.theme, (v) => { st.appearance.theme = v; applyTheme(v); draw(); })));
      const langs: [string, string][] = [['system', t('settings.theme.system')], ...LANGS.map((x) => [x, LANGUAGE_NAMES[x]] as [string, string])];
      const sel = dropdown(langs, st.appearance.language as string, (v) => { st.appearance.language = v as 'system' | Lang; }, t('settings.language.label'));
      if (openLangDemo) { openLangDemo = false; window.setTimeout(() => sel.openList(), 300); }
      r.append(setLine(t('settings.language.label'), t('settings.language.desc'), sel));
    }
  };
  draw();
  redrawAgentTab = () => { if (settingsTab === 'agents') draw(); };
  const before = settings.appearance.theme;
  const beforeLang = settings.appearance.language;
  let saved = false;
  const save = el('button', 'primary', t('common.save'));
  save.onclick = async () => {
    try {
      if (pick !== defaultEffort) await invoke('set_default_effort', { dir, effort: pick });
      const pathChanged = AGENTS.some((a) => (st.agents[a].path ?? '') !== (settings.agents[a].path ?? ''));
      settings = mergeSettings(await invoke<Settings>('save_settings', { dir, settings: st }));
      if (pathChanged) void checkAgents(true);
      await loadDictationInfo();
    } catch (e) { toast(String(e)); return; }
    saved = true; defaultEffort = pick; applyTheme(settings.appearance.theme);
    // a new language redraws everything: reload the window
    if (settings.appearance.language !== beforeLang) { location.reload(); return; }
    closeDialog(); toast(t('settings.saved'));
    lastRowsKey = ''; await refresh(); reopenDrawer();
    if (resetGuide) maybeShowWelcome(true);
  };
  const box = openDialog(t('settings.title'), t('settings.sub'), [bar, pane], [save]);
  box.classList.add('wide');
  // closing without saving puts a previewed theme back
  onDialogClose = () => { redrawAgentTab = null; capAdding = null; if (!saved) applyTheme(before); };
}

/** "Claude · Opus 5.5 · Orta · ekip: 3 rol" — the model and effort the engine will use, defaults included. */
function runsWith(i: Item) {
  const a = i.agentEffective;
  const line = pickLine(a, i.model ?? defaultModel(a)?.id ?? null, i.effort ?? defaultEffort);
  const n = i.team?.roles.length ?? 0;
  return n ? tp('start.runsLead', n, { line }) : t('start.runsSolo', { line });
}

function showStart(agent: Agent | null) {
  // model names come from the live lists; read them first (a failed read still opens the dialog)
  if (!models) { void loadModels().catch(() => {}).finally(() => { if (models) showStart(agent); else showStartNow(agent); }); return; }
  showStartNow(agent);
}
function showStartNow(agent: Agent | null) {
  const all = (snap?.items ?? []).filter((i) => i.state === 'waiting' && (!agent || i.agentEffective === agent));
  const waiting = all.filter((i) => isOn(i.agentEffective));
  const parked = all.length - waiting.length;   // jobs of an agent switched off in Ayarlar stay waiting
  if (!waiting.length) { toast(agent ? t('start.noneAgent', { agent: AGENT_NAME[agent] }) : t('start.none')); return; }
  // every agent that will spend quota: the jobs' own and their teammates'
  const used = new Set<Agent>(waiting.flatMap((i) => [i.agentEffective, ...(i.team?.roles ?? []).map((r) => r.agent)]));
  const agents = AGENTS.filter((a) => used.has(a));
  const teams = waiting.filter((i) => i.team?.roles.length).length;
  const rows: [string, string, string?][] = [
    [t('start.jobs'), `${tp('count.jobs', waiting.length)} · ${settings.general.parallel > 1 && waiting.length > 1 ? t('start.upTo', { n: Math.min(settings.general.parallel, waiting.length) }) : t('start.oneByOne')}${teams ? ' · ' + t('start.teamParallel') : ''}`],
    ...agents.map(quotaFact),
  ];
  // exactly what each job runs with (defaults written out), so nothing is a guess
  for (const i of waiting.slice(0, 6)) rows.push([i.title, runsWith(i)]);
  if (waiting.length > 6) rows.push(['…', tp('start.moreJobs', waiting.length - 6)]);
  if (parked) rows.push([t('start.willWait'), tp('start.parked', parked), 'lvl-warn']);
  rows.push([t('start.longQueue'), t('start.longQueueText')]);
  const ok = el('button', 'primary', agent ? t('start.btnAgent', { agent: AGENT_NAME[agent] }) : t('btn.start'));
  ok.onclick = () => void startQueue(Math.min(settings.general.parallel, waiting.length), agent, []);
  openDialog(agent ? t('start.titleAgent', { agent: AGENT_NAME[agent] }) : t('start.title'),
    agent ? t('start.subAgent') : t('start.sub'), [facts(rows)], [ok]);
}

function showParallel() {
  const waiting = (snap?.items ?? []).filter((i) => i.state === 'waiting' && isOn(i.agentEffective));
  if (waiting.length < 2) { toast(t('parallel.few')); return; }
  // Preselect up to 3 jobs that work in different folders.
  const picked = new Set<string>(); const folders = new Set<string>();
  for (const it of waiting) {
    const f = (it.cwd ?? it.workDir).toLowerCase();
    if (picked.size < 3 && !folders.has(f)) { picked.add(it.id); folders.add(f); }
  }
  const list = el('div', 'list');
  const warn = el('div', 'sub lvl-warn');
  const ok = el('button', 'primary', '');
  const update = () => {
    const sel = waiting.filter((i) => picked.has(i.id));
    const dirs = sel.map((i) => (i.cwd ?? i.workDir).toLowerCase());
    const clash = dirs.length !== new Set(dirs).size;
    warn.textContent = clash ? t('parallel.clash') : '';
    ok.textContent = tp('parallel.btn', sel.length);
    ok.disabled = sel.length < 2 || sel.length > 5;
  };
  for (const it of waiting) {
    const li = el('label', 'li check');
    const cb = el('input'); cb.type = 'checkbox'; cb.checked = picked.has(it.id);
    cb.onchange = () => { if (cb.checked) picked.add(it.id); else picked.delete(it.id); update(); };
    const grow = el('div', 'grow');
    grow.append(el('div', 'job-title ellipsis', it.title), el('div', 'job-sub ellipsis', it.cwd ?? it.workDir));
    li.append(cb, modelChip(it), grow); list.append(li);
  }
  const agents = [...new Set(waiting.map((i) => i.agentEffective))] as Agent[];
  ok.onclick = () => { const ids = waiting.filter((i) => picked.has(i.id)).map((i) => i.id); void startQueue(ids.length, null, ids); };
  update();
  openDialog(t('btn.parallel'), t('parallel.sub'), [list, warn, facts(agents.map(quotaFact))], [ok]);
}

function showStop(now: boolean) {
  const running = (snap?.items ?? []).filter((i) => i.state === 'running');
  const ok = el('button', now ? 'bad' : 'warn', now ? t('btn.stopNow') : t('btn.stopAfter'));
  ok.onclick = async () => {
    closeDialog();
    try { await invoke('stop_queue', { dir, now }); toast(now ? t('stop.cutting') : t('stop.after')); } catch (e) { toast(String(e)); }
  };
  openDialog(now ? t('btn.stopNow') : t('btn.stopAfter'),
    now ? t('stop.subNow') : t('stop.subAfter'),
    [facts([[t('stop.running'), running.length ? running.map((r) => r.title).join(' · ') : t('stop.none')],
      [t('stop.waiting'), tp('stop.waitingText', (snap?.items ?? []).filter((i) => i.state === 'waiting').length)]])], [ok]);
}
function showRemove() {
  const dlg = $('dialog'); dlg.replaceChildren();
  const box = el('div', 'box');
  box.append(el('h3', '', t('remove.title')), el('div', 'sub', t('remove.sub')));
  const list = el('div', 'list');
  const fill = () => {
    list.replaceChildren();
    const items = (snap?.items ?? []).filter((i) => i.state !== 'running');
    if (!items.length) { list.append(el('span', 'muted', t('remove.empty'))); return; }
    for (const it of items) {
      const li = el('div', 'li'); const grow = el('div', 'grow');
      grow.append(el('div', 'job-title ellipsis', it.title), el('div', 'job-sub ellipsis', `${it.state === 'done' ? t('remove.donePrefix') : it.state === 'failed' ? t('remove.failedPrefix') : ''}${it.file}`));
      const btn = el('button', it.state === 'done' ? '' : 'bad', it.state === 'done' ? t('remove.fromList') : t('remove.remove'));
      btn.onclick = async () => {
        if (snap?.demo) { toast(t('demo.noChange')); return; }
        try { await invoke('remove_item', { dir, id: it.id }); await refresh(); fill(); syncClear(); } catch (e) { toast(String(e)); }
      };
      li.append(modelChip(it), grow, btn); list.append(li);
    }
  };
  // All finished jobs off the list at once (their files stay in Done, their logs and reports are kept).
  const clearDone = el('button', '');
  const syncClear = () => {
    const n = (snap?.items ?? []).filter((i) => i.state === 'done').length;
    clearDone.hidden = n === 0; clearDone.textContent = t('remove.allDone', { n });
  };
  clearDone.onclick = async () => {
    if (snap?.demo) { toast(t('demo.noChange')); return; }
    clearDone.disabled = true;
    for (const it of (snap?.items ?? []).filter((i) => i.state === 'done')) {
      try { await invoke('remove_item', { dir, id: it.id }); } catch (e) { toast(String(e)); break; }
    }
    clearDone.disabled = false;
    await refresh(); fill(); syncClear();
  };
  const fillAll = () => { fill(); syncClear(); };
  fillAll();
  const actions = el('div', 'actions'); const done = el('button', '', t('common.done')); done.onclick = closeDialog; actions.append(clearDone, done);
  box.append(list, actions); dlg.append(box); dlg.hidden = false;
  dlg.onclick = (e) => { if (e.target === dlg) closeDialog(); };
}

// ---------------------------------------------------------------- render
function render(s: Snapshot) {
  if (s.demo) s.items = s.items.map(applyDemoPatch);
  // A job that just finished opens its panel with the run summary (unless something else is open).
  const before = new Map((snap?.items ?? []).map((i) => [i.id, i.state]));
  // an orchestrator job whose plan just became ready says so
  const phases = new Map((snap?.items ?? []).map((i) => [i.id, i.phase]));
  if (snap) for (const i of s.items) if (i.phase === 'awaitingApproval' && phases.get(i.id) !== 'awaitingApproval') toast(t('orch.planReadyToast', { title: i.title }));
  const finished = s.items.find((i) => before.get(i.id) === 'running' && (i.state === 'done' || i.state === 'failed'));
  snap = s;
  if (s.items.some((i) => i.state === 'done' && before.get(i.id) === 'running')) markGuide('finished');
  if (finished && $('drawer').hidden && $('dialog').hidden) window.setTimeout(() => openDrawer(finished), 0);
  $('demo-tag').hidden = !s.demo;
  const pill = $('pill'); pill.classList.toggle('running', s.running); $('pill-text').textContent = s.running ? t('pill.running') : t('pill.stopped');
  const waiting = s.items.filter((i) => i.state === 'waiting');
  // the band says only what needs attention: a stop on its way or a quota wait (the engine writes it)
  const banner = s.running ? s.note ?? '' : '';
  $('banner').textContent = banner; $('banner').hidden = !banner;

  const done = s.items.filter((i) => i.state === 'done').length, total = s.items.length;
  // a running team job counts by the share of its tasks that ended (never a whole job until it is done)
  const partial = s.items.reduce((n, i) => n + (i.state === 'running' && i.tasks?.started ? Math.min(0.95, (i.tasks.done + i.tasks.failed) / i.tasks.started) : 0), 0);
  const pct = total ? Math.round((100 * (done + partial)) / total) : 0;
  $('pct').textContent = pctText(pct);
  $('count').textContent = tp('progress.count', total, { done, total });
  const circ = 2 * Math.PI * 43;
  // inline style: a CSS rule would override the attribute; it starts at the top and fills clockwise
  $('ring-fill').style.strokeDasharray = `${(circ * pct) / 100} ${circ}`;
  $('ring-fill').style.opacity = pct ? '1' : '0';   // a round cap would draw a dot at 0%
  const running = s.items.filter((i) => i.state === 'running');
  // only while something runs: the ring and the count say the rest
  const now = $('now-text');
  now.replaceChildren();
  if (running.length) {
    now.append(el('span', 'now-cap', t('progress.now')), el('span', 'now-title', running[0].title));
    if (running.length > 1) now.append(el('span', 'now-cap', tp('progress.more', running.length - 1)));
    now.title = running.map((r) => r.title).join('\n');
  }

  const count = (a: Agent) => waiting.filter((i) => i.agentEffective === a).length;
  renderQuota($('quota-codex'), 'codex', s.quota.codex, count('codex'));
  renderQuota($('quota-claude'), 'claude', s.quota.claude, count('claude'));
  renderQuota($('quota-antigravity'), 'antigravity', s.quota.antigravity, count('antigravity'), s.quota.antigravityThird);
  const readAt = Math.max(s.quota.codex?.readAt ?? 0, s.quota.claude?.readAt ?? 0, s.quota.antigravity?.readAt ?? 0);
  $('quota-age').textContent = readAt ? t('quota.updated', { when: hhmm(new Date(readAt * 1000)) }) : '';
  $('quota-age').title = t('quota.autoTip');

  renderRows(s.items);
  renderEvents(s.events);
  ($('btn-codex') as HTMLButtonElement).disabled = s.running || !count('codex');
  ($('btn-claude') as HTMLButtonElement).disabled = s.running || !count('claude');
  ($('btn-antigravity') as HTMLButtonElement).disabled = s.running || !count('antigravity');
  const par = $('btn-parallel') as HTMLButtonElement;
  const runnable = waiting.filter((i) => isOn(i.agentEffective));
  par.disabled = s.running || runnable.length < 2;
  par.title = s.running ? t('parallel.tipRunning')
    : runnable.length < 2 ? t('parallel.tipFew')
    : t('parallel.tip');
  ($('btn-start') as HTMLButtonElement).disabled = s.running || !runnable.length;
  ($('btn-stop-after') as HTMLButtonElement).disabled = !s.running;
  ($('btn-stop-now') as HTMLButtonElement).disabled = !s.running;
}

let quotaBusy = false;
async function refreshQuota(claude: boolean) {
  if (snap?.demo || quotaBusy || !dir) return;
  quotaBusy = true;
  const btn = $('quota-refresh') as HTMLButtonElement;
  btn.disabled = true; btn.textContent = '…';
  try {
    const q = await invoke<Snapshot['quota']>('refresh_quota', { dir, claude });
    if (snap) { snap.quota = q; render(snap); }
  } catch (e) { toast(t('quota.readFailed', { err: String(e) })); }
  finally { quotaBusy = false; btn.disabled = false; btn.textContent = '↻'; }
}

async function refresh() {
  if (!dir) return;
  try { render(await invoke<Snapshot>('snapshot', { dir })); } catch (e) { toast(t('queue.readFailed', { err: String(e) })); }
}

const PROMPT_EXTS = ['md', 'markdown', 'txt', 'docx', 'pdf'];

async function addPaths(paths: string[]) {
  if (!paths.length) return;
  if (snap?.demo) { toast(t('demo.noFiles')); return; }
  try {
    const r = await invoke<AddResult>('add_files', { dir, paths });
    if (r.added.length) markGuide('jobCreated');
    toast(r.skipped.length ? tp('add.addedSkipped', r.added.length, { list: r.skipped.join(', ') }) : tp('add.added', r.added.length));
    lastRowsKey = ''; await refresh();
  } catch (e) { toast(String(e)); }
}

/** Waiting or failed job under a drop position (physical px): its row, or its open panel. */
function dropTarget(pos: { x: number; y: number } | undefined): { item: Item; el: HTMLElement } | null {
  if (!pos || !snap) return null;
  const r = window.devicePixelRatio || 1;
  const stack = document.elementsFromPoint(pos.x / r, pos.y / r);
  const drawer = $('drawer');
  let item: Item | undefined; let host: HTMLElement | undefined;
  if (!drawer.hidden) {
    // With the panel open, the rows behind the scrim are not targets.
    if (!stack.includes(drawer)) return null;
    item = snap.items.find((i) => i.id === drawerId); host = drawer.querySelector<HTMLElement>('.attachments') ?? drawer;
  } else {
    const row = stack.find((n): n is HTMLElement => n instanceof HTMLElement && n.classList.contains('row') && !!n.dataset.id);
    item = row && snap.items.find((i) => i.id === row.dataset.id); host = row;
  }
  return item && host && (item.state === 'waiting' || item.state === 'failed') ? { item, el: host } : null;
}

async function attachPaths(it: Item, paths: string[]) {
  if (!paths.length) return;
  try {
    const r = await invoke<AddResult>('add_attachments', { dir, id: it.id, paths });
    toast(`${tp('att.added', r.added.length, { title: it.title })}${r.skipped.length ? t('att.skipped', { list: r.skipped.join(', ') }) : ''}`);
  } catch (e) { toast(String(e)); return; }
  lastRowsKey = ''; await refresh(); reopenDrawer();
}

// ---------------------------------------------------------------- wiring
/** Fills every `data-i18n*` element of index.html and the dynamic placeholders; runs once, right after setLang. */
function applyI18n() {
  document.documentElement.lang = lang();
  document.querySelectorAll<HTMLElement>('[data-i18n]').forEach((n) => { n.textContent = t(n.dataset.i18n as MessageKey); });
  const attrs: [string, string][] = [['data-i18n-title', 'title'], ['data-i18n-placeholder', 'placeholder'], ['data-i18n-aria-label', 'aria-label']];
  for (const [data, attr] of attrs) {
    document.querySelectorAll<HTMLElement>(`[${data}]`).forEach((n) => n.setAttribute(attr, t(n.getAttribute(data) as MessageKey)));
  }
  $('btn-codex').title = t('start.titleAgent', { agent: AGENT_NAME.codex });
  $('btn-claude').title = t('start.titleAgent', { agent: AGENT_NAME.claude });
  $('btn-antigravity').title = t('start.titleAgent', { agent: AGENT_NAME.antigravity });
  $('pct').textContent = pctText(0);
  $('count').textContent = tp('progress.count', 0, { done: 0, total: 0 });
}

/** The UI language: the app resolves "system" from the OS; in a plain browser the browser's languages decide. */
async function resolveUiLang(): Promise<Lang> {
  try {
    const l = await invoke<string>('ui_language');
    if ((LANGS as readonly string[]).includes(l)) return l as Lang;
  } catch { /* not running inside the app */ }
  return resolveLang(navigator.languages?.length ? navigator.languages : [navigator.language]);
}

async function main() {
  setLang(await resolveUiLang());
  applyI18n();
  ($('logo') as HTMLImageElement).src = logoUrl;
  const forced = await invoke<ThemeChoice | null>('forced_theme');
  applyTheme(forced ?? storedTheme());
  $('events-clear').onclick = async () => {
    try { await invoke('clear_events', { dir }); lastRowsKey = ''; await refresh(); } catch (e) { toast(String(e)); }
  };
  $('win-min').onclick = () => win.minimize();
  $('win-max').onclick = () => win.toggleMaximize();
  $('win-close').onclick = () => win.close();
  $('btn-settings').onclick = showSettings;
  $('btn-folder').onclick = () => invoke('open_folder', { path: dir }).catch((e) => toast(String(e)));
  $('btn-add').onclick = openComposer;
  $('btn-files').onclick = async () => {
    const picked = await open({ multiple: true, title: t('files.pickTitle'), filters: [{ name: t('dialog.promptFilter'), extensions: PROMPT_EXTS }] });
    await addPaths(Array.isArray(picked) ? picked : picked ? [picked] : []);
  };
  $('btn-remove').onclick = showRemove;
  $('btn-start').onclick = () => showStart(null);
  $('btn-codex').onclick = () => showStart('codex');
  $('btn-claude').onclick = () => showStart('claude');
  $('btn-antigravity').onclick = () => showStart('antigravity');
  watchBottomBar();
  $('btn-parallel').onclick = showParallel;
  $('btn-stop-after').onclick = () => showStop(false);
  $('btn-stop-now').onclick = () => showStop(true);
  $('scrim').onclick = closeDrawer;
  window.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    if (!$('confirm').hidden) { closeConfirm(); return; }
    closeDialog(); closeDrawer();
  });

  // Files dropped on a waiting/failed job's row (or on its open panel) become its attachments;
  // anywhere else they join the queue as new jobs.
  const clearTarget = () => document.querySelectorAll('.attach-target').forEach((n) => n.classList.remove('attach-target'));
  await getCurrentWebview().onDragDropEvent((e) => {
    const p = e.payload;
    clearTarget();
    if (p.type === 'leave') { $('drop').hidden = true; return; }
    // The new-job panel takes every drop as an attachment of the draft.
    if (composerOpen) {
      $('drawer').classList.toggle('attach-target', p.type !== 'drop');
      if (p.type === 'drop') void addDraftFiles(p.paths);
      return;
    }
    const target = dropTarget(p.position);
    if (p.type === 'drop') {
      $('drop').hidden = true;
      if (target) void attachPaths(target.item, p.paths); else void addPaths(p.paths);
      return;
    }
    target?.el.classList.add('attach-target');
    $('drop').hidden = !!target;
  });

  dir = await invoke<string>('default_dir');
  try { defaultEffort = await invoke<string>('default_effort', { dir }); } catch { /* keep medium */ }
  try { settings = mergeSettings(await invoke<Settings>('settings', { dir })); } catch { /* defaults */ }
  try { capDefaults = await invoke<Partial<Record<CapKey, CapPick[]>>>('capability_defaults'); } catch { /* no "Back to default" */ }
  void listen<{ id: number; line: string }>('agent-action-progress', (e) => onActionProgress(e.payload)).catch(() => { /* not inside the app */ });
  void listen<ActionDone>('agent-action-done', (e) => onActionDone(e.payload)).catch(() => { /* not inside the app */ });
  await loadDictationInfo();
  // an older window kept the theme only in the browser store; the settings file wins once it names one
  if (!forced) applyTheme(settings.appearance.theme === 'system' ? storedTheme() : settings.appearance.theme);
  await refresh();
  const demoOpen = await invoke<{ row: number | null; dialog: string | null } | null>('demo_open');
  initGuide(demoOpen?.dialog ?? null);
  if (snap) { lastRowsKey = ''; render(snap); }
  void checkAgents(false).then(() => { if (!maybeShowWelcome(demoOpen?.dialog === 'welcome')) maybeShowSetup(); });
  $('update-pill').onclick = showUpdate;
  void getVersion().then((v) => { appVersion = v; }).catch(() => { /* not inside the app */ });
  scheduleUpdateCheck();
  window.addEventListener('focus', () => {
    // back from a sign-in window: look again at once
    const waiting = [...actionRuns.values()].some((r) => r.phase === 'done' && r.reason === 'terminal');
    if (waiting) void checkAgents(true, true);
    else if (agentCheckedAt && Date.now() - agentCheckedAt > 10 * 60 * 1000) void checkAgents(true);
  });
  if ((demoOpen?.dialog === 'suggest' || demoOpen?.dialog === 'suggest-edit') && demoOpen.row && snap?.items[demoOpen.row - 1]) {
    // a sample suggestion with a second opinion, and the ⚙ settings open (screenshots only)
    const it = snap.items[demoOpen.row - 1];
    const roles: SuggestedRole[] = [
      { name: t('demo.role.images'), agent: 'codex', model: 'gpt-6.2-sol', effort: 'high', why: t('demo.why.images') },
      { name: t('demo.role.ui'), agent: 'claude', model: 'sonnet', effort: 'high', why: t('demo.why.ui') },
      { name: t('demo.role.review'), agent: 'codex', model: 'gpt-6.1-terra', effort: 'medium', why: t('demo.why.review') },
    ];
    const lead: Pick3 = { agent: 'claude', model: 'opus', effort: 'high' };
    advice.set(it.id, {
      primary: { suggestion: { lead, roles, summary: t('demo.sum.main') }, by: { agent: 'claude', model: 'sonnet', effort: 'medium' } },
      alternative: { suggestion: { lead, roles: roles.slice(0, 2), summary: t('demo.sum.alt') }, by: { agent: 'codex', model: 'gpt-6.2-sol', effort: 'medium' } },
      same: false, errors: [],
    });
    if (demoOpen.dialog === 'suggest-edit') cardEditing = it.id + ':p'; else plannerOpen = true;
  }
  if (demoOpen?.row && snap?.items[demoOpen.row - 1]) { await loadModels(); openDrawer(snap.items[demoOpen.row - 1]); }
  if (demoOpen?.dialog === 'team') window.setTimeout(() => document.querySelector('.drawer .team .lead-row')?.scrollIntoView({ block: 'start' }), 1500);
  else if (demoOpen?.dialog === 'suggest' || demoOpen?.dialog === 'suggest-edit') window.setTimeout(() => document.querySelector('.drawer .suggest-btn')?.scrollIntoView({ block: 'start' }), 2500);
  else if (demoOpen?.dialog === 'new') { await loadModels(); openComposer(); }
  else if (demoOpen?.dialog === 'orchestra' || demoOpen?.dialog === 'swarm') {
    // the new-job panel with the orchestrator and a mixed pool (screenshots only)
    await loadModels();
    draft = { ...emptyDraft(), orch: true, chosen: true, title: t('demo.orch.title'), prompt: t('demo.orch.prompt'), orchestra: demoOpen.dialog === 'swarm' ? {
      mode: 'swarm', lead: { agent: 'claude', model: 'opus', effort: null },
      workers: [{ agent: 'antigravity', model: 'gemini-4-neon', effort: null, count: 0, capability: null }],
      approvePlan: false, isolation: 'auto', test: null,
    } : {
      mode: 'orchestra', lead: { agent: 'claude', model: 'opus', effort: 'high' },
      workers: [
        { agent: 'codex', model: 'gpt-6.2-sol', effort: null, count: 1, capability: 'frontend' },
        { agent: 'codex', model: 'gpt-6.1-terra', effort: null, count: 1, capability: null },
        { agent: 'antigravity', model: 'gemini-4-hydrogen', effort: null, count: 1, capability: 'testing' },
      ],
      approvePlan: true, isolation: 'auto', test: 'npm test',
    } };
    openComposer();
    window.setTimeout(() => document.querySelector('.drawer .mode-row')?.scrollIntoView({ block: 'start' }), 1500);
  }
  else if (demoOpen?.dialog === 'plan') {
    const it = snap?.items.find((i) => i.phase === 'awaitingApproval');
    if (it) { await loadModels(); await openPlanFor(it); }
  }
  else if (demoOpen?.dialog === 'snapshots') window.setTimeout(() => document.querySelector('.drawer .snaps')?.scrollIntoView({ block: 'start' }), 1500);
  else if (demoOpen?.dialog?.startsWith('settings')) { await loadModels(); const parts = demoOpen.dialog.split(':'); settingsTab = parts[1] ?? 'general'; openLangDemo = parts[2] === 'open'; showSettings(); }
  else if (demoOpen?.dialog === 'start') showStart(null);
  else if (demoOpen?.dialog === 'parallel') showParallel();
  else if (demoOpen?.dialog === 'stop') showStop(true);
  void loadModels();   // cached for 6 h; a live read only when stale
  // Quotas refresh on their own every minute:
  // - Codex: read live every minute (free).
  // - Claude: running jobs and Claude Code's status line (`dawnrun-app --statusline`) write it on every reply
  //   and the snapshot (every 4 s) shows it; when nothing fresh arrived for 5 min, Claude Code's own `/usage`
  //   is read (free, no model turn; its server rate-limits frequent calls). ↻ reads it now.
  const claudeStale = () => { const t = snap?.quota.claude?.readAt ?? 0; return Date.now() / 1000 - t > 5 * 60; };
  const quotaTick = (forceClaude = false) => refreshQuota(forceClaude || claudeStale());
  $('quota-refresh').onclick = () => void quotaTick(true);
  void quotaTick();
  window.setInterval(() => void quotaTick(), 60 * 1000);
  window.setInterval(refresh, 4000);
  window.setInterval(pollOrchestra, 2500);   // an open orchestrator job panel follows its waves
}
void main();

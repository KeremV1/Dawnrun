// Dawnrun window. Data comes from the Rust side (`snapshot`); this file only renders and forwards actions.
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { open } from '@tauri-apps/plugin-dialog';
import logoUrl from '../assets/dawnrun-256.png';

type Agent = 'codex' | 'claude';
type State = 'waiting' | 'running' | 'done' | 'failed';

interface Item {
  id: string; file: string; title: string; agent: string | null; model: string | null; effort: string | null; cwd: string | null;
  state: State; thread: string | null; runs: number; fails: number; added: string | null; started: string | null; ended: string | null;
  result: string | null; attachments: string[]; team?: Team | null; handed_from?: string | null;
  agentEffective: Agent; activity: string | null; workDir: string;
  tasks: { started: number; done: number; failed: number } | null;
}
interface QuotaWindow { left: number | null; resets: number | string | null }
interface AgentQuota { fiveHour: QuotaWindow; weekly: QuotaWindow; readAt: number | null }
interface EventView { time: string; text: string; agent: Agent | null }
interface Snapshot {
  dir: string; demo: boolean; running: boolean; note: string | null; items: Item[];
  quota: { codex: AgentQuota | null; claude: AgentQuota | null }; events: EventView[];
}
interface AddResult { added: string[]; skipped: string[] }

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const AGENT_NAME: Record<Agent, string> = { codex: 'Codex', claude: 'Claude' };
const AGENTS: Agent[] = ['codex', 'claude'];
/** "↪ Codex'ten devralındı" for a job handed over from another agent, else ''. */
function handedText(from: string | null | undefined): string {
  if (from !== 'codex' && from !== 'claude') return '';
  return `↪ ${AGENT_NAME[from]}${from === 'codex' ? "'ten" : "'dan"} devralındı`;
}
/** An agent switched off in Ayarlar keeps its jobs waiting; its choices are shown, faded and not clickable. */
const isOn = (a: Agent) => settings.agents[a]?.enabled ?? true;
const OFF = (a: Agent) => `${AGENT_NAME[a]} Ayarlar'da kapalı · işleri sırada bekler`;
const win = getCurrentWindow();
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
function toDate(v: number | string | null): Date | null {
  if (v === null || v === undefined) return null;
  if (typeof v === 'number') return new Date(v * 1000);
  const d = new Date(v.replace(' ', 'T'));
  return Number.isNaN(d.getTime()) ? null : d;
}
function until(d: Date | null): string {
  if (!d) return '';
  const mins = Math.ceil((d.getTime() - Date.now()) / 60000);
  if (mins <= 0) return 'şimdi';
  const h = Math.floor(mins / 60), m = mins % 60;
  if (h >= 24) return `${Math.floor(h / 24)} gün ${h % 24} sa sonra`;
  return h ? `${h} sa ${m} dk sonra` : `${m} dk sonra`;
}
const hhmm = (d: Date) => d.toLocaleTimeString('tr-TR', { hour: '2-digit', minute: '2-digit' });
const dayTime = (d: Date) => d.toLocaleString('tr-TR', { day: 'numeric', month: 'long', weekday: 'long', hour: '2-digit', minute: '2-digit' });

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
    val.textContent = `%${used}`; val.className = `val lvl-${level(left)}`;
    val.title = `%${used} kullanıldı · %${left} kaldı`;
    leftText = `%${left} kaldı · `;
  }
  bar.append(fill); row.append(bar, val);
  // short line under the bar; the full reset time is in the tooltip
  const d = toDate(w.resets);
  if (d || leftText) {
    const when = d ? (long ? d.toLocaleDateString('tr-TR', { day: 'numeric', month: 'short' }) : hhmm(d)) : '';
    const sub = el('span', 'sub', `${leftText}${when ? `yenilenir ${when}` : ''}`);
    if (d) sub.title = long ? `Sıfırlanma: ${dayTime(d)}` : `Sıfırlanma: ${hhmm(d)} · ${until(d)}`;
    row.append(sub);
  }
  return row;
}
function renderQuota(host: HTMLElement, agent: Agent, q: AgentQuota | null, waiting: number) {
  host.replaceChildren();
  const head = el('div', 'agent-head');
  head.append(el('i', `dot ${agent}`), el('span', '', AGENT_NAME[agent]));
  if (waiting) head.append(el('span', 'badge idle', `${waiting} iş bekliyor`));
  host.append(head);
  host.classList.toggle('inactive', !isOn(agent));
  host.title = isOn(agent) ? '' : OFF(agent);
  if (!isOn(agent)) head.append(el('span', 'soon', 'kapalı'));
  if (!q) { host.append(el('div', 'quota-empty', 'Kota henüz okunmadı.')); return; }
  host.append(quotaRow('5 saatlik', q.fiveHour, false), quotaRow('Haftalık', q.weekly, true));
}

// ---------------------------------------------------------------- rows
function modelChip(it: Item) {
  const a = it.agentEffective;
  // no model chosen = the default one (Claude Opus, Codex's newest Sol), shown as such
  const id = it.model ?? defaultModel(a)?.id ?? null;
  const known = id ? models?.[a]?.find((m) => m.id === id) : undefined;
  const name = known?.name ?? id ?? 'varsayılan model';
  const effort = it.effort ?? defaultEffort;
  const roles = it.team?.roles ?? [];
  if (roles.length) {
    // a team job: say so first, then who leads
    const c = el('span', 'chip team');
    c.append(el('i', 'dot team'), el('span', '', `Ekip · ${name} + ${roles.length}`));
    c.title = [
      'Ekip işi',
      `Yönetici: ${AGENT_NAME[a]} · ${name} · ${EFFORT_NAME[effort] ?? effort}`,
      ...roles.map((r) => `${r.name}: ${pickLine(r.agent, r.model ?? defaultModel(r.agent)?.id ?? null, r.effort ?? defaultEffort)}`),
    ].join('\n');
    return c;
  }
  const c = el('span', `chip ${a}${isOn(a) ? '' : ' inactive'}`);
  c.append(el('i', `dot ${a}`), el('span', '', `${name} · ${EFFORT_NAME[effort] ?? effort}`));
  c.title = `${AGENT_NAME[a]} · ${it.model ?? `${name} (varsayılan)`} · efor ${it.effort ?? `${effort} (varsayılan)`}${isOn(a) ? '' : `\n${OFF(a)}`}`;
  return c;
}
function stateBadge(it: Item) {
  const b = el('span');
  const t = (cls: string, text: string) => { b.className = `badge ${cls}`; b.append(el('span', '', text)); b.title = text; };
  switch (it.state) {
    case 'done': t('ok', '✓  Tamamlandı'); break;
    case 'failed': t('bad', it.result ? `Hata · ${it.result}` : 'Hata'); break;
    case 'running': t('run', `▶  ${it.activity ?? 'Çalışıyor'}`); break;
    default: t('idle', !isOn(it.agentEffective) ? `${AGENT_NAME[it.agentEffective]} kapalı · bekliyor` : it.thread ? 'Yarım · sürecek' : 'Bekliyor');
  }
  return b;
}
function progressBar(it: Item) {
  const bar = el('div', 'bar'); const f = el('i');
  const t = it.tasks;
  if (it.state === 'done') { f.style.width = '100%'; f.className = 'bg-ok'; }
  else if (it.state === 'failed') { f.style.width = '100%'; f.className = 'bg-bad'; }
  else if (it.state === 'running' && t && t.started > 0) {
    // a team job: the bar fills as the tasks the lead handed out end (the lead may add more later)
    const ended = t.done + t.failed;
    const pct = Math.round((ended / t.started) * 100);
    bar.classList.add('running', 'tasks');
    f.style.width = `${Math.max(pct, 4)}%`;
    const wrap = el('div', 'bar-wrap'); wrap.append(bar, el('span', 'bar-label', `${ended}/${t.started}`));
    wrap.title = `Ekip görevleri: ${t.started} verildi · ${t.done} bitti${t.failed ? ` · ${t.failed} sorunlu` : ''} · ${t.started - ended} sürüyor (%${pct})`;
    bar.append(f); return wrap;
  }
  else if (it.state === 'running') { bar.classList.add('running'); f.style.width = '100%'; }
  bar.append(f); return bar;
}
function renderRows(items: Item[]) {
  const key = JSON.stringify([models ? 1 : 0, items.map((i) => [i.id, i.state, i.agent, i.model, i.effort, i.activity, i.runs, i.title, i.attachments.length, i.team?.roles.length ?? 0, i.tasks?.started ?? 0, i.tasks?.done ?? 0, i.tasks?.failed ?? 0, i.handed_from ?? ''])]);
  if (key === lastRowsKey || dragging) return;
  lastRowsKey = key;
  const host = $('rows');
  host.replaceChildren();
  if (!items.length) {
    const e = el('div', 'empty');
    e.innerHTML = '<strong>Sırada iş yok.</strong><br>“＋ İş oluştur”a bas ya da .md / .pdf / .docx dosyalarını pencereye sürükle: her dosya ayrı bir iş olur, sonra sürükleyerek sırala.<br>Model ve efor dosyada yazmıyorsa satırdan seçilir.';
    host.append(e); return;
  }
  items.forEach((it, i) => {
    const row = el('div', `row row-grid${it.state === 'running' ? ' current' : ''}${it.state === 'waiting' ? '' : ' locked'}`);
    row.dataset.id = it.id;
    const order = el('div', 'order'); order.append(el('span', 'grip'), el('span', 'num', String(i + 1).padStart(2, '0')));
    const job = el('div', 'job');
    const title = el('span', 'job-title clamp2', it.title); title.title = it.title;
    const subText = [
      handedText(it.handed_from), it.team?.roles.length ? `ekip: ${it.team.roles.length} rol` : '', it.attachments.length ? `${it.attachments.length} ek` : '', it.file,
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
  if (!events.length) { host.append(el('p', 'muted small', 'Henüz olay yok.')); return; }
  [...events].reverse().slice(0, 60).forEach((e) => {
    const row = el('div', `ev${e.agent ? ' ' + e.agent : ''}`);
    row.append(el('i', `dot${e.agent ? ' ' + e.agent : ''}`), el('time', '', e.time), el('p', '', e.text));
    if (e.agent) row.title = AGENT_NAME[e.agent];
    host.append(row);
  });
}

// ---------------------------------------------------------------- drawer
interface ModelInfo { id: string; name: string; description: string; efforts: string[]; defaultEffort: string | null; isDefault: boolean }
type ListSource = 'live' | 'cache' | 'none';
interface ModelLists { codex: ModelInfo[]; claude: ModelInfo[]; codexSource: ListSource; claudeSource: ListSource }
interface Patch { agent?: string | null; model?: string | null; effort?: string | null; cwd?: string | null; team?: Team | null }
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
      .catch((e) => toast(`Model listesi okunamadı: ${e}`))
      .finally(() => { modelsLoading = null; if (drawerId || composerOpen) reopenDrawer(); });
  }
  return modelsLoading ?? Promise.resolve();
}
const EFFORT_NAME: Record<string, string> = { low: 'Düşük', medium: 'Orta', high: 'Yüksek', xhigh: 'Çok yüksek', max: 'En yüksek', ultra: 'Ultra' };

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
    const up = el('button', '', '↑ Yukarı'); up.title = 'Sırada bir öne al';
    const down = el('button', '', '↓ Aşağı'); down.title = 'Sırada bir arkaya al';
    up.disabled = pos <= 0; down.disabled = pos < 0 || pos >= items.length - 1;
    up.onclick = () => void after(invoke('reorder', { dir, id: it.id, index: pos - 1 }));
    down.onclick = () => void after(invoke('reorder', { dir, id: it.id, index: pos + 1 }));
    bar.append(up, down, el('span', 'muted small', `Sırada ${pos + 1}. iş`));
    return bar;
  }
  if (it.state === 'failed') {
    const again = el('button', 'primary', '↻ Yeniden dene');
    again.title = it.thread ? 'Aynı sohbetten sürer; ajan önceki denemeyi görür' : 'Bekleyenlere döner';
    again.onclick = () => void after(invoke('retry_item', { dir, id: it.id, fresh: false }),
      snap?.running ? 'İş bekleyenlere döndü · sıra çalıştığı için birazdan başlar' : 'İş bekleyenlere döndü');
    bar.append(again);
    if (it.thread) {
      const fresh = el('button', '', 'Baştan başlat');
      fresh.title = 'Yeni bir sohbette, prompt dosyasının şimdiki haliyle baştan başlar';
      fresh.onclick = () => void after(invoke('retry_item', { dir, id: it.id, fresh: true }),
        'İş yeni sohbetle baştan başlayacak');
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
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', 'PROMPT'));
  const info = el('span', 'muted small', 'okunuyor…');
  const expand = el('button', 'link-btn', 'Genişlet'); expand.hidden = true;
  const ext = el('button', 'link-btn', 'Dosyayı aç');
  ext.title = 'Prompt dosyasını varsayılan düzenleyicide aç';
  ext.onclick = () => invoke('open_prompt', { dir, id: it.id }).catch((e) => toast(String(e)));
  const editable = it.state === 'waiting' || it.state === 'failed';   // changes would not reach a running agent
  if (!editable) ext.hidden = true;
  h.append(info, expand, ext);
  const box = el('pre', 'prompt-text');
  // actions under the text: edit in place, or add notes below it (translated into English)
  const acts = el('div', 'opts prompt-acts'); acts.hidden = true;
  const edit = el('button', '', '✎ Düzenle'); edit.title = 'Promptu burada düzenle';
  const add = el('button', '', '＋ Ekle'); add.title = 'Promptun altına ek istek yaz; İngilizceye çevrilip ayrı bir bölüm olarak eklenir';
  acts.append(edit, add);
  sec.append(h, box, acts);
  expand.onclick = () => { const open = box.classList.toggle('open'); expand.textContent = open ? 'Daralt' : 'Genişlet'; };
  let full = '';
  edit.onclick = () => {
    const ta = el('textarea', 'prompt-edit'); ta.value = full; ta.spellcheck = false;
    const bar = el('div', 'opts');
    const save = el('button', 'primary', 'Kaydet');
    const cancel = el('button', '', 'Vazgeç');
    const mic = dictateButton(ta);
    const tr = el('button', '', '⇄ İngilizceye çevir');
    tr.title = 'Promptun tamamını İngilizceye çevirir (Codex Luna ya da Claude Haiku, kotası boş olan). Sonucu kaydetmeden önce görürsün.';
    const undo = el('button', 'link-btn', 'Çeviriyi geri al'); undo.hidden = true;
    const note = el('span', 'muted small tr-note');
    bar.append(save, cancel, mic, tr, undo, note);
    box.replaceWith(ta); sec.append(bar); acts.hidden = true; expand.hidden = true;
    ta.focus();
    let before = '';
    tr.onclick = async () => {
      if (!ta.value.trim()) { toast('Çevrilecek metin yok.'); return; }
      tr.disabled = true; save.disabled = true; ta.readOnly = true; note.textContent = 'çevriliyor…';
      try {
        const r = await invoke<{ text: string; by: string }>('translate_text', { dir, id: it.id, text: ta.value, mode: 'whole' });
        before = ta.value; ta.value = r.text; undo.hidden = false;
        note.textContent = `${r.by} çevirdi · kontrol et, sonra Kaydet`;
      } catch (e) { note.textContent = ''; toast(String(e)); }
      finally { tr.disabled = false; save.disabled = false; ta.readOnly = false; }
    };
    undo.onclick = () => { ta.value = before; undo.hidden = true; note.textContent = 'çeviri geri alındı'; };
    cancel.onclick = () => reopenDrawer();
    save.onclick = async () => {
      if (!ta.value.trim()) { toast('Prompt boş olamaz.'); return; }
      try { await invoke('save_prompt', { dir, id: it.id, text: ta.value }); } catch (e) { toast(String(e)); return; }
      toast('Prompt kaydedildi'); reopenDrawer();
    };
  };
  add.onclick = () => {
    acts.hidden = true;
    const box2 = el('div', 'prompt-add');
    box2.append(el('div', 'cap', 'EK İSTEK'));
    box2.append(el('p', 'muted small', 'Türkçe yazabilir ya da dikte edebilirsin. İngilizceye çevrilir ve promptun altına "★ Additional instructions" bölümü olarak eklenir; promptun kendisi değişmez. Eklerdeki dosyalara buradan değinebilirsin (ör. "renkleri ekteki paletten al").'));
    const ta = el('textarea', 'prompt-edit add'); ta.placeholder = 'Ör. Uygulamanın renklerini ekteki paletten al; koyu temayı da ona göre ayarla.';
    const bar = el('div', 'opts');
    const go = el('button', 'primary', 'Çevir ve göster');
    const raw = el('button', '', 'Çevirmeden ekle'); raw.title = 'Yazdığını olduğu gibi ekler';
    const cancel = el('button', '', 'Vazgeç');
    const note = el('span', 'muted small tr-note');
    bar.append(go, raw, cancel, dictateButton(ta), note);
    box2.append(ta, bar);
    sec.append(box2);
    ta.focus();
    cancel.onclick = () => reopenDrawer();
    const append = async (text: string) => {
      try { await invoke('append_prompt', { dir, id: it.id, text }); } catch (e) { toast(String(e)); return; }
      toast('Prompta eklendi'); reopenDrawer();
    };
    raw.onclick = () => { if (ta.value.trim()) void append(ta.value); else toast('Önce eklenecek metni yaz.'); };
    go.onclick = async () => {
      if (!ta.value.trim()) { toast('Önce eklenecek metni yaz.'); ta.focus(); return; }
      go.disabled = true; raw.disabled = true; ta.readOnly = true; note.textContent = 'çevriliyor…';
      let r: { text: string; by: string };
      try { r = await invoke<{ text: string; by: string }>('translate_text', { dir, id: it.id, text: ta.value, mode: 'addition' }); }
      catch (e) { note.textContent = 'çeviri olmadı · istersen çevirmeden ekle'; toast(String(e)); go.disabled = false; raw.disabled = false; ta.readOnly = false; return; }
      // show what the agent will get; it can still be corrected before adding
      const out = el('textarea', 'prompt-edit add'); out.value = r.text; out.spellcheck = false;
      const outCap = el('div', 'pick-head'); outCap.append(el('span', 'cap', 'AJANA GİDECEK'), el('span', 'muted small', `${r.by} çevirdi · düzeltebilirsin`));
      const bar2 = el('div', 'opts');
      const ok = el('button', 'primary', 'Prompta ekle');
      const back = el('button', '', 'Geri dön');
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
      box.textContent = p.text || '(boş)';
      if (p.truncated) box.append(el('span', 'muted', `\n\n… ${p.chars.toLocaleString('tr-TR')} karakterin ilk bölümü gösteriliyor`));
      info.textContent = `${p.chars.toLocaleString('tr-TR')} karakter · ajana giden metin`;
      if (p.path) info.title = p.path;
      requestAnimationFrame(() => { expand.hidden = box.scrollHeight <= box.clientHeight + 2; });
    })
    .catch((e) => { info.textContent = 'okunamadı'; box.textContent = String(e); box.classList.add('bad'); });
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
  if (!id) return 'varsayılan model';
  return models?.[agent]?.find((m) => m.id === id)?.name ?? id;
}
function pickLine(agent: Agent, model: string | null, effort: string | null) {
  return `${AGENT_NAME[agent]} · ${modelLabel(agent, model)}${effort ? ' · ' + (EFFORT_NAME[effort] ?? effort) : ''}`;
}
/** Same rule as the backend: Claude's newest Sonnet, Codex's newest Sol (lists are newest first). */
function defaultPlanner(agent: Agent): string | null {
  const key = agent === 'codex' ? 'sol' : 'sonnet';
  return models?.[agent]?.find((m) => m.id.toLowerCase().includes(key))?.id ?? null;
}
const otherAgent = (a: Agent): Agent => (a === 'codex' ? 'claude' : 'codex');
/** What runs when no model is chosen (same rule as the engine): Claude Opus, Codex's newest Sol. */
function defaultModel(agent: Agent): ModelInfo | undefined {
  const list = models?.[agent] ?? [];
  return agent === 'claude'
    ? list.find((m) => m.id === 'opus') ?? list.find((m) => m.isDefault)
    : list.find((m) => m.id.toLowerCase().includes('sol')) ?? list.find((m) => m.isDefault);
}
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

/** Agent switch (Codex · Claude). An agent switched off in Ayarlar is shown, disabled. */
function agentSeg(cur: Agent, pick: (a: Agent) => void) {
  const seg = el('div', 'seg');
  for (const a of AGENTS) {
    const b = el('button', `seg-btn ${a}${cur === a ? ' on' : ''}${isOn(a) ? '' : ' inactive'}`);
    b.append(el('i', `dot ${a}`), el('span', '', AGENT_NAME[a]));
    if (!isOn(a) && cur !== a) { b.disabled = true; b.title = OFF(a); } else b.onclick = () => { if (cur !== a) pick(a); };
    seg.append(b);
  }
  return seg;
}
/** A select whose empty value is "the default": it shows the default's name and a small "varsayılan" tag. */
function withDefTag(s: HTMLSelectElement) {
  const w = el('div', 'sel-wrap'); const tag = el('span', 'def-tag', 'varsayılan');
  const sync = () => { const def = s.value === ''; tag.hidden = !def; s.classList.toggle('has-tag', def); };
  s.addEventListener('change', sync); sync();
  w.append(s, tag); return w;
}
function modelSelect(agent: Agent, value: string | null, onChange: (m: string | null) => void) {
  const list = models?.[agent] ?? [];
  const s = el('select', 'role-select'); s.title = 'Model';
  const fallback = defaultModel(agent);
  s.append(new Option(fallback ? fallback.name : 'Varsayılan model', ''));
  for (const m of list) s.append(new Option(m.name, m.id));
  if (value && !list.some((m) => m.id === value)) s.append(new Option(value, value));
  s.value = value ?? '';
  s.onchange = () => onChange(s.value || null);
  return withDefTag(s);
}
function effortSelect(efforts: string[], value: string | null, onChange: (e: string | null) => void) {
  const s = el('select', 'role-select'); s.title = 'Efor';
  s.append(new Option(EFFORT_NAME[defaultEffort] ?? defaultEffort, ''));
  for (const e of efforts) s.append(new Option(EFFORT_NAME[e] ?? e, e));
  if (value && !efforts.includes(value)) s.append(new Option(value, value));
  s.value = value ?? '';
  s.onchange = () => onChange(s.value || null);
  return withDefTag(s);
}
/** The lead's name cell and lock: same box as a role's name, but fixed. */
function leadName(label: string) {
  const n = el('span', 'role-name fixed', label); n.title = 'Yönetici işi planlar, rollere dağıtır ve birleştirir';
  return n;
}
function leadLock() {
  const l = el('span', 'lock', '🔒'); l.title = 'Yönetici bu işin kendi ajanıdır; çıkarılamaz, yalnız değiştirilir';
  return l;
}

/** One editable line: name (roles), agent, model, effort, remove (roles). Edits `x` in place, then calls
 *  `changed` (default: redraw the panel). Used by suggestion cards and by the lead row of EKİP. */
function editRow(x: Pick3 & { name?: string }, label: string, remove: (() => void) | null, changed: () => void = reopenDrawer) {
  const row = el('div', `role ${x.agent} sg-edit`);
  if (remove) {
    const name = el('input', 'role-name'); name.value = x.name ?? label; name.maxLength = 40; name.title = 'Rol adı';
    name.onchange = () => { const v = name.value.trim(); if (v) x.name = v; else name.value = x.name ?? ''; };
    row.append(name);
  } else row.append(leadName(label));
  const agents = agentSeg(x.agent, (a) => { x.agent = a; x.model = null; if (x.effort && !modelEfforts(a, null).includes(x.effort)) x.effort = null; changed(); });
  const model = modelSelect(x.agent, x.model, (m) => { x.model = m; if (x.effort && !modelEfforts(x.agent, x.model).includes(x.effort)) x.effort = null; changed(); });
  const effort = effortSelect(modelEfforts(x.agent, x.model), x.effort, (e) => { x.effort = e; if (changed !== reopenDrawer) changed(); });
  row.append(agents, model, effort);
  if (remove) { const del = el('button', 'icon-btn', '✕'); del.title = 'Rolü öneriden çıkar'; del.onclick = remove; row.append(del); }
  else row.append(leadLock());
  return row;
}

/** ⚙ settings: which model suggests, at which effort; the second opinion follows from it. */
function plannerSettings() {
  const box = el('div', 'planner');
  const row = el('div', 'opts');
  const model = el('select', 'role-select'); model.title = 'Ekibi öneren model';
  for (const a of ['claude', 'codex'] as Agent[]) {
    const g = document.createElement('optgroup'); g.label = AGENT_NAME[a];
    const def = defaultPlanner(a);
    g.append(new Option(`${AGENT_NAME[a]} · ${def ? modelLabel(a, def) : 'varsayılan'} (varsayılan)`, `${a}|`));
    for (const m of models?.[a] ?? []) if (m.id !== def) g.append(new Option(`${AGENT_NAME[a]} · ${m.name}`, `${a}|${m.id}`));
    model.append(g);
  }
  model.value = `${planner.agent}|${planner.model ?? ''}`;
  const cur = planner.model ?? defaultPlanner(planner.agent);
  const efforts = models?.[planner.agent]?.find((m) => m.id === cur)?.efforts ?? [];
  const effort = el('select', 'role-select'); effort.title = 'Efor';
  for (const e of efforts) effort.append(new Option(EFFORT_NAME[e] ?? e, e));
  if (!efforts.length) effort.append(new Option('Efor: olağan', ''));
  effort.value = planner.effort && efforts.includes(planner.effort) ? planner.effort : (efforts.includes('medium') ? 'medium' : efforts[0] ?? '');
  model.onchange = () => {
    const [a, m] = model.value.split('|') as [Agent, string];
    planner = { agent: a, model: m || null, effort: planner.effort ?? 'medium' };
    writePref('dawnrun.planner', planner); reopenDrawer();
  };
  effort.onchange = () => { planner = { ...planner, effort: effort.value || null }; writePref('dawnrun.planner', planner); };
  const reset = el('button', 'link-btn', 'Varsayılana dön');
  reset.onclick = () => { planner = { agent: 'claude', model: null, effort: 'medium' }; writePref('dawnrun.planner', planner); reopenDrawer(); };
  row.append(model, effort, reset);
  const other = otherAgent(planner.agent);
  box.append(el('div', 'cap', 'ÖNERİYİ YAPAN MODEL'), row,
    el('p', 'muted small', `İkinci görüş: ${pickLine(other, defaultPlanner(other), 'medium')}. Seçtiğin modelin 5 saatlik kotasında %25'ten az kaldıysa öneriyi bu model yapar.`));
  return box;
}

/** "✨ Prompttan ekip öner": button, ⚙ settings, second-opinion switch and the suggestion cards. */
function suggestBlock(ctx: SuggestCtx) {
  const wrap = el('div', 'suggest');
  const bar = el('div', 'opts');
  const go = el('button', 'suggest-btn', '✨ Prompttan ekip öner');
  go.title = `${pickLine(planner.agent, planner.model ?? defaultPlanner(planner.agent), planner.effort)} promptu ve iki ajanın model listesini okuyup yönetici ve roller önerir. Biraz kota harcar.`;
  const gear = el('button', `gear${plannerOpen ? ' on' : ''}`, '⚙'); gear.title = 'Öneriyi yapan model';
  gear.onclick = () => { plannerOpen = !plannerOpen; reopenDrawer(); };
  const second = el('button', `toggle${secondOpinion ? ' on' : ''}`);
  second.setAttribute('aria-pressed', String(secondOpinion));
  second.append(el('i', 'box', secondOpinion ? '✓' : ''), el('span', '', 'İkinci görüş'));
  const other = otherAgent(planner.agent);
  second.title = `Aynı anda ${pickLine(other, defaultPlanner(other), 'medium')} modeline de sorulur; iki öneri yan yana görünür (kota iki katı)`;
  second.onclick = () => { secondOpinion = !secondOpinion; writePref('dawnrun.secondOpinion2', { on: secondOpinion }); reopenDrawer(); };
  bar.append(go, gear, second);
  wrap.append(bar);
  if (plannerOpen) wrap.append(plannerSettings());
  const state = advice.get(ctx.key);
  if (state === 'busy') {
    go.disabled = true; go.textContent = '✨ Prompt okunuyor…';
    wrap.append(el('p', 'muted small', 'Model promptu okuyup ekibi kuruyor; 1–2 dakika sürebilir.'));
  } else if (state) {
    const card = (p: TeamPick, label: string, slot: string) => {
      const editing = cardEditing === `${ctx.key}:${slot}`;
      const c = el('div', `suggest-card${editing ? ' editing' : ''}`);
      const head = el('div', 'pick-head'); head.append(el('span', 'cap', label), el('span', 'muted small', `${pickLine(p.by.agent, p.by.model, p.by.effort)} önerdi`));
      c.append(head);
      const s = p.suggestion;   // edits change the stored suggestion in place, so "Uygula" takes them
      if (editing) {
        // one effort for everyone (e.g. bring all "Yüksek" down to "Orta"); each model keeps only efforts it offers
        const all = el('div', 'opts sg-all');
        const pickAll = el('select', 'role-select'); pickAll.title = 'Yöneticinin ve bütün rollerin eforu';
        pickAll.append(new Option('Tüm eforlar…', ''));
        for (const e of ['low', 'medium', 'high', 'xhigh', 'max']) pickAll.append(new Option(EFFORT_NAME[e] ?? e, e));
        pickAll.onchange = () => {
          const e = pickAll.value; if (!e) return;
          const fit = (x: Pick3) => { const ef = modelEfforts(x.agent, x.model); x.effort = !ef.length || ef.includes(e) ? e : x.effort; };
          fit(s.lead); s.roles.forEach(fit); reopenDrawer();
        };
        all.append(el('span', 'muted small', 'Hepsine aynı efor:'), pickAll);
        c.append(all);
        c.append(editRow(s.lead, 'Yönetici', null));
        s.roles.forEach((r, i) => c.append(editRow(r, r.name, () => { s.roles.splice(i, 1); reopenDrawer(); })));
      } else {
        const lead = el('div', `sg-row lead ${s.lead.agent}`); lead.append(el('i', `dot ${s.lead.agent}`), el('b', '', 'Yönetici'), el('span', '', pickLine(s.lead.agent, s.lead.model, s.lead.effort)));
        c.append(lead);
        if (!s.roles.length) c.append(el('p', 'muted small', 'Ekip önerilmedi · yönetici işi tek başına yapar.'));
        for (const r of s.roles) {
          const row = el('div', `sg-row ${r.agent}`);
          row.append(el('i', `dot ${r.agent}`), el('b', '', r.name), el('span', '', pickLine(r.agent, r.model, r.effort)));
          if (r.why) row.append(el('span', 'muted small sg-why', r.why));
          c.append(row);
        }
      }
      if (s.summary) c.append(el('p', 'muted small', s.summary));
      const acts = el('div', 'opts');
      const use = el('button', 'primary', 'Kaydet · ekiple çalış');
      use.onclick = () => { advice.delete(ctx.key); cardEditing = null; ctx.apply(s); };
      const edit = el('button', '', editing ? '✓ Düzenlemeyi bitir' : '⚙ Düzenle');
      edit.title = 'Uygulamadan önce ajan, model, efor ve rol adlarını değiştir';
      edit.onclick = () => { cardEditing = editing ? null : `${ctx.key}:${slot}`; reopenDrawer(); };
      acts.append(use, edit);
      c.append(acts);
      return c;
    };
    if (state.primary) wrap.append(card(state.primary, state.alternative ? 'ÖNERİ 1' : 'ÖNERİ', 'p'));
    if (state.alternative) wrap.append(card(state.alternative, 'ÖNERİ 2 · İKİNCİ GÖRÜŞ', 'a'));
    if (state.alternative) wrap.append(el('p', `small ${state.same ? 'good' : 'muted'}`, state.same ? '✓ İki model aynı ekibi önerdi.' : 'İki öneri farklı; esas olan 1. öneri, ama istediğini uygulayabilirsin.'));
    if (state.errors.length) wrap.append(el('p', 'muted small', state.errors.join(' · ')));
    const close = el('button', 'link-btn', 'Öneriyi kapat'); close.onclick = () => { advice.delete(ctx.key); reopenDrawer(); };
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
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', 'EKİP'));
  h.append(el('span', 'muted small', roles.length
    ? `${AGENT_NAME[it.agentEffective]} yönetir, işleri rollere dağıtır`
    : 'Ekip yok · iş tek ajanla çalışır. Rol eklersen bu işin ajanı yönetici olur.'));
  sec.append(h);
  if (lead) {
    // what will run, in one line: the guarantee the user asked for
    const v = lead.value;
    const leadName = pickLine(v.agent, v.model ?? defaultModel(v.agent)?.id ?? null, v.effort ?? defaultEffort);
    const sum = el('div', `team-sum ${roles.length ? 'ok' : 'warn'}`);
    sum.append(roles.length
      ? el('span', '', `✓ Bu iş ekiple çalışır · Yönetici: ${leadName} · ${roles.length} rol`)
      : el('span', '', 'Henüz rol yok · rol ekle ya da ✨ ile öner. Rol olmadan iş yalnız yöneticiyle çalışır.'));
    sec.append(sum);
  }
  if (editable && suggest) sec.append(suggestBlock(suggest));
  if (lead) {
    const x: Pick3 = { ...lead.value };
    const row = editRow(x, 'Yönetici', null, () => lead.save(x));
    row.classList.add('lead-row');
    row.title = 'Yönetici işi planlar, rollere dağıtır ve birleştirir';
    if (!editable) row.querySelectorAll<HTMLSelectElement | HTMLButtonElement>('select, button').forEach((n) => (n.disabled = true));
    sec.append(row);
  }
  const save = (next: Role[]) => saveRoles ? saveRoles(next) : savePatch(it, { team: next.length ? { roles: next } : null });

  const list = el('div', 'role-list');
  roles.forEach((r, i) => {
    const row = el('div', `role ${r.agent}`);
    const name = el('input', 'role-name'); name.value = r.name; name.placeholder = 'Rol adı'; name.maxLength = 40;
    name.title = 'Yönetici işi bu ada göre verir: "Tasarım", "Testler", "Belgeler"…';
    name.onchange = () => { const v = name.value.trim(); if (v && v !== r.name) { roles[i] = { ...r, name: v }; void save(roles); } else name.value = r.name; };
    name.onkeydown = (e) => { if (e.key === 'Enter') name.blur(); };
    const agents = agentSeg(r.agent, (a) => { roles[i] = { ...r, agent: a, model: null, effort: null }; void save(roles); });
    const list2 = models?.[r.agent] ?? [];
    const model = modelSelect(r.agent, r.model, (m) => {
      const info = list2.find((x) => x.id === m);
      roles[i] = { ...r, model: m, effort: r.effort && info?.efforts.includes(r.effort) ? r.effort : null }; void save(roles);
    });
    const effort = effortSelect(modelEfforts(r.agent, r.model), r.effort, (e) => { roles[i] = { ...r, effort: e }; void save(roles); });
    const x = el('button', 'icon-btn', '✕'); x.title = 'Rolü çıkar';
    x.onclick = () => { roles.splice(i, 1); void save(roles); };
    row.append(name, agents, model, effort, x);
    if (!editable) row.querySelectorAll<HTMLInputElement | HTMLSelectElement | HTMLButtonElement>('input, select, button').forEach((n) => (n.disabled = true));
    list.append(row);
  });
  if (roles.length) sec.append(list);

  if (editable) {
    const bar = el('div', 'opts');
    const add = el('button', '', '＋ Rol ekle');
    add.onclick = () => {
      // Mixing agents is the point: a new teammate is the other agent by default.
      const other: Agent = otherAgent(it.agentEffective);
      let n = roles.length + 1; while (roles.some((r) => r.name === `Rol ${n}`)) n++;
      void save([...roles, { name: `Rol ${n}`, agent: other, model: null, effort: null }]);
    };
    bar.append(add);
    if (roles.length) {
      const keep = el('button', '', 'Şablon olarak kaydet…');
      keep.onclick = () => showSaveTemplate(roles);
      bar.append(keep);
    }
    sec.append(bar);
    // saved templates: click puts that team on this job
    const tpl = el('div', 'tpl-list');
    const fill = () => {
      tpl.replaceChildren();
      if (!templates?.length) return;
      tpl.append(el('span', 'muted small', 'Şablonlar:'));
      for (const t of templates) {
        const chip = el('span', 'tpl');
        const use = el('button', 'tpl-use', t.name);
        use.title = t.roles.map((r) => `${r.name} · ${AGENT_NAME[r.agent] ?? r.agent}${r.model ? ' · ' + r.model : ''}`).join('\n');
        use.onclick = () => void save(t.roles.map((r) => ({ ...r })));
        const del = el('button', 'tpl-del', '✕'); del.title = `"${t.name}" şablonunu sil`;
        del.onclick = async () => {
          try { templates = await invoke<Template[]>('delete_team_template', { dir, name: t.name }); } catch (e) { toast(String(e)); return; }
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
  const input = el('input', 'dlg-input'); input.placeholder = 'Şablon adı, ör. "Web ekibi"'; input.maxLength = 40;
  const ok = el('button', 'primary', 'Kaydet');
  ok.onclick = async () => {
    const name = input.value.trim();
    if (!name) { input.focus(); return; }
    try { templates = await invoke<Template[]>('save_team_template', { dir, name, roles }); } catch (e) { toast(String(e)); return; }
    closeDialog(); toast(`"${name}" şablonu kaydedildi`); reopenDrawer();
  };
  input.onkeydown = (e) => { if (e.key === 'Enter') ok.click(); };
  openDialog('Ekibi şablon olarak kaydet', 'Kayıtlı şablonu başka işlere tek tıkla verebilirsin. Aynı adla kaydedersen eskisinin yerine geçer.', [input], [ok]);
  input.focus();
}

/** EKLER section: the job's attachments with remove buttons, "Ek ekle…" and a drop hint. */
function attachmentSection(it: Item, editable: boolean) {
  const sec = el('section', 'pick attachments');
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', 'EKLER'));
  h.append(el('span', 'muted small', editable ? 'Görsel, PDF ya da herhangi bir dosya · pencereye sürükleyip bu panele bırakabilirsin' : 'Ek, iş beklerken eklenir'));
  const list = el('div', 'att-list');
  for (const name of it.attachments) {
    const row = el('div', 'att');
    const ext = name.includes('.') ? (name.split('.').pop() ?? '').slice(0, 4).toUpperCase() : 'DOSYA';
    row.append(el('span', 'att-ext', ext), el('span', 'att-name ellipsis', name));
    if (editable) {
      const x = el('button', 'icon-btn', '✕'); x.title = 'Eki çıkar';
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
  else if (!editable) sec.append(el('p', 'muted small', 'Ek yok.'));
  if (editable) {
    sec.append(dropZone('Fotoğraf, metin, PDF, ses… buraya sürükle-bırak; işin eki olur.', async () => {
      const picked = await open({ multiple: true, title: `“${it.title}” işine ek` });
      await attachPaths(it, Array.isArray(picked) ? picked : picked ? [picked] : []);
    }));
  }
  return sec;
}

// ---------------------------------------------------------------- version snapshots
interface Snap { commit: string; parent: string; jobId: string; kind: string; at: string; title: string; files: number }
interface Change { status: string; path: string }
const SNAP_LABEL: Record<string, string> = { before: 'Başlamadan önce', after: 'Bittikten sonra', 'before-restore': 'Geri dönmeden önce' };

function snapshotSection(it: Item) {
  const sec = el('section', 'pick snaps');
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', 'SÜRÜMLER'), el('span', 'muted small', 'çalışma klasörünün iş başlarken ve bitince alınan kopyaları'));
  const list = el('div', 'att-list');
  sec.append(h, list);
  invoke<Snap[]>('job_snapshots', { dir, id: it.id }).then((snaps) => {
    if (drawerId !== it.id) return;
    if (!snaps.length) { list.append(el('p', 'muted small', 'Henüz sürüm yok · iş başlarken ve bitince kaydedilir.')); return; }
    for (const s of snaps) {
      const row = el('div', 'snap');
      const line = el('div', 'snap-line');
      const when = el('span', 'muted small', s.at.slice(11, 16)); when.title = s.at;
      line.append(el('strong', 'snap-kind', SNAP_LABEL[s.kind] ?? s.kind), when, el('span', 'muted small grow', `${s.files} dosya değişti`));
      const changed = el('div', 'snap-changes'); changed.hidden = true;
      const show = el('button', 'link-btn', 'Değişenler');
      show.onclick = () => {
        changed.hidden = !changed.hidden;
        if (changed.hidden || changed.childElementCount) return;
        changed.append(el('span', 'muted small', 'okunuyor…'));
        invoke<Change[]>('snapshot_changes', { dir, id: it.id, from: s.parent, to: s.commit }).then((cs) => {
          changed.replaceChildren();
          if (!cs.length) changed.append(el('span', 'muted small', 'Dosya değişmedi.'));
          for (const c of cs) {
            const r = el('div', 'snap-file');
            r.append(el('span', `snap-st ${c.status === 'A' ? 'ok' : c.status === 'D' ? 'bad' : 'acc'}`, c.status), el('code', 'ellipsis', c.path));
            changed.append(r);
          }
        }).catch((e) => { changed.replaceChildren(el('span', 'muted small', String(e))); });
      };
      const out = el('button', 'link-btn', 'Ayrı klasöre çıkar');
      out.onclick = () => {
        out.disabled = true;
        invoke<string>('export_snapshot', { dir, id: it.id, commit: s.commit }).then((p) => toast(`Çıkarıldı: ${p}`)).catch((e) => toast(String(e))).finally(() => (out.disabled = false));
      };
      const back = el('button', 'link-btn', 'Bu sürüme dön');
      if (it.state === 'running') { back.disabled = true; back.title = 'İş çalışırken sürüme dönülmez'; }
      back.onclick = () => {
        const ok = el('button', 'primary', 'Bu sürüme dön');
        ok.onclick = async () => {
          try { await invoke('restore_snapshot', { dir, id: it.id, commit: s.commit }); } catch (e) { closeDialog(); toast(String(e)); return; }
          closeDialog(); toast('Klasör o sürüme döndü · önceki hâli de sürümlerde'); reopenDrawer();
        };
        openDialog('Bu sürüme dön', `“${SNAP_LABEL[s.kind] ?? s.kind}” (${s.at.slice(0, 16)}) hâline dönülecek. Şu anki hâl önce “Geri dönmeden önce” olarak kaydedilir; istersen ona da dönebilirsin. Sürümde olmayan dosyalar silinir, node_modules gibi atlanan klasörlere dokunulmaz.`, [], [ok]);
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
interface JobReport { id: string; title: string; wall_secs: number | null; idle_secs: number; work_secs: number; peak_parallel: number; runs: RunStats[]; totals: AgentTotals[] }

function dur(secs: number): string {
  const h = Math.floor(secs / 3600), m = Math.floor((secs % 3600) / 60);
  return h ? `${h} sa ${m} dk` : m ? `${m} dk` : `${secs} sn`;
}
function tok(n: number): string {
  return n >= 1e6 ? `${(n / 1e6).toLocaleString('tr-TR', { maximumFractionDigits: 1 })} M` : n >= 1000 ? `${Math.round(n / 1000)} B` : String(n);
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
  const h = el('div', 'pick-head'); h.append(el('span', 'cap', 'ÖZET'), el('span', 'muted small', 'günlüklerden okunuyor…'));
  sec.append(h);
  invoke<JobReport>('job_report', { dir, id: it.id }).then((r) => {
    if (drawerId !== it.id) return;
    h.lastElementChild!.textContent = 'süre, token ve kota · günlüklerden';
    const tiles = el('div', 'tiles');
    const tile = (label: string, value: string, sub?: string) => {
      const t = el('div', 'tile'); t.append(el('span', 'cap', label), el('strong', '', value)); if (sub) t.append(el('span', 'muted small', sub)); tiles.append(t);
    };
    const total = r.totals.reduce((s, t) => s + tokTotal(t.tokens), 0);
    const t0 = r.runs.find((x) => x.started)?.started;
    const span = t0 && it.ended ? `${hhmm(new Date(t0))} → ${it.ended.slice(11, 16)}` : undefined;
    tile('Toplam süre', r.wall_secs !== null ? dur(r.wall_secs) : '—',
      r.idle_secs >= 120 && r.wall_secs !== null ? `${dur(r.wall_secs - r.idle_secs)} çalışma · ${dur(r.idle_secs)} kota beklemesi` : span);
    tile('Ajanların çalışması', dur(r.work_secs), r.wall_secs ? `süreden ${(r.work_secs / Math.max(1, r.wall_secs)).toLocaleString('tr-TR', { maximumFractionDigits: 1 })} kat` : undefined);
    tile('Aynı anda', r.peak_parallel > 1 ? `${r.peak_parallel} ajan` : 'tek ajan', 'en kalabalık an');
    tile('Token', tok(total), 'önbellek dahil');
    sec.append(tiles);

    for (const t of r.totals) {
      const row = el('div', `agent-sum ${t.agent}`);
      const head = el('div', 'agent-sum-head'); head.append(el('i', `dot ${t.agent}`), el('strong', '', AGENT_NAME[t.agent]), el('span', 'muted small', `${t.runs} çalışma · ${dur(t.secs)}`));
      const parts: string[] = [`${tok(tokTotal(t.tokens))} token (yeni ${tok(t.tokens.input)} · önbellek ${tok(t.tokens.cached)} · çıktı ${tok(t.tokens.output)})`];
      const five = moved(t.five_hour), week = moved(t.week);
      if (five !== null) parts.push(`5 saatlik kota +${five} puan (%${Math.round(t.five_hour.first!.percent)} → %${Math.round(t.five_hour.last!.percent)})`);
      else if (t.five_hour.first) parts.push('5 saatlik kota arada yenilendi');
      if (week !== null) parts.push(`haftalık kota +${week} puan`);
      if (t.images) parts.push(`${t.images} görsel üretildi`);
      if (t.cost_usd !== null) parts.push(`liste fiyatıyla ≈ $${t.cost_usd.toFixed(2)} (abonelikte ayrıca ödenmez)`);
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
        const name = el('span', 'tl-name ellipsis', x.role ?? 'Yönetici'); name.title = x.role ?? 'İşin kendi ajanı (yönetici)';
        const track = el('div', 'tl-track');
        const bar = el('i', `tl-bar ${x.agent}${x.ok && !x.last_text.startsWith('❌') ? '' : ' fail'}`);
        bar.style.left = `${((Date.parse(x.started!) - t0) / span) * 100}%`;
        bar.style.width = `${Math.max(0.8, ((Date.parse(x.ended!) - Date.parse(x.started!)) / span) * 100)}%`;
        bar.title = `${x.role ?? 'Yönetici'} · ${AGENT_NAME[x.agent]}${x.model ? ' · ' + x.model : ''}\n${hhmm(new Date(x.started!))}–${hhmm(new Date(x.ended!))} · ${dur(x.secs)} · ${tok(tokTotal(x.tokens))} token${x.images ? ` · ${x.images} görsel` : ''}\n\n${x.last_text}`;
        track.append(bar);
        line.append(name, track, el('span', 'tl-dur', dur(x.secs)));
        tl.append(line);
      }
      const axis = el('div', 'tl-axis'); axis.append(el('span', '', hhmm(new Date(t0))), el('span', '', hhmm(new Date(t1))));
      sec.append(el('span', 'cap tl-cap', 'ZAMAN ÇİZELGESİ · üstüne gelince ayrıntı'), tl, axis);
    }
  }).catch((e) => { h.lastElementChild!.textContent = `okunamadı: ${e}`; });
  return sec;
}

// ---------------------------------------------------------------- dictation, composer
/** 🎤 button: puts the cursor in the box and starts the system's dictation (Windows Win+H, macOS Dictation). */
const IS_WINDOWS = /Windows/i.test(navigator.userAgent);
const IS_MAC = /Mac OS X|Macintosh/i.test(navigator.userAgent);
function dictateButton(target: HTMLTextAreaElement | HTMLInputElement) {
  const b = el('button', 'mic', '🎤 Dikte');
  b.title = IS_MAC
    ? 'Sesle yaz: macOS Dikte açılır. Konuşman imlecin olduğu yere yazılır. Dikte kapalıysa Sistem Ayarları › Klavye › Dikte bölümünden açılır.'
    : 'Sesle yaz: Windows sesle yazma açılır (Win+H). Konuşman imlecin olduğu yere yazılır.';
  b.hidden = !IS_WINDOWS && !IS_MAC;
  b.onclick = async () => {
    target.focus();
    try { await invoke('dictate'); } catch (e) { toast(String(e)); }
  };
  return b;
}

interface Draft { title: string; prompt: string; agent: Agent; model: string | null; effort: string | null; cwd: string | null; roles: Role[]; attachments: string[]; team: boolean }
function emptyDraft(): Draft { return { title: '', prompt: '', agent: 'claude', model: null, effort: null, cwd: null, roles: [], attachments: [], team: false }; }
let draft: Draft = (() => {
  try { const d = { ...emptyDraft(), ...JSON.parse(localStorage.getItem('dawnrun.draft') ?? '{}') } as Draft; if (d.roles.length) d.team = true; return d; } catch { return emptyDraft(); }
})();
let composerOpen = false;
function keepDraft() { try { localStorage.setItem('dawnrun.draft', JSON.stringify(draft)); } catch { /* private mode */ } }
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
  const parts = [filled ? `“${filled}” prompta yazıldı` : '', fresh.length ? `${fresh.length} dosya ek olarak eklendi` : ''].filter(Boolean);
  if (parts.length) toast(parts.join(' · '));
  if (composerOpen) openComposer();
}

/** A visible drop area; the whole panel takes drops, this just says so. */
function dropZone(text: string, onPick: () => void) {
  const z = el('div', 'dropzone');
  const b = el('button', '', '＋ Dosya seç…'); b.onclick = onPick;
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
  const close = el('button', 'icon-btn', '✕'); close.title = 'Kapat (Esc) · yazdıkların saklanır'; close.onclick = closeDrawer;
  top.append(el('h2', '', 'Yeni iş'), close);
  head.append(top, el('span', 'muted small', 'Promptu yaz ya da sesle anlat, dosya ve görselleri sürükle; iş sıraya eklenir.'));

  const body = el('div', 'body');
  const title = el('input', 'dlg-input title-input'); title.placeholder = 'Başlık (boş kalırsa ilk satırdan alınır)'; title.value = draft.title; title.maxLength = 90;
  title.oninput = () => { draft.title = title.value; keepDraft(); };
  body.append(title);

  // prompt
  const ps = el('section', 'pick');
  const ph = el('div', 'pick-head'); ph.append(el('span', 'cap', 'PROMPT'));
  const count = el('span', 'muted small'); ph.append(count);
  const ta = el('textarea', 'prompt-edit big'); ta.value = draft.prompt; ta.spellcheck = false;
  ta.placeholder = 'Ajan ne yapsın? Hedefi, kuralları ve nasıl kontrol edeceğini yaz.\n\nGörsel yapıştırmak için Ctrl+V; dosyaları bu panele sürükle.';
  const upd = () => { count.textContent = `${ta.value.length.toLocaleString('tr-TR')} karakter`; };
  ta.oninput = () => { draft.prompt = ta.value; keepDraft(); upd(); }; upd();
  ta.onpaste = async (e) => {
    const files = [...(e.clipboardData?.files ?? [])].filter((f) => f.type.startsWith('image/'));
    if (!files.length) return;
    e.preventDefault();
    const saved: string[] = [];
    for (const f of files) {
      try { saved.push(await invoke<string>('save_pasted', { dir, name: f.name || 'gorsel.png', data: [...new Uint8Array(await f.arrayBuffer())] })); } catch (err) { toast(String(err)); }
    }
    void addDraftFiles(saved);
  };
  const tools = el('div', 'opts');
  const fromFile = el('button', '', 'Dosyadan al…'); fromFile.title = 'Var olan .md / .txt / .docx / .pdf dosyalarını olduğu gibi sıraya ekle';
  fromFile.onclick = async () => {
    const picked = await open({ multiple: true, title: 'Sıraya iş ekle', filters: [{ name: 'Prompt (Markdown, metin, Word, PDF)', extensions: PROMPT_EXTS }] });
    await addPaths(Array.isArray(picked) ? picked : picked ? [picked] : []);
  };
  tools.append(dictateButton(ta), fromFile);
  ps.append(ph, ta, tools);
  body.append(ps);

  // attachments
  const as = el('section', 'pick attachments');
  const ah = el('div', 'pick-head'); ah.append(el('span', 'cap', 'EKLER'), el('span', 'muted small', 'Görsel, PDF, ses ya da herhangi bir dosya · sürükle-bırak ya da Ctrl+V'));
  as.append(ah);
  if (draft.attachments.length) {
    const list = el('div', 'att-list');
    for (const p of draft.attachments) {
      const row = el('div', 'att');
      const name = baseName(p);
      row.append(el('span', 'att-ext', name.includes('.') ? (name.split('.').pop() ?? '').slice(0, 4).toUpperCase() : 'DOSYA'), el('span', 'att-name ellipsis', name));
      row.title = p;
      const x = el('button', 'icon-btn', '✕'); x.title = 'Eki çıkar';
      x.onclick = () => { draft.attachments = draft.attachments.filter((a) => a !== p); keepDraft(); openComposer(); };
      row.append(x); list.append(row);
    }
    as.append(list);
  }
  as.append(dropZone('Fotoğraf, metin, PDF, ses… buraya sürükle-bırak. Prompt boşsa .md / .txt / .docx dosyasının metni prompta yazılır.', async () => {
    const picked = await open({ multiple: true, title: 'Yeni işe dosya ekle' });
    await addDraftFiles(Array.isArray(picked) ? picked : picked ? [picked] : []);
  }));
  body.append(as);

  // agent: Codex or Claude alone (model, effort here), or a team (lead and roles in EKİP)
  const list = models?.[draft.agent] ?? [];
  body.append(optionRow('AJAN', draft.team ? 'Ekip: yönetici işi rollere dağıtır' : 'İşi hangi yapay zekâ tek başına yapsın?', (o) => {
    for (const a of AGENTS) {
      o.append(agentOpt(a, !draft.team && draft.agent === a, () => {
        if (!draft.team && draft.agent === a) return;
        if (draft.agent !== a) { draft.model = null; draft.effort = null; }
        draft.agent = a; draft.team = false; keepDraft(); openComposer();
      }));
    }
    const team = opt('Ekip', draft.team, null, () => { if (!draft.team) { draft.team = true; keepDraft(); openComposer(); } }, 'Birden çok ajan: bir yönetici ve roller');
    team.classList.add('team-opt'); team.prepend(el('i', 'dot team'));
    o.append(team);
    if (draft.team) return;
    const model = modelSelect(draft.agent, draft.model, (m) => {
      draft.model = m; const info = list.find((x) => x.id === m); if (draft.effort && !info?.efforts.includes(draft.effort)) draft.effort = null; keepDraft(); openComposer();
    });
    const effort = effortSelect(modelEfforts(draft.agent, draft.model), draft.effort, (e) => { draft.effort = e; keepDraft(); });
    o.append(model, effort);
  }));

  // team (same editor as a job's panel, kept in the draft)
  if (draft.team) {
    const fake = { team: draft.roles.length ? { roles: draft.roles } : null, agentEffective: draft.agent } as Item;
    body.append(teamSection(fake, true, (roles) => { draft.roles = roles; keepDraft(); openComposer(); }, {
      key: 'draft',
      args: () => {
        if (!draft.prompt.trim()) { toast('Önce promptu yaz.'); return null; }
        return { id: null, prompt: draft.prompt, attachments: draft.attachments.map(baseName) };
      },
      apply: (s) => {
        draft.agent = s.lead.agent; draft.model = s.lead.model; draft.effort = s.lead.effort; draft.team = true;
        draft.roles = s.roles.map(({ name, agent, model, effort }) => ({ name, agent, model, effort }));
        keepDraft(); openComposer(); toast('Ekip kaydedildi · iş bu ekiple oluşturulacak');
      },
    }, {
      value: { agent: draft.agent, model: draft.model, effort: draft.effort },
      save: (p) => { draft.agent = p.agent; draft.model = p.model; draft.effort = p.effort; keepDraft(); openComposer(); },
    }));
  }

  // working folder
  body.append(optionRow('ÇALIŞMA KLASÖRÜ', draft.cwd ? 'Seçtiğin klasör' : 'Seçmezsen iş kendi klasöründe çalışır', (o) => {
    o.classList.add('folder');
    o.append(el('code', 'path', draft.cwd ?? `${dir}\\Projeler\\…`));
    const pick = el('button', '', 'Seç…');
    pick.onclick = async () => { const folder = await open({ directory: true, title: 'Çalışma klasörünü seç' }); if (typeof folder === 'string') { draft.cwd = folder; keepDraft(); openComposer(); } };
    o.append(pick);
    if (draft.cwd) { const reset = el('button', '', 'Varsayılan'); reset.onclick = () => { draft.cwd = null; keepDraft(); openComposer(); }; o.append(reset); }
  }));

  // actions
  const foot = el('footer', 'drawer-foot');
  const clear = el('button', '', 'Temizle'); clear.title = 'Taslağı sil';
  clear.onclick = () => { draft = emptyDraft(); keepDraft(); openComposer(); };
  const add = el('button', 'primary', 'Sıraya ekle');
  add.onclick = async () => {
    if (!draft.prompt.trim()) { toast('Önce promptu yaz.'); ta.focus(); return; }
    if (snap?.demo) { toast('Örnek veri kipinde iş oluşturulmaz.'); return; }
    add.disabled = true;
    try {
      const job = { title: draft.title, prompt: draft.prompt, agent: draft.agent, model: draft.model, effort: draft.effort, cwd: draft.cwd, team: draft.team && draft.roles.length ? { roles: draft.roles } : null };
      await invoke<string>('create_job', { dir, job, attachments: draft.attachments });
    } catch (e) { toast(String(e)); add.disabled = false; return; }
    const name = draft.title.trim() || 'Yeni iş';
    draft = emptyDraft(); keepDraft(); closeDrawer();
    toast(`“${name}” sıraya eklendi`); lastRowsKey = ''; await refresh();
  };
  foot.append(clear, el('span', 'grow'), add);

  d.append(head, body, foot);
  d.hidden = false; $('scrim').hidden = false;
  body.scrollTop = keepScroll;
  if (!models) void loadModels();
  if (!keepScroll) ta.focus();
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
  if (!isOn(a) && !selected) { b.classList.add('inactive'); b.onclick = null; b.title = OFF(a); b.append(el('span', 'soon', 'kapalı')); }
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
  const close = el('button', 'icon-btn', '✕'); close.title = 'Kapat (Esc)'; close.onclick = closeDrawer;
  top.append(el('h2', '', it.title), close);
  const meta = el('div', 'drawer-meta');
  meta.append(stateBadge(it), modelChip(it), el('span', 'muted small', [it.file, it.runs ? `${it.runs} deneme${it.fails ? ` · ${it.fails} hata` : ''}` : ''].filter(Boolean).join(' · ')));
  const handed = handedText(it.handed_from);
  if (handed) { const h = el('span', 'muted small', handed); h.title = 'Kota azalınca öbür ajana devredildi; yeni ajan dosyaların son halinden sürdü.'; meta.append(h); }
  head.append(top, meta);
  const actions = drawerActions(it);
  if (actions) head.append(actions);
  if (it.result) {
    const box = el('div', `result ${it.state === 'failed' ? 'bad' : 'ok'}`);
    box.append(el('span', 'cap', it.state === 'failed' ? 'Neden durdu' : 'Son mesaj'), el('p', '', it.result));
    head.append(box);
  }

  const body = el('div', 'body');
  if (!editable) body.append(el('div', 'note', it.state === 'running' ? 'İş çalışırken ayarları değiştirilemez.' : 'Bitmiş işin ayarları değiştirilemez.'));
  const finished = it.state === 'done' || it.state === 'failed';
  if (finished) body.append(reportSection(it), snapshotSection(it));
  body.append(promptSection(it), attachmentSection(it, editable));
  if (!finished && it.state === 'waiting') body.append(snapshotSection(it));

  // agent: Codex or Claude alone, or a team (its lead is chosen inside EKİP)
  const inTeam = !!it.team?.roles.length || teamMode.has(it.id);
  body.append(optionRow('AJAN', inTeam ? 'Ekip: yönetici işi rollere dağıtır' : 'İşi hangi yapay zekâ tek başına yapsın?', (o) => {
    for (const a of AGENTS) {
      o.append(agentOpt(a, !inTeam && agent === a, () => {
        if (!editable || (!inTeam && agent === a)) return;
        teamMode.delete(it.id);
        if (it.team?.roles.length) teamStash.set(it.id, it.team.roles.map((r) => ({ ...r })));   // back if "Ekip" is picked again
        const same = agent === a;   // models differ per agent
        void savePatch(it, { agent: a, model: same ? it.model : null, effort: same ? it.effort : null, team: null });
      }));
    }
    const team = opt('Ekip', inTeam, null, () => {
      if (!editable || inTeam) return;
      teamMode.add(it.id);
      const back = teamStash.get(it.id);
      if (back?.length) void savePatch(it, { team: { roles: back } }); else reopenDrawer();
    }, 'Birden çok ajan: bir yönetici ve roller');
    team.classList.add('team-opt'); team.prepend(el('i', 'dot team'));
    o.append(team);
  }));

  if (!inTeam) {
    // model
    const list = models?.[agent] ?? [];
    const current = list.find((m) => m.id === it.model) ?? null;
    const fallback = defaultModel(agent) ?? null;
    const src = models ? (agent === 'codex' ? models.codexSource : models.claudeSource) : null;
    const modelHint = !models ? 'Liste yükleniyor…'
      : src === 'none' ? `${AGENT_NAME[agent]} listesi okunamadı`
      : `${AGENT_NAME[agent]} listesi · ${list.length} model${src === 'live' ? ' · az önce güncellendi' : ''}`;
    const modelSec = optionRow('MODEL', modelHint, (o) => {
      o.append(opt(fallback ? `Varsayılan (${fallback.name})` : 'Varsayılan', !it.model, null, () => { if (editable && it.model) void savePatch(it, { model: null, effort: null }); },
        "Model seçmezsen Claude'da Opus, Codex'te en yeni Sol kullanılır"));
      for (const m of list) {
        o.append(opt(m.name, it.model === m.id, agent, () => {
          if (!editable || it.model === m.id) return;
          const effort = it.effort && m.efforts.includes(it.effort) ? it.effort : null;
          void savePatch(it, { model: m.id, effort });
        }, m.description));
      }
      if (it.model && !current && models) o.append(opt(`${it.model} (dosyadan)`, true, agent, () => {}, 'Dosyada yazan model listede yok'));
    });
    // ↻ fetches both lists live again (new models show up here)
    const reload = el('button', 'link-btn', '↻ yenile');
    reload.title = "Model listelerini Codex ve Claude'dan yeniden oku";
    reload.onclick = () => { reload.textContent = 'okunuyor…'; void loadModels(true); };
    modelSec.querySelector('.pick-head')?.append(reload);
    body.append(modelSec);
    const desc = current?.description || (it.model ? '' : fallback ? `Varsayılan: ${fallback.name} — ${fallback.description}` : '');
    if (desc) body.append(el('p', 'pick-desc', desc));

    // effort
    const efforts = current?.efforts ?? fallback?.efforts ?? [];
    const defEffort = efforts.includes(defaultEffort) || !efforts.length ? defaultEffort : current?.defaultEffort ?? null;
    body.append(optionRow('EFOR', 'Ne kadar düşünsün? Yüksek efor daha iyi ama daha çok kota harcar.', (o) => {
      o.append(opt(defEffort ? `Varsayılan (${EFFORT_NAME[defEffort] ?? defEffort})` : 'Varsayılan', !it.effort, null, () => { if (editable && it.effort) void savePatch(it, { effort: null }); }));
      for (const e of efforts) o.append(opt(EFFORT_NAME[e] ?? e, it.effort === e, agent, () => { if (editable && it.effort !== e) void savePatch(it, { effort: e }); }, e));
      if (it.effort && !efforts.includes(it.effort)) o.append(opt(`${it.effort} (dosyadan)`, true, agent, () => {}));
    }));
  } else {
    body.append(teamSection(it, editable, undefined, {
      key: it.id,
      args: () => ({ id: it.id, prompt: null, attachments: [] }),
      apply: (s) => {
        const roles = s.roles.map(({ name, agent, model, effort }) => ({ name, agent, model, effort }));
        teamMode.add(it.id);
        void savePatch(it, { agent: s.lead.agent, model: s.lead.model, effort: s.lead.effort, team: roles.length ? { roles } : null })
          .then(() => toast(roles.length ? 'Ekip kaydedildi · iş bu ekiple çalışacak' : 'Kaydedildi · öneride rol yok, iş yöneticiyle çalışacak'));
      },
    }, {
      value: { agent, model: it.model, effort: it.effort },
      save: (p) => void savePatch(it, { agent: p.agent, model: p.model, effort: p.effort }),
    }));
  }

  // working folder
  body.append(optionRow('ÇALIŞMA KLASÖRÜ', it.cwd ? 'Seçtiğin klasör' : 'Seçmezsen iş kendi klasöründe çalışır', (o) => {
    o.classList.add('folder');
    o.append(el('code', 'path', it.cwd ?? it.workDir));
    const pick = el('button', '', 'Seç…');
    pick.onclick = async () => {
      if (!editable) return;
      const folder = await open({ directory: true, title: 'Çalışma klasörünü seç' });
      if (typeof folder === 'string') void savePatch(it, { cwd: folder });
    };
    o.append(pick);
    if (it.cwd) { const reset = el('button', '', 'Varsayılan'); reset.onclick = () => { if (editable) void savePatch(it, { cwd: null }); }; o.append(reset); }
  }));

  // facts
  const facts = el('section', 'facts');
  const fact = (label: string, value: string) => { const f = el('div', 'field'); f.append(el('span', '', label), el('code', '', value)); facts.append(f); };
  fact('Dosya', it.file);
  if (it.thread) fact('Sohbet', it.thread);
  if (it.added) fact('Eklendi', it.added);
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
  const cancel = el('button', '', 'Vazgeç'); cancel.onclick = closeDialog;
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
  if (!q || q.fiveHour.left === null) return [`${AGENT_NAME[a]} kotası`, 'okunamadı — iş başlarken yeniden denenir'];
  const left = Math.round(q.fiveHour.left), wk = q.weekly.left === null ? null : Math.round(q.weekly.left);
  const d = toDate(q.fiveHour.resets);
  const text = `5 saatlik %${100 - left} dolu${wk !== null ? ` · haftalık %${100 - wk} dolu` : ''}${left <= 10 && d ? ` · ${hhmm(d)}'te yenilenir` : ''}`;
  return [`${AGENT_NAME[a]} kotası`, text, left <= 10 || (wk !== null && wk <= 5) ? 'lvl-warn' : undefined];
}
async function startQueue(parallel: number, agent: Agent | null, ids: string[]) {
  closeDialog();
  try {
    await invoke('start_queue', { dir, parallel, agent, ids });
    toast('Sıra başladı · pencereyi kapatsan da arka planda sürer');
    window.setTimeout(refresh, 1500);
  } catch (e) { toast(String(e)); }
}

// ---------------------------------------------------------------- settings
interface AgentSettings { enabled: boolean; minLeft5h: number; stopLeftWeekly: number; whenLow: 'wait' | 'handover'; handoverWhenLeft: number; fallbackOrder: Agent[] }
interface Settings {
  general: { parallel: number; keepAwake: boolean };
  appearance: { theme: ThemeChoice; language: 'tr' | 'en' };
  agents: Record<Agent, AgentSettings>;
  team: { roleBlockUsed: number; roleFallback: 'leadDoesIt' | 'otherRole'; fallbackLeadUsed: number; maxParallel: number };
  planner: { switchBelowLeft: number };
}
const agentDefaults = (enabled: boolean): AgentSettings => ({ enabled, minLeft5h: 10, stopLeftWeekly: 5, whenLow: 'wait', handoverWhenLeft: 50, fallbackOrder: [] });
function defaultSettings(): Settings {
  return {
    general: { parallel: 1, keepAwake: true },
    appearance: { theme: storedTheme(), language: 'tr' },
    agents: { codex: agentDefaults(true), claude: agentDefaults(true) },
    team: { roleBlockUsed: 99, roleFallback: 'leadDoesIt', fallbackLeadUsed: 90, maxParallel: 0 },
    planner: { switchBelowLeft: 25 },
  };
}
/** Fills what an older or partial settings file leaves out. */
function mergeSettings(x: Partial<Settings> | null | undefined): Settings {
  const d = defaultSettings();
  if (!x) return d;
  const agents = { ...d.agents };
  for (const a of AGENTS) agents[a] = { ...d.agents[a], ...(x.agents?.[a] ?? {}) };
  return {
    general: { ...d.general, ...(x.general ?? {}) }, appearance: { ...d.appearance, ...(x.appearance ?? {}) },
    agents, team: { ...d.team, ...(x.team ?? {}) }, planner: { ...d.planner, ...(x.planner ?? {}) },
  };
}
let settings: Settings = defaultSettings();
let settingsTab = 'general';

/** A small number box with a % unit, for thresholds. */
function numBox(value: number, min: number, max: number, onChange: (v: number) => void, disabled = false, unit = '%') {
  const w = el('span', 'num-box');
  const i = el('input', 'dlg-input num-input'); i.type = 'number'; i.min = String(min); i.max = String(max); i.step = '1';
  i.value = String(value); i.disabled = disabled;
  i.onchange = () => { const v = Math.max(min, Math.min(max, Math.round(Number(i.value) || 0))); i.value = String(v); onChange(v); };
  // "%10" reads with the sign first in Turkish; a count reads "4 üye"
  if (unit === '%') w.append(el('span', 'unit', unit), i); else w.append(i, el('span', 'unit', unit));
  return w;
}
/** One settings line: label (its explanation in the tooltip), control, optional "yakında". */
function setLine(label: string, tip: string, control: HTMLElement, later = false) {
  const li = el('div', `set-line${later ? ' later' : ''}`);
  const l = el('span', 'set-label', label); l.title = tip;
  li.append(l, control);
  if (later) { li.append(el('span', 'soon', 'yakında')); li.title = `${tip}\n\nAyar saklanır; motor bunu bir sonraki sürümde uygular.`; }
  return li;
}
function choice<T extends string>(items: [T, string, boolean?][], cur: T, onPick: (v: T) => void) {
  const o = el('div', 'opts');
  for (const [v, text, later] of items) {
    const b = opt(text, cur === v, null, () => { if (!later && cur !== v) onPick(v); });
    if (later) { b.disabled = true; b.title = 'Yakında'; }
    o.append(b);
  }
  return o;
}
function toggle(on: boolean, text: string, onFlip: (v: boolean) => void, disabled = false) {
  const b = el('button', `toggle${on ? ' on' : ''}`);
  b.append(el('i', 'tick', on ? '✓' : ''), el('span', '', text));
  b.disabled = disabled; b.onclick = () => onFlip(!on);
  return b;
}

/** Ayarlar: general defaults, agents, quota thresholds and handover, team, appearance. */
function showSettings() {
  let pick = defaultEffort;
  const st: Settings = JSON.parse(JSON.stringify(settings));
  const tabs: [string, string][] = [['general', 'Genel'], ['agents', 'Ajanlar'], ['quota', 'Kota ve devir'], ['team', 'Ekip'], ['look', 'Görünüm']];
  const bar = el('div', 'tabs');
  const pane = el('div', 'set-pane');
  const draw = () => {
    bar.replaceChildren(...tabs.map(([k, t]) => { const b = el('button', settingsTab === k ? 'on' : '', t); b.onclick = () => { settingsTab = k; draw(); }; return b; }));
    pane.replaceChildren();
    const sec = (title: string, sub?: string) => {
      const x = el('section', 'set-sec'); const h = el('div', 'pick-head'); h.append(el('span', 'cap', title));
      if (sub) h.append(el('span', 'muted small', sub));
      x.append(h); pane.append(x); return x;
    };
    if (settingsTab === 'general') {
      const e = sec('VARSAYILAN EFOR', 'işte ya da rolde seçilmemişse');
      e.append(choice(['low', 'medium', 'high', 'xhigh', 'max'].map((v) => [v, EFFORT_NAME[v] ?? v] as [string, string]), pick, (v) => { pick = v; draw(); }));
      e.append(el('p', 'muted small', "Varsayılan model: Claude'da Opus, Codex'te en yeni Sol. Yüksek efor daha iyi sonuç verir, kotayı daha hızlı harcar."));
      const r = sec('ÇALIŞMA');
      r.append(setLine('Başlat ile aynı anda', "Başlat'a basınca en çok kaç iş aynı anda çalışsın. Aynı klasördeki işler yine sırayla çalışır.",
        choice([1, 2, 3, 4, 5].map((n) => [String(n), n === 1 ? '1 · sırayla' : `${n} iş`] as [string, string]), String(st.general.parallel), (v) => { st.general.parallel = Number(v); draw(); })));
      r.append(setLine('Uyanık tut', 'Sıra çalışırken bilgisayar uykuya geçmez, ekran kapanmaz.',
        toggle(st.general.keepAwake, st.general.keepAwake ? 'Açık' : 'Kapalı', (v) => { st.general.keepAwake = v; draw(); })));
      const f = sec('PROJE KLASÖRÜ', 'klasör seçilmeyen işler burada çalışır');
      const row = el('div', 'opts folder'); row.append(el('code', 'path', `${dir}\\Projeler`));
      const openF = el('button', '', 'Aç'); openF.onclick = () => invoke('open_folder', { path: `${dir}\\Projeler` }).catch((x) => toast(String(x)));
      row.append(openF); f.append(row);
    } else if (settingsTab === 'agents') {
      const a = sec('AJANLAR', 'kapalı ajanın işleri sırada bekler');
      for (const ag of AGENTS) {
        const line = el('div', `agent-line ${ag}`);
        const src = ag === 'codex' ? models?.codexSource : models?.claudeSource;
        const n = models?.[ag]?.length ?? 0;
        const state = !models ? ['off', 'denetleniyor…'] : src === 'none' ? ['off', 'Bulunamadı'] : ['on', `Bağlı · ${n} model`];
        const desc = ag === 'codex' ? 'Codex uygulaması ya da VS Code eklentisi' : 'Claude Code (komut satırı)';
        const nameBox = el('div', 'grow'); nameBox.append(el('strong', '', AGENT_NAME[ag]), el('div', 'muted small', desc));
        line.append(el('i', `dot ${ag}`), nameBox, el('span', `state ${state[0]}`, state[1]),
          toggle(st.agents[ag].enabled, 'Etkin', (v) => { st.agents[ag].enabled = v; draw(); }));
        a.append(line);
      }
    } else if (settingsTab === 'quota') {
      pane.append(el('p', 'muted small set-intro', 'Motor her işi başlatmadan önce ajanın kotasını okur. Eşiğin altındaysa o ajana yeni iş vermez; diğer ajanların işleri sürer. Devret seçiliyse kota azalınca işler öbür ajana geçer; haftalık kota bittiğinde de.'));
      for (const ag of AGENTS) {
        const c = st.agents[ag];
        const box = sec(AGENT_NAME[ag].toLocaleUpperCase('tr-TR'), c.enabled ? undefined : 'kapalı');
        box.classList.add('agent-card', ag);
        box.append(setLine('Yeni iş alma sınırı', '5 saatlik kotada kalan bu yüzdenin altına inince bu ajana yeni iş verilmez. Aynı ajanın her ek paralel işi sınırı bir kat artırır (10 → 20 → 30, en çok 60).',
          numBox(c.minLeft5h, 0, 90, (v) => (c.minLeft5h = v))));
        box.append(setLine('Haftalık durma', 'Haftalık kotada kalan bu yüzdenin altına inince ajan bu sıra boyunca yeni iş almaz.',
          numBox(c.stopLeftWeekly, 0, 50, (v) => (c.stopLeftWeekly = v))));
        box.append(setLine('Kota azalınca', 'Bekle: kota yenilenince iş aynı sohbetten sürer. Devret: bekleyen işler öbür ajanda yeni bir sohbetle sürer; yeni ajan dosyaların son halinden devam eder.',
          choice([['wait', 'Yenilenmesini bekle'], ['handover', 'Öbür ajana devret']] as ['wait' | 'handover', string][], c.whenLow, (v) => {
            c.whenLow = v;
            // with two agents the fallback is simply the other one
            c.fallbackOrder = v === 'handover' ? AGENTS.filter((x) => x !== ag) : [];
            draw();
          })));
        box.append(setLine('Devir eşiği', '5 saatlik kotada kalan bu yüzdenin altına inince bekleyen işler öbür ajana geçer (öbür ajanın da kotası varsa). Yeni iş alma sınırından yüksek tutarsan iş daha erken devredilir.',
          numBox(c.handoverWhenLeft, 0, 100, (v) => (c.handoverWhenLeft = v), c.whenLow !== 'handover')));
      }
    } else if (settingsTab === 'team') {
      const t = sec('EKİP ÜYELERİ');
      const leadState = () => (st.team.fallbackLeadUsed >= 100 ? 'Kapalı' : 'Açık · öbür ajan devralır');
      const leadNote = el('p', 'muted small', leadState());
      t.append(setLine('Üyeye iş verme sınırı', 'Üyenin ajanının kotası bu kadar dolduysa yönetici ona iş veremez; işi kendisi yapar ya da bildirir. Yüzde, kullanılan kotadır.',
        numBox(st.team.roleBlockUsed, 50, 100, (v) => (st.team.roleBlockUsed = v))));
      t.append(setLine('Kotası biten üye', 'Yönetici işi kendisi yapsın ya da işi aynı türden başka bir role versin. Başka role ver: işi kotası olan ilk başka role verir ve yöneticiye söyler.',
        choice([['leadDoesIt', 'Yönetici kendisi yapar'], ['otherRole', 'Başka role ver']] as ['leadDoesIt' | 'otherRole', string][], st.team.roleFallback, (v) => { st.team.roleFallback = v; draw(); })));
      t.append(setLine('En çok paralel üye', 'Bir ekip işinde aynı anda çalışan üye sayısı. 0 = sınır yok.', numBox(st.team.maxParallel, 0, 8, (v) => (st.team.maxParallel = v), false, 'üye')));
      const l = sec('YÖNETİCİ');
      l.append(setLine('Yedek yönetici eşiği', 'Yöneticinin 5 saatlik kotası bu kadar dolunca Dawnrun yöneticiden işi toparlamasını ve .dawnrun/devir.md yazmasını ister; iş öbür ajanın yönetiminde sürer. Üyelerin işleri kaybolmaz. 100 = kapalı.',
        numBox(st.team.fallbackLeadUsed, 50, 100, (v) => { st.team.fallbackLeadUsed = v; leadNote.textContent = leadState(); })));
      l.append(leadNote);
      const p = sec('EKİP ÖNERİCİ', '✨ Prompttan ekip öner');
      p.append(setLine('Öbür ajana geç', 'Öneriyi yapacak modelin 5 saatlik kotasında kalan bunun altındaysa öneriyi öbür ajan yapar.',
        numBox(st.planner.switchBelowLeft, 0, 90, (v) => (st.planner.switchBelowLeft = v))));
      p.append(el('p', 'muted small', `Şu an öneren: ${pickLine(planner.agent, planner.model ?? defaultPlanner(planner.agent), planner.effort)} · iş panelindeki ⚙ ile değişir.`));
    } else {
      const th = sec('TEMA');
      th.append(choice([['system', 'Sistem'], ['light', 'Açık'], ['dark', 'Koyu']] as [ThemeChoice, string][], st.appearance.theme, (v) => { st.appearance.theme = v; applyTheme(v); draw(); }));
      th.append(el('p', 'muted small', 'Sistem: Windows açık ya da koyu temaya geçince pencere de geçer.'));
      const lg = sec('DİL');
      lg.append(choice([['tr', 'Türkçe'], ['en', 'English', true]] as ['tr' | 'en', string, boolean?][], st.appearance.language, (v) => { st.appearance.language = v; draw(); }));
      lg.append(el('p', 'muted small', 'İngilizce arayüz yakında. Ajanlara giden ek istekler zaten İngilizceye çevrilir.'));
    }
  };
  draw();
  const before = settings.appearance.theme;
  let saved = false;
  const save = el('button', 'primary', 'Kaydet');
  save.onclick = async () => {
    try {
      if (pick !== defaultEffort) await invoke('set_default_effort', { dir, effort: pick });
      settings = mergeSettings(await invoke<Settings>('save_settings', { dir, settings: st }));
    } catch (e) { toast(String(e)); return; }
    saved = true; defaultEffort = pick; applyTheme(settings.appearance.theme);
    closeDialog(); toast('Ayarlar kaydedildi · çalışan sıra da yeni eşikleri kullanır');
    lastRowsKey = ''; await refresh(); reopenDrawer();
  };
  const box = openDialog('Ayarlar', 'Kaydedince hemen geçerli olur', [bar, pane], [save]);
  box.classList.add('wide');
  // closing without saving puts a previewed theme back
  onDialogClose = () => { if (!saved) applyTheme(before); };
}

/** "Claude · Opus 5.5 · Orta · ekip: 3 rol" — the model and effort the engine will use, defaults included. */
function runsWith(i: Item) {
  const a = i.agentEffective;
  const line = pickLine(a, i.model ?? defaultModel(a)?.id ?? null, i.effort ?? defaultEffort);
  const n = i.team?.roles.length ?? 0;
  return n ? `${line} yönetir · ekip: ${n} rol` : `${line} · tek başına`;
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
  if (!waiting.length) { toast(agent ? `Bekleyen ${AGENT_NAME[agent]} işi yok.` : 'Bekleyen iş yok.'); return; }
  // every agent that will spend quota: the jobs' own and their teammates'
  const used = new Set<Agent>(waiting.flatMap((i) => [i.agentEffective, ...(i.team?.roles ?? []).map((r) => r.agent)]));
  const agents = AGENTS.filter((a) => used.has(a));
  const teams = waiting.filter((i) => i.team?.roles.length).length;
  const rows: [string, string, string?][] = [
    ['İşler', `${waiting.length} iş · ${settings.general.parallel > 1 && waiting.length > 1 ? `aynı anda en çok ${Math.min(settings.general.parallel, waiting.length)} (Ayarlar)` : 'sırayla, tek tek'}${teams ? ' · ekip işinde roller kendi içinde paralel çalışır' : ''}`],
    ...agents.map(quotaFact),
  ];
  // exactly what each job runs with (defaults written out), so nothing is a guess
  for (const i of waiting.slice(0, 6)) rows.push([i.title, runsWith(i)]);
  if (waiting.length > 6) rows.push(['…', `${waiting.length - 6} iş daha`]);
  if (parked) rows.push(['Bekleyecek', `${parked} iş Ayarlar'da kapalı bir ajanda · açılana kadar sırada kalır`, 'lvl-warn']);
  rows.push(['Uzun sıra', "Kota bitince bekler ya da Ayarlar'da seçtiysen öbür ajana devreder; bilgisayar uyanık kalır."]);
  const ok = el('button', 'primary', agent ? `${AGENT_NAME[agent]} işlerini başlat` : 'Başlat');
  ok.onclick = () => void startQueue(Math.min(settings.general.parallel, waiting.length), agent, []);
  openDialog(agent ? `Yalnız ${AGENT_NAME[agent]} işlerini başlat` : 'Sırayı başlat',
    agent ? `Diğer ajanın işleri beklemeye devam eder` : 'Codex ve Claude işleri sırayla çalışır', [facts(rows)], [ok]);
}

function showParallel() {
  const waiting = (snap?.items ?? []).filter((i) => i.state === 'waiting' && isOn(i.agentEffective));
  if (waiting.length < 2) { toast('Paralel için en az 2 bekleyen iş gerekir.'); return; }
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
    warn.textContent = clash ? 'Aynı klasörde çalışan işler aynı anda başlamaz; sırayla çalışırlar.' : '';
    ok.textContent = `Paralel başlat · ${sel.length} iş`;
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
  openDialog('Paralel başlat', '2–5 iş aynı anda, ayrı oturumlarda · kota daha hızlı biter', [list, warn, facts(agents.map(quotaFact))], [ok]);
}

function showStop(now: boolean) {
  const running = (snap?.items ?? []).filter((i) => i.state === 'running');
  const ok = el('button', now ? 'bad' : 'warn', now ? 'Hemen durdur' : 'Bitince durdur');
  ok.onclick = async () => {
    closeDialog();
    try { await invoke('stop_queue', { dir, now }); toast(now ? 'Çalışan işler kesiliyor…' : 'Çalışan işler bitince sıra duracak.'); } catch (e) { toast(String(e)); }
  };
  openDialog(now ? 'Hemen durdur' : 'Bitince durdur',
    now ? 'Çalışan işler şimdi kesilir; sonraki başlatmada aynı sohbetten sürer' : 'Çalışan işler bitsin, yenisi başlamasın',
    [facts([['Çalışan', running.length ? running.map((r) => r.title).join(' · ') : 'yok'],
      ['Bekleyen', `${(snap?.items ?? []).filter((i) => i.state === 'waiting').length} iş · klasörde kalır`]])], [ok]);
}
function showRemove() {
  const dlg = $('dialog'); dlg.replaceChildren();
  const box = el('div', 'box');
  box.append(el('h3', '', 'İş çıkar'), el('div', 'sub', 'Bekleyen ve hatalı işin sıradaki kopyası silinir (asıl dosyan yerinde kalır). Biten iş yalnız listeden kalkar; dosyası "3 - BİTTİ"de, kayıtları duruyor.'));
  const list = el('div', 'list');
  const fill = () => {
    list.replaceChildren();
    const items = (snap?.items ?? []).filter((i) => i.state !== 'running');
    if (!items.length) { list.append(el('span', 'muted', 'Çıkarılabilecek iş yok · çalışan iş çıkarılamaz.')); return; }
    for (const it of items) {
      const li = el('div', 'li'); const grow = el('div', 'grow');
      grow.append(el('div', 'job-title ellipsis', it.title), el('div', 'job-sub ellipsis', `${it.state === 'done' ? 'Bitti · ' : it.state === 'failed' ? 'Hatalı · ' : ''}${it.file}`));
      const btn = el('button', it.state === 'done' ? '' : 'bad', it.state === 'done' ? 'Listeden kaldır' : 'Çıkar');
      btn.onclick = async () => {
        if (snap?.demo) { toast('Örnek veri kipinde değişiklik yapılmaz.'); return; }
        try { await invoke('remove_item', { dir, id: it.id }); await refresh(); fill(); } catch (e) { toast(String(e)); }
      };
      li.append(modelChip(it), grow, btn); list.append(li);
    }
  };
  fill();
  const actions = el('div', 'actions'); const done = el('button', '', 'Bitti'); done.onclick = closeDialog; actions.append(done);
  box.append(list, actions); dlg.append(box); dlg.hidden = false;
  dlg.onclick = (e) => { if (e.target === dlg) closeDialog(); };
}

// ---------------------------------------------------------------- render
function render(s: Snapshot) {
  if (s.demo) s.items = s.items.map(applyDemoPatch);
  // A job that just finished opens its panel with the run summary (unless something else is open).
  const before = new Map((snap?.items ?? []).map((i) => [i.id, i.state]));
  const finished = s.items.find((i) => before.get(i.id) === 'running' && (i.state === 'done' || i.state === 'failed'));
  snap = s;
  if (finished && $('drawer').hidden && $('dialog').hidden) window.setTimeout(() => openDrawer(finished), 0);
  $('demo-tag').hidden = !s.demo;
  const pill = $('pill'); pill.classList.toggle('running', s.running); $('pill-text').textContent = s.running ? 'Çalışıyor' : 'Duruyor';
  const waiting = s.items.filter((i) => i.state === 'waiting');
  // the band says only what needs attention: a stop on its way or a quota wait (the engine writes it)
  const banner = s.running ? s.note ?? '' : '';
  $('banner').textContent = banner; $('banner').hidden = !banner;

  const done = s.items.filter((i) => i.state === 'done').length, total = s.items.length;
  // a running team job counts by the share of its tasks that ended (never a whole job until it is done)
  const partial = s.items.reduce((n, i) => n + (i.state === 'running' && i.tasks?.started ? Math.min(0.95, (i.tasks.done + i.tasks.failed) / i.tasks.started) : 0), 0);
  const pct = total ? Math.round((100 * (done + partial)) / total) : 0;
  $('pct').textContent = `%${pct}`;
  $('count').textContent = `${done} / ${total} iş`;
  const circ = 2 * Math.PI * 43;
  // inline style: a CSS rule would override the attribute; it starts at the top and fills clockwise
  $('ring-fill').style.strokeDasharray = `${(circ * pct) / 100} ${circ}`;
  $('ring-fill').style.opacity = pct ? '1' : '0';   // a round cap would draw a dot at 0%
  const running = s.items.filter((i) => i.state === 'running');
  $('now-text').textContent = running.length ? `Şimdi: ${running.map((r) => r.title).join(' · ')}` : total && done === total ? 'Sıradaki tüm işler bitti' : 'Henüz başlamadı';

  const count = (a: Agent) => waiting.filter((i) => i.agentEffective === a).length;
  renderQuota($('quota-codex'), 'codex', s.quota.codex, count('codex'));
  renderQuota($('quota-claude'), 'claude', s.quota.claude, count('claude'));
  const readAt = Math.max(s.quota.codex?.readAt ?? 0, s.quota.claude?.readAt ?? 0);
  $('quota-age').textContent = readAt ? `güncellendi ${hhmm(new Date(readAt * 1000))}` : '';
  $('quota-age').title = 'Kotalar her dakika kendiliğinden okunur';

  renderRows(s.items);
  renderEvents(s.events);
  ($('btn-codex') as HTMLButtonElement).disabled = s.running || !count('codex');
  ($('btn-claude') as HTMLButtonElement).disabled = s.running || !count('claude');
  const par = $('btn-parallel') as HTMLButtonElement;
  const runnable = waiting.filter((i) => isOn(i.agentEffective));
  par.disabled = s.running || runnable.length < 2;
  par.title = s.running ? 'Sıra zaten çalışıyor'
    : runnable.length < 2 ? 'Birden çok bekleyen iş olunca açılır: birkaç ayrı işi aynı anda çalıştırır. Bir ekip işinin rolleri zaten kendi içinde paralel çalışır.'
    : 'Seçtiğin işleri aynı anda çalıştır (aynı klasördeki işler sırayla)';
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
  } catch (e) { toast(`Kota okunamadı: ${e}`); }
  finally { quotaBusy = false; btn.disabled = false; btn.textContent = '↻'; }
}

async function refresh() {
  if (!dir) return;
  try { render(await invoke<Snapshot>('snapshot', { dir })); } catch (e) { toast(`Sıra okunamadı: ${e}`); }
}

const PROMPT_EXTS = ['md', 'markdown', 'txt', 'docx', 'pdf'];

async function addPaths(paths: string[]) {
  if (!paths.length) return;
  if (snap?.demo) { toast('Örnek veri kipinde dosya eklenmez.'); return; }
  try {
    const r = await invoke<AddResult>('add_files', { dir, paths });
    toast(r.skipped.length
      ? `${r.added.length} iş eklendi · eklenmeyen: ${r.skipped.join(', ')} (iş: .md .txt .docx .pdf · başka dosyaları ek olarak bir işin satırına bırak)`
      : `${r.added.length} iş eklendi`);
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
    toast(`“${it.title}” işine ${r.added.length} ek eklendi${r.skipped.length ? ` · eklenmeyen: ${r.skipped.join(', ')} (klasör eklenmez)` : ''}`);
  } catch (e) { toast(String(e)); return; }
  lastRowsKey = ''; await refresh(); reopenDrawer();
}

// ---------------------------------------------------------------- wiring
async function main() {
  ($('logo') as HTMLImageElement).src = logoUrl;
  const forced = await invoke<ThemeChoice | null>('forced_theme');
  applyTheme(forced ?? storedTheme());
  $('win-min').onclick = () => win.minimize();
  $('win-max').onclick = () => win.toggleMaximize();
  $('win-close').onclick = () => win.close();
  $('btn-settings').onclick = showSettings;
  $('btn-folder').onclick = () => invoke('open_folder', { path: dir }).catch((e) => toast(String(e)));
  $('btn-add').onclick = openComposer;
  $('btn-files').onclick = async () => {
    const picked = await open({ multiple: true, title: 'Dosyalardan iş ekle · her dosya ayrı bir iş', filters: [{ name: 'Prompt (Markdown, metin, Word, PDF)', extensions: PROMPT_EXTS }] });
    await addPaths(Array.isArray(picked) ? picked : picked ? [picked] : []);
  };
  $('btn-remove').onclick = showRemove;
  $('btn-start').onclick = () => showStart(null);
  $('btn-codex').onclick = () => showStart('codex');
  $('btn-claude').onclick = () => showStart('claude');
  $('btn-parallel').onclick = showParallel;
  $('btn-stop-after').onclick = () => showStop(false);
  $('btn-stop-now').onclick = () => showStop(true);
  $('scrim').onclick = closeDrawer;
  window.addEventListener('keydown', (e) => { if (e.key === 'Escape') { closeDialog(); closeDrawer(); } });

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
  // an older window kept the theme only in the browser store; the settings file wins once it names one
  if (!forced) applyTheme(settings.appearance.theme === 'system' ? storedTheme() : settings.appearance.theme);
  await refresh();
  const demoOpen = await invoke<{ row: number | null; dialog: string | null } | null>('demo_open');
  if ((demoOpen?.dialog === 'suggest' || demoOpen?.dialog === 'suggest-edit') && demoOpen.row && snap?.items[demoOpen.row - 1]) {
    // a sample suggestion with a second opinion, and the ⚙ settings open (screenshots only)
    const it = snap.items[demoOpen.row - 1];
    const roles: SuggestedRole[] = [
      { name: 'Görseller', agent: 'codex', model: 'gpt-6.2-sol', effort: 'high', why: 'Görsel üretimi yalnız Codex\'te var.' },
      { name: 'Arayüz', agent: 'claude', model: 'sonnet', effort: 'high', why: 'Ekranlar ve bileşenler; paletle uyumlu temalar.' },
      { name: 'Denetim', agent: 'codex', model: 'gpt-6.1-terra', effort: 'medium', why: 'Ekran görüntüsüyle düzen ve kontrast kontrolü.' },
    ];
    const lead: Pick3 = { agent: 'claude', model: 'opus', effort: 'high' };
    advice.set(it.id, {
      primary: { suggestion: { lead, roles, summary: 'Opus işi üç aşamaya böler; görseller ve arayüz paralel ilerler, denetim sonda.' }, by: { agent: 'claude', model: 'sonnet', effort: 'medium' } },
      alternative: { suggestion: { lead, roles: roles.slice(0, 2), summary: 'Denetimi yönetici kendisi yapar.' }, by: { agent: 'codex', model: 'gpt-6.2-sol', effort: 'medium' } },
      same: false, errors: [],
    });
    if (demoOpen.dialog === 'suggest-edit') cardEditing = it.id + ':p'; else plannerOpen = true;
  }
  if (demoOpen?.row && snap?.items[demoOpen.row - 1]) { await loadModels(); openDrawer(snap.items[demoOpen.row - 1]); }
  if (demoOpen?.dialog === 'team') window.setTimeout(() => document.querySelector('.drawer .team .lead-row')?.scrollIntoView({ block: 'start' }), 1500);
  else if (demoOpen?.dialog === 'suggest' || demoOpen?.dialog === 'suggest-edit') window.setTimeout(() => document.querySelector('.drawer .suggest-btn')?.scrollIntoView({ block: 'start' }), 2500);
  else if (demoOpen?.dialog === 'new') { await loadModels(); openComposer(); }
  else if (demoOpen?.dialog === 'snapshots') window.setTimeout(() => document.querySelector('.drawer .snaps')?.scrollIntoView({ block: 'start' }), 1500);
  else if (demoOpen?.dialog?.startsWith('settings')) { await loadModels(); settingsTab = demoOpen.dialog.split(':')[1] ?? 'general'; showSettings(); }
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
}
void main();

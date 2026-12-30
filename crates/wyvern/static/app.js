'use strict';
// Wyvern UI. No framework: h() builds DOM, pages re-render from fetched state.

// Opened as http://user:password@host/ (a headless Wyvern asks for a password), a
// browser will not fetch a path relative to that address. The origin never carries
// the password, and the browser already has it for the site.
{
  const fetchAt = window.fetch.bind(window);
  window.fetch = (url, opts) => fetchAt(typeof url === 'string' && url.startsWith('/') ? location.origin + url : url, opts);
}

const $ = (id) => document.getElementById(id);
function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'class') el.className = v;
    else if (k in el && k !== 'list') el[k] = v;
    else el.setAttribute(k, v);
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid == null || kid === false) continue;
    el.append(kid.nodeType ? kid : document.createTextNode(String(kid)));
  }
  return el;
}
const fill = (el, ...kids) => { el.replaceChildren(...kids.flat(Infinity).filter((k) => k != null && k !== false).map((k) => (k.nodeType ? k : document.createTextNode(String(k))))); return el; };
async function api(method, url, body) {
  const r = await fetch(url, { method, headers: body ? { 'content-type': 'application/json' } : {}, body: body ? JSON.stringify(body) : undefined });
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(j.error || r.statusText);
  return j;
}
const get = (u) => api('GET', u);
function toast(msg, bad) {
  const t = $('toast');
  t.textContent = msg; t.className = bad ? 'bad' : ''; t.hidden = false;
  clearTimeout(toast.t); toast.t = setTimeout(() => (t.hidden = true), bad ? 7000 : 2600);
}
const guard = (fn) => async (...a) => { try { return await fn(...a); } catch (e) { toast(e.message, true); } };
const badge = (text, kind) => h('span', { class: 'badge ' + (kind || '') }, text);
const bytes = (n) => { if (!n) return '0'; const u = ['B', 'KB', 'MB', 'GB', 'TB']; let i = 0; while (n >= 1024 && i < 4) { n /= 1024; i++; } return n.toFixed(n < 10 && i ? 1 : 0) + ' ' + u[i]; };
const dur = (s) => { if (s == null) return ''; s = Math.round(s); const m = Math.floor(s / 60) % 60, hh = Math.floor(s / 3600); return (hh ? hh + ':' + String(m).padStart(2, '0') : m) + ':' + String(s % 60).padStart(2, '0'); };
const tsec = (t) => { const hh = Math.floor(t / 3600), m = Math.floor(t / 60) % 60; return hh + ':' + String(m).padStart(2, '0') + ':' + (t % 60).toFixed(2).padStart(5, '0'); };
const dayName = (d) => { try { return new Date(d + 'T12:00:00').toLocaleDateString(undefined, { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' }); } catch { return d; } };

const S = { meta: null, shows: [], show: null, spaces: [], types: [], sessions: [], inputs: [], jobs: { active: [], recent: [], queued: 0 }, page: '', rec: { sel: new Set(), filter: 'all', space: '', type: '', offload: '', q: '', open: null },
  deck: { sel: new Set(), filter: 'all', space: '', q: '', open: null, version: null } };

// ------------------------------------------------------------------ dialogs
function closeModal() { $('modal').hidden = true; $('modal').replaceChildren(); }
function modal(title, body, actions) {
  const box = h('div', { class: 'box' }, h('h2', {}, title), body, h('div', { class: 'actions' }, actions));
  fill($('modal'), box); $('modal').hidden = false;
  const first = box.querySelector('input,select,textarea'); if (first) first.focus();
}
$('modal').addEventListener('mousedown', (e) => { if (e.target === $('modal')) closeModal(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') { if (!$('modal').hidden) closeModal(); else closeDrawer(); } });

// fields: {key,label,type:text|date|time|number|textarea|select|check, options:[[value,label]], help}
function fieldInput(f, value) {
  if (f.type === 'select') {
    const s = h('select', {}, f.options.map(([v, l]) => h('option', { value: v == null ? '' : v }, l)));
    s.value = value == null ? '' : value; return s;
  }
  if (f.type === 'textarea') return h('textarea', { value: value || '', placeholder: f.placeholder });
  if (f.type === 'check') return h('input', { type: 'checkbox', checked: !!value });
  return h('input', { type: f.type || 'text', value: value == null ? '' : value, placeholder: f.placeholder, step: f.type === 'number' ? 'any' : undefined });
}
function readField(f, el) {
  if (f.type === 'check') return el.checked ? 1 : 0;
  if (f.type === 'number') return el.value === '' ? null : Number(el.value);
  if (f.type === 'select' && f.numeric) return el.value === '' ? null : Number(el.value);
  return el.value;
}
function buildForm(fields, init) {
  const els = {};
  const grid = h('div', { class: 'form' }, fields.map((f) => {
    els[f.key] = fieldInput(f, init[f.key]);
    return [h('label', {}, f.label), els[f.key], f.help ? h('div', { class: 'help' }, f.help) : null];
  }));
  return { grid, read: () => Object.fromEntries(fields.map((f) => [f.key, readField(f, els[f.key])])), els };
}
function formDialog(title, fields, init, save, extra) {
  const f = buildForm(fields, init || {});
  modal(title, f.grid, [
    extra,
    h('button', { onclick: closeModal }, 'Cancel'),
    h('button', { class: 'primary', onclick: guard(async () => { await save(f.read()); closeModal(); render(); }) }, 'Save'),
  ]);
  return f;
}
function confirmDialog(title, text, label, act) {
  modal(title, h('p', {}, text), [h('button', { onclick: closeModal }, 'Cancel'), h('button', { class: 'primary', onclick: guard(async () => { await act(); closeModal(); render(); }) }, label)]);
}
// Folder picker over the server's filesystem.
function pickFolder(start, done) {
  const list = h('div', { class: 'browse' });
  const here = h('input', { class: 'grow mono', value: start || '' });
  const load = guard(async (p) => {
    const r = await get('/api/fs?path=' + encodeURIComponent(p || ''));
    here.value = r.path;
    fill(list, 
      r.parent ? h('div', { onclick: () => load(r.parent) }, '↑ ..') : null,
      r.dirs.map((d) => h('div', { onclick: () => load(d.path) }, '📁 ' + d.name)),
      h('div', { class: 'dimtext' }, r.files + ' file(s) here'));
    fill(vols, r.volumes.map((v) => h('button', { class: 'small', onclick: () => load(v.path) }, v.name)));
  });
  const vols = h('div', { class: 'row' });
  modal('Choose a folder', h('div', {}, h('div', { class: 'row' }, here, h('button', { onclick: () => load(here.value) }, 'Go')), h('div', { style: 'margin:8px 0' }, vols), list),
    [h('button', { onclick: closeModal }, 'Cancel'), h('button', { class: 'primary', onclick: () => { const v = here.value; closeModal(); done(v); } }, 'Use this folder')]);
  load(start);
}
function closeDrawer() { $('drawer').hidden = true; S.rec.open = null; S.deck.open = null; }

// ------------------------------------------------------------------ routing
const NAV = [
  ['Show', [['overview', 'Overview'], ['schedule', 'Spaces & schedule'], ['import', 'Import CSV'], ['storage', 'Storage'], ['activity', 'Activity']]],
  ['Recording', [['offload', 'Offload'], ['recordings', 'Recordings'], ['checks', 'Checks'], ['colour', 'Colour'], ['scheme', 'Storage scheme'], ['transcode', 'Transcode']]],
  ['Presentation', [['intake', 'Intake'], ['decks', 'Decks'], ['deckchecks', 'Deck checks'], ['fonts', 'Fonts'], ['delivery', 'Delivery']]],
  ['Signage', [['-', 'Not built yet']]],
];
// Pages that are drawn again while work is going on.
const LIVE_PAGES = ['activity', 'offload', 'recordings', 'colour', 'overview', 'intake', 'decks', 'fonts', 'delivery'];
function route() {
  const m = location.hash.match(/^#\/s\/(\d+)\/(\w+)/);
  return m ? { show: Number(m[1]), page: m[2] } : { show: null, page: location.hash === '#/storage' ? 'gstorage' : 'shows' };
}
async function loadShow(id) {
  const [spaces, types, sessions, inputs] = await Promise.all([get('/api/t/spaces?show_id=' + id), get('/api/t/recording_types?show_id=' + id), get('/api/t/sessions?show_id=' + id), get('/api/t/inputs?show_id=' + id)]);
  Object.assign(S, { spaces, types, sessions, inputs });
  S.show = S.shows.find((s) => s.id === id) || null;
}
function sidebar() {
  const r = route();
  const kids = [h('div', { class: 'brand' }, 'WYVERN')];
  if (S.show) {
    kids.push(h('div', { class: 'show', onclick: () => (location.hash = '#/') }, h('b', {}, S.show.name), h('span', {}, 'Change show')));
    for (const [group, items] of NAV) {
      kids.push(h('div', { class: 'group' }, group));
      for (const [key, label] of items) {
        const n = key === 'activity' ? S.jobs.active.length : 0;
        kids.push(h('a', { class: 'nav' + (key === '-' ? ' off' : r.page === key ? ' on' : ''), href: `#/s/${S.show.id}/${key}` }, label, n ? h('span', { class: 'count' }, S.jobs.queued + S.jobs.active.filter((j) => j.status === 'running').length) : null));
      }
    }
  } else {
    kids.push(h('a', { class: 'nav' + (r.page === 'shows' ? ' on' : ''), href: '#/' }, 'Shows'), h('a', { class: 'nav' + (r.page === 'gstorage' ? ' on' : ''), href: '#/storage' }, 'Storage'));
  }
  const t = S.meta.tools;
  kids.push(h('div', { class: 'foot' }, 'v' + S.meta.version, h('br'),
    ['ffmpeg', 'ffprobe', 'rclone'].map((k) => h('span', { style: 'margin-right:8px;color:' + (t[k] ? 'var(--good)' : 'var(--bad)') }, (t[k] ? '● ' : '○ ') + k))));
  fill($('side'), kids);
}
let rendering = 0;
async function render() {
  const mine = ++rendering;
  try {
    const r = route();
    if (!S.meta) S.meta = await get('/api/meta');
    S.shows = await get('/api/t/shows');
    if (r.show) { await loadShow(r.show); if (!S.show) { location.hash = '#/'; return; } } else S.show = null;
    if (S.page !== r.page + ':' + r.show) { closeDrawer(); S.page = r.page + ':' + r.show; }
    const page = await (PAGES[r.page] || PAGES.shows)();
    if (mine !== rendering) return;
    sidebar();
    const main = $('main'), y = main.scrollTop;
    fill(main, h('div', {}, page));
    main.scrollTop = y;
  } catch (e) { toast(e.message, true); }
}
window.addEventListener('hashchange', () => { $('main').scrollTop = 0; render(); });

const PAGES = {};
const head = (title, lead, ...right) => h('div', {}, h('div', { class: 'row spread' }, h('h1', {}, title), h('div', { class: 'row' }, right)), lead ? h('p', { class: 'lead' }, lead) : null);
const optSpaces = (blank) => [[null, blank || '—'], ...S.spaces.map((s) => [s.id, s.name])];
const optTypes = (blank) => [[null, blank || '—'], ...S.types.map((t) => [t.code ? t.id : t.id, t.code])];
const spaceName = (id) => (S.spaces.find((s) => s.id === id) || {}).name || '';
const typeCode = (id) => (S.types.find((t) => t.id === id) || {}).code || '';

// ------------------------------------------------------------------ shows
const SHOW_FIELDS = [
  { key: 'name', label: 'Show name' },
  { key: 'code', label: 'Short code', help: 'Optional, for file names: e.g. DCL26.' },
  { key: 'venue', label: 'Venue' },
  { key: 'venue_address', label: 'Venue address' },
  { key: 'start_date', label: 'First day', type: 'date' },
  { key: 'end_date', label: 'Last day', type: 'date' },
];
PAGES.shows = async () => [
  head('Shows', 'Each show has its own spaces, schedule and recordings. Storage locations, standards and cascades are shared between shows.',
    h('button', { class: 'primary', onclick: () => formDialog('New show', SHOW_FIELDS, {}, async (v) => { const s = await api('POST', '/api/t/shows', v); location.hash = `#/s/${s.id}/overview`; }) }, 'New show')),
  S.shows.length ? h('div', { class: 'cards' }, S.shows.map((s) => h('div', { class: 'card click', onclick: () => (location.hash = `#/s/${s.id}/overview`) },
    h('h2', { style: 'margin:0 0 4px' }, s.name), h('div', { class: 'dimtext' }, [s.venue, s.start_date && (s.start_date + (s.end_date && s.end_date !== s.start_date ? ' → ' + s.end_date : ''))].filter(Boolean).join(' · ') || 'No dates yet'))))
    : h('div', { class: 'card' }, 'No shows yet. Create one to start.'),
];
PAGES.gstorage = async () => storagePage(null);

PAGES.overview = async () => {
  const [sum, st, dk] = await Promise.all([get(`/api/shows/${S.show.id}/summary`), get(`/api/shows/${S.show.id}/storage`), get(`/api/shows/${S.show.id}/decks`)]);
  const c = sum.counts, sh = S.show;
  const dn = (k) => dk.decks.filter(DFILTER_FN[k]).length;
  const dtile = (n, label, cls, filter) => h('div', { class: 'tile ' + (cls || ''), style: 'cursor:pointer', onclick: () => { S.deck.filter = filter; location.hash = `#/s/${sh.id}/decks`; } }, h('b', {}, n), h('span', {}, label));
  const f = buildForm([...SHOW_FIELDS,
    { key: 'dates', label: 'Days (if not every day)', help: 'Comma-separated dates, for shows with gaps. Leave empty to use first day to last day.', placeholder: '2026-12-10, 2026-12-12' },
    { key: 'folder_name', label: 'Show folder', help: 'Created inside every storage location. Fixed once recordings have been offloaded.' },
    { key: 'notes', label: 'Notes', type: 'textarea' }], { ...sh, dates: (sh.dates || []).join(', ') });
  const tile = (n, label, cls, page, filter) => h('div', { class: 'tile ' + (cls || ''), style: page ? 'cursor:pointer' : '', onclick: page ? () => { if (filter) S.rec.filter = filter; location.hash = `#/s/${sh.id}/${page}`; } : null }, h('b', {}, n), h('span', {}, label));
  return [
    head(sh.name, [sh.venue, sh.start_date].filter(Boolean).join(' · '),
      h('button', { class: 'danger', onclick: () => confirmDialog('Delete show', `Delete "${sh.name}" and everything recorded about it in Wyvern? Files already offloaded to storage are not touched.`, 'Delete', async () => { await api('DELETE', '/api/t/shows/' + sh.id); location.hash = '#/'; }) }, 'Delete show')),
    !S.meta.tools.ffmpeg || !S.meta.tools.ffprobe ? h('div', { class: 'note bad' }, 'ffmpeg and ffprobe were not found. Metadata, inspection and transcode need them (brew install ffmpeg).') : null,
    st.warnings.map((w) => h('div', { class: 'note' }, w, ' ', h('a', { href: `#/s/${sh.id}/storage` }, 'Storage'))),
    h('div', { class: 'tiles' },
      tile(c.spaces, 'spaces', '', 'schedule'), tile(c.sessions, 'sessions', '', 'schedule'),
      tile(`${sum.sessions_with_recording}/${sum.sessions_to_record}`, 'sessions with a recording', '', 'recordings'),
      tile(c.recordings, `recordings · ${bytes(c.bytes)} · ${dur(c.seconds)}`, '', 'recordings', 'all'),
      tile(c.safe, `safe (${sum.standard.name})`, c.recordings && c.safe === c.recordings ? 'good' : '', 'recordings', 'notsafe'),
      tile(c.waiting, 'waiting to offload', c.waiting ? 'warn' : '', 'recordings', 'waiting'),
      tile(c.unsorted, 'unsorted', c.unsorted ? 'warn' : '', 'recordings', 'unsorted'),
      tile(c.no_session, 'with no session', c.no_session ? 'warn' : '', 'recordings', 'nosession'),
      tile(c.issues + c.unreadable, 'with issues', c.issues + c.unreadable ? 'bad' : '', 'recordings', 'issues'),
      tile(c.to_check, 'to check', c.to_check ? 'warn' : '', 'recordings', 'check'),
      tile(c.failed, 'failed copies', c.failed ? 'bad' : '', 'recordings', 'failed')),
    h('h2', {}, 'Presentations'),
    h('div', { class: 'tiles' },
      dtile(dk.decks.length, 'decks and media', '', 'all'), dtile(dk.awaited.length, 'sessions still waiting for a deck', dk.awaited.length ? 'warn' : '', 'all'),
      dtile(dn('unsorted'), 'not matched to a session', dn('unsorted') ? 'warn' : '', 'unsorted'), dtile(dn('issues'), 'with issues', dn('issues') ? 'bad' : '', 'issues'),
      dtile(dn('check'), 'to check', dn('check') ? 'warn' : '', 'check'), dtile(dn('updated'), 'changed since approval', dn('updated') ? 'warn' : '', 'updated'),
      dtile(dn('undelivered'), 'to deliver', dn('undelivered') ? 'warn' : '', 'undelivered'), dtile(dn('delivered'), 'on their show machine', dn('delivered') && !dn('undelivered') ? 'good' : '', 'delivered')),
    h('h2', {}, 'Show details'),
    h('div', { class: 'card' }, f.grid, h('div', { class: 'row', style: 'margin-top:14px;justify-content:flex-end' },
      h('button', { class: 'primary', onclick: guard(async () => { const v = f.read(); v.dates = v.dates.split(',').map((d) => d.trim()).filter(Boolean); await api('PUT', '/api/t/shows/' + sh.id, v); toast('Saved'); render(); }) }, 'Save'))),
  ];
};

// ------------------------------------------------------------------ spaces & schedule
const SPACE_FIELDS = [
  { key: 'name', label: 'Name', help: 'Used in folder names and to recognise recordings by their path.' },
  { key: 'code', label: 'Short code', help: 'Optional. Also matched in paths, e.g. RMA.' },
  { key: 'kind', label: 'Kind', type: 'select', options: [['theatre', 'Theatre'], ['stage', 'Stage'], ['room', 'Room'], ['zone', 'Zone'], ['other', 'Other']] },
  { key: 'aspect', label: 'Screen shape', placeholder: '16:9', help: 'Decks for this space are checked against it: 16:9, 4:3, 21:9, or a size like 3840x1080.' },
  { key: 'camera_mask', label: 'Left out of camera checks', placeholder: '78, 5, 20, 25', help: 'A part of this space\'s camera picture the fault checks should not look at: the room\'s own screen in a locked-off shot changes slide, and reads as flicker or as part of the picture dropping out. Left, top, width and height, in percent of the picture. Empty: the whole picture is checked. Inspect the camera recordings again after changing it.' },
  { key: 'notes', label: 'Notes', type: 'textarea' },
];
const sessionFields = () => [
  { key: 'title', label: 'Title' },
  { key: 'space_id', label: 'Space', type: 'select', numeric: true, options: optSpaces('Not placed') },
  { key: 'date', label: 'Date', type: 'date' },
  { key: 'start_time', label: 'Start', type: 'time' },
  { key: 'end_time', label: 'End', type: 'time' },
  { key: 'speakers', label: 'Speakers', help: 'Separate names with semicolons.' },
  { key: 'summary', label: 'Summary', type: 'textarea' },
  { key: 'requirements', label: 'Production requirements', type: 'textarea' },
  { key: 'track', label: 'Track' },
  { key: 'external_id', label: 'Session ID', help: 'From the event platform, if there is one. CSV re-imports update by this.' },
  { key: 'record', label: 'To be recorded', type: 'check' },
  { key: 'deck_expected', label: 'Slides expected', type: 'check', help: 'Untick for sessions with no deck, so they are not listed as awaited.' },
  { key: 'notes', label: 'Notes', type: 'textarea' },
];
const editSession = (s) => formDialog(s.id ? 'Edit session' : 'New session', sessionFields(), s, (v) => s.id ? api('PUT', '/api/t/sessions/' + s.id, v) : api('POST', '/api/t/sessions', { ...v, show_id: S.show.id }),
  s.id ? [h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/sessions/' + s.id); closeModal(); render(); }) }, 'Delete'),
    h('button', { title: 'A speaker swapped, a session moved or cancelled once the event is running: kept as a change, with how the schedule had it.', onclick: () => { closeModal(); changeSession(s); } }, 'Change on the day…')] : null);
// How the schedule had a session before it changed on the day, in a few words.
// why nothing is owed for a session that is off
const offWords = (s) => (s.cancelled === 2 ? 'not recorded: client\'s request' : 'cancelled');
const wasWords = (s) => {
  const w = s.was, t = (x) => (x || '').slice(0, 5), p = [];
  if (!w) return '';
  if ((w.title || '') !== (s.title || '')) p.push(`“${w.title}”`);
  if ((w.speakers || '') !== (s.speakers || '')) p.push(w.speakers || 'no speaker named');
  if (w.date !== s.date || t(w.start_time) !== t(s.start_time) || t(w.end_time) !== t(s.end_time)) p.push(`${w.date !== s.date ? w.date + ' ' : ''}${t(w.start_time)}–${t(w.end_time)}`);
  if (w.space_id !== s.space_id) p.push(w.space || spaceName(w.space_id));
  return (p.length ? 'was ' + p.join(' · ') : '') + (s.change_note ? `${p.length ? ' — ' : ''}${s.change_note}` : '');
};
const changeSession = (s) => formDialog('Change on the day', [
  { key: 'title', label: 'Title' },
  { key: 'speakers', label: 'Speakers', help: 'Separate names with semicolons.' },
  { key: 'space_id', label: 'Space', type: 'select', numeric: true, options: optSpaces('As it is') },
  { key: 'date', label: 'Date', type: 'date' },
  { key: 'start_time', label: 'Start', type: 'time' },
  { key: 'end_time', label: 'End', type: 'time' },
  { key: 'state', label: 'The session', type: 'select', options: [['on', 'takes place, as set out here'], ['cancelled', 'was cancelled: it did not take place'], ['not_recorded', 'took place, and was not recorded at the client\'s request']],
    help: 'A session that was cancelled, or that the client asked not to have recorded, stays in the schedule, marked as which. Nothing is expected for it: it is not listed as missing a recording or a deck, it claims no recording, and it is left out when folders and timelines are made for every session. If a recording does run through a session that was not to be recorded, the Deliverables page says so.' },
  { key: 'note', label: 'What happened', type: 'textarea', help: 'In a few words: “speaker ill, swapped with the 14:00 in Room A”. It goes into the READ ME left in any folder already made under the old name, the editor\'s notes and the reports.' }],
{ ...s, note: s.change_note || '', state: s.cancelled === 2 ? 'not_recorded' : s.cancelled ? 'cancelled' : 'on' },
async (v) => { const r = await api('POST', `/api/sessions/${s.id}/change`, v); toast(r.recordings_moved ? `Recorded. ${r.recordings_moved} recording${r.recordings_moved > 1 ? 's' : ''} now under another session` : 'Recorded'); },
s.was || s.cancelled ? h('button', { onclick: guard(async () => { await api('POST', `/api/sessions/${s.id}/change`, { undo: true }); closeModal(); toast('Back to how the schedule had it'); render(); }) }, 'Back to how it was') : null);
const sched = { space: '', day: '' };
PAGES.schedule = async () => {
  const id = S.show.id;
  const editSpace = (sp) => formDialog(sp.id ? 'Edit space' : 'New space', SPACE_FIELDS, sp, (v) => sp.id ? api('PUT', '/api/t/spaces/' + sp.id, v) : api('POST', '/api/t/spaces', { ...v, show_id: id, sort_order: S.spaces.length }),
    sp.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/spaces/' + sp.id); closeModal(); render(); }) }, 'Delete') : null);
  const days = [...new Set(S.sessions.map((s) => s.date).filter(Boolean))].sort();
  const shown = S.sessions.filter((s) => (!sched.space || String(s.space_id) === sched.space) && (!sched.day || s.date === sched.day));
  const sel = (key, opts) => { const el = h('select', { onchange: () => { sched[key] = el.value; render(); } }, opts.map(([v, l]) => h('option', { value: v }, l))); el.value = sched[key]; return el; };
  const byDay = {};
  for (const s of shown) (byDay[s.date || ''] = byDay[s.date || ''] || []).push(s);
  return [
    head('Spaces & schedule', 'Theatres, stages and zones, and the sessions in each. Recordings are matched to sessions by space and time.'),
    h('div', { class: 'row spread' }, h('h2', { style: 'margin:0' }, 'Spaces'), h('button', { onclick: () => editSpace({ kind: 'theatre' }) }, 'Add space')),
    h('div', { class: 'cards', style: 'margin-top:10px' }, S.spaces.map((sp) => h('div', { class: 'card click', onclick: () => editSpace(sp) },
      h('b', {}, sp.name), ' ', sp.code ? badge(sp.code) : null, h('div', { class: 'dimtext' }, sp.kind + ' · ' + S.sessions.filter((s) => s.space_id === sp.id).length + ' sessions')))),
    !S.spaces.length ? h('div', { class: 'card', style: 'margin-top:10px' }, 'No spaces yet. Add them here, or import a schedule CSV and they are created from it.') : null,
    h('div', { class: 'row spread', style: 'margin-top:26px' }, h('h2', { style: 'margin:0' }, `Sessions (${shown.length})`),
      h('div', { class: 'row' }, sel('space', [['', 'All spaces'], ...S.spaces.map((s) => [String(s.id), s.name])]), sel('day', [['', 'All days'], ...days.map((d) => [d, d])]),
        h('a', { class: 'btn', href: `#/s/${id}/import` }, 'Import CSV'), h('button', { class: 'primary', onclick: () => editSession({ record: 1, date: sched.day || days[0] || S.show.start_date, space_id: sched.space ? Number(sched.space) : null }) }, 'Add session'))),
    Object.keys(byDay).sort().map((d) => [h('div', { class: 'day' }, d ? dayName(d) : 'No date'),
      h('table', {}, h('thead', {}, h('tr', {}, ['Time', 'Space', 'Title', 'Speakers', 'Production', ''].map((t) => h('th', {}, t)))),
        h('tbody', {}, byDay[d].map((s) => h('tr', { class: 'click', onclick: () => editSession(s) },
          h('td', { class: 'mono' }, (s.start_time || '') + (s.end_time ? '–' + s.end_time : '')), h('td', {}, spaceName(s.space_id) || badge('not placed', 'warn')),
          h('td', {}, s.title, s.track ? h('div', { class: 'sub' }, s.track) : null, s.was || s.cancelled ? h('div', { class: 'sub' }, wasWords(s)) : null), h('td', {}, s.speakers), h('td', {}, s.requirements),
          h('td', {}, s.cancelled ? badge(offWords(s), 'warn') : s.was ? badge('changed', 'info') : null, ' ', s.record ? null : badge('not recorded'))))))]),
  ];
};

// ------------------------------------------------------------------ CSV import
const imp = { csv: '', preview: null, mapping: {}, name: '' };
PAGES.import = async () => {
  const id = S.show.id;
  const file = h('input', { type: 'file', accept: '.csv,.tsv,.txt,text/csv', onchange: guard(async () => {
    if (!file.files[0]) return;
    imp.name = file.files[0].name; imp.csv = await file.files[0].text();
    imp.preview = await api('POST', `/api/shows/${id}/import/preview`, { csv: imp.csv }); imp.mapping = { ...imp.preview.mapping }; render();
  }) });
  const out = [head('Import CSV', 'Bring in a schedule exported from an event platform or a spreadsheet. Pick the file, check which column is which, then import. Spaces named in the file are created if they do not exist.'),
    h('div', { class: 'card' }, h('div', { class: 'row' }, file, imp.name ? h('span', { class: 'dimtext' }, `${imp.name}: ${imp.preview.total} rows`) : null))];
  const p = imp.preview;
  if (!p) return out;
  const opts = buildForm([
    { key: 'default_date', label: 'Date for rows without one', type: 'date' },
    { key: 'default_space_id', label: 'Space for rows without one', type: 'select', numeric: true, options: optSpaces('None') },
    { key: 'day_first', label: 'Dates are day/month', type: 'check', help: 'For 03/04/2026 style dates: ticked reads 3 April, unticked 4 March.' },
    { key: 'split_commas', label: 'Commas separate speakers', type: 'check', help: 'Untick if speaker cells look like "Name, Company".' },
    { key: 'update_existing', label: 'Update sessions already here', type: 'check', help: 'Matched by session ID, or by space, date, start and title.' },
  ], { default_date: S.show.start_date, day_first: 1, split_commas: 1, update_existing: 1 });
  const col = (key) => { const s = h('select', { onchange: () => { imp.mapping[key] = s.value === '' ? null : Number(s.value); render(); } }, h('option', { value: '' }, '— not in this file —'), p.headers.map((hd, n) => h('option', { value: n }, hd || `column ${n + 1}`))); s.value = imp.mapping[key] == null ? '' : imp.mapping[key]; return s; };
  const sample = (key) => imp.mapping[key] == null ? '' : p.rows.slice(0, 3).map((r) => r[imp.mapping[key]]).filter(Boolean).join('  ·  ');
  out.push(h('h2', {}, 'Columns'),
    h('table', {}, h('thead', {}, h('tr', {}, ['Wyvern field', 'Column in the file', 'First values'].map((t) => h('th', {}, t)))),
      h('tbody', {}, p.fields.map((f) => h('tr', {}, h('td', {}, f.label), h('td', {}, col(f.key)), h('td', { class: 'sub' }, sample(f.key)))))),
    imp.mapping.title == null ? h('div', { class: 'note bad' }, 'Choose the column that holds the session title.') : null,
    imp.mapping.start == null && imp.mapping.slot == null ? h('div', { class: 'note bad' }, 'Choose a start time column, or a time slot column.') : null,
    h('h2', {}, 'Options'), h('div', { class: 'card' }, opts.grid),
    h('div', { class: 'row', style: 'margin-top:14px' }, h('button', { class: 'primary', onclick: guard(async () => {
      const o = opts.read();
      const r = await api('POST', `/api/shows/${id}/import/commit`, { csv: imp.csv, mapping: imp.mapping, ...o, day_first: !!o.day_first, split_commas: !!o.split_commas, update_existing: !!o.update_existing });
      modal('Import finished', h('div', {}, h('p', {}, `${r.created} sessions created, ${r.updated} updated, ${r.spaces_created} spaces created, ${r.skipped.length} rows skipped.`),
        r.skipped.length ? h('table', {}, h('tbody', {}, r.skipped.slice(0, 50).map((s) => h('tr', {}, h('td', {}, 'row ' + s.row), h('td', {}, s.title || ''), h('td', {}, s.reason))))) : null),
        [h('button', { class: 'primary', onclick: () => { closeModal(); imp.preview = null; imp.name = ''; location.hash = `#/s/${id}/schedule`; } }, 'See the schedule')]);
    }) }, `Import ${p.total} rows`)));
  return out;
};

// ------------------------------------------------------------------ storage
/** A recording's chain of custody: every hash taken of it, where and when, shown when asked. */
function custodyBox(aid) {
  const box = h('div', { style: 'margin-top:6px' });
  const show = guard(async () => {
    const r = await get(`/api/assets/${aid}/custody`);
    fill(box, r.chain.length ? h('table', {}, h('thead', {}, h('tr', {}, ['When', 'What', 'Where', 'Hash'].map((t) => h('th', {}, t)))),
      h('tbody', {}, r.chain.map((e) => h('tr', { class: e.ok ? '' : 'bad' }, h('td', { class: 'mono' }, (e.at || '').replace('T', ' ').slice(0, 19)), h('td', {}, e.event, e.note ? h('div', { class: 'sub' }, e.note) : null),
        h('td', {}, h('b', {}, e.location || ''), h('div', { class: 'sub mono', style: 'word-break:break-all' }, e.path || '')), h('td', { class: 'mono' }, e.hash ? (e.algo + ' ' + e.hash) : '')))))
      : h('div', { class: 'dimtext' }, 'Nothing recorded yet: the chain starts when the card is first read.'));
  });
  fill(box, h('button', { class: 'small', onclick: show }, 'Chain of custody'));
  return box;
}

const KINDS = [['local', 'Local storage'], ['das', 'DAS (direct-attached)'], ['nas', 'NAS (mounted share)'], ['cloud', 'Cloud service (via rclone)'], ['rclone', 'rclone endpoint'], ['inplace', 'Where the footage already is (clones, takes no room)'], ['wyvern', 'Wyvern server (this computer offloads for a show held there)']];
const isRemote = (k) => k === 'cloud' || k === 'rclone' || k === 'wyvern';

// ------------------------------------------------------------------ ingest station
// A show held on a Wyvern server, offloaded into from this computer: the server's password,
// taking one of its shows on, and how the sending stands.
function serverPassword(l) {
  const pw = h('input', { type: 'password', autocomplete: 'new-password', placeholder: 'the password the server was started with', style: 'width:100%' });
  modal('Password for ' + l.name, h('div', {}, h('div', { class: 'form' }, h('label', {}, 'Password'), pw),
    h('p', { class: 'dimtext' }, 'Kept on this computer only, apart from the location, and never shown again. Leave it empty to remove it.')),
    [h('button', { onclick: closeModal }, 'Cancel'),
      h('button', { class: 'primary', onclick: guard(async () => { await api('POST', `/api/station/servers/${l.id}/password`, { password: pw.value }); closeModal(); toast(pw.value ? 'Password kept' : 'Password removed'); }) }, 'Save')]);
}
async function takeOnShow(l, locs) {
  const r = await api('GET', `/api/station/servers/${l.id}/shows`);
  const local = locs.filter((x) => x.enabled && !isRemote(x.kind));
  if (!local.length) return toast('Add storage on this computer first: the cards are copied there before they are sent.', true);
  const show = h('select', { style: 'width:100%' }, r.shows.map((s) => h('option', { value: s.id }, s.name + (s.start_date ? ' (' + s.start_date + ')' : ''))));
  const cache = h('select', { style: 'width:100%' }, local.map((x) => h('option', { value: x.id }, `${x.name} (${x.path})`)));
  const clear = h('input', { type: 'checkbox', style: 'width:auto' });
  modal('Offload here for a show on ' + l.name, h('div', {},
    h('p', { class: 'dimtext' }, `This computer is "${r.station}" to the server (Wyvern ${r.version}). It keeps a copy of the show's schedule, copies each card to its own storage and proves it, then sends every recording to the server with the card's hash; the server files it and proves its own copy against that hash. While the server cannot be reached the recordings wait here, and go when it answers again.`),
    r.shows.length ? h('div', { class: 'form' }, h('label', {}, 'Show on the server'), show, h('label', {}, 'Copy cards first to'), cache,
      h('label', {}, 'Afterwards'), h('label', { style: 'display:flex; gap:8px; align-items:center; width:auto' }, clear, h('span', {}, 'Clear a recording from this computer once the server has proved its copy')))
      : h('div', { class: 'note' }, 'The server holds no shows yet.')),
    [h('button', { onclick: closeModal }, 'Cancel'),
      h('button', { class: 'primary', disabled: !r.shows.length, onclick: guard(async () => {
        const got = await api('POST', '/api/station/link', { location_id: l.id, show_id: Number(show.value), cache_location_id: Number(cache.value), clear: clear.checked });
        closeModal(); toast(got.already ? 'Already taken on: the schedule was brought down again' : 'Taken on'); location.hash = `#/s/${got.show.id}/offload`;
      }) }, 'Take it on')]);
}
async function stationCard(show) {
  const st = await get(`/api/shows/${show.id}/station`);
  if (!st.station) return null;
  const r = st.recordings || {};
  return h('div', { class: 'card' },
    h('div', { class: 'row' }, h('b', {}, 'Offloaded here for ' + st.server), st.reachable ? badge('server answers', 'good') : badge('server not reachable', 'bad'), st.password_set ? null : badge('no password', 'warn')),
    h('div', { class: 'sub' }, `This computer is "${st.name}". ${r.sent || 0} of ${r.total || 0} recordings are on the server, proved against their cards` + (r.total > r.sent ? `; ${bytes(r.bytes_to_go || 0)} to go` : '') + (st.queued ? `, ${st.queued} queued` : '') + '.'),
    (st.recent_failures || []).length && r.total > r.sent ? h('div', { class: 'note' }, 'Last try: ' + st.recent_failures[0].error) : null,
    h('div', { class: 'row', style: 'margin-top:8px' },
      h('button', { class: 'small', onclick: guard(async () => { await api('POST', `/api/shows/${show.id}/station/refresh`); toast('Schedule brought down'); render(); }) }, 'Bring the schedule down again'),
      h('button', { class: 'small', onclick: guard(async () => { const q = await api('POST', `/api/shows/${show.id}/station/send`); toast(q.queued ? `${q.queued} queued` : 'Nothing to send'); render(); }) }, 'Send now')));
}
async function storagePage(show) {
  const [locs, stds, cascades, st, up] = await Promise.all([get('/api/t/storage_locations'), get('/api/t/storage_standards'), get('/api/t/cascades'), show ? get(`/api/shows/${show.id}/storage`) : null, show ? get(`/api/shows/${show.id}/uploads`) : {}]);
  const locName = (id) => (locs.find((l) => l.id === id) || {}).name || 'missing location';
  const editLoc = (l) => {
    const f = formDialog(l.id ? 'Edit storage location' : 'New storage location', [
      { key: 'name', label: 'Name', help: 'e.g. "RAID A", "Office NAS", "B2 archive".' },
      { key: 'kind', label: 'Kind', type: 'select', options: KINDS },
      { key: 'path', label: 'Path or remote', help: 'A folder for local, DAS and NAS storage. Where the footage already is: a folder on the same disk as the recordings, which clones them there rather than copying (APFS, or a Linux disk with reflinks); a clone takes no room, and is not a second copy. For cloud and rclone, a remote and path as rclone writes it: remote:bucket/folder. For a Wyvern server, its address, e.g. http://nas.local:47600.' + (S.meta.remotes.length ? ' Remotes configured here: ' + S.meta.remotes.join(' ') : S.meta.tools.rclone ? ' No rclone remotes are configured on this machine yet.' : ' rclone is not installed.') },
      { key: 'enabled', label: 'In use', type: 'check' },
      { key: 'notes', label: 'Notes', type: 'textarea' },
    ], l, (v) => l.id ? api('PUT', '/api/t/storage_locations/' + l.id, v) : api('POST', '/api/t/storage_locations', v),
      [l.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/storage_locations/' + l.id); closeModal(); render(); }) }, 'Delete') : null,
        l.id && l.kind === 'wyvern' ? h('button', { onclick: () => serverPassword(l) }, 'Password…') : null,
        l.id && l.kind === 'wyvern' ? h('button', { onclick: guard(() => takeOnShow(l, locs)) }, 'Take on a show…') : null,
        h('button', { onclick: () => { const cur = f.read(); if (isRemote(cur.kind)) return toast(cur.kind === 'wyvern' ? 'Type the server\'s address.' : 'Type the rclone remote and path for this kind.'); pickFolder(cur.path, (p) => editLoc({ ...l, ...cur, path: p })); } }, 'Browse…')]);
  };
  const editStd = (s) => formDialog(s.id ? 'Edit storage standard' : 'New storage standard', [
    { key: 'name', label: 'Name' },
    { key: 'copies', label: 'Copies required', type: 'select', numeric: true, options: [[1, '1: no backup'], [2, '2 places'], [3, '3 places'], [4, '4 places']] },
    { key: 'verify', label: 'Verification', type: 'select', options: [['checksum', 'Checksum: read every copy back and compare'], ['size', 'Size only'], ['none', 'None']] },
    { key: 'algo', label: 'Checksum', type: 'select', options: [['xxh64', 'xxHash64 (fast, the offload standard)'], ['sha256', 'SHA-256 (slower)']] },
    { key: 'notes', label: 'Notes', type: 'textarea' },
  ], s, (v) => s.id ? api('PUT', '/api/t/storage_standards/' + s.id, v) : api('POST', '/api/t/storage_standards', v),
    s.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/storage_standards/' + s.id); closeModal(); render(); }) }, 'Delete') : null);
  const editCascade = (c) => {
    const steps = (c.steps || []).map((s) => ({ ...s }));
    const name = h('input', { value: c.name || '', placeholder: 'e.g. RAID then NAS then cloud', style: 'width:100%' });
    const box = h('div', { class: 'steps' });
    const draw = () => fill(box, steps.map((st, n) => {
      const loc = h('select', { class: 'grow', onchange: () => { st.location_id = Number(loc.value); draw(); } }, locs.map((l) => h('option', { value: l.id }, `${l.name} (${l.kind})`)));
      loc.value = st.location_id;
      const src = h('select', { onchange: () => (st.source = src.value), disabled: n === 0 }, h('option', { value: 'previous' }, 'copy from the step before'), h('option', { value: 'media' }, 'copy from the recording media'));
      src.value = n === 0 ? 'media' : st.source || 'previous';
      const l = locs.find((x) => x.id === Number(st.location_id)) || {};
      const tick = (key, words, on = true) => h('label', { style: 'display:flex; gap:8px; align-items:flex-start; width:auto' }, h('input', { type: 'checkbox', style: 'flex:none; width:auto; margin-top:3px', checked: !!st[key], disabled: !on, onchange: (e) => { st[key] = e.target.checked; draw(); } }), h('span', {}, words));
      const cached = !!(steps[0] || {}).cache;
      let opts = null;
      if (n === 0 && !isRemote(l.kind)) {
        opts = [tick('cache', 'Fast cache: the card is free once this copy is proved; the other steps follow from it in the background'),
          tick('clear', 'Clear a recording from the cache once the standard\'s copies on the other steps are proved by checksum against the card', !!st.cache)];
        if (st.cache && st.clear) {
          const field = (key, place) => h('input', { type: 'number', min: 0, step: 'any', value: st[key] || '', placeholder: place, style: 'width:6em', onchange: (e) => { const v = Number(e.target.value); if (v > 0) st[key] = v; else delete st[key]; } });
          const line = (...kids) => h('div', { style: 'display:flex; gap:6px; align-items:center; margin-left:24px' }, ...kids);
          opts.push(line('Keep it', field('keep_h', '0'), 'hours after it is cached'),
            line('Clear only when fewer than', field('free_gb', 'any'), 'GB are free on it'),
            h('div', { class: 'sub', style: 'margin-left:24px' }, 'Left empty, a recording goes as soon as it is safe. With a GB figure the oldest safe recordings go first, only while the cache is that full, and the hours are not waited for.'));
        }
      } else if (n > 0 && isRemote(l.kind)) {
        if (st.made === undefined) st.made = true;
        if (st.read_back === undefined) st.read_back = true;
        const mode = h('select', { onchange: () => (st.mode = mode.value) }, h('option', { value: 'all' }, 'everything, in one go'), h('option', { value: 'proxies_first' }, 'proxies and what has no proxy first, then the originals'), h('option', { value: 'proxies_only' }, 'proxies and what has no proxy only'));
        mode.value = st.mode || 'all';
        const bw = h('input', { value: st.bwlimit || '', placeholder: 'no limit', style: 'width:9em', title: 'rclone --bwlimit, e.g. 20M or "08:00,10M 19:00,off"', onchange: () => (st.bwlimit = bw.value) });
        opts = [h('div', { class: 'row', style: 'gap:6px' }, 'Send', mode, 'at most', bw),
          tick('made', 'Also send what Wyvern makes (sound, proxies, reports, finished files): not the editor\'s folders or the one copy, which are clones', st.made !== false),
          tick('read_back', 'Where the service keeps no hash (an SMB share, an encrypted remote), read every file back and check it: a second transfer, and without it copies there are checked by size and do not count towards clearing the cache')];
      } else if (n > 0 && !cached) {
        opts = tick('background', 'In the background, after the card is free');
      } else if (n > 0) {
        opts = h('span', { class: 'dimtext' }, 'Copied on from the cache in the background.');
      }
      return h('div', {}, h('div', { class: 'step' }, h('b', {}, n + 1 + '.'), n === 0 ? 'Write to' : 'then', loc, src,
        h('button', { class: 'small', disabled: n === 0, onclick: () => { steps.splice(n - 1, 0, steps.splice(n, 1)[0]); draw(); } }, '↑'),
        h('button', { class: 'small danger', onclick: () => { steps.splice(n, 1); draw(); } }, '✕')),
        opts ? h('div', { class: 'sub', style: 'margin:0 0 10px 22px; display:grid; gap:4px' }, opts) : null);
    }), h('button', { disabled: !locs.length, onclick: () => { steps.push({ location_id: locs[0].id, source: 'previous' }); draw(); } }, 'Add step'),
      !locs.length ? h('div', { class: 'dimtext' }, 'Create a storage location first.') : null);
    draw();
    modal(c.id ? 'Edit cascade' : 'New cascade', h('div', {}, h('div', { class: 'form' }, h('label', {}, 'Name'), name), h('h2', {}, 'Steps'), box,
      h('p', { class: 'dimtext' }, 'Each step makes one copy. "From the step before" reads the copy just made (fast disk to disk, and frees the card reader sooner); "from the recording media" reads the card again, which is independent of the first copy. A cloud service (Box, Google Drive, Dropbox, OneDrive, Nextcloud, anything rclone reaches) is sent to in the background, and every file there is checked against the remote\'s own hash. Nothing there is written over: what a newer file replaces is kept in .wyvern-replaced.')),
      [c.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/cascades/' + c.id); closeModal(); render(); }) }, 'Delete') : null,
        h('button', { onclick: closeModal }, 'Cancel'),
        h('button', { class: 'primary', onclick: guard(async () => { const v = { name: name.value || 'Cascade', steps }; await (c.id ? api('PUT', '/api/t/cascades/' + c.id, v) : api('POST', '/api/t/cascades', v)); closeModal(); render(); }) }, 'Save')]);
  };
  const out = [head('Storage', 'Where recordings go, how many copies there must be, and in what order they are made. These are shared between shows; each show chooses a standard and a cascade.')];
  if (show) {
    const pick = (key, rows, blank) => { const s = h('select', { onchange: guard(async () => { await api('PUT', '/api/t/shows/' + show.id, { [key]: s.value === '' ? null : Number(s.value) }); render(); }) }, h('option', { value: '' }, blank), rows.map((r) => h('option', { value: r.id }, r.name))); s.value = show[key] == null ? '' : show[key]; return s; };
    const sc = show.remote ? await stationCard(show) : null;
    if (sc) out.push(h('h2', {}, 'Ingest station'), sc);
    out.push(h('h2', {}, 'This show'), h('div', { class: 'card' },
      h('div', { class: 'form' }, h('label', {}, 'Storage standard'), pick('standard_id', stds, 'Choose…'), h('label', {}, 'Storage cascade'), pick('cascade_id', cascades, 'Choose…')),
      st.warnings.map((w) => h('div', { class: 'note' }, w)),
      st.steps.length ? h('div', { style: 'margin-top:12px' }, st.steps.map((x, n) => { const u = (up.steps || []).find((y) => y.step === n) || {}; const r = u.recordings || {}; return h('div', { style: 'margin:4px 0' }, h('div', { class: 'row' }, h('b', {}, n + 1 + '.'), x.location ? x.location.name : 'missing', h('span', { class: 'sub mono' }, x.location ? x.location.path + (x.location.kind === 'wyvern' ? '' : '/' + show.folder_name) : ''), x.available ? badge('available', 'good') : badge('not available', 'bad'),
        r.n ? h('span', { class: 'sub' }, [`${r.proved} proved`, r.by_size ? `${r.by_size} by size` : '', r.waiting ? `${r.waiting} waiting` : '', r.failed ? `${r.failed} failed` : '', r.cleared ? `${r.cleared} cleared` : ''].filter(Boolean).join(' · ')) : null,
        u.job ? badge(u.job.status === 'running' ? `sending ${Math.round((u.job.progress || 0) * 100)}%` : 'queued', 'info') : null),
        u.remote ? h('div', { class: 'sub', style: 'margin-left:22px' }, (u.made && u.made.n ? `${u.made.n} files Wyvern made are there (${bytes(u.made.bytes)}). ` : '') + (u.last ? `Last send ${(u.last.at || '').replace('T', ' ').slice(0, 16)}: ${u.last.error || ((u.last.detail || {}).sent || 0) + ' sent'}` + (((u.last.detail || {}).held || []).length ? `, ${u.last.detail.held.length} held back by the step's choice` : '') : 'Not sent to yet.'), ' ',
          h('button', { class: 'small', onclick: guard(async () => { await api('POST', `/api/shows/${show.id}/uploads`); toast('Queued'); render(); }) }, 'Send now')) : null); })) : null));
  }
  out.push(
    h('div', { class: 'row spread' }, h('h2', {}, 'Storage locations'), h('button', { onclick: () => editLoc({ kind: 'local', enabled: 1 }) }, 'Add location')),
    locs.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Name', 'Kind', 'Path or remote', ''].map((t) => h('th', {}, t)))), h('tbody', {}, locs.map((l) => h('tr', { class: 'click' + (l.enabled ? '' : ' dim'), onclick: () => editLoc(l) }, h('td', {}, l.name), h('td', {}, (KINDS.find((k) => k[0] === l.kind) || [0, l.kind])[1]), h('td', { class: 'mono' }, l.path), h('td', {}, l.enabled ? null : badge('disabled'))))))
      : h('div', { class: 'card' }, 'No storage locations yet. Add the drives, shares and remotes recordings should be written to.'),
    h('div', { class: 'row spread' }, h('h2', {}, 'Storage standards'), h('button', { onclick: () => editStd({ copies: 2, verify: 'checksum', algo: 'xxh64' }) }, 'Add standard')),
    h('table', {}, h('thead', {}, h('tr', {}, ['Name', 'Copies', 'Verification', 'Notes'].map((t) => h('th', {}, t)))), h('tbody', {}, stds.map((s) => h('tr', { class: 'click', onclick: () => editStd(s) }, h('td', {}, s.name), h('td', {}, s.copies), h('td', {}, s.verify === 'checksum' ? 'checksum (' + s.algo + ')' : s.verify), h('td', { class: 'dimtext' }, s.notes))))),
    h('div', { class: 'row spread' }, h('h2', {}, 'Storage cascades'), h('button', { onclick: () => editCascade({ steps: [] }) }, 'Add cascade')),
    cascades.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Name', 'Steps'].map((t) => h('th', {}, t)))), h('tbody', {}, cascades.map((c) => h('tr', { class: 'click', onclick: () => editCascade(c) }, h('td', {}, c.name), h('td', {}, (c.steps || []).map((s, n) => (n ? (s.source === 'media' ? ' + media → ' : ' → ') : 'media → ') + locName(s.location_id) + (s.cache ? ' (cache' + (s.clear ? ', cleared when safe' + (s.free_gb ? ` and under ${s.free_gb} GB free` : s.keep_h ? ` after ${s.keep_h} h` : '') : '') + ')' : '') + (s.mode && s.mode !== 'all' ? (s.mode === 'proxies_only' ? ' (proxies only)' : ' (proxies first)') : '')).join(''))))))
      : h('div', { class: 'card' }, 'No cascades yet. A cascade says: write to X, then copy to Y.'));
  return out;
}
PAGES.storage = async () => storagePage(S.show);

// ------------------------------------------------------------------ offload
const off = { path: '', label: '', space_id: null, type_id: null, auto_copy: true, recorder: '' };
PAGES.offload = async () => {
  const id = S.show.id;
  const [offloads, assets, st, recs, card] = await Promise.all([get('/api/t/offloads?show_id=' + id), get(`/api/shows/${id}/assets`), get(`/api/shows/${id}/storage`), get('/api/t/recorders?show_id=' + id),
    off.path ? get(`/api/shows/${id}/card?path=` + encodeURIComponent(off.path)).catch(() => ({})) : {}]);
  const marked = card.other_show != null ? `Its mark is from another show (${card.other_show || 'not named'}): it is not used.` : card.name ? `Marked as ${card.name}'s.` : off.path ? 'It has no mark.' : 'A card that Wyvern marked says whose it is.';
  const rec = h('select', { onchange: () => (off.recorder = rec.value) }, [['', card.name && card.other_show == null ? `${card.name} (as marked)` : 'As its mark says'], ...recs.map((r) => [r.id, r.name]), [0, 'None of them']].map(([v, l]) => h('option', { value: v }, l)));
  rec.value = off.recorder;
  const path = h('input', { class: 'grow mono', value: off.path, placeholder: '/Volumes/CARD_A', oninput: () => (off.path = path.value) });
  const label = h('input', { value: off.label, placeholder: 'Left empty: the recorder\'s name, or the card\'s', oninput: () => (off.label = label.value), style: 'width:100%' });
  const mk = (key, opts) => { const s = fieldInput({ type: 'select', options: opts }, off[key]); s.onchange = () => (off[key] = s.value === '' ? null : Number(s.value)); return s; };
  const auto = h('input', { type: 'checkbox', checked: off.auto_copy, onchange: () => (off.auto_copy = auto.checked) });
  const start = guard(async () => {
    if (!off.path) return toast('Choose the card or folder to offload.', true);
    const r = await api('POST', `/api/shows/${id}/offloads`, { source_path: off.path, label: off.label, space_id: off.space_id, type_id: off.type_id, auto_copy: off.auto_copy, recorder_id: off.recorder === '' ? null : Number(off.recorder) });
    off.path = ''; off.label = ''; off.recorder = ''; toast(r.recorder ? `Reading the card of ${r.recorder}…` : 'Reading the source…'); render();
  });
  return [
    head('Offload', 'Bring footage and audio in from recording media. Wyvern reads every file\'s metadata, works out where it belongs, copies it through the storage cascade and verifies it. Nothing on the source is changed or deleted.'),
    st.warnings.map((w) => h('div', { class: 'note' }, w, ' ', h('a', { href: `#/s/${id}/storage` }, 'Storage'))),
    h('div', { class: 'card' },
      h('div', { class: 'row', style: 'margin-bottom:10px' }, S.meta.volumes.map((v) => h('button', { class: 'small', onclick: () => { off.path = v.path; off.recorder = ''; render(); } }, '⏏ ' + v.name))),
      h('div', { class: 'form' },
        h('label', {}, 'Source'), h('div', { class: 'row' }, path, h('button', { onclick: () => pickFolder(off.path || '/Volumes', (p) => { off.path = p; render(); }) }, 'Browse…')),
        h('label', {}, 'Recorder'), h('div', { class: 'row' }, rec, h('span', { class: 'dimtext' }, marked)), h('div', { class: 'help' }, 'Gives the space, and puts right the times if its clock was out.'),
        h('label', {}, 'Label'), label, h('div', { class: 'help' }, 'Names the card or recorder. Also used to recognise the space and type, and as {source} in folder templates.'),
        h('label', {}, 'If the path does not say'), h('div', { class: 'row' }, 'space', mk('space_id', optSpaces('work it out')), 'type', mk('type_id', optTypes('work it out'))),
        h('label', {}, 'Copy straight away'), h('div', { class: 'row' }, auto, h('span', { class: 'dimtext' }, 'Untick to scan and sort only, and review before anything is copied.'))),
      h('div', { class: 'row', style: 'margin-top:14px;justify-content:flex-end' }, h('button', { class: 'primary', onclick: start }, 'Start'))),
    h('h2', {}, 'Offloads'),
    offloads.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Source', 'Files', 'Sorting', 'Copies', ''].map((t) => h('th', {}, t)))),
      h('tbody', {}, offloads.map((o) => {
        const mine = assets.filter((a) => a.offload_id === o.id), live = mine.filter((a) => a.status !== 'duplicate' && a.status !== 'excluded' && a.status !== 'replaced');
        const n = (f) => live.filter(f).length;
        const safe = n((a) => a.safe), waiting = n((a) => a.status === 'scanned'), failed = n((a) => a.status === 'failed'), uns = n((a) => a.sort_status === 'unsorted');
        const dups = mine.filter((a) => a.status === 'duplicate').length;
        return h('tr', {},
          h('td', {}, h('b', {}, o.label), o.recorder && o.recorder !== o.label ? h('div', { class: 'sub' }, 'from ' + o.recorder) : null, h('div', { class: 'sub mono' }, o.source_path), h('div', { class: 'sub' }, o.created_at.replace('T', ' '))),
          h('td', {}, o.status === 'scanning' ? badge('reading…', 'info') : o.status === 'error' ? badge(o.note || 'error', 'bad') : live.length ? `${live.length} · ${bytes(live.reduce((t, a) => t + a.size, 0))}` : 'nothing new', dups ? h('div', { class: 'sub' }, dups + ' already brought in') : null, o.status !== 'error' && o.note ? h('div', { class: 'sub' }, o.note) : null),
          h('td', {}, uns ? badge(uns + ' unsorted', 'warn') : live.length ? badge('all sorted', 'good') : ''),
          h('td', {}, live.length && safe === live.length ? badge('all safe: source can be wiped', 'good') : [safe ? badge(safe + ' safe', 'good') : null, ' ', waiting ? badge(waiting + ' waiting') : null, ' ', failed ? badge(failed + ' failed', 'bad') : null]),
          h('td', {}, h('div', { class: 'row' }, h('button', { class: 'small', onclick: () => { S.rec.offload = String(o.id); S.rec.filter = 'all'; location.hash = `#/s/${id}/recordings`; } }, 'Review'),
            waiting + failed ? h('button', { class: 'small primary', onclick: guard(async () => { const r = await api('POST', `/api/offloads/${o.id}/start`); toast(r.queued + ' copies queued'); render(); }) }, failed && !waiting ? 'Retry failed' : 'Copy now') : null)));
      }))) : h('div', { class: 'card' }, 'Nothing offloaded yet.'),
  ];
};

// ------------------------------------------------------------------ recordings
const FILTERS = [['all', 'All'], ['unsorted', 'Unsorted'], ['nosession', 'No session'], ['waiting', 'Waiting to copy'], ['notsafe', 'Not safe yet'], ['failed', 'Failed copies'], ['misfiled', 'To refile'], ['issues', 'Issues'], ['check', 'To check'], ['unchecked', 'Not inspected'], ['log', 'Log or HDR colour'], ['colour', 'Colour findings'], ['dupes', 'Duplicates & excluded']];
const live = (a) => a.status !== 'duplicate' && a.status !== 'excluded' && a.status !== 'replaced';
// ---- colour: what a recording is in, in words
let CAT = null;
const colourCat = async () => CAT || (CAT = await get('/api/colour/catalogue'));
const MATRIX = { bt709: 'BT.709', bt601: 'BT.601', bt2020: 'BT.2020', rgb: 'RGB', smpte240m: 'SMPTE 240M', fcc: 'FCC' };
const spaceOf = (a) => a.colour_space || (a.colour || {}).space || '';
const isDisplay = (a) => ['rec709', 'srgb', ''].includes(spaceOf(a));
const spaceLabel = (a) => a.colour_space ? ((CAT && CAT.spaces.find((s) => s.id === a.colour_space)) || { name: a.colour_space === 'pq' ? 'PQ (HDR10)' : a.colour_space }).name : (a.colour || {}).label || '';
const pixWords = (c) => c.model === 'rgb' ? `RGB ${c.bits}-bit` : c.model === 'yuv' ? `${c.sub} ${c.bits}-bit` : `${c.pix_fmt}`;
const colourFindings = (a) => (a.colour || {}).findings || [];
const FILTER_FN = {
  all: live, unsorted: (a) => live(a) && a.sort_status === 'unsorted', nosession: (a) => live(a) && !a.session_id && a.kind !== 'other',
  waiting: (a) => a.status === 'scanned', notsafe: (a) => live(a) && !a.safe, failed: (a) => a.status === 'failed', misfiled: (a) => live(a) && a.misfiled > 0,
  issues: (a) => live(a) && (a.verdict === 'ISSUES' || a.verdict === 'ERROR'), check: (a) => live(a) && a.verdict === 'CHECK',
  unchecked: (a) => live(a) && a.kind !== 'other' && !a.verdict, dupes: (a) => !live(a),
  log: (a) => live(a) && a.kind === 'video' && !isDisplay(a), colour: (a) => live(a) && colourFindings(a).length > 0,
};
const verdictBadge = (a) => a.verdict ? badge({ ISSUES: 'issues', CHECK: 'check', CLEAN: 'clean', ERROR: 'unreadable' }[a.verdict], { ISSUES: 'bad', CHECK: 'warn', CLEAN: 'good', ERROR: 'bad' }[a.verdict]) : a.kind === 'other' ? '' : h('span', { class: 'dimtext' }, '—');
const copyBadge = (a, want) => a.status === 'duplicate' ? badge('duplicate') : a.status === 'excluded' ? badge('excluded') : a.status === 'replaced' ? badge('replaced', 'info') : a.status === 'failed' ? badge('failed', 'bad') : a.status === 'copying' ? badge('copying…', 'info')
  : a.safe ? badge(`safe ${a.copies}/${want}`, 'good') : a.copies ? badge(`${a.copies}/${want} copies`, 'warn') : badge('on source only', 'warn');
const sessionLabel = (s) => `${s.date || ''} ${s.start_time || ''} ${spaceName(s.space_id)}: ${s.title}`.trim();
PAGES.recordings = async () => {
  const id = S.show.id, R = S.rec;
  const [assets, sum, presets, offloads, cat] = await Promise.all([get(`/api/shows/${id}/assets`), get(`/api/shows/${id}/summary`), get('/api/t/transcode_presets?show_id=' + id), get('/api/t/offloads?show_id=' + id), colourCat()]);
  const want = sum.standard.copies;
  const q = R.q.toLowerCase();
  const sessTitle = Object.fromEntries(S.sessions.map((s) => [s.id, s]));
  const shown = assets.filter((a) => (FILTER_FN[R.filter] || live)(a) && (!R.space || String(a.space_id) === R.space) && (!R.type || String(a.type_id) === R.type) && (!R.offload || String(a.offload_id) === R.offload)
    && (!q || (a.file_name + ' ' + (a.dest_rel || '') + ' ' + ((sessTitle[a.session_id] || {}).title || '') + ' ' + ((sessTitle[a.session_id] || {}).speakers || '')).toLowerCase().includes(q)));
  for (const s of [...R.sel]) if (!assets.some((a) => a.id === s)) R.sel.delete(s);
  const sel = (key, opts) => { const el = h('select', { onchange: () => { R[key] = el.value; render(); } }, opts.map(([v, l]) => h('option', { value: v }, l))); el.value = R[key]; return el; };
  const search = h('input', { placeholder: 'Search file, session, speaker', value: R.q, style: 'width:230px', oninput: () => { R.q = search.value; clearTimeout(search.t); search.t = setTimeout(async () => { await render(); const s2 = document.querySelector('#main input[placeholder^=Search]'); if (s2) { s2.focus(); s2.setSelectionRange(s2.value.length, s2.value.length); } }, 250); } });
  const ids = () => [...R.sel];
  const update = (body, msg) => guard(async () => { const r = await api('POST', '/api/assets/update', { ids: ids(), ...body }); toast((msg || 'Updated') + (r.refiling ? `; moving ${r.refiling} on storage` : '')); render(); })();
  const act = (action, extra) => guard(async () => { const r = await api('POST', '/api/assets/action', { ids: ids(), action, ...extra }); toast(r.queued + ' queued'); render(); })();
  const bulkSel = (blank, opts, fn) => { const el = h('select', { onchange: () => { if (el.value !== '') fn(el.value === 'null' ? null : Number(el.value)); } }, h('option', { value: '' }, blank), opts.map(([v, l]) => h('option', { value: v == null ? 'null' : v }, l))); return el; };
  const selAssets = assets.filter((a) => R.sel.has(a.id));
  const selSpaces = new Set(selAssets.map((a) => a.space_id));
  const sessOpts = S.sessions.filter((s) => selSpaces.size !== 1 || selSpaces.has(null) || selSpaces.has(s.space_id)).map((s) => [s.id, sessionLabel(s)]);
  const bulk = R.sel.size ? h('div', { class: 'bulk row' }, h('b', {}, R.sel.size + ' selected'),
    bulkSel('Set space…', optSpaces('No space'), (v) => update({ space_id: v })),
    bulkSel('Set type…', optTypes('No type'), (v) => update({ type_id: v })),
    bulkSel('Set session…', [[null, 'No session'], ...sessOpts], (v) => update({ session_id: v })),
    h('button', { onclick: () => update({ auto: true }, 'Sorted automatically') }, 'Auto-sort again'),
    h('button', { title: 'Set by hand the space, type, session, time or note of the selected recordings', onclick: () => correctRecordings(ids(), selAssets) }, 'Correct\u2026'),
    h('span', { class: 'grow' }),
    spacePick('Set colour…', cat, (v) => update({ colour_space: v }, v ? 'Colour space set by hand' : 'Colour space as found')),
    h('button', { onclick: () => act('copy') }, 'Offload'), h('button', { onclick: () => act('inspect') }, 'Inspect'), h('button', { title: 'Measure the colour of the selected recordings without a full inspection', onclick: () => act('colour') }, 'Measure colour'),
    bulkSel('Transcode…', presets.filter((p) => p.enabled).map((p) => [p.id, p.name]), (v) => act('transcode', { preset_id: v })),
    selAssets.some((a) => a.misfiled) ? h('button', { onclick: () => act('refile') }, 'Refile') : null,
    R.filter === 'dupes' ? h('button', { onclick: () => update({ status: 'scanned' }, 'Brought back') }, 'Include') : h('button', { class: 'danger', onclick: () => update({ status: 'excluded' }, 'Excluded (only files not yet copied)') }, 'Exclude'),
    h('button', { onclick: () => { R.sel.clear(); render(); } }, 'Clear')) : null;
  const all = h('input', { type: 'checkbox', checked: shown.length > 0 && shown.every((a) => R.sel.has(a.id)), onchange: () => { shown.forEach((a) => (all.checked ? R.sel.add(a.id) : R.sel.delete(a.id))); render(); } });
  const rows = shown.slice(0, 600).map((a) => {
    const s = sessTitle[a.session_id];
    const cb = h('input', { type: 'checkbox', checked: R.sel.has(a.id), onclick: (e) => e.stopPropagation(), onchange: () => { cb.checked ? R.sel.add(a.id) : R.sel.delete(a.id); render(); } });
    return h('tr', { class: 'click' + (R.sel.has(a.id) ? ' sel' : '') + (live(a) ? '' : ' dim'), onclick: () => openAsset(a.id) },
      h('td', {}, cb),
      h('td', {}, a.file_name, h('div', { class: 'sub mono' }, a.dest_rel || ''), a.misfiled ? badge('filed elsewhere: refile', 'warn') : null,
        a.clash && live(a) ? badge('its name was already used', 'warn') : null),
      h('td', { class: 'mono' }, a.rec_start ? a.rec_start.slice(0, 10) : '', h('div', { class: 'sub' }, a.rec_start ? a.rec_start.slice(11, 16) + '–' + (a.rec_end || '').slice(11, 16) + ' · ' + dur(a.duration) : bytes(a.size))),
      h('td', {}, a.kind === 'video' ? `${a.width}×${a.height} ${a.fps || ''}` : a.kind === 'audio' ? `${a.channels || '?'} ch audio` : 'file', h('div', { class: 'sub' }, [a.vcodec, a.acodec].filter(Boolean).join(' / ')),
        a.colour ? h('div', { class: 'sub', title: a.colour_space ? 'colour space set by hand' : a.colour.space_why }, [spaceLabel(a), pixWords(a.colour), a.colour.range === 'full' ? 'full range' : null].filter(Boolean).join(' · '),
          isDisplay(a) ? null : [' ', badge(a.colour_space ? 'set' : 'log/HDR', 'info')], colourFindings(a).length ? [' ', badge(colourFindings(a).length + ' colour', 'warn')] : null) : null),
      h('td', {}, spaceName(a.space_id) || badge('?', 'warn')), h('td', {}, typeCode(a.type_id) || badge('?', 'warn'), inputOf(a.input_id) ? h('div', { class: 'sub' }, inputLabel(inputOf(a.input_id)) + (a.seq ? ' · ' + a.seq : '')) : null),
      h('td', {}, s ? [s.title, h('div', { class: 'sub' }, `${s.start_time || ''}–${s.end_time || ''} ${s.speakers || ''}`)] : a.kind === 'other' ? '' : h('span', { class: 'dimtext' }, 'none')),
      h('td', { title: a.sort_note || '' }, badge(a.sort_status, a.sort_status === 'unsorted' ? 'warn' : a.sort_status === 'manual' ? 'info' : '')),
      h('td', {}, copyBadge(a, want)), h('td', {}, verdictBadge(a)));
  });
  return [
    head('Recordings', 'Everything brought into the show. Sorting is automatic from the file\'s path and recording time; select recordings to place them by hand, and click one for its metadata, copies and inspection results.',
      h('a', { class: 'btn', href: `/api/shows/${id}/recordings.csv` }, 'Export index CSV')),
    h('div', { class: 'toolbar' }, h('div', { class: 'row' },
      sel('filter', FILTERS.map(([k, l]) => [k, `${l} (${assets.filter(FILTER_FN[k]).length})`])), sel('space', [['', 'All spaces'], ...S.spaces.map((s) => [String(s.id), s.name])]),
      sel('type', [['', 'All types'], ...S.types.map((t) => [String(t.id), t.code])]), sel('offload', [['', 'All offloads'], ...offloads.map((o) => [String(o.id), o.label])]), search,
      h('span', { class: 'dimtext' }, `${shown.length} shown · ${bytes(shown.reduce((t, a) => t + a.size, 0))}`)), bulk),
    shown.length ? h('table', {}, h('thead', {}, h('tr', {}, [all, 'File and destination', 'Recorded', 'Format', 'Space', 'Type', 'Session', 'Sorted', 'Copies', 'Checks'].map((t) => h('th', {}, t)))), h('tbody', {}, rows))
      : h('div', { class: 'card' }, assets.length ? 'Nothing matches these filters.' : 'No recordings yet. Start with Offload.'),
    shown.length > 600 ? h('p', { class: 'dimtext' }, 'Showing the first 600. Narrow the filters to see the rest.') : null,
  ];
};
// A select of colour spaces by maker; `done` gets the id, or '' for "as found".
function spacePick(blank, cat, done, value) {
  const groups = [...new Set(cat.spaces.map((s) => s.group))];
  // With no `value` this is a menu of things to do: its first line is only a title.
  const menu = value === undefined;
  const el = h('select', { onchange: () => { if (el.value !== '-') done(el.value); } },
    menu ? h('option', { value: '-' }, blank) : null,
    h('option', { value: '' }, menu ? 'As found in the file' : blank),
    groups.map((g) => h('optgroup', { label: g }, cat.spaces.filter((s) => s.group === g).map((s) => h('option', { value: s.id }, s.name)))),
    h('optgroup', { label: 'HDR' }, h('option', { value: 'pq' }, 'PQ (HDR10): cannot be transformed here')));
  el.value = menu ? '-' : value || '';
  return el;
}
const pct = (v) => (v * 100 >= 0.05 ? (v * 100).toFixed(1) : v > 0 ? '<0.1' : '0') + '%';
// The Colour section of a recording's drawer.
function colourSection(a, cat, one, act) {
  const c = a.colour;
  if (a.kind !== 'video') return null;
  if (!c) return [h('div', { class: 'row spread' }, h('h2', {}, 'Colour'), h('button', { class: 'small', onclick: () => act('colour') }, 'Measure')), h('div', { class: 'dimtext' }, 'Not looked at yet.')];
  const f = c.flags || {}, l = c.levels, cam = c.camera;
  const flags = [f.range && 'range ' + f.range, f.matrix && 'matrix ' + f.matrix, f.transfer && 'transfer ' + f.transfer, f.primaries && 'primaries ' + f.primaries].filter(Boolean).join(' · ') || 'none in the file';
  const rows = [
    ['Colour space', h('div', {}, spacePick('As found: ' + c.label, cat, (v) => one({ colour_space: v }, v ? 'Colour space set by hand' : 'Colour space as found'), a.colour_space || ''),
      h('div', { class: 'sub' }, a.colour_space ? `Set by hand. Found: ${c.label} (${c.space_why}).` : c.space_why))],
    ['Picture', `${c.model === 'rgb' ? 'RGB' : c.model === 'yuv' ? 'YUV ' + c.sub : c.model} ${c.bits}-bit (${c.pix_fmt})`],
    c.model === 'rgb' ? null : ['Matrix', `${MATRIX[c.matrix] || c.matrix} (${c.matrix_why})`],
    ['Range', `${c.range === 'full' ? 'full' : 'video'} (${c.range_why})`],
    ['Flags', flags],
    cam ? ['Camera', [cam.make, cam.model, cam.gamma && 'gamma ' + cam.gamma, cam.gamut && 'gamut ' + cam.gamut, cam.monitor_lut && 'monitor LUT ' + cam.monitor_lut.split(':').pop()].filter(Boolean).join(' · ') + (cam.from ? ` (${cam.from})` : '')] : null,
    c.hdr ? ['HDR', Object.entries(c.hdr).map(([k, v]) => k.replace(/_/g, ' ') + ' ' + v).join(' · ')] : null,
    l ? ['Levels', h('div', {}, `${c.model === 'yuv' ? 'luma' : 'RGB'} ${l.y.min}–${l.y.max} of 1023; middle 98% ${l.y.p01}–${l.y.p99}, median ${l.y.p50}`,
      c.model === 'yuv' ? h('div', { class: 'sub' }, `chroma ${l.c.min}–${l.c.max}; ${pct(l.below_black)} below video black, ${pct(l.above_white)} above video white`) : null,
      h('div', { class: 'sub' }, `${l.frames} frame(s) sampled` + (l.depth_used < l.bits ? `; only ${l.depth_used} of ${l.bits} bits used` : '')))] : null,
    c.levels_error ? ['Levels', 'not measured: ' + c.levels_error] : null,
  ].filter(Boolean);
  return [
    h('div', { class: 'row spread' }, h('h2', {}, 'Colour'), h('div', { class: 'row' }, isDisplay(a) ? null : badge(spaceOf(a) === 'pq' ? 'HDR' : 'needs a transform', 'info'), h('button', { class: 'small', onclick: () => act('colour') }, l ? 'Measure again' : 'Measure'))),
    h('div', { class: 'kv' }, rows.flatMap(([k, v]) => [h('span', {}, k), h('span', {}, v)])),
    (c.findings || []).map((x) => h('div', { class: 'note ' + (x.conf === 'low' ? 'info' : 'bad') }, x.note)),
    !isDisplay(a) && cat.spaces.some((s) => s.id === spaceOf(a)) ? h('div', { class: 'sub', style: 'margin-top:6px' }, 'This is not a finished picture: a transcode preset with an ACES transform turns it into one. ',
      h('a', { href: `/api/colour/lut?from=${spaceOf(a)}&to=aces_rec709` }, 'Download a LUT to Rec.709'), ' to use it elsewhere.') : null,
  ];
}
const DESCRIBE = (e) => {
  const d = e.detail || {}, out = [];
  if (d.bbox && d.area < 1) out.push(`${Math.round(d.area * 100)}% of frame, x ${Math.round(d.bbox[0] * 100)}–${Math.round(d.bbox[2] * 100)}% y ${Math.round(d.bbox[1] * 100)}–${Math.round(d.bbox[3] * 100)}%`);
  if (d.window) out.push('in the ' + d.window + ' box');
  if (d.count > 1) out.push(d.count + ' flashes');
  if (d.black_frames) out.push(d.black_frames + ' black frame(s)');
  if (d.repeated_frames) out.push(d.repeated_frames + ' repeated frame(s)');
  if (d.missing_frames) out.push(d.missing_frames + ' frame(s) missing');
  if (d.yuv) out.push('Y/U/V ' + d.yuv.join('/'));
  if (d.channel) out.push('channel ' + d.channel);
  for (const k of ['peak_db', 'samples_at_peak', 'rms_db', 'lufs', 'video_seconds', 'audio_seconds', 'seconds', 'this', 'others', 'average', 'nominal', 'messages']) if (d[k] != null) out.push(k.replace(/_/g, ' ') + ' ' + d[k]);
  if (d.note) out.push(d.note);
  return out.join('; ');
};
async function openAsset(aid) {
  S.rec.open = aid;
  const [d, checks, cat] = await Promise.all([get('/api/assets/' + aid), get('/api/checks'), colourCat()]);
  if (S.rec.open !== aid) return;
  const a = d.asset, name = Object.fromEntries(checks.map((c) => [c.id, c.name]));
  const one = (body, msg) => guard(async () => { const r = await api('POST', '/api/assets/update', { ids: [aid], ...body }); toast((msg || 'Updated') + (r.refiling ? '; moving it on storage' : '')); await render(); openAsset(aid); })();
  const act = (action, extra) => guard(async () => { await api('POST', '/api/assets/action', { ids: [aid], action, ...extra }); toast('Queued'); render(); })();
  const pick = (key, opts) => { const s = fieldInput({ type: 'select', options: opts }, a[key]); s.onchange = () => one({ [key]: s.value === '' ? null : Number(s.value) }); return s; };
  const sess = S.sessions.filter((s) => !a.space_id || s.space_id === a.space_id).map((s) => [s.id, sessionLabel(s)]);
  const sm = a.inspect_summary || {};
  const streams = ((a.probe || {}).streams || []).map((s) => [s.type, s.codec, s.profile, s.width && `${s.width}×${s.height}`, s.pix_fmt, s.avg_frame_rate && s.type === 'video' && s.avg_frame_rate + ' fps', s.sample_rate && s.sample_rate + ' Hz', s.channels && s.channels + ' ch', s.channel_layout].filter(Boolean).join(' · '));
  // refreshed in place while work on it finishes: keep the reader's place
  const dr = $('drawer'), keep = dr.dataset.aid === String(aid) && !dr.hidden ? dr.scrollTop : 0;
  dr.dataset.aid = aid;
  setTimeout(() => (dr.scrollTop = keep), 0);
  fill($('drawer'),
    h('div', { class: 'row spread' }, h('h1', { style: 'word-break:break-all' }, a.file_name), h('button', { onclick: closeDrawer }, 'Close')),
    h('div', { class: 'sub mono', style: 'word-break:break-all' }, a.source_path),
    a.error ? h('div', { class: 'note bad' }, a.error) : null,
    h('h2', {}, 'Sorting'),
    h('div', { class: 'form' }, h('label', {}, 'Space'), pick('space_id', optSpaces('Unknown')), h('label', {}, 'Type'), pick('type_id', optTypes('Unknown')),
      S.inputs.some((x) => x.space_id === a.space_id) ? [h('label', {}, 'Input'), pick('input_id', [[null, 'None'], ...S.inputs.filter((x) => x.space_id === a.space_id).map((x) => [x.id, inputLabel(x)])])] : null, h('label', {}, 'Session'), pick('session_id', [[null, 'None'], ...sess]),
      h('label', {}, 'How'), h('div', { class: 'row' }, badge(a.sort_status, a.sort_status === 'unsorted' ? 'warn' : a.sort_status === 'manual' ? 'info' : ''), h('span', { class: 'dimtext' }, a.sort_note), a.sort_status === 'manual' ? h('button', { class: 'small', onclick: () => one({ auto: true }, 'Sorted automatically') }, 'Back to automatic') : null),
      h('label', {}, 'Filed as'), h('div', { class: 'mono', style: 'word-break:break-all' }, a.dest_rel),
      h('label', {}, 'Set by hand'), fixedLine(a, one, () => correctRecordings([aid], [a], () => openAsset(aid))),
      ((a.ruled || {}).rules || []).length ? [h('label', {}, 'Filters'), h('div', {}, a.ruled.rules.join(' \u00b7 '))] : null,
      h('label', {}, 'Note'), noteBox(a, one)),
    h('h2', {}, 'Metadata'),
    h('div', { class: 'kv' }, ...[['Recorded', a.rec_start ? a.rec_start.replace('T', ' ') + ' → ' + (a.rec_end || '').slice(11) : 'unknown'], ['Length', dur(a.duration)], ['Size', bytes(a.size)], ['Start timecode', a.timecode || 'none'],
      ['Container', (a.probe || {}).format || a.kind], ...streams.map((s, n) => ['Stream ' + n, s]), ['Checksum', a.hash ? a.hash_algo + ' ' + a.hash : 'not yet taken']].flatMap(([k, v]) => [h('span', {}, k), h('span', {}, v)])),
    colourSection(a, cat, one, act),
    h('div', { class: 'row spread' }, h('h2', {}, 'Copies'), h('button', { class: 'small', onclick: () => act('copy') }, d.copies.length ? 'Run cascade again' : 'Offload now')),
    d.copies.length ? [h('div', { class: 'pathlist' }, d.copies.map((c) => h('div', {}, badge(c.status + (c.method && c.method !== 'none' ? ' · ' + c.method : ''), c.status === 'verified' ? 'good' : c.status === 'failed' ? 'bad' : c.status === 'cleared' ? 'info' : 'warn'), ' ', h('b', {}, c.location || ''),
        c.status === 'cleared' ? [' ', h('button', { class: 'small', onclick: guard(async () => { await api('POST', `/api/assets/${aid}/fetch`); toast('Queued'); render(); }) }, 'Bring back')] : null,
        h('div', { class: 'sub mono' }, c.status === 'waiting' ? 'waiting for the card to be safe in the cache' : c.path), c.status === 'cleared' ? h('div', { class: 'sub' }, 'Cleared from the cache once the other copies were proved against the card.') : null, c.error ? h('div', { class: 'note bad' }, c.error) : null))),
      custodyBox(aid)]
      : h('div', { class: 'dimtext' }, a.status === 'duplicate' ? 'A duplicate of a recording already in the show; not copied.' : a.status === 'replaced' ? 'The file at its source was replaced under the same name. This is the earlier one: it is kept, and left out of the work.' : 'Still only on the source.'),
    h('div', { class: 'row spread' }, h('h2', {}, 'Inspection'), h('div', { class: 'row' }, verdictBadge(a), a.kind !== 'other' ? h('button', { class: 'small', onclick: () => act('inspect') }, a.verdict ? 'Inspect again' : 'Inspect') : null)),
    sm.error ? h('div', { class: 'note bad' }, sm.error) : null,
    (sm.notes || []).map((n) => h('div', { class: 'note info' }, n)),
    a.inspected_at ? h('div', { class: 'sub' }, `Inspected ${a.inspected_at.replace('T', ' ')} in ${sm.seconds}s` + (sm.frames ? `, ${sm.frames} frames` : '') + (sm.lufs != null ? `, ${sm.lufs} LUFS` : '')) : null,
    d.events.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Check', 'At', 'Length', 'Confidence', 'Detail'].map((t) => h('th', {}, t)))),
      h('tbody', {}, d.events.map((e) => { const fl = (e.detail || {}).file_level; return [h('tr', {}, h('td', {}, name[e.check_id] || e.check_id), h('td', { class: 'mono' }, fl ? 'whole file' : tsec(e.start)), h('td', { class: 'mono' }, fl ? '' : (e.end - e.start).toFixed(2) + ' s'),
        h('td', {}, badge(e.confidence, e.confidence === 'high' ? 'bad' : e.confidence === 'medium' ? 'warn' : '')), h('td', {}, DESCRIBE(e))),
        e.snapshot ? h('tr', {}, h('td', { colSpan: 5 }, h('img', { class: 'snap', src: '/api/snapshot/' + e.snapshot, title: 'before | during | after' }))) : null]; })))
      : a.verdict === 'CLEAN' ? h('div', { class: 'dimtext' }, 'Nothing found.') : null,
    d.transcodes.length ? [h('h2', {}, 'Transcodes'), h('div', { class: 'pathlist' }, d.transcodes.map((t) => h('div', {}, badge(t.status, t.status === 'done' ? 'good' : t.status === 'failed' ? 'bad' : 'info'), ' ', h('b', {}, t.preset || ''), t.note ? h('div', { class: 'sub' }, t.note) : null, h('div', { class: 'sub mono' }, t.out_path || t.error || ''))))] : null);
  $('drawer').hidden = false;
}

// ------------------------------------------------------------------ checks
PAGES.checks = async () => {
  const checks = await get('/api/checks'), sh = S.show, cfg = JSON.parse(JSON.stringify(sh.checks || {}));
  const save = guard(async () => { await api('PUT', '/api/t/shows/' + sh.id, { checks: cfg }); toast('Saved. Applies to inspections from now on.'); });
  const groups = [...new Set(checks.map((c) => c.group))];
  const auto = h('input', { type: 'checkbox', checked: !!sh.auto_inspect, onchange: guard(async () => { await api('PUT', '/api/t/shows/' + sh.id, { auto_inspect: auto.checked ? 1 : 0 }); toast('Saved'); }) });
  return [
    head('Checks', 'What inspection looks for in each recording. Every frame is examined for picture and audio faults; colour is measured from frames sampled through the file. Low-confidence findings mark a recording "to check"; anything stronger marks it as having issues.',
      h('button', { onclick: guard(async () => { const a = await get(`/api/shows/${sh.id}/assets`); const ids = a.filter((x) => live(x) && x.kind !== 'other' && x.copies).map((x) => x.id); const r = await api('POST', '/api/assets/action', { ids, action: 'inspect' }); toast(r.queued + ' inspections queued'); }) }, 'Inspect everything again')),
    h('div', { class: 'card row' }, auto, 'Inspect each recording automatically once it has been offloaded'),
    groups.map((g) => [h('h2', {}, g), h('table', {}, h('tbody', {}, checks.filter((c) => c.group === g).map((c) => {
      const cur = (cfg[c.id] = cfg[c.id] || {});
      const on = h('input', { type: 'checkbox', checked: cur.enabled == null ? c.on : cur.enabled, onchange: () => { cur.enabled = on.checked; save(); } });
      return h('tr', {}, h('td', { style: 'width:30px' }, on), h('td', { style: 'width:36%' }, h('b', {}, c.name), h('div', { class: 'sub' }, c.help)),
        h('td', {}, c.params.map((p) => { const inp = h('input', { type: 'number', step: 'any', value: cur[p.key] == null ? p.default : cur[p.key], style: 'width:90px', onchange: () => { cur[p.key] = inp.value === '' ? p.default : Number(inp.value); save(); } }); return h('div', { class: 'row', style: 'margin-bottom:4px' }, inp, h('span', { class: 'dimtext' }, p.label + ` (default ${p.default})`)); })));
    })))]),
  ];
};

// ------------------------------------------------------------------ colour
const lutForm = { from: 'slog3_sgamut3cine', to: 'aces_rec709', size: '33', in: 'video', out: 'video' };
PAGES.colour = async () => {
  const id = S.show.id, [c, cat, luts, checks, fin] = await Promise.all([get(`/api/shows/${id}/colour`), colourCat(), get('/api/t/luts'), get('/api/checks'), get(`/api/shows/${id}/finish`)]);
  const gradeSet = (fin.settings || fin).grade || { default: {}, spaces: {} };
  const saveGrade = (v) => guard(async () => { await api('PUT', `/api/shows/${id}/finish`, { grade: { ...gradeSet, ...v } }); toast('Saved'); render(); })();
  const gradeWords = (g) => {
    if (!g) return 'as the show';
    const lut = g.lut === 'none' ? 'no LUT' : g.lut === 'auto' || g.lut == null ? 'the maker\'s LUT where the camera is log and named its look' : `the LUT "${(luts.find((x) => String(x.id) === String(g.lut)) || {}).name || 'missing'}"`;
    const three = (v, d) => (Array.isArray(v) && v.some((x) => x !== d) ? v.join(' ') : null);
    const cdl = [three(g.slope, 1) && 'slope ' + three(g.slope, 1), g.offset ? 'offset ' + g.offset.join(' ') : null, three(g.power, 1) && 'power ' + three(g.power, 1), g.saturation != null && g.saturation !== 1 ? 'saturation ' + g.saturation : null].filter(Boolean);
    return lut + (cdl.length ? ', after a CDL of ' + cdl.join(', ') : '');
  };
  const editGrade = (title, g0, onsave, clear) => {
    const g = { lut: 'auto', offset: null, slope: [1, 1, 1], power: [1, 1, 1], saturation: 1, ...(g0 || {}) };
    const trip = (v) => (Array.isArray(v) ? v.join(' ') : '');
    const f = buildForm([
      { key: 'lut', label: 'LUT', type: 'select', options: [['auto', 'The maker\'s LUT, where the camera is log and named the look it showed'], ['none', 'None'], ...luts.map((l) => [String(l.id), l.name])] },
      { key: 'slope', label: 'Slope (R G B)', help: 'Gain: 1 1 1 leaves it. One stop brighter is 2 2 2; warmer is a little more red and a little less blue, such as 1.04 1 0.96.' },
      { key: 'offset', label: 'Offset (R G B)', help: 'Added to every level. Leave empty for the default: -0.02 ahead of the maker\'s LUT, nothing otherwise.' },
      { key: 'power', label: 'Power (R G B)', help: 'Gamma on each channel: above 1 darkens the mid-tones, below 1 lifts them.' },
      { key: 'saturation', label: 'Saturation', type: 'number', help: '1 leaves it, 0 is black and white.' }],
    { lut: g.lut == null ? 'auto' : String(g.lut), slope: trip(g.slope), offset: trip(g.offset), power: trip(g.power), saturation: g.saturation });
    const nums = (s, what) => { if (!s.trim()) return null; const v = s.trim().split(/[\s,]+/).map(Number); if (v.length === 1) return [v[0], v[0], v[0]]; if (v.length !== 3 || v.some((x) => Number.isNaN(x))) throw new Error(`${what}: three numbers, for red, green and blue`); return v; };
    modal(title, f.grid, [clear ? h('button', { class: 'danger', onclick: guard(async () => { await clear(); closeModal(); }) }, 'Use the show\'s') : null, h('button', { onclick: closeModal }, 'Cancel'),
      h('button', { class: 'primary', onclick: guard(async () => { const v = f.read(); await onsave({ lut: /^\d+$/.test(v.lut) ? Number(v.lut) : v.lut, slope: nums(v.slope, 'Slope') || [1, 1, 1], offset: nums(v.offset, 'Offset'), power: nums(v.power, 'Power') || [1, 1, 1], saturation: v.saturation == null ? 1 : v.saturation }); closeModal(); }) }, 'Save')]);
  };
  const regrade = guard(async () => {
    toast('Asking Resolve…');
    const r = await api('POST', `/api/shows/${id}/resolve/grades`, {});
    const n = (r.timelines || []).filter((t) => t.state === 'graded' || t.state === 'graded in part').length, left = (r.timelines || []).reduce((k, t) => k + (t.left || []).length, 0), bad = (r.timelines || []).reduce((k, t) => k + (t.failed || []).length, 0);
    toast(`${r.clips} camera clip${r.clips === 1 ? '' : 's'} graded in ${n} timeline${n === 1 ? '' : 's'} of "${r.project || 'the open project'}"` + (left ? `; ${left} left alone (a LUT put on by hand)` : '') + (bad ? `; ${bad} not taken` : ''), !!bad);
  });
  const checkName = Object.fromEntries(checks.map((x) => [x.id, x.name]));
  const setSpace = (ids, v) => guard(async () => { await api('POST', '/api/assets/update', { ids, colour_space: v }); toast(v ? 'Colour space set by hand' : 'Colour space as found'); render(); })();
  const measure = (ids) => guard(async () => { const r = await api('POST', '/api/assets/action', { ids, action: 'colour' }); toast(r.queued + ' queued'); render(); })();
  const allIds = c.groups.flatMap((g) => g.ids);
  const groupRow = (g) => h('tr', {},
    h('td', {}, h('b', {}, g.label), ' ', g.display ? null : badge(g.space === 'pq' ? 'HDR' : 'needs a transform', 'info'), h('div', { class: 'sub' }, Object.entries(g.sources).map(([k, n]) => `${k} ${n}`).join(' · '))),
    h('td', {}, g.model === 'rgb' ? `RGB ${g.bits}-bit` : `YUV ${g.sub} ${g.bits}-bit`, h('div', { class: 'sub mono' }, g.pix_fmt)),
    h('td', {}, g.model === 'rgb' ? '—' : MATRIX[g.matrix] || g.matrix, h('div', { class: 'sub' }, g.range === 'full' ? 'full range' : 'video range')),
    h('td', {}, g.count, h('div', { class: 'sub' }, dur(g.seconds))),
    h('td', { class: 'sub' }, Object.entries(g.types).map(([k, n]) => `${k} ${n}`).join(' · ')),
    h('td', {}, h('div', { class: 'row' }, spacePick('Set colour space…', cat, (v) => setSpace(g.ids, v)),
      g.transformable && !g.display ? h('a', { class: 'btn small', href: `/api/colour/lut?from=${g.space}&to=aces_rec709&in=${g.range === 'full' || g.model === 'rgb' ? 'full' : 'video'}` }, 'LUT to Rec.709') : null)));
  // a LUT through ACES, to take away
  const pickOf = (key, opts) => { const el = h('select', { onchange: () => { lutForm[key] = el.value; link.href = lutHref(); } }, opts.map(([v, l]) => h('option', { value: v }, l))); el.value = lutForm[key]; return el; };
  const lutHref = () => '/api/colour/lut?' + new URLSearchParams(lutForm);
  const link = h('a', { class: 'btn primary', href: lutHref() }, 'Download .cube');
  const levelOpts = [['video', 'video-range files (64–940)'], ['full', 'full-range code values']];
  const addLuts = async (files) => {
    for (const f of files) {
      const r = await fetch('/api/luts/upload?' + new URLSearchParams({ name: f.name }), { method: 'POST', body: f });
      const j = await r.json().catch(() => ({}));
      toast(r.ok ? `${j.name}: ${j.size}×${j.size}×${j.size} LUT added` : j.error || r.statusText, !r.ok);
    }
    await render();
  };
  const editLut = (l) => formDialog('LUT', [{ key: 'name', label: 'Name' }, { key: 'notes', label: 'Notes', type: 'textarea', help: 'What it expects and what it gives: for example "S-Log3/S-Gamut3.Cine to Rec.709, video levels".' }], l, (v) => api('PUT', '/api/t/luts/' + l.id, v),
    h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/luts/' + l.id); closeModal(); render(); }) }, 'Remove'));
  return [
    head('Colour', 'What colour each recording is in: its pixel format, range and matrix, and its colour space, taken from the camera\'s own metadata, the file\'s flags and the picture itself. Log and HDR recordings need a transform before they look right; a transcode preset can apply one through ACES, or a LUT of your own.',
      h('button', { disabled: !allIds.length, onclick: () => measure(allIds) }, 'Measure every recording')),
    h('div', { class: 'tiles' }, [[c.recordings, 'video recordings'], [c.measured, 'with levels measured'], [c.groups.filter((g) => !g.display).reduce((t, g) => t + g.count, 0), 'log or HDR'], [c.by_hand, 'set by hand'], [c.findings.length, 'colour findings', c.findings.length ? 'warn' : '']]
      .map(([n, l, k]) => h('div', { class: 'tile ' + (k || '') }, h('b', {}, n), h('span', {}, l)))),
    c.unknown ? h('div', { class: 'note info' }, `${c.unknown} recording(s) were brought in before colour was looked at: "Measure every recording" reads them.`) : null,
    h('h2', {}, 'Recordings by colour'),
    c.groups.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Colour space', 'Picture', 'Matrix and range', 'Recordings', 'Types', ''].map((t) => h('th', {}, t)))), h('tbody', {}, c.groups.map(groupRow)))
      : h('div', { class: 'card' }, c.recordings ? 'Nothing looked at yet.' : 'No video recordings yet. Start with Offload.'),
    h('p', { class: 'dimtext' }, 'A colour space set by hand overrides what was found, for transforms and for the "differs from the rest" check. Levels are measured from up to 24 frames spread through each recording, in the file\'s own pixel format.'),
    c.findings.length ? [h('h2', {}, 'Findings'), h('table', {}, h('thead', {}, h('tr', {}, ['Recording', 'Check', 'What was found'].map((t) => h('th', {}, t)))),
      h('tbody', {}, c.findings.map((f) => h('tr', { class: 'click', onclick: () => openAsset(f.asset_id) }, h('td', {}, f.file_name), h('td', {}, checkName[f.check] || f.check, ' ', badge(f.conf, f.conf === 'low' ? '' : 'warn')), h('td', {}, f.note)))))] : null,
    (c.looks || []).length ? [h('h2', {}, 'Log recordings and the look their cameras showed'),
      h('table', {}, h('thead', {}, h('tr', {}, ['Recorded in', 'Monitor LUT on the camera\'s output', 'Recordings', 'The maker\'s LUT for that look', ''].map((t) => h('th', {}, t)))),
        h('tbody', {}, c.looks.map((k) => h('tr', {}, h('td', {}, k.label), h('td', {}, h('b', {}, k.shown), h('div', { class: 'sub' }, k.monitor)), h('td', {}, String(k.count)),
          h('td', {}, k.lut ? [badge('in the library', 'ok'), ' ', k.lut.name] : [badge('not in the library', 'warn'), ' ', k.wanted || 'the maker\'s own LUT for this look', k.here ? h('div', { class: 'sub' }, 'On this computer: ' + k.here) : h('div', { class: 'sub' }, 'Not found on this computer. Add the .cube file to the LUT library below.')]),
          h('td', {}, !k.lut && k.here ? h('button', { class: 'small', onclick: guard(async () => { const l = await api('POST', '/api/luts/take', { path: k.here }); toast(`${l.name} is in the LUT library`); await render(); }) }, 'Take it into the library') : null))))),
      h('p', { class: 'dimtext' }, 'A camera set to a log curve records a flat picture and puts another on its output: anything fed from that output, a live mix or a programme recording, has the monitor LUT\'s look. The neutral way out of log (through ACES) does not give that look; the maker\'s own LUT for it does, with an offset of −0.02 ahead of it. A transcode preset set to "Match the live mix" applies it to each such recording, and an editor\'s folder carries the LUT beside the camera clip with a note. The monitor LUT\'s name is read from the frames of Sony MXF files.')] : null,
    h('div', { class: 'row spread' }, h('h2', {}, 'Camera grade'), h('div', { class: 'row' }, h('button', { class: 'small', onclick: regrade }, 'Send the grades to Resolve again'))),
    h('div', { class: 'card' },
      h('p', { class: 'dimtext' }, 'A LUT and an ASC CDL for the camera clips, set in the editing program and never rendered into a file. The Resolve link puts the grade on the first node of each camera clip it lays, where it can be changed like any other; Final Cut Pro and Premiere Pro cannot take one from a timeline, so the editor\'s folder has a .cdl and the LUT beside each graded clip, and the notes give the numbers. A space can have a grade of its own.'),
      h('table', {}, h('tbody', {},
        h('tr', { class: 'click', onclick: () => editGrade('Camera grade: the show', gradeSet.default, (g) => saveGrade({ default: g })) }, h('td', {}, h('b', {}, 'The show')), h('td', {}, gradeWords(gradeSet.default))),
        (S.spaces || []).map((sp) => { const own = (gradeSet.spaces || {})[sp.id]; return h('tr', { class: 'click', onclick: () => editGrade('Camera grade: ' + sp.name, own || gradeSet.default, (g) => saveGrade({ spaces: { ...(gradeSet.spaces || {}), [sp.id]: g } }), own ? () => { const spaces = { ...(gradeSet.spaces || {}) }; delete spaces[sp.id]; return saveGrade({ spaces }); } : null) },
          h('td', {}, sp.name), h('td', { class: own ? '' : 'dimtext' }, gradeWords(own))); }))),
      h('div', { class: 'row', style: 'margin-top:8px;gap:16px' },
        h('label', { class: 'row' }, h('input', { type: 'checkbox', checked: gradeSet.resolve !== false, onchange: (e) => saveGrade({ resolve: e.target.checked }) }), 'Set in Resolve by the link'),
        h('label', { class: 'row' }, h('input', { type: 'checkbox', checked: gradeSet.sidecars !== false, onchange: (e) => saveGrade({ sidecars: e.target.checked }) }), 'A .cdl beside each graded clip in the editor\'s folders')),
      h('p', { class: 'dimtext' }, 'A changed grade reaches Resolve when a session is sent again, or at once with "Send the grades to Resolve again", which works on the project Resolve has open, writes it to a file first, and passes over a clip whose first node has a LUT Wyvern did not put there. A CDL changed by hand on that node is written over: grade on the nodes after it. The editor\'s folders take a changed grade when they are made again.')),
    h('h2', {}, 'A LUT through ACES'),
    h('div', { class: 'card' }, h('div', { class: 'form' },
      h('label', {}, 'From'), pickOf('from', cat.spaces.map((s) => [s.id, `${s.group}: ${s.name}`])),
      h('label', {}, 'To'), pickOf('to', [...cat.targets.map((t) => [t.id, t.name]), ...cat.spaces.map((s) => [s.id, `${s.group}: ${s.name} (no tone mapping)`])]),
      h('label', {}, 'Input is'), pickOf('in', levelOpts), h('label', {}, 'Output is for'), pickOf('out', levelOpts),
      h('label', {}, 'Size'), pickOf('size', [['17', '17 points a side'], ['33', '33 points a side'], ['65', '65 points a side']])),
      h('div', { class: 'row', style: 'margin-top:10px' }, link),
      h('p', { class: 'dimtext' }, 'The source curve is decoded to scene-linear light, taken to ACES2065-1, and either rendered for a Rec.709 or sRGB screen with the ACES 1.x output transform (100 nits, dim surround) or re-encoded in another camera space. "Video-range files" is right for a LUT used on RGB that was opened out from video levels, as most editors and ffmpeg do; "full-range code values" for tools that hand the LUT the code values as they are.')),
    h('div', { class: 'row spread' }, h('h2', {}, 'LUT library'), filePicker('Add .cube files', '', addLuts, '.cube')),
    luts.length ? h('table', {}, h('thead', {}, h('tr', {}, ['LUT', 'Size', 'Notes', ''].map((t) => h('th', {}, t)))),
      h('tbody', {}, luts.map((l) => h('tr', { class: 'click', onclick: () => editLut(l) }, h('td', {}, h('b', {}, l.name), l.title ? h('div', { class: 'sub' }, l.title) : null), h('td', {}, `${l.size}×${l.size}×${l.size}`), h('td', { class: 'sub' }, l.notes),
        h('td', {}, h('a', { class: 'btn small', href: `/api/luts/${l.id}/file`, onclick: (e) => e.stopPropagation() }, 'Download'))))))
      : h('div', { class: 'card dimtext' }, 'No LUTs yet. Add 3D .cube files here (a camera maker\'s or your own grade) and a transcode preset can apply them.'),
  ];
};

// ------------------------------------------------------------------ storage scheme
PAGES.scheme = async () => {
  const id = S.show.id, pv = await get(`/api/shows/${id}/scheme`);
  const path = Object.fromEntries(pv.types.map((t) => [t.type_id, t.path]));
  const editType = (t) => formDialog(t.id ? 'Edit recording type' : 'New recording type', [
    { key: 'code', label: 'Code', help: 'Short, used as {type} in folder names: PGM, CAM-ISO…' },
    { key: 'name', label: 'Name' },
    { key: 'content', label: 'What it carries', type: 'select', options: [['programme', 'Programme mix (stills can be content)'], ['camera', 'Camera (any freeze is a fault)'], ['slides', 'Slides (meant to sit still)'], ['audio', 'Audio only'], ['other', 'Other']], help: 'Tells inspection what a normal picture looks like.' },
    { key: 'patterns', label: 'Also recognised by', help: 'Comma-separated words that mark this type in a folder or file name on the source.' },
    { key: 'folder_template', label: 'Folder', help: 'Inside the show folder.' },
    { key: 'name_template', label: 'File name', help: '{original} keeps the name from the recorder, with its number. Or e.g. {space_code}_{input}_{seq}, or {date}_{space}_{start}_{speakers}_{type}' },
  ], t, (v) => t.id ? api('PUT', '/api/t/recording_types/' + t.id, v) : api('POST', '/api/t/recording_types', { ...v, show_id: id, sort_order: S.types.length }),
    t.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/recording_types/' + t.id); closeModal(); render(); }) }, 'Delete') : null);
  const uns = h('input', { class: 'mono grow', value: S.show.unsorted_template });
  const ts = fieldInput({ type: 'select', options: [['auto', 'Automatic: creation time in the file, else file date minus length'], ['creation_time', 'Creation time written in the file'], ['mtime_end', 'File date is when recording stopped'], ['mtime_start', 'File date is when recording started'], ['timecode', 'Start timecode is time of day']] }, S.show.time_source);
  const saveShow = guard(async () => { await api('PUT', '/api/t/shows/' + id, { unsorted_template: uns.value, time_source: ts.value }); toast('Saved'); render(); });
  return [
    head('Storage scheme', `How recordings are laid out inside the show folder "${pv.folder}" on every storage location. Each recording type has its own folder and file-name pattern. Changing a pattern re-files nothing by itself: recordings already copied show as "to refile" on the Recordings page.`,
      h('button', { onclick: () => editType({ content: 'programme', folder_template: '01_INGEST/Day{daynum}_{date}/{space}/{type}', name_template: '{original}' }) }, 'Add type')),
    h('table', {}, h('thead', {}, h('tr', {}, ['Type', 'Carries', 'Recognised by', 'Example of where a recording lands'].map((t) => h('th', {}, t)))),
      h('tbody', {}, S.types.map((t) => h('tr', { class: 'click', onclick: () => editType(t) }, h('td', {}, h('b', {}, t.code), h('div', { class: 'sub' }, t.name)), h('td', {}, t.content), h('td', { class: 'sub' }, t.patterns),
        h('td', { class: 'mono' }, path[t.id], h('div', { class: 'sub' }, t.folder_template + ' / ' + t.name_template)))))),
    h('h2', {}, 'Unsorted recordings'),
    h('div', { class: 'card' }, h('div', { class: 'row' }, 'Folder', uns, h('button', { onclick: saveShow }, 'Save')), h('div', { class: 'sub mono', style: 'margin-top:8px' }, 'e.g. ' + pv.unsorted),
      h('p', { class: 'dimtext' }, 'Files whose type could not be worked out are still copied and verified, here, so nothing waits on a card. Sorting them later moves them into place.')),
    h('h2', {}, 'Recording time'),
    h('div', { class: 'card' }, h('div', { class: 'row' }, 'Read the recording time from', ts, h('button', { onclick: saveShow }, 'Save')), h('p', { class: 'dimtext' }, 'Used to match recordings to sessions. Applies to files scanned from now on. Times are read in this computer\'s time zone.')),
    h('h2', {}, 'Tokens'),
    h('div', { class: 'card kv' }, pv.tokens.flatMap((t) => [h('span', { class: 'mono' }, '{' + t.token + '}'), h('span', {}, t.help)])),
  ];
};

// ------------------------------------------------------------------ transcode
PAGES.transcode = async () => {
  const id = S.show.id, [presets, assets, cat, luts] = await Promise.all([get('/api/t/transcode_presets?show_id=' + id), get(`/api/shows/${id}/assets`), colourCat(), get('/api/t/luts')]);
  const nameOf = (list, v) => (list.find((x) => String(x.id) === String(v)) || {}).name;
  // what a preset does about colour, in a line
  const colourWords = (c) => {
    if (!c) return '';
    const out = [];
    if (c.transform === 'aces') out.push(`${!c.from || c.from === 'auto' ? 'each recording\'s own space' : nameOf(cat.spaces, c.from) || c.from} → ${nameOf(cat.targets, c.to) || nameOf(cat.spaces, c.to) || c.to}`);
    if (c.transform === 'maker') out.push('each log camera through the maker\'s LUT for the look it showed' + (c.offset == null ? ', offset −0.02' : ''));
    if (c.transform === 'lut') {
      const dataIn = c.levels === 'data', dataOut = c.levels_out ? c.levels_out === 'data' : dataIn;
      out.push(`LUT "${nameOf(luts, c.lut_id) || 'missing'}"` + (dataIn && dataOut ? ' at data levels' : dataIn ? ', code values in, picture out' : dataOut ? ', picture in, code values out' : ''));
    }
    if (c.transform && c.transform !== 'none' && c.offset) out.push(`offset ${c.offset > 0 ? '+' : ''}${c.offset}`);
    if (c.pix) out.push(nameOf(cat.pix, c.pix) || c.pix);
    if (c.matrix) out.push(MATRIX[c.matrix] || c.matrix);
    if (c.range) out.push(c.range === 'full' ? 'full range' : 'video range');
    return out.join(' · ');
  };
  const edit = (p) => {
    const chosen = new Set(p.type_ids || []);
    const c0 = p.colour || {};
    const pickC = (opts, v) => fieldInput({ type: 'select', options: opts }, v == null ? '' : v);
    const C = {
      transform: pickC([['', 'Leave it as it is'], ['aces', 'Transform through ACES'], ['maker', 'Match the live mix: the maker\'s LUT for the look each camera showed'], ['lut', 'Apply a LUT from the library']], c0.transform === 'none' ? '' : c0.transform),
      from: pickC([['auto', 'Whatever each recording is in'], ...cat.spaces.map((s) => [s.id, `${s.group}: ${s.name}`])], c0.from || 'auto'),
      to: pickC([...cat.targets.map((t) => [t.id, t.name]), ...cat.spaces.map((s) => [s.id, `${s.group}: ${s.name} (no tone mapping)`])], c0.to || 'aces_rec709'),
      lut_id: pickC(luts.length ? luts.map((l) => [l.id, l.name]) : [['', 'No LUTs in the library yet: add them on the Colour page']], c0.lut_id),
      levels: pickC([['video', 'A picture with black at 0 and white at 1: video levels opened out, as editors and ffmpeg do'], ['data', 'The code values as they are in the file (data levels)']], c0.levels || 'video'),
      levels_out: pickC([['', 'The same as it expects'], ['video', 'A picture with black at 0 and white at 1'], ['data', 'Code values, with video levels in them']], c0.levels_out || ''),
      offset: fieldInput({ type: 'number', placeholder: '0' }, c0.offset != null ? c0.offset : c0.transform === 'maker' ? -0.02 : ''),
      tag: pickC(cat.tags.map((t) => [t.id, t.name]), c0.tag || ''),
      pix: pickC([['', 'As the recording, or as the ffmpeg options say'], ...cat.pix.map((x) => [x.id, `${x.name} (${x.id})`])], c0.pix),
      matrix: pickC([['', 'Automatic: the target\'s, else the recording\'s'], ...cat.matrices.map((m) => [m.id, m.name])], c0.matrix),
      range: pickC([['', 'As the recording'], ...cat.ranges.map((r) => [r.id, r.name])], c0.range),
    };
    const rowsOf = { aces: ['from', 'to', 'offset'], maker: ['offset', 'tag'], lut: ['lut_id', 'levels', 'levels_out', 'offset', 'tag'] };
    const LABEL = { transform: 'Colour', from: 'From', to: 'To', lut_id: 'LUT', levels: 'The LUT expects', levels_out: 'The LUT gives', offset: 'Offset first', tag: 'Flag the result as', pix: 'Pixel format', matrix: 'YUV matrix', range: 'Range' };
    const HELP = {
      transform: 'Done ahead of any filters in the options above. Audio-only presets (-vn) are left alone. "Match the live mix" is for a log camera recorded beside a mix that took the camera\'s output: each such recording gets the maker\'s LUT for the monitor LUT its camera names (it has to be in the LUT library: see the Colour page), read at data levels; recordings that are already Rec.709 pass through untouched.',
      from: 'Recordings that are already Rec.709 or sRGB pass through untouched when this is left to each recording.',
      levels_out: 'A camera maker\'s log LUT as an editor uses it (Sony\'s S-Log3 LUTs supplied with Resolve, for one) expects code values and gives a picture. The same LUT made for a LUT box gives code values back.',
      offset: 'Added to red, green and blue just before the LUT or transform, as a fraction of its input scale: an exposure trim on a log picture. −0.02 darkens a little; on S-Log3 code values 0.077 is one stop. Leave empty for none.',
      pix: 'RGB or YUV, and how deep. Converting between them uses the matrix and range found for each recording.',
    };
    const cells = {};
    const colourRows = ['transform', 'from', 'to', 'lut_id', 'levels', 'levels_out', 'offset', 'tag', 'pix', 'matrix', 'range'].flatMap((k) => (cells[k] = [h('label', {}, LABEL[k]), C[k], HELP[k] ? h('div', { class: 'help' }, HELP[k]) : null].filter(Boolean)));
    const show = () => { for (const k of new Set(Object.values(rowsOf).flat())) for (const el of cells[k]) el.hidden = !(rowsOf[C.transform.value] || []).includes(k); };
    C.transform.onchange = () => { if (C.transform.value === 'maker' && C.offset.value === '') C.offset.value = -0.02; show(); };
    const readColour = () => {
      const t = C.transform.value, out = { transform: t || 'none' };
      if (t === 'aces') Object.assign(out, { from: C.from.value, to: C.to.value });
      if (t === 'lut') Object.assign(out, { lut_id: C.lut_id.value === '' ? null : Number(C.lut_id.value), levels: C.levels.value, tag: C.tag.value });
      if (t === 'lut' && C.levels_out.value) out.levels_out = C.levels_out.value;
      if (t && (Number(C.offset.value) || (t === 'maker' && C.offset.value !== ''))) out.offset = Number(C.offset.value);
      if (t === 'maker' && C.tag.value) out.tag = C.tag.value;
      for (const k of ['pix', 'matrix', 'range']) if (C[k].value) out[k] = C[k].value;
      return Object.keys(out).length === 1 && !t ? null : out;
    };
    const types = h('div', { class: 'row' }, S.types.map((t) => { const c = h('input', { type: 'checkbox', checked: chosen.has(t.id), onchange: () => (c.checked ? chosen.add(t.id) : chosen.delete(t.id)) }); return h('label', { class: 'row', style: 'gap:4px' }, c, t.code); }));
    const f = formDialog(p.id ? 'Edit transcode preset' : 'New transcode preset', [
      { key: 'name', label: 'Name' },
      { key: 'args', label: 'ffmpeg options', type: 'textarea', help: 'Everything between the input and the output file.' },
      { key: 'ext', label: 'Extension', placeholder: 'mp4' },
      { key: 'folder_template', label: 'Folder', help: 'Inside the show folder, on the same storage as the first copy. {preset} is this preset\'s name.' },
      { key: 'name_template', label: 'File name', help: '{stem} is the recording\'s filed name without its extension.' },
      { key: 'auto', label: 'Run automatically', type: 'check', help: 'On each matching recording as soon as it has been offloaded.' },
      { key: 'enabled', label: 'Enabled', type: 'check' },
    ], p, (v) => {
      v.type_ids = [...chosen]; v.colour = readColour();
      if (v.colour && v.colour.transform === 'lut' && !v.colour.lut_id) throw new Error('Choose a LUT, or add one on the Colour page first.');
      return p.id ? api('PUT', '/api/t/transcode_presets/' + p.id, v) : api('POST', '/api/t/transcode_presets', { ...v, show_id: id });
    },
      p.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/transcode_presets/' + p.id); closeModal(); render(); }) }, 'Delete') : null);
    f.grid.append(h('label', {}, 'Recording types'), types, h('div', { class: 'help' }, 'None ticked means every type.'), ...colourRows);
    show();
  };
  const runAll = (p) => guard(async () => {
    const ids = assets.filter((a) => live(a) && a.kind !== 'other' && a.copies && (!(p.type_ids || []).length || p.type_ids.includes(a.type_id))).map((a) => a.id);
    const r = await api('POST', '/api/assets/action', { ids, action: 'transcode', preset_id: p.id }); toast(r.queued + ' transcodes queued');
  })();
  return [
    head('Transcode', 'Presets that turn offloaded recordings into proxies, mezzanine files or audio. A preset can run by itself after each offload, or on demand from here or the Recordings page. Transcodes always read a copy on storage, never the card. A preset can also change colour: transform log or HDR recordings through ACES, apply a LUT, and convert between RGB and YUV.',
      h('button', { onclick: () => edit({ enabled: 1, ext: 'mp4', args: '-c:v libx264 -crf 23 -c:a aac', folder_template: '02_TRANSCODES/{preset}/Day{daynum}_{date}/{space}', name_template: '{stem}', type_ids: [] }) }, 'Add preset')),
    h('table', {}, h('thead', {}, h('tr', {}, ['Preset', 'ffmpeg options', 'Colour', 'For', 'Runs', ''].map((t) => h('th', {}, t)))),
      h('tbody', {}, presets.map((p) => h('tr', { class: 'click' + (p.enabled ? '' : ' dim'), onclick: () => edit(p) }, h('td', {}, h('b', {}, p.name), h('div', { class: 'sub' }, '.' + p.ext)), h('td', { class: 'mono sub' }, p.args),
        h('td', { class: 'sub' }, colourWords(p.colour) || '—'),
        h('td', {}, (p.type_ids || []).length ? p.type_ids.map(typeCode).join(', ') : 'every type'), h('td', {}, p.auto ? badge('automatically', 'info') : 'on demand'),
        h('td', {}, h('button', { class: 'small', disabled: !p.enabled, onclick: (e) => { e.stopPropagation(); runAll(p); } }, 'Run on all')))))),
  ];
};

// ------------------------------------------------------------------ activity
PAGES.activity = async () => {
  const id = S.show.id, j = await get(`/api/shows/${id}/jobs`);
  S.jobs = j;
  const KIND = { scan: 'Read source', copy: 'Offload', refile: 'Refile', inspect: 'Inspect', colour: 'Measure colour', transcode: 'Transcode', intake: 'Deck intake', deck_inspect: 'Inspect deck', deck_optimise: 'Optimise deck', deck_web: 'Web video', deck_convert: 'PDF + notes', deck_deliver: 'Deliver deck' };
  const row = (x) => h('tr', {}, h('td', {}, KIND[x.kind] || x.kind), h('td', {}, x.label, x.message && x.status !== 'running' ? h('div', { class: 'sub' }, x.message) : null),
    h('td', {}, x.status === 'running' ? [h('div', { class: 'bar' }, h('i', { style: `width:${Math.round(x.progress * 100)}%` })), h('div', { class: 'sub' }, Math.round(x.progress * 100) + '% ' + (x.message || '')),
      x.quiet_s >= 1500 ? h('div', { class: 'warn sub' }, `Has said nothing for ${Math.round(x.quiet_s / 60)} minutes. A job that is stuck looks like one that is running: look at what it is working on, and stop it if it is stuck.`) : null]
      : badge(x.status, x.status === 'done' ? 'good' : x.status === 'failed' ? 'bad' : '')),
    h('td', {}, x.status === 'queued' || x.status === 'running' ? h('button', { class: 'small', onclick: guard(async () => { await api('POST', `/api/jobs/${x.id}/cancel`); render(); }) }, 'Stop') : h('span', { class: 'sub' }, (x.finished_at || '').slice(11))));
  return [
    head('Activity', 'Work in progress and recently finished, for recordings and decks. Offloads run ahead of inspection and transcode, decks never wait behind footage, and the queue survives a restart.',
      h('button', { onclick: guard(async () => { await api('POST', `/api/shows/${id}/jobs/clear`); render(); }) }, 'Clear finished')),
    h('h2', {}, `Running and queued (${j.active.filter((x) => x.status === 'running').length} running, ${j.queued} queued)`),
    j.active.length ? h('table', {}, h('tbody', {}, j.active.slice(0, 60).map(row))) : h('div', { class: 'card' }, 'Nothing running.'),
    h('h2', {}, 'Recent'),
    j.recent.length ? h('table', {}, h('tbody', {}, j.recent.map(row))) : h('div', { class: 'dimtext' }, 'Nothing yet.'),
  ];
};

// ------------------------------------------------------------------ presentation: intake
const intk = { source: '', label: '', watch: false, session_id: null, space_id: null };
async function uploadDecks(files, extra) {
  for (const f of files) {
    toast(`Bringing in ${f.name}…`);
    const r = await fetch(`/api/shows/${S.show.id}/decks/upload?` + new URLSearchParams({ name: f.name, ...(extra || {}) }), { method: 'POST', body: f });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) toast(`${f.name}: ${j.error || r.statusText}`, true);
    else if (j.duplicate) toast(`${f.name} is already in the show`);
    else toast(`${f.name} → ${j.deck.name}, version ${j.deck.version}` + (j.deck.session_id ? '' : ' (not matched to a session)') + (j.deck.error ? ': ' + j.deck.error : ''), !!j.deck.error);
  }
  await render();
}
function filePicker(label, cls, done, accept) {
  const inp = h('input', { type: 'file', multiple: true, accept, style: 'display:none', onchange: guard(async () => { if (inp.files.length) await done([...inp.files]); inp.value = ''; }) });
  return h('span', {}, inp, h('button', { class: cls, onclick: (e) => { e.stopPropagation(); inp.click(); } }, label));
}
PAGES.intake = async () => {
  const id = S.show.id;
  const [d, st] = await Promise.all([get(`/api/shows/${id}/decks`), get(`/api/shows/${id}/storage`)]);
  const src = h('input', { class: 'grow mono', value: intk.source, placeholder: '/Volumes/USB  ·  ~/Nextcloud/Speaker uploads  ·  Nextcloud:Speaker uploads  ·  https://…', oninput: () => (intk.source = src.value) });
  const label = h('input', { value: intk.label, placeholder: 'e.g. Speaker upload folder, Client batch 2', oninput: () => (intk.label = label.value), style: 'width:100%' });
  const watch = h('input', { type: 'checkbox', checked: intk.watch, onchange: () => (intk.watch = watch.checked) });
  const mk = (key, opts) => { const s = fieldInput({ type: 'select', options: opts }, intk[key]); s.onchange = () => (intk[key] = s.value === '' ? null : Number(s.value)); return s; };
  const extra = () => (intk.session_id ? { session_id: intk.session_id } : {});
  const start = guard(async () => {
    if (!intk.source.trim()) return toast('Give a folder, an rclone remote or a link.', true);
    await api('POST', `/api/shows/${id}/intakes`, intk);
    intk.source = ''; intk.label = ''; toast('Reading…'); render();
  });
  const zone = h('div', { class: 'drop', ondragover: (e) => { e.preventDefault(); zone.classList.add('over'); }, ondragleave: () => zone.classList.remove('over'),
    ondrop: guard(async (e) => { e.preventDefault(); zone.classList.remove('over'); await uploadDecks([...e.dataTransfer.files], extra()); }) },
    h('b', {}, 'Drop decks here'), h('span', { class: 'dimtext' }, 'from an email, a download or the desktop'), filePicker('Choose files…', '', (f) => uploadDecks(f, extra())));
  return [
    head('Intake', 'Bring decks in from wherever they arrive: a stick, a folder that speakers upload into, a link, a batch from the client. Each file is matched to a session from its name and folder, kept as a new version if the deck is already here, and inspected. Nothing at the source is changed.'),
    st.warnings.map((w) => h('div', { class: 'note' }, w, ' ', h('a', { href: `#/s/${id}/storage` }, 'Storage'))),
    zone,
    h('div', { class: 'card', style: 'margin-top:14px' },
      h('div', { class: 'row', style: 'margin-bottom:10px' }, S.meta.volumes.map((v) => h('button', { class: 'small', onclick: () => { intk.source = v.path; if (!intk.label) intk.label = v.name; render(); } }, '⏏ ' + v.name))),
      h('div', { class: 'form' },
        h('label', {}, 'Folder, remote or link'), h('div', { class: 'row' }, src, h('button', { onclick: () => pickFolder(intk.source.startsWith('/') ? intk.source : '', (p) => { intk.source = p; render(); }) }, 'Browse…')),
        h('div', { class: 'help' }, 'A folder is read with everything under it. An rclone remote (' + (S.meta.remotes.join(' ') || 'none configured') + ') is pulled down first. A link is downloaded: Google Slides, Dropbox, OneDrive and direct links work when shared with anyone who has the link.'),
        h('label', {}, 'Label'), label,
        h('label', {}, 'Keep watching'), h('div', { class: 'row' }, watch, h('span', { class: 'dimtext' }, 'Look again every 30 seconds and bring in whatever is new or changed. For a speaker upload folder.')),
        h('label', {}, 'If the name does not say'), h('div', { class: 'row' }, 'space', mk('space_id', optSpaces('work it out')), 'every file is for', mk('session_id', [[null, 'work it out'], ...S.sessions.map((s) => [s.id, sessionLabel(s)])]))),
      h('div', { class: 'row', style: 'margin-top:14px;justify-content:flex-end' }, h('button', { class: 'primary', onclick: start }, 'Bring in'))),
    h('h2', {}, 'Sources'),
    d.intakes.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Source', 'Kind', 'Last read', 'Files', ''].map((t) => h('th', {}, t)))),
      h('tbody', {}, d.intakes.map((it) => h('tr', {},
        h('td', {}, h('b', {}, it.label), h('div', { class: 'sub mono', style: 'word-break:break-all' }, it.source), it.session_title ? h('div', { class: 'sub' }, 'all for: ' + it.session_title) : null),
        h('td', {}, { folder: 'folder', remote: 'rclone remote', url: 'link' }[it.kind], ' ', it.watch ? badge('watching', 'info') : null),
        h('td', {}, it.status === 'error' ? badge('failed', 'bad') : it.status === 'new' ? badge('reading…', 'info') : null, h('div', { class: it.status === 'error' ? 'note bad' : 'sub' }, it.note), h('div', { class: 'sub' }, (it.last_scan || '').replace('T', ' '))),
        h('td', {}, it.versions),
        h('td', {}, h('div', { class: 'row' },
          h('button', { class: 'small', onclick: guard(async () => { await api('POST', `/api/intakes/${it.id}/scan`); toast('Reading…'); render(); }) }, 'Read again'),
          it.kind !== 'url' ? h('button', { class: 'small', onclick: guard(async () => { await api('PUT', '/api/t/intakes/' + it.id, { watch: it.watch ? 0 : 1 }); render(); }) }, it.watch ? 'Stop watching' : 'Watch') : null,
          h('button', { class: 'small danger', onclick: () => confirmDialog('Remove source', `Stop using "${it.label}"? Decks already brought in from it stay.`, 'Remove', () => api('DELETE', '/api/t/intakes/' + it.id)) }, 'Remove')))))))
      : h('div', { class: 'card' }, 'No sources yet.'),
  ];
};

// ------------------------------------------------------------------ presentation: decks
const DFILTERS = [['all', 'All'], ['unsorted', 'Unmatched'], ['issues', 'Issues'], ['check', 'To check'], ['unchecked', 'Not inspected'], ['unapproved', 'Not approved'], ['updated', 'Changed since approval'], ['undelivered', 'To deliver'], ['delivered', 'Delivered']];
const DFILTER_FN = {
  all: () => true, unsorted: (d) => !d.session_id, issues: (d) => d.current && ['ISSUES', 'ERROR'].includes(d.current.verdict), check: (d) => d.current && d.current.verdict === 'CHECK',
  unchecked: (d) => d.current && !d.current.verdict, unapproved: (d) => !d.approved_version_id, updated: (d) => d.newer,
  undelivered: (d) => !!d.session_id && d.needs_delivery, delivered: (d) => !!d.delivered_version_id && !d.needs_delivery,
};
const deckStatus = (d) => [
  d.delivered_version_id && !d.needs_delivery ? badge('delivered', 'good') : d.approved_version_id ? badge('approved', 'info') : badge('received'),
  d.ahead ? [' ', badge(`edited on the show machine: v${d.ahead} is there`, 'warn')]
    : [d.newer ? [' ', badge('newer version waiting', 'warn')] : null, d.delivered_version_id && d.needs_delivery ? [' ', badge('show machine has an older one', 'warn')] : null]];
const FONT_STATE = { embedded: ['embedded in the deck', 'good'], library: ['in the font library', 'good'], office: ['ships with Office', ''], here: ['on this computer only', 'warn'], missing: ['missing', 'bad'] };
const deckAct = (ids, action, extra) => guard(async () => {
  const r = await api('POST', '/api/decks/action', { ids, action, ...extra });
  toast((r.queued ? r.queued + ' queued' : 'Nothing to do for that') + (r.held ? `. ${r.held} left alone: edited on the show machine. Approve that version, or deliver the deck by itself to replace it.` : ''), !!r.held && !r.queued);
  render();
})();
// Delivering over an edit made on the show machine has to be asked for.
const deliverOne = (d, after) => d.ahead
  ? confirmDialog('Replace the show machine\'s copy', `"${d.name}" was edited on the show machine and came back as version ${d.ahead}. Delivering now replaces it there with the older version. Version ${d.ahead} stays in Wyvern either way.`, 'Replace it', async () => { await api('POST', '/api/decks/action', { ids: [d.id], action: 'deliver', force: true }); toast('Queued'); if (after) after(); })
  : deckAct([d.id], 'deliver');
PAGES.decks = async () => {
  const id = S.show.id, D = S.deck;
  const data = await get(`/api/shows/${id}/decks`), decks = data.decks;
  const q = D.q.toLowerCase();
  const shown = decks.filter((d) => (DFILTER_FN[D.filter] || DFILTER_FN.all)(d) && (!D.space || String(d.place_id) === D.space)
    && (!q || [d.name, d.session_title, d.speakers, d.space, (d.current || {}).file_name].join(' ').toLowerCase().includes(q)));
  for (const s of [...D.sel]) if (!decks.some((d) => d.id === s)) D.sel.delete(s);
  const sel = (key, opts) => { const el = h('select', { onchange: () => { D[key] = el.value; render(); } }, opts.map(([v, l]) => h('option', { value: v }, l))); el.value = D[key]; return el; };
  const search = h('input', { placeholder: 'Search deck, session, speaker', value: D.q, style: 'width:230px', oninput: () => { D.q = search.value; clearTimeout(search.t); search.t = setTimeout(async () => { await render(); const s2 = document.querySelector('#main input[placeholder^=Search]'); if (s2) { s2.focus(); s2.setSelectionRange(s2.value.length, s2.value.length); } }, 250); } });
  const ids = () => [...D.sel];
  const update = (body, msg) => guard(async () => { await api('POST', '/api/decks/update', { ids: ids(), ...body }); toast(msg || 'Updated'); render(); })();
  const sessSel = h('select', { onchange: () => { if (sessSel.value !== '') update({ session_id: sessSel.value === 'null' ? null : Number(sessSel.value) }, 'Placed'); } }, h('option', { value: '' }, 'Match to session…'), h('option', { value: 'null' }, 'No session'), S.sessions.map((s) => h('option', { value: s.id }, sessionLabel(s))));
  const bulk = D.sel.size ? h('div', { class: 'bulk row' }, h('b', {}, D.sel.size + ' selected'), sessSel,
    h('button', { onclick: () => update({ auto: true }, 'Matched again') }, 'Match again'),
    h('button', { title: 'Set by hand the session, space, kind or note of the selected decks', onclick: () => correctDecks(ids(), decks.filter((d) => D.sel.has(d.id))) }, 'Correct\u2026'), h('span', { class: 'grow' }),
    h('button', { onclick: () => deckAct(ids(), 'inspect') }, 'Inspect'), h('button', { onclick: () => deckAct(ids(), 'web') }, 'Download web video'),
    h('button', { onclick: () => deckAct(ids(), 'optimise') }, 'Optimise'), h('button', { onclick: () => deckAct(ids(), 'convert') }, 'PDF + notes'),
    h('button', { onclick: () => update({ approve: true }, 'Approved') }, 'Approve'), h('button', { class: 'primary', onclick: () => deckAct(ids(), 'deliver') }, 'Deliver'),
    h('button', { onclick: () => { D.sel.clear(); render(); } }, 'Clear')) : null;
  const all = h('input', { type: 'checkbox', checked: shown.length > 0 && shown.every((d) => D.sel.has(d.id)), onchange: () => { shown.forEach((d) => (all.checked ? D.sel.add(d.id) : D.sel.delete(d.id))); render(); } });
  const rows = shown.map((d) => {
    const c = d.current || {}, sm = c.inspect_summary || {};
    const cb = h('input', { type: 'checkbox', checked: D.sel.has(d.id), onclick: (e) => e.stopPropagation(), onchange: () => { cb.checked ? D.sel.add(d.id) : D.sel.delete(d.id); render(); } });
    const out = (kind, st) => (d.outputs.find((o) => o.kind === kind && o.status === st) || {}).n || 0;
    return h('tr', { class: 'click' + (D.sel.has(d.id) ? ' sel' : ''), onclick: () => openDeck(d.id) },
      h('td', {}, cb),
      h('td', {}, d.session_id ? [d.session_title, h('div', { class: 'sub' }, [d.date, (d.start_time || '') + (d.end_time ? '–' + d.end_time : ''), d.space, d.speakers].filter(Boolean).join(' · '))] : [badge('unmatched', 'warn'), h('div', { class: 'sub' }, d.sort_note)]),
      h('td', {}, d.name, d.kind === 'media' ? [' ', badge('media')] : null, h('div', { class: 'sub mono' }, c.file_name ? `${c.file_name} · v${c.version}${d.versions > 1 ? ' of ' + d.versions : ''} · ${bytes(c.size)}` : 'no stored version'), c.status === 'failed' ? badge('not stored', 'bad') : null),
      h('td', {}, c.slides != null ? c.slides + ' slides' : c.format || '', h('div', { class: 'sub' }, [c.aspect, c.notes ? c.notes + ' with notes' : null].filter(Boolean).join(' · '))),
      h('td', {}, verdictBadge({ verdict: c.verdict, kind: 'deck' }), sm.high || sm.medium || sm.low ? h('div', { class: 'sub' }, [sm.high && sm.high + ' high', sm.medium && sm.medium + ' medium', sm.low && sm.low + ' low'].filter(Boolean).join(' · ')) : null),
      h('td', {}, c.web ? badge(`web video ${out('web', 'done')}/${c.web}`, out('web', 'done') >= c.web ? 'good' : out('web', 'failed') ? 'bad' : 'warn') : null, ' ',
        out('optimised', 'done') ? badge('optimised', 'good') : out('optimised', 'failed') ? badge('optimise failed', 'bad') : null, ' ', out('pdf', 'done') ? badge('PDF', 'good') : out('pdf', 'failed') ? badge('PDF failed', 'bad') : null),
      h('td', {}, deckStatus(d)));
  });
  const await_ = data.awaited.filter((s) => !D.space || String(s.space_id) === D.space);
  return [
    head('Decks', 'Every presentation in the show against its session. Click a deck for its versions, what inspection found, its fonts and media. Approve the version that should be shown; Delivery puts it on the space\'s show machine.',
      filePicker('Add files…', '', (f) => uploadDecks(f)), h('a', { class: 'btn', href: `#/s/${id}/intake` }, 'Intake')),
    h('div', { class: 'toolbar' }, h('div', { class: 'row' },
      sel('filter', DFILTERS.map(([k, l]) => [k, `${l} (${decks.filter(DFILTER_FN[k]).length})`])), sel('space', [['', 'All spaces'], ...S.spaces.map((s) => [String(s.id), s.name])]), search,
      h('span', { class: 'dimtext' }, `${shown.length} shown · ${data.awaited.length} session(s) still waiting for a deck`)), bulk),
    shown.length ? h('table', {}, h('thead', {}, h('tr', {}, [all, 'Session', 'Deck', 'Slides', 'Checks', 'Extras', 'Status'].map((t) => h('th', {}, t)))), h('tbody', {}, rows))
      : h('div', { class: 'card' }, decks.length ? 'Nothing matches these filters.' : 'No decks yet. Start with Intake, or drop files on that page.'),
    await_.length ? [h('h2', {}, `Awaited (${await_.length})`),
      h('table', {}, h('thead', {}, h('tr', {}, ['When', 'Space', 'Session', 'Speakers', ''].map((t) => h('th', {}, t)))),
        h('tbody', {}, await_.map((s) => h('tr', {}, h('td', { class: 'mono' }, (s.date || '') + ' ' + (s.start_time || '')), h('td', {}, s.space || ''), h('td', {}, s.title), h('td', {}, s.speakers),
          h('td', {}, h('div', { class: 'row' }, filePicker('Add deck…', 'small', (f) => uploadDecks(f, { session_id: s.id })),
            h('button', { class: 'small', onclick: guard(async () => { await api('PUT', '/api/t/sessions/' + s.id, { deck_expected: 0 }); render(); }) }, 'No slides')))))))] : null,
  ];
};
async function openDeck(did) {
  if (S.deck.open !== did) S.deck.version = null;
  S.deck.open = did;
  const [d, checks] = await Promise.all([get('/api/decks/' + did), get('/api/deckchecks')]);
  if (S.deck.open !== did) return;
  const deck = d.deck, cname = Object.fromEntries(checks.map((c) => [c.id, c.name]));
  const v = d.versions.find((x) => x.id === (S.deck.version || d.current_version_id)) || d.versions[0] || { meta: {}, findings: [], outputs: [] };
  const m = v.meta || {};
  const again = async () => { await render(); openDeck(did); };
  const one = (body, msg) => guard(async () => { await api('POST', '/api/decks/update', { ids: [did], ...body }); toast(msg || 'Updated'); await again(); })();
  const curV = d.versions.find((x) => x.id === d.current_version_id), thereV = d.versions.find((x) => x.id === deck.delivered_version_id);
  const state = { ...deck, newer: !!d.versions[0] && d.current_version_id !== d.versions[0].id, needs_delivery: d.current_version_id !== deck.delivered_version_id, ahead: curV && thereV && thereV.version > curV.version ? thereV.version : null };
  const act = (action) => action === 'deliver' ? deliverOne(state) : guard(async () => { const r = await api('POST', '/api/decks/action', { ids: [did], action, version_id: v.id }); toast(r.queued ? 'Queued' : 'Nothing to do for that'); render(); })();
  const sess = fieldInput({ type: 'select', options: [[null, 'None'], ...S.sessions.map((s) => [s.id, sessionLabel(s)])] }, deck.session_id);
  sess.onchange = () => one({ session_id: sess.value === '' ? null : Number(sess.value) }, 'Placed; its folder on storage has moved');
  const outs = (kind) => (v.outputs || []).filter((o) => o.kind === kind);
  const outRow = (o, text) => h('div', {}, badge(o.status, o.status === 'done' ? 'good' : 'bad'), ' ', text, o.path ? h('div', { class: 'sub mono' }, o.path) : null, o.error ? h('div', { class: 'note bad' }, o.error) : null);
  const opt = outs('optimised')[0], od = (opt || {}).detail || {};
  const media = (m.media || []).filter((x) => x.kind === 'video' || x.kind === 'audio'), pics = (m.media || []).filter((x) => x.kind === 'image');
  fill($('drawer'),
    h('div', { class: 'row spread' }, h('h1', { style: 'word-break:break-all' }, deck.name), h('button', { onclick: closeDrawer }, 'Close')),
    h('div', { class: 'row' }, deckStatus(state)),
    h('h2', {}, 'Session'),
    h('div', { class: 'form' }, h('label', {}, 'For'), sess,
      h('label', {}, 'How'), h('div', { class: 'row' }, badge(deck.sort_status, deck.sort_status === 'unsorted' ? 'warn' : deck.sort_status === 'manual' ? 'info' : ''), h('span', { class: 'dimtext' }, deck.sort_note), h('button', { class: 'small', onclick: () => one({ auto: true }, 'Matched again') }, 'Match again'),
        h('button', { class: 'small', onclick: () => correctDecks([did], [deck], () => openDeck(did)) }, 'Correct\u2026')),
      h('label', {}, 'Filed in'), h('div', { class: 'mono', style: 'word-break:break-all' }, deck.dir_rel)),
    h('div', { class: 'row spread' }, h('h2', {}, `Versions (${d.versions.length})`), filePicker('Add a version…', 'small', (f) => uploadDecks(f.slice(0, 1), { deck_id: did }).then(() => openDeck(did)))),
    h('table', {}, h('tbody', {}, d.versions.map((x) => h('tr', { class: 'click' + (x.id === v.id ? ' sel' : ''), onclick: () => { S.deck.version = x.id; openDeck(did); } },
      h('td', {}, h('b', {}, 'v' + x.version)), h('td', {}, x.file_name, h('div', { class: 'sub' }, `${x.origin} · ${(x.created_at || '').replace('T', ' ')} · ${bytes(x.size)}`)),
      h('td', {}, verdictBadge({ verdict: x.verdict, kind: 'deck' })),
      h('td', {}, x.id === deck.approved_version_id ? badge('approved', 'info') : h('button', { class: 'small', onclick: (e) => { e.stopPropagation(); one({ approve: true, version_id: x.id }, 'Approved v' + x.version); } }, 'Approve'), ' ', x.id === deck.delivered_version_id ? badge('on show machine', 'good') : null))))),
    h('div', { class: 'row', style: 'margin-top:10px' }, deck.approved_version_id ? h('button', { class: 'small', onclick: () => one({ approve: false }, 'No longer approved') }, 'Withdraw approval') : null,
      h('button', { class: 'small primary', onclick: () => act('deliver') }, 'Deliver ' + (curV ? 'v' + curV.version : '')),
      h('span', { class: 'dimtext' }, deck.delivered_at ? `Delivered ${deck.delivered_at.replace('T', ' ')}` : 'Not delivered yet')),
    deck.delivered_path ? h('div', { class: 'sub mono', style: 'word-break:break-all' }, deck.delivered_path) : null,
    h('h2', {}, `Version ${v.version || ''}`),
    v.error ? h('div', { class: 'note bad' }, v.error) : null,
    h('div', { class: 'pathlist' }, (v.copies || []).map((c) => h('div', {}, badge(c.status, c.status === 'verified' ? 'good' : 'bad'), ' ', h('b', {}, c.location || ''), h('div', { class: 'sub mono' }, c.path), c.error ? h('div', { class: 'note bad' }, c.error) : null))),
    h('div', { class: 'row spread' }, h('h2', {}, 'Inspection'), h('div', { class: 'row' }, verdictBadge({ verdict: v.verdict, kind: 'deck' }), h('button', { class: 'small', onclick: () => act('inspect') }, v.verdict ? 'Inspect again' : 'Inspect'))),
    (v.findings || []).length ? h('table', {}, h('thead', {}, h('tr', {}, ['Check', 'Slide', 'Confidence', 'Detail'].map((t) => h('th', {}, t)))),
      h('tbody', {}, v.findings.map((f) => h('tr', {}, h('td', {}, cname[f.check_id] || f.check_id), h('td', { class: 'mono' }, f.slide || ''), h('td', {}, badge(f.confidence, f.confidence === 'high' ? 'bad' : f.confidence === 'medium' ? 'warn' : '')), h('td', { style: 'word-break:break-word' }, (f.detail || {}).text || '')))))
      : v.verdict === 'CLEAN' ? h('div', { class: 'dimtext' }, 'Nothing found.') : null,
    m.slides != null ? h('div', { class: 'kv', style: 'margin-top:12px' }, ...[['Slides', m.slides + ((m.hidden || []).length ? ` (${m.hidden.length} hidden)` : '')], ['Shape', m.aspect || 'unknown'], ['Made with', [m.app, m.app_version].filter(Boolean).join(' ') || 'unknown'],
      ['Speaker notes', m.notes ? Object.keys(m.notes).length + ' slide(s)' : 'not read'], ['Pictures', pics.length ? `${pics.length} · ${bytes(pics.reduce((t, x) => t + x.size, 0))}` : 'none']].flatMap(([k, val]) => [h('span', {}, k), h('span', {}, val)])) : null,
    (m.fonts || []).length ? [h('h2', {}, 'Fonts'), h('div', { class: 'pathlist' }, m.fonts.map((f) => { const st = FONT_STATE[f.state] || [f.state, '']; return h('div', { class: 'row' }, h('b', {}, f.name), badge(st[0], st[1]), h('span', { class: 'sub' }, f.where === 'slides' ? ((f.slides || []).length ? 'slide ' + f.slides.join(', ') : '') : 'from the ' + f.where),
      f.state === 'here' ? h('button', { class: 'small', onclick: guard(async () => { await api('POST', `/api/shows/${S.show.id}/fonts/add`, { family: f.name }); toast(f.name + ' added to the font library'); openDeck(did); }) }, 'Add to library') : null); }))] : null,
    media.length ? [h('h2', {}, 'Video and audio'), h('table', {}, h('tbody', {}, media.map((x) => h('tr', {}, h('td', {}, x.name, h('div', { class: 'sub' }, (x.slides || []).length ? 'slide ' + x.slides.join(', ') : '')), h('td', {}, bytes(x.size)),
      h('td', {}, x.error ? badge('unreadable', 'bad') : [[x.vcodec, x.acodec].filter(Boolean).join(' / '), h('div', { class: 'sub' }, [x.width && `${x.width}×${x.height}`, x.duration && dur(x.duration), x.mbps && x.mbps + ' Mb/s'].filter(Boolean).join(' · '))])))))] : null,
    (m.web || []).length ? [h('div', { class: 'row spread' }, h('h2', {}, 'Online video'), h('button', { class: 'small', onclick: () => act('web') }, 'Download')),
      h('div', { class: 'pathlist' }, m.web.map((w) => { const o = outs('web').find((x) => x.label === w.url); return h('div', {}, o ? badge(o.status === 'done' ? 'downloaded' : 'failed', o.status === 'done' ? 'good' : 'bad') : badge('online only', 'warn'), ' slide ' + w.slide + ' ', h('span', { class: 'mono', style: 'word-break:break-all' }, w.url), o && o.path ? h('div', { class: 'sub mono' }, o.path) : null, o && o.error ? h('div', { class: 'note bad' }, o.error) : null); }))] : null,
    (m.linked || []).length ? [h('h2', {}, 'Linked files (not in the deck)'), h('div', { class: 'pathlist' }, m.linked.map((l) => h('div', {}, 'slide ' + l.slide + ' · ' + l.kind + ' ', h('span', { class: 'mono', style: 'word-break:break-all' }, l.target))))] : null,
    v.format === 'pptx' || v.format === 'keynote' ? [h('div', { class: 'row spread' }, h('h2', {}, 'Made from this version'), h('div', { class: 'row' }, v.format === 'pptx' ? h('button', { class: 'small', onclick: () => act('optimise') }, 'Optimise') : null, h('button', { class: 'small', onclick: () => act('convert') }, 'PDF + notes'))),
      h('div', { class: 'pathlist' },
        opt ? outRow(opt, od.changed ? `Optimised copy: ${bytes(od.before)} → ${bytes(od.after)}, ${od.changed} file(s) re-encoded` : 'Optimised copy: ' + (od.note || 'not made')) : null,
        (od.items || []).map((x) => h('div', { class: 'sub' }, `${x.part}${x.now !== x.part ? ' → ' + x.now : ''}: ${bytes(x.before)} → ${bytes(x.after)}. ${x.what}`)),
        (od.skipped || []).map((x) => h('div', { class: 'sub' }, 'left alone: ' + x)),
        outs('pdf').map((o) => outRow(o, 'PDF' + ((o.detail || {}).engine ? ' via ' + o.detail.engine : ''))), outs('notes').map((o) => outRow(o, 'Speaker notes sidecar')),
        !(v.outputs || []).length ? h('div', { class: 'dimtext' }, 'Nothing yet.') : null)] : null,
    h('div', { class: 'row', style: 'margin-top:22px;justify-content:flex-end' }, h('button', { class: 'danger small', onclick: () => confirmDialog('Remove deck', `Remove "${deck.name}" and its ${d.versions.length} version(s) from Wyvern? The files already on storage are left where they are.`, 'Remove', async () => { await api('DELETE', '/api/t/decks/' + did); closeDrawer(); }) }, 'Remove deck')));
  $('drawer').hidden = false;
}

// ------------------------------------------------------------------ presentation: checks and options
PAGES.deckchecks = async () => {
  const sh = S.show, [checks, o] = await Promise.all([get('/api/deckchecks'), get(`/api/shows/${sh.id}/deckoptions`)]);
  const cfg = JSON.parse(JSON.stringify(sh.deck_checks || {})), opts = { ...(sh.deck_options || {}) };
  const save = guard(async () => { await api('PUT', '/api/t/shows/' + sh.id, { deck_checks: cfg }); toast('Saved. Applies to inspections from now on.'); });
  const saveOpt = guard(async () => { await api('PUT', '/api/t/shows/' + sh.id, { deck_options: opts }); toast('Saved'); });
  const tick = (key, text) => { const c = h('input', { type: 'checkbox', checked: !!o.values[key], onchange: () => { opts[key] = c.checked; saveOpt(); } }); return h('div', { class: 'row', style: 'margin:5px 0' }, c, text); };
  const numb = (key, text) => { const c = h('input', { type: 'number', step: 'any', value: o.values[key], style: 'width:90px', onchange: () => { opts[key] = Number(c.value); saveOpt(); } }); return h('div', { class: 'row', style: 'margin:5px 0' }, c, h('span', { class: 'dimtext' }, text)); };
  const conv = h('input', { class: 'mono grow', value: o.values.converter_cmd, onchange: () => { opts.converter_cmd = conv.value; saveOpt().then(render); } });
  const dt = h('input', { class: 'mono grow', value: o.deck_template }), lt = h('input', { class: 'mono grow', value: o.delivery_template });
  const saveTpl = guard(async () => { await api('PUT', '/api/t/shows/' + sh.id, { deck_template: dt.value, delivery_template: lt.value }); toast('Saved. Applies to decks filed and delivered from now on.'); });
  const groups = [...new Set(checks.map((c) => c.group))];
  return [
    head('Deck checks', 'What inspection looks for in each deck, and what Wyvern does to a deck by itself. A high-confidence finding marks the deck as having issues; anything else marks it "to check".',
      h('button', { onclick: guard(async () => { const d = await get(`/api/shows/${sh.id}/decks`); const r = await api('POST', '/api/decks/action', { ids: d.decks.map((x) => x.id), action: 'inspect' }); toast(r.queued + ' inspections queued'); }) }, 'Inspect every deck again')),
    h('h2', {}, 'When a deck arrives'),
    h('div', { class: 'card' }, tick('auto_inspect', 'Inspect it'), tick('auto_web', 'Download any online video its slides play'), tick('auto_optimise', 'Make an optimised copy if its media is heavy or may not play'), tick('auto_pdf', 'Make a PDF and a speaker-notes sidecar'),
      !o.tools['yt-dlp'] ? h('div', { class: 'note' }, 'yt-dlp is not installed, so online video (YouTube, Vimeo…) cannot be downloaded: only direct links to video files can. Install it with: brew install yt-dlp') : null),
    h('h2', {}, 'Optimised copies'),
    h('div', { class: 'card' }, h('p', { class: 'dimtext', style: 'margin-top:0' }, 'The original is never changed. The optimised copy has video that is not H.264/AAC MP4 re-encoded so PowerPoint plays it on Windows and Mac, and video and pictures above these limits reduced.'),
      numb('video_max_height', 'Tallest video, pixels'), numb('video_max_mbps', 'Highest video bit rate, Mb/s'), numb('video_crf', 'Video quality (x264 CRF: lower is better, 18–23 is usual)'), numb('image_max_px', 'Longest side of a picture, pixels')),
    h('h2', {}, 'PDF conversion'),
    h('div', { class: 'card' }, h('div', { class: 'row' }, 'Converter command', conv),
      h('div', { class: 'sub', style: 'margin-top:8px' }, '{in} is the deck, {outdir} the folder to write into, {out} the PDF. Speaker notes are always written, as a .notes.json sidecar Presentation Commander reads.'),
      o.converter.engine === 'command' ? h('div', { class: 'note info' }, 'The converter command is available.') : o.converter.engine === 'soffice' ? h('div', { class: 'note info' }, 'The converter command was not found; LibreOffice will be used instead.')
        : h('div', { class: 'note' }, 'No PDF converter was found on this computer. Install presentation-converter (and put it on the PATH, or give its full path above) or LibreOffice. Notes sidecars are still written.')),
    h('h2', {}, 'Delivery'),
    h('div', { class: 'card' }, tick('deliver_optimised', 'Deliver the optimised copy when there is one (otherwise the original)'), tick('deliver_web', 'Deliver downloaded web video beside the deck, in a "web" folder'),
      tick('deliver_fonts', 'Deliver the fonts the deck needs from the font library, in a "_Fonts" folder'), tick('deliver_pdf', 'Deliver the PDF and notes sidecar too')),
    h('h2', {}, 'Folders'),
    h('div', { class: 'card' }, h('div', { class: 'form' }, h('label', {}, 'On storage'), dt, h('div', { class: 'help' }, 'Inside the show folder; each deck gets a folder here with one folder per version.'),
      h('label', {}, 'On show machines'), lt, h('div', { class: 'help' }, 'Inside each space\'s delivery folder. Tokens as in the storage scheme: {daynum} {date} {space} {start} {speakers} {title} {session_id}.')),
      h('div', { class: 'row', style: 'margin-top:12px;justify-content:flex-end' }, h('button', { onclick: saveTpl }, 'Save'))),
    groups.map((g) => [h('h2', {}, g), h('table', {}, h('tbody', {}, checks.filter((c) => c.group === g).map((c) => {
      const cur = (cfg[c.id] = cfg[c.id] || {});
      const on = h('input', { type: 'checkbox', checked: cur.enabled == null ? c.on : cur.enabled, onchange: () => { cur.enabled = on.checked; save(); } });
      return h('tr', {}, h('td', { style: 'width:30px' }, on), h('td', { style: 'width:44%' }, h('b', {}, c.name), h('div', { class: 'sub' }, c.help)),
        h('td', {}, c.params.map((p) => { const inp = h('input', { type: 'number', step: 'any', value: cur[p.key] == null ? p.default : cur[p.key], style: 'width:90px', onchange: () => { cur[p.key] = inp.value === '' ? p.default : Number(inp.value); save(); } }); return h('div', { class: 'row', style: 'margin-bottom:4px' }, inp, h('span', { class: 'dimtext' }, p.label + ` (default ${p.default})`)); })));
    })))]),
  ];
};

// ------------------------------------------------------------------ presentation: fonts
PAGES.fonts = async () => {
  const id = S.show.id, r = await get(`/api/shows/${id}/fonts`);
  const add = (body, msg) => guard(async () => { const x = await api('POST', `/api/shows/${id}/fonts/add`, body); toast(msg || x.added + ' font face(s) added'); render(); })();
  const upload = guard(async (files) => {
    for (const f of files) {
      const res = await fetch(`/api/shows/${id}/fonts/upload?` + new URLSearchParams({ name: f.name }), { method: 'POST', body: f });
      const j = await res.json().catch(() => ({}));
      toast(res.ok ? `${f.name} added` : `${f.name}: ${j.error || res.statusText}`, !res.ok);
    }
    render();
  });
  const need = r.fonts.filter((f) => f.state === 'missing' || f.state === 'here');
  return [
    head('Fonts', 'Every font the show\'s current decks use, and whether it will be there on a show machine. A font is covered when it is embedded in the deck, ships with Office, or is in this show\'s font library, which is delivered to the show machines with the decks.',
      h('button', { onclick: guard(async () => { await get(`/api/shows/${id}/fonts?rescan=1`); toast('Fonts on this computer read again'); render(); }) }, 'Read this computer\'s fonts again'),
      h('button', { onclick: () => pickFolder('', (p) => add({ path: p })) }, 'Add a folder of fonts…'), filePicker('Add font files…', 'primary', upload, '.ttf,.otf,.ttc,.otc')),
    need.length ? h('div', { class: 'note' + (need.some((f) => f.state === 'missing' && !f.indirect) ? ' bad' : '') }, `${need.filter((f) => f.state === 'missing').length} font(s) are missing and ${need.filter((f) => f.state === 'here').length} are only on this computer.`,
      need.some((f) => f.state === 'here') ? [' ', h('button', { class: 'small', onclick: guard(async () => { for (const f of need.filter((x) => x.state === 'here')) await api('POST', `/api/shows/${id}/fonts/add`, { family: f.name }).catch(() => {}); toast('Added to the font library'); render(); }) }, 'Add all that are on this computer')] : null) : null,
    r.fonts.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Font', 'Used by', 'On a show machine', ''].map((t) => h('th', {}, t)))),
      h('tbody', {}, r.fonts.map((f) => { const st = FONT_STATE[f.state] || [f.state, '']; return h('tr', { class: f.state === 'office' || f.state === 'embedded' ? 'dim' : '' },
        h('td', {}, h('b', {}, f.name), f.indirect ? h('div', { class: 'sub' }, 'named by templates only') : null),
        h('td', {}, f.decks.length + ' deck(s)', h('div', { class: 'sub' }, f.decks.slice(0, 4).map((d) => d.deck + ((d.slides || []).length ? ' (slide ' + d.slides.slice(0, 6).join(', ') + (d.slides.length > 6 ? '…' : '') + ')' : '')).join(' · ') + (f.decks.length > 4 ? ' …' : ''))),
        h('td', {}, badge(st[0], st[1]), f.installed_here && f.state !== 'here' ? h('span', { class: 'sub' }, ' also on this computer') : null),
        h('td', {}, f.state === 'here' ? h('button', { class: 'small', onclick: () => add({ family: f.name }, f.name + ' added to the font library') }, 'Add to library') : f.state === 'missing' ? h('span', { class: 'sub' }, 'get the font files and add them') : null)); })))
      : h('div', { class: 'card' }, 'No fonts yet: they are listed once decks have been inspected.'),
    h('h2', {}, `Font library (${r.library.length} file(s))`),
    r.library.length ? h('table', {}, h('tbody', {}, r.library.map((l) => h('tr', {}, h('td', { class: 'mono' }, l.file_name), h('td', {}, ((f) => f.slice(0, 4).join(', ') + (f.length > 4 ? ` and ${f.length - 4} more faces` : ''))([...new Set(l.families)])),
      h('td', {}, h('button', { class: 'small danger', onclick: guard(async () => { await api('POST', `/api/shows/${id}/fonts/remove`, { file_name: l.file_name }); render(); }) }, 'Remove'))))))
      : h('div', { class: 'card' }, 'Empty. Add the fonts the decks need, and they are copied to a "_Fonts" folder on each show machine with the decks, ready to install.'),
    h('p', { class: 'dimtext' }, `${r.installed_count} font families are installed on this computer. Fonts are copied to show machines, not installed there: install them from the _Fonts folder before the show.`),
  ];
};

// ------------------------------------------------------------------ presentation: delivery
PAGES.delivery = async () => {
  const id = S.show.id;
  const [dl, data, locs] = await Promise.all([get(`/api/shows/${id}/delivery`), get(`/api/shows/${id}/decks`), get('/api/t/storage_locations')]);
  const ready = data.decks.filter((d) => d.session_id && d.approved_version_id && d.needs_delivery && !d.ahead);
  return [
    head('Delivery', 'Put each space\'s decks on its show machine, in running order, with the fonts and downloaded video they need. A space\'s target is any storage location: a shared folder on the show machine, a stick, or an rclone remote. Wyvern stops there: PowerPoint, Keynote or Presentation Commander does the presenting.',
      h('button', { onclick: guard(async () => { const r = await api('POST', `/api/shows/${id}/delivery/collect`); toast(r.collected ? r.collected + ' deck(s) had been changed on a show machine and came back as new versions' : 'Nothing on the show machines has changed'); render(); }) }, 'Collect changes made on show machines'),
      h('button', { class: 'primary', disabled: !ready.length, onclick: () => deckAct(ready.map((d) => d.id), 'deliver') }, `Deliver ${ready.length} approved`)),
    !locs.length ? h('div', { class: 'note' }, 'There are no storage locations yet. Add one for each show machine under ', h('a', { href: `#/s/${id}/storage` }, 'Storage'), '.') : null,
    dl.spaces.map((sp) => {
      const loc = fieldInput({ type: 'select', options: [[null, 'No target'], ...locs.map((l) => [l.id, `${l.name} (${l.path})`])] }, sp.delivery_location_id);
      const sub = h('input', { class: 'mono', value: sp.delivery_path || '', placeholder: 'subfolder (optional)', style: 'width:220px' });
      const asp = h('input', { value: sp.aspect || '', placeholder: '16:9', style: 'width:80px' });
      const save = guard(async () => { await api('PUT', '/api/t/spaces/' + sp.id, { delivery_location_id: loc.value === '' ? null : Number(loc.value), delivery_path: sub.value, aspect: asp.value }); toast('Saved'); render(); });
      const mine = data.decks.filter((d) => d.place_id === sp.id && d.session_id);
      return [h('h2', {}, sp.name, ' ', sp.location ? (sp.available ? badge('reachable', 'good') : badge('not reachable', 'bad')) : badge('no target', 'warn')),
        h('div', { class: 'card' }, h('div', { class: 'row' }, 'Deliver to', loc, sub, 'screen', asp, h('button', { onclick: save }, 'Save')),
          sp.location ? h('div', { class: 'sub mono', style: 'margin-top:8px' }, [sp.location.path, sp.delivery_path, S.show.delivery_template].filter(Boolean).join('/')) : null),
        mine.length ? h('table', {}, h('thead', {}, h('tr', {}, ['When', 'Session', 'Deck', 'Checks', 'On the show machine', ''].map((t) => h('th', {}, t)))),
          h('tbody', {}, mine.map((d) => { const c = d.current || {}; return h('tr', { class: 'click', onclick: () => { location.hash = `#/s/${id}/decks`; setTimeout(() => openDeck(d.id), 300); } },
            h('td', { class: 'mono' }, (d.date || '') + ' ' + (d.start_time || '')), h('td', {}, d.session_title, h('div', { class: 'sub' }, d.speakers)),
            h('td', {}, d.name, h('div', { class: 'sub mono' }, c.file_name ? `${c.file_name} · v${c.version}` : '')), h('td', {}, verdictBadge({ verdict: c.verdict, kind: 'deck' })),
            h('td', {}, deckStatus(d), d.delivered_at ? h('div', { class: 'sub' }, d.delivered_at.replace('T', ' ')) : null),
            h('td', {}, h('button', { class: 'small', disabled: !sp.location, onclick: (e) => { e.stopPropagation(); deliverOne(d, render); } }, d.ahead ? 'Replace…' : d.approved_version_id ? 'Deliver' : 'Deliver unapproved'))); })))
          : h('div', { class: 'dimtext', style: 'margin-top:8px' }, 'No decks matched to sessions in this space yet.')];
    }),
    !dl.spaces.length ? h('div', { class: 'card' }, 'No spaces yet.') : null,
  ];
};

// ------------------------------------------------------------------ live updates
let lastBusy = false, lastDone = null;
async function poll() {
  try {
    if (S.show && $('modal').hidden) {
      const r = route(), j = await get(`/api/shows/${S.show.id}/jobs`);
      // A small deck is inspected or delivered between two looks, so also notice what has just finished.
      const done = S.show.id + ':' + j.recent.slice(0, 6).map((x) => x.id + x.status).join(',');
      const busy = j.active.length > 0, changed = busy || lastBusy || (lastDone !== null && done !== lastDone);
      S.jobs = j; lastBusy = busy; lastDone = done; sidebar();
      const typing = document.activeElement && ['INPUT', 'SELECT', 'TEXTAREA'].includes(document.activeElement.tagName);
      if (changed && !typing && LIVE_PAGES.includes(r.page)) {
        await render();
        if (S.deck.open && r.page === 'decks') openDeck(S.deck.open);
        if (S.rec.open && r.page !== 'decks') openAsset(S.rec.open);
      }
    }
  } catch { /* server away; try again */ }
  setTimeout(poll, 1500);
}

// Start once every script of the page has run: the later ones add pages of their own.
window.addEventListener('load', async () => {
  await render();
  poll();
});

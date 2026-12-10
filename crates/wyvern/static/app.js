'use strict';
// Wyvern UI. No framework: h() builds DOM, pages re-render from fetched state.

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

const S = { meta: null, shows: [], show: null, spaces: [], types: [], sessions: [], jobs: { active: [], recent: [], queued: 0 }, page: '', rec: { sel: new Set(), filter: 'all', space: '', type: '', offload: '', q: '', open: null } };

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
function closeDrawer() { $('drawer').hidden = true; S.rec.open = null; }

// ------------------------------------------------------------------ routing
const NAV = [
  ['Show', [['overview', 'Overview'], ['schedule', 'Spaces & schedule'], ['import', 'Import CSV'], ['storage', 'Storage']]],
  ['Recording', [['offload', 'Offload'], ['recordings', 'Recordings'], ['checks', 'Checks'], ['scheme', 'Storage scheme'], ['transcode', 'Transcode'], ['activity', 'Activity']]],
  ['Presentation', [['-', 'Not built yet']]],
  ['Signage', [['-', 'Not built yet']]],
];
function route() {
  const m = location.hash.match(/^#\/s\/(\d+)\/(\w+)/);
  return m ? { show: Number(m[1]), page: m[2] } : { show: null, page: location.hash === '#/storage' ? 'gstorage' : 'shows' };
}
async function loadShow(id) {
  const [spaces, types, sessions] = await Promise.all([get('/api/t/spaces?show_id=' + id), get('/api/t/recording_types?show_id=' + id), get('/api/t/sessions?show_id=' + id)]);
  Object.assign(S, { spaces, types, sessions });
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
  const [sum, st] = await Promise.all([get(`/api/shows/${S.show.id}/summary`), get(`/api/shows/${S.show.id}/storage`)]);
  const c = sum.counts, sh = S.show;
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
  { key: 'notes', label: 'Notes', type: 'textarea' },
];
const editSession = (s) => formDialog(s.id ? 'Edit session' : 'New session', sessionFields(), s, (v) => s.id ? api('PUT', '/api/t/sessions/' + s.id, v) : api('POST', '/api/t/sessions', { ...v, show_id: S.show.id }),
  s.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/sessions/' + s.id); closeModal(); render(); }) }, 'Delete') : null);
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
          h('td', {}, s.title, s.track ? h('div', { class: 'sub' }, s.track) : null), h('td', {}, s.speakers), h('td', {}, s.requirements),
          h('td', {}, s.record ? null : badge('not recorded'))))))]),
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
const KINDS = [['local', 'Local storage'], ['das', 'DAS (direct-attached)'], ['nas', 'NAS (mounted share)'], ['cloud', 'Cloud service (via rclone)'], ['rclone', 'rclone endpoint']];
const isRemote = (k) => k === 'cloud' || k === 'rclone';
async function storagePage(show) {
  const [locs, stds, cascades, st] = await Promise.all([get('/api/t/storage_locations'), get('/api/t/storage_standards'), get('/api/t/cascades'), show ? get(`/api/shows/${show.id}/storage`) : null]);
  const locName = (id) => (locs.find((l) => l.id === id) || {}).name || 'missing location';
  const editLoc = (l) => {
    const f = formDialog(l.id ? 'Edit storage location' : 'New storage location', [
      { key: 'name', label: 'Name', help: 'e.g. "RAID A", "Office NAS", "B2 archive".' },
      { key: 'kind', label: 'Kind', type: 'select', options: KINDS },
      { key: 'path', label: 'Path or remote', help: 'A folder for local, DAS and NAS storage. For cloud and rclone, a remote and path as rclone writes it: remote:bucket/folder.' + (S.meta.remotes.length ? ' Remotes configured here: ' + S.meta.remotes.join(' ') : S.meta.tools.rclone ? ' No rclone remotes are configured on this machine yet.' : ' rclone is not installed.') },
      { key: 'enabled', label: 'In use', type: 'check' },
      { key: 'notes', label: 'Notes', type: 'textarea' },
    ], l, (v) => l.id ? api('PUT', '/api/t/storage_locations/' + l.id, v) : api('POST', '/api/t/storage_locations', v),
      [l.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/storage_locations/' + l.id); closeModal(); render(); }) }, 'Delete') : null,
        h('button', { onclick: () => { const cur = f.read(); if (isRemote(cur.kind)) return toast('Type the rclone remote and path for this kind.'); pickFolder(cur.path, (p) => editLoc({ ...l, ...cur, path: p })); } }, 'Browse…')]);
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
      const loc = h('select', { class: 'grow', onchange: () => (st.location_id = Number(loc.value)) }, locs.map((l) => h('option', { value: l.id }, `${l.name} (${l.kind})`)));
      loc.value = st.location_id;
      const src = h('select', { onchange: () => (st.source = src.value), disabled: n === 0 }, h('option', { value: 'previous' }, 'copy from the step before'), h('option', { value: 'media' }, 'copy from the recording media'));
      src.value = n === 0 ? 'media' : st.source || 'previous';
      return h('div', { class: 'step' }, h('b', {}, n + 1 + '.'), n === 0 ? 'Write to' : 'then', loc, src,
        h('button', { class: 'small', disabled: n === 0, onclick: () => { steps.splice(n - 1, 0, steps.splice(n, 1)[0]); draw(); } }, '↑'),
        h('button', { class: 'small danger', onclick: () => { steps.splice(n, 1); draw(); } }, '✕'));
    }), h('button', { disabled: !locs.length, onclick: () => { steps.push({ location_id: locs[0].id, source: 'previous' }); draw(); } }, 'Add step'),
      !locs.length ? h('div', { class: 'dimtext' }, 'Create a storage location first.') : null);
    draw();
    modal(c.id ? 'Edit cascade' : 'New cascade', h('div', {}, h('div', { class: 'form' }, h('label', {}, 'Name'), name), h('h2', {}, 'Steps'), box,
      h('p', { class: 'dimtext' }, 'Each step makes one copy. "From the step before" reads the copy just made (fast disk to disk, and frees the card reader sooner); "from the recording media" reads the card again, which is independent of the first copy.')),
      [c.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/cascades/' + c.id); closeModal(); render(); }) }, 'Delete') : null,
        h('button', { onclick: closeModal }, 'Cancel'),
        h('button', { class: 'primary', onclick: guard(async () => { const v = { name: name.value || 'Cascade', steps }; await (c.id ? api('PUT', '/api/t/cascades/' + c.id, v) : api('POST', '/api/t/cascades', v)); closeModal(); render(); }) }, 'Save')]);
  };
  const out = [head('Storage', 'Where recordings go, how many copies there must be, and in what order they are made. These are shared between shows; each show chooses a standard and a cascade.')];
  if (show) {
    const pick = (key, rows, blank) => { const s = h('select', { onchange: guard(async () => { await api('PUT', '/api/t/shows/' + show.id, { [key]: s.value === '' ? null : Number(s.value) }); render(); }) }, h('option', { value: '' }, blank), rows.map((r) => h('option', { value: r.id }, r.name))); s.value = show[key] == null ? '' : show[key]; return s; };
    out.push(h('h2', {}, 'This show'), h('div', { class: 'card' },
      h('div', { class: 'form' }, h('label', {}, 'Storage standard'), pick('standard_id', stds, 'Choose…'), h('label', {}, 'Storage cascade'), pick('cascade_id', cascades, 'Choose…')),
      st.warnings.map((w) => h('div', { class: 'note' }, w)),
      st.steps.length ? h('div', { style: 'margin-top:12px' }, st.steps.map((x, n) => h('div', { class: 'row', style: 'margin:4px 0' }, h('b', {}, n + 1 + '.'), x.location ? x.location.name : 'missing', h('span', { class: 'sub mono' }, x.location ? x.location.path + '/' + show.folder_name : ''), x.available ? badge('available', 'good') : badge('not available', 'bad')))) : null));
  }
  out.push(
    h('div', { class: 'row spread' }, h('h2', {}, 'Storage locations'), h('button', { onclick: () => editLoc({ kind: 'local', enabled: 1 }) }, 'Add location')),
    locs.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Name', 'Kind', 'Path or remote', ''].map((t) => h('th', {}, t)))), h('tbody', {}, locs.map((l) => h('tr', { class: 'click' + (l.enabled ? '' : ' dim'), onclick: () => editLoc(l) }, h('td', {}, l.name), h('td', {}, (KINDS.find((k) => k[0] === l.kind) || [0, l.kind])[1]), h('td', { class: 'mono' }, l.path), h('td', {}, l.enabled ? null : badge('disabled'))))))
      : h('div', { class: 'card' }, 'No storage locations yet. Add the drives, shares and remotes recordings should be written to.'),
    h('div', { class: 'row spread' }, h('h2', {}, 'Storage standards'), h('button', { onclick: () => editStd({ copies: 2, verify: 'checksum', algo: 'xxh64' }) }, 'Add standard')),
    h('table', {}, h('thead', {}, h('tr', {}, ['Name', 'Copies', 'Verification', 'Notes'].map((t) => h('th', {}, t)))), h('tbody', {}, stds.map((s) => h('tr', { class: 'click', onclick: () => editStd(s) }, h('td', {}, s.name), h('td', {}, s.copies), h('td', {}, s.verify === 'checksum' ? 'checksum (' + s.algo + ')' : s.verify), h('td', { class: 'dimtext' }, s.notes))))),
    h('div', { class: 'row spread' }, h('h2', {}, 'Storage cascades'), h('button', { onclick: () => editCascade({ steps: [] }) }, 'Add cascade')),
    cascades.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Name', 'Steps'].map((t) => h('th', {}, t)))), h('tbody', {}, cascades.map((c) => h('tr', { class: 'click', onclick: () => editCascade(c) }, h('td', {}, c.name), h('td', {}, (c.steps || []).map((s, n) => (n ? (s.source === 'media' ? ' + media → ' : ' → ') : 'media → ') + locName(s.location_id)).join(''))))))
      : h('div', { class: 'card' }, 'No cascades yet. A cascade says: write to X, then copy to Y.'));
  return out;
}
PAGES.storage = async () => storagePage(S.show);

// ------------------------------------------------------------------ offload
const off = { path: '', label: '', space_id: null, type_id: null, auto_copy: true };
PAGES.offload = async () => {
  const id = S.show.id;
  const [offloads, assets, st] = await Promise.all([get('/api/t/offloads?show_id=' + id), get(`/api/shows/${id}/assets`), get(`/api/shows/${id}/storage`)]);
  const path = h('input', { class: 'grow mono', value: off.path, placeholder: '/Volumes/CARD_A', oninput: () => (off.path = path.value) });
  const label = h('input', { value: off.label, placeholder: 'e.g. Room A PGM recorder, card 2', oninput: () => (off.label = label.value), style: 'width:100%' });
  const mk = (key, opts) => { const s = fieldInput({ type: 'select', options: opts }, off[key]); s.onchange = () => (off[key] = s.value === '' ? null : Number(s.value)); return s; };
  const auto = h('input', { type: 'checkbox', checked: off.auto_copy, onchange: () => (off.auto_copy = auto.checked) });
  const start = guard(async () => {
    if (!off.path) return toast('Choose the card or folder to offload.', true);
    await api('POST', `/api/shows/${id}/offloads`, { source_path: off.path, label: off.label, space_id: off.space_id, type_id: off.type_id, auto_copy: off.auto_copy });
    off.path = ''; off.label = ''; toast('Reading the source…'); render();
  });
  return [
    head('Offload', 'Bring footage and audio in from recording media. Wyvern reads every file\'s metadata, works out where it belongs, copies it through the storage cascade and verifies it. Nothing on the source is changed or deleted.'),
    st.warnings.map((w) => h('div', { class: 'note' }, w, ' ', h('a', { href: `#/s/${id}/storage` }, 'Storage'))),
    h('div', { class: 'card' },
      h('div', { class: 'row', style: 'margin-bottom:10px' }, S.meta.volumes.map((v) => h('button', { class: 'small', onclick: () => { off.path = v.path; if (!off.label) off.label = v.name; render(); } }, '⏏ ' + v.name))),
      h('div', { class: 'form' },
        h('label', {}, 'Source'), h('div', { class: 'row' }, path, h('button', { onclick: () => pickFolder(off.path || '/Volumes', (p) => { off.path = p; render(); }) }, 'Browse…')),
        h('label', {}, 'Label'), label, h('div', { class: 'help' }, 'Names the card or recorder. Also used to recognise the space and type, and as {source} in folder templates.'),
        h('label', {}, 'If the path does not say'), h('div', { class: 'row' }, 'space', mk('space_id', optSpaces('work it out')), 'type', mk('type_id', optTypes('work it out'))),
        h('label', {}, 'Copy straight away'), h('div', { class: 'row' }, auto, h('span', { class: 'dimtext' }, 'Untick to scan and sort only, and review before anything is copied.'))),
      h('div', { class: 'row', style: 'margin-top:14px;justify-content:flex-end' }, h('button', { class: 'primary', onclick: start }, 'Start'))),
    h('h2', {}, 'Offloads'),
    offloads.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Source', 'Files', 'Sorting', 'Copies', ''].map((t) => h('th', {}, t)))),
      h('tbody', {}, offloads.map((o) => {
        const mine = assets.filter((a) => a.offload_id === o.id), live = mine.filter((a) => a.status !== 'duplicate' && a.status !== 'excluded');
        const n = (f) => live.filter(f).length;
        const safe = n((a) => a.safe), waiting = n((a) => a.status === 'scanned'), failed = n((a) => a.status === 'failed'), uns = n((a) => a.sort_status === 'unsorted');
        const dups = mine.filter((a) => a.status === 'duplicate').length;
        return h('tr', {},
          h('td', {}, h('b', {}, o.label), h('div', { class: 'sub mono' }, o.source_path), h('div', { class: 'sub' }, o.created_at.replace('T', ' '))),
          h('td', {}, o.status === 'scanning' ? badge('reading…', 'info') : o.status === 'error' ? badge(o.note || 'error', 'bad') : live.length ? `${live.length} · ${bytes(live.reduce((t, a) => t + a.size, 0))}` : 'nothing new', dups ? h('div', { class: 'sub' }, dups + ' already brought in') : null),
          h('td', {}, uns ? badge(uns + ' unsorted', 'warn') : live.length ? badge('all sorted', 'good') : ''),
          h('td', {}, live.length && safe === live.length ? badge('all safe: source can be wiped', 'good') : [safe ? badge(safe + ' safe', 'good') : null, ' ', waiting ? badge(waiting + ' waiting') : null, ' ', failed ? badge(failed + ' failed', 'bad') : null]),
          h('td', {}, h('div', { class: 'row' }, h('button', { class: 'small', onclick: () => { S.rec.offload = String(o.id); S.rec.filter = 'all'; location.hash = `#/s/${id}/recordings`; } }, 'Review'),
            waiting + failed ? h('button', { class: 'small primary', onclick: guard(async () => { const r = await api('POST', `/api/offloads/${o.id}/start`); toast(r.queued + ' copies queued'); render(); }) }, failed && !waiting ? 'Retry failed' : 'Copy now') : null)));
      }))) : h('div', { class: 'card' }, 'Nothing offloaded yet.'),
  ];
};

// ------------------------------------------------------------------ recordings
const FILTERS = [['all', 'All'], ['unsorted', 'Unsorted'], ['nosession', 'No session'], ['waiting', 'Waiting to copy'], ['notsafe', 'Not safe yet'], ['failed', 'Failed copies'], ['misfiled', 'To refile'], ['issues', 'Issues'], ['check', 'To check'], ['unchecked', 'Not inspected'], ['dupes', 'Duplicates & excluded']];
const live = (a) => a.status !== 'duplicate' && a.status !== 'excluded';
const FILTER_FN = {
  all: live, unsorted: (a) => live(a) && a.sort_status === 'unsorted', nosession: (a) => live(a) && !a.session_id && a.kind !== 'other',
  waiting: (a) => a.status === 'scanned', notsafe: (a) => live(a) && !a.safe, failed: (a) => a.status === 'failed', misfiled: (a) => live(a) && a.misfiled > 0,
  issues: (a) => live(a) && (a.verdict === 'ISSUES' || a.verdict === 'ERROR'), check: (a) => live(a) && a.verdict === 'CHECK',
  unchecked: (a) => live(a) && a.kind !== 'other' && !a.verdict, dupes: (a) => !live(a),
};
const verdictBadge = (a) => a.verdict ? badge({ ISSUES: 'issues', CHECK: 'check', CLEAN: 'clean', ERROR: 'unreadable' }[a.verdict], { ISSUES: 'bad', CHECK: 'warn', CLEAN: 'good', ERROR: 'bad' }[a.verdict]) : a.kind === 'other' ? '' : h('span', { class: 'dimtext' }, '—');
const copyBadge = (a, want) => a.status === 'duplicate' ? badge('duplicate') : a.status === 'excluded' ? badge('excluded') : a.status === 'failed' ? badge('failed', 'bad') : a.status === 'copying' ? badge('copying…', 'info')
  : a.safe ? badge(`safe ${a.copies}/${want}`, 'good') : a.copies ? badge(`${a.copies}/${want} copies`, 'warn') : badge('on source only', 'warn');
const sessionLabel = (s) => `${s.date || ''} ${s.start_time || ''} ${spaceName(s.space_id)}: ${s.title}`.trim();
PAGES.recordings = async () => {
  const id = S.show.id, R = S.rec;
  const [assets, sum, presets, offloads] = await Promise.all([get(`/api/shows/${id}/assets`), get(`/api/shows/${id}/summary`), get('/api/t/transcode_presets?show_id=' + id), get('/api/t/offloads?show_id=' + id)]);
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
    h('span', { class: 'grow' }),
    h('button', { onclick: () => act('copy') }, 'Offload'), h('button', { onclick: () => act('inspect') }, 'Inspect'),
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
      h('td', {}, a.file_name, h('div', { class: 'sub mono' }, a.dest_rel || ''), a.misfiled ? badge('filed elsewhere: refile', 'warn') : null),
      h('td', { class: 'mono' }, a.rec_start ? a.rec_start.slice(0, 10) : '', h('div', { class: 'sub' }, a.rec_start ? a.rec_start.slice(11, 16) + '–' + (a.rec_end || '').slice(11, 16) + ' · ' + dur(a.duration) : bytes(a.size))),
      h('td', {}, a.kind === 'video' ? `${a.width}×${a.height} ${a.fps || ''}` : a.kind === 'audio' ? `${a.channels || '?'} ch audio` : 'file', h('div', { class: 'sub' }, [a.vcodec, a.acodec].filter(Boolean).join(' / '))),
      h('td', {}, spaceName(a.space_id) || badge('?', 'warn')), h('td', {}, typeCode(a.type_id) || badge('?', 'warn')),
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
const DESCRIBE = (e) => {
  const d = e.detail || {}, out = [];
  if (d.bbox && d.area < 1) out.push(`${Math.round(d.area * 100)}% of frame, x ${Math.round(d.bbox[0] * 100)}–${Math.round(d.bbox[2] * 100)}% y ${Math.round(d.bbox[1] * 100)}–${Math.round(d.bbox[3] * 100)}%`);
  if (d.count > 1) out.push(d.count + ' flashes');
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
  const [d, checks] = await Promise.all([get('/api/assets/' + aid), get('/api/checks')]);
  if (S.rec.open !== aid) return;
  const a = d.asset, name = Object.fromEntries(checks.map((c) => [c.id, c.name]));
  const one = (body, msg) => guard(async () => { const r = await api('POST', '/api/assets/update', { ids: [aid], ...body }); toast((msg || 'Updated') + (r.refiling ? '; moving it on storage' : '')); await render(); openAsset(aid); })();
  const act = (action, extra) => guard(async () => { await api('POST', '/api/assets/action', { ids: [aid], action, ...extra }); toast('Queued'); render(); })();
  const pick = (key, opts) => { const s = fieldInput({ type: 'select', options: opts }, a[key]); s.onchange = () => one({ [key]: s.value === '' ? null : Number(s.value) }); return s; };
  const sess = S.sessions.filter((s) => !a.space_id || s.space_id === a.space_id).map((s) => [s.id, sessionLabel(s)]);
  const sm = a.inspect_summary || {};
  const streams = ((a.probe || {}).streams || []).map((s) => [s.type, s.codec, s.profile, s.width && `${s.width}×${s.height}`, s.pix_fmt, s.avg_frame_rate && s.type === 'video' && s.avg_frame_rate + ' fps', s.sample_rate && s.sample_rate + ' Hz', s.channels && s.channels + ' ch', s.channel_layout].filter(Boolean).join(' · '));
  fill($('drawer'), 
    h('div', { class: 'row spread' }, h('h1', { style: 'word-break:break-all' }, a.file_name), h('button', { onclick: closeDrawer }, 'Close')),
    h('div', { class: 'sub mono', style: 'word-break:break-all' }, a.source_path),
    a.error ? h('div', { class: 'note bad' }, a.error) : null,
    h('h2', {}, 'Sorting'),
    h('div', { class: 'form' }, h('label', {}, 'Space'), pick('space_id', optSpaces('Unknown')), h('label', {}, 'Type'), pick('type_id', optTypes('Unknown')), h('label', {}, 'Session'), pick('session_id', [[null, 'None'], ...sess]),
      h('label', {}, 'How'), h('div', { class: 'row' }, badge(a.sort_status, a.sort_status === 'unsorted' ? 'warn' : a.sort_status === 'manual' ? 'info' : ''), h('span', { class: 'dimtext' }, a.sort_note), a.sort_status === 'manual' ? h('button', { class: 'small', onclick: () => one({ auto: true }, 'Sorted automatically') }, 'Back to automatic') : null),
      h('label', {}, 'Filed as'), h('div', { class: 'mono', style: 'word-break:break-all' }, a.dest_rel)),
    h('h2', {}, 'Metadata'),
    h('div', { class: 'kv' }, ...[['Recorded', a.rec_start ? a.rec_start.replace('T', ' ') + ' → ' + (a.rec_end || '').slice(11) : 'unknown'], ['Length', dur(a.duration)], ['Size', bytes(a.size)], ['Start timecode', a.timecode || 'none'],
      ['Container', (a.probe || {}).format || a.kind], ...streams.map((s, n) => ['Stream ' + n, s]), ['Checksum', a.hash ? a.hash_algo + ' ' + a.hash : 'not yet taken']].flatMap(([k, v]) => [h('span', {}, k), h('span', {}, v)])),
    h('div', { class: 'row spread' }, h('h2', {}, 'Copies'), h('button', { class: 'small', onclick: () => act('copy') }, d.copies.length ? 'Run cascade again' : 'Offload now')),
    d.copies.length ? h('div', { class: 'pathlist' }, d.copies.map((c) => h('div', {}, badge(c.status + (c.method && c.method !== 'none' ? ' · ' + c.method : ''), c.status === 'verified' ? 'good' : c.status === 'failed' ? 'bad' : 'warn'), ' ', h('b', {}, c.location || ''), h('div', { class: 'sub mono' }, c.path), c.error ? h('div', { class: 'note bad' }, c.error) : null)))
      : h('div', { class: 'dimtext' }, a.status === 'duplicate' ? 'A duplicate of a recording already in the show; not copied.' : 'Still only on the source.'),
    h('div', { class: 'row spread' }, h('h2', {}, 'Inspection'), h('div', { class: 'row' }, verdictBadge(a), a.kind !== 'other' ? h('button', { class: 'small', onclick: () => act('inspect') }, a.verdict ? 'Inspect again' : 'Inspect') : null)),
    sm.error ? h('div', { class: 'note bad' }, sm.error) : null,
    (sm.notes || []).map((n) => h('div', { class: 'note info' }, n)),
    a.inspected_at ? h('div', { class: 'sub' }, `Inspected ${a.inspected_at.replace('T', ' ')} in ${sm.seconds}s` + (sm.frames ? `, ${sm.frames} frames` : '') + (sm.lufs != null ? `, ${sm.lufs} LUFS` : '')) : null,
    d.events.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Check', 'At', 'Length', 'Confidence', 'Detail'].map((t) => h('th', {}, t)))),
      h('tbody', {}, d.events.map((e) => { const fl = (e.detail || {}).file_level; return [h('tr', {}, h('td', {}, name[e.check_id] || e.check_id), h('td', { class: 'mono' }, fl ? 'whole file' : tsec(e.start)), h('td', { class: 'mono' }, fl ? '' : (e.end - e.start).toFixed(2) + ' s'),
        h('td', {}, badge(e.confidence, e.confidence === 'high' ? 'bad' : e.confidence === 'medium' ? 'warn' : '')), h('td', {}, DESCRIBE(e))),
        e.snapshot ? h('tr', {}, h('td', { colSpan: 5 }, h('img', { class: 'snap', src: '/api/snapshot/' + e.snapshot, title: 'before | during | after' }))) : null]; })))
      : a.verdict === 'CLEAN' ? h('div', { class: 'dimtext' }, 'Nothing found.') : null,
    d.transcodes.length ? [h('h2', {}, 'Transcodes'), h('div', { class: 'pathlist' }, d.transcodes.map((t) => h('div', {}, badge(t.status, t.status === 'done' ? 'good' : t.status === 'failed' ? 'bad' : 'info'), ' ', h('b', {}, t.preset || ''), h('div', { class: 'sub mono' }, t.out_path || t.error || ''))))] : null);
  $('drawer').hidden = false;
}

// ------------------------------------------------------------------ checks
PAGES.checks = async () => {
  const checks = await get('/api/checks'), sh = S.show, cfg = JSON.parse(JSON.stringify(sh.checks || {}));
  const save = guard(async () => { await api('PUT', '/api/t/shows/' + sh.id, { checks: cfg }); toast('Saved. Applies to inspections from now on.'); });
  const groups = [...new Set(checks.map((c) => c.group))];
  const auto = h('input', { type: 'checkbox', checked: !!sh.auto_inspect, onchange: guard(async () => { await api('PUT', '/api/t/shows/' + sh.id, { auto_inspect: auto.checked ? 1 : 0 }); toast('Saved'); }) });
  return [
    head('Checks', 'What inspection looks for in each recording. Every frame is examined, nothing is sampled. Low-confidence findings mark a recording "to check"; anything stronger marks it as having issues.',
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
    { key: 'name_template', label: 'File name', help: '{original} keeps the name from the recorder. Or e.g. {date}_{space}_{start}_{speakers}_{type}' },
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
  const id = S.show.id, [presets, assets] = await Promise.all([get('/api/t/transcode_presets?show_id=' + id), get(`/api/shows/${id}/assets`)]);
  const edit = (p) => {
    const chosen = new Set(p.type_ids || []);
    const types = h('div', { class: 'row' }, S.types.map((t) => { const c = h('input', { type: 'checkbox', checked: chosen.has(t.id), onchange: () => (c.checked ? chosen.add(t.id) : chosen.delete(t.id)) }); return h('label', { class: 'row', style: 'gap:4px' }, c, t.code); }));
    const f = formDialog(p.id ? 'Edit transcode preset' : 'New transcode preset', [
      { key: 'name', label: 'Name' },
      { key: 'args', label: 'ffmpeg options', type: 'textarea', help: 'Everything between the input and the output file.' },
      { key: 'ext', label: 'Extension', placeholder: 'mp4' },
      { key: 'folder_template', label: 'Folder', help: 'Inside the show folder, on the same storage as the first copy. {preset} is this preset\'s name.' },
      { key: 'name_template', label: 'File name', help: '{stem} is the recording\'s filed name without its extension.' },
      { key: 'auto', label: 'Run automatically', type: 'check', help: 'On each matching recording as soon as it has been offloaded.' },
      { key: 'enabled', label: 'Enabled', type: 'check' },
    ], p, (v) => { v.type_ids = [...chosen]; return p.id ? api('PUT', '/api/t/transcode_presets/' + p.id, v) : api('POST', '/api/t/transcode_presets', { ...v, show_id: id }); },
      p.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/transcode_presets/' + p.id); closeModal(); render(); }) }, 'Delete') : null);
    f.grid.append(h('label', {}, 'Recording types'), types, h('div', { class: 'help' }, 'None ticked means every type.'));
  };
  const runAll = (p) => guard(async () => {
    const ids = assets.filter((a) => live(a) && a.kind !== 'other' && a.copies && (!(p.type_ids || []).length || p.type_ids.includes(a.type_id))).map((a) => a.id);
    const r = await api('POST', '/api/assets/action', { ids, action: 'transcode', preset_id: p.id }); toast(r.queued + ' transcodes queued');
  })();
  return [
    head('Transcode', 'Presets that turn offloaded recordings into proxies, mezzanine files or audio. A preset can run by itself after each offload, or on demand from here or the Recordings page. Transcodes always read a copy on storage, never the card.',
      h('button', { onclick: () => edit({ enabled: 1, ext: 'mp4', args: '-c:v libx264 -crf 23 -c:a aac', folder_template: '02_TRANSCODES/{preset}/Day{daynum}_{date}/{space}', name_template: '{stem}', type_ids: [] }) }, 'Add preset')),
    h('table', {}, h('thead', {}, h('tr', {}, ['Preset', 'ffmpeg options', 'For', 'Runs', ''].map((t) => h('th', {}, t)))),
      h('tbody', {}, presets.map((p) => h('tr', { class: 'click' + (p.enabled ? '' : ' dim'), onclick: () => edit(p) }, h('td', {}, h('b', {}, p.name), h('div', { class: 'sub' }, '.' + p.ext)), h('td', { class: 'mono sub' }, p.args),
        h('td', {}, (p.type_ids || []).length ? p.type_ids.map(typeCode).join(', ') : 'every type'), h('td', {}, p.auto ? badge('automatically', 'info') : 'on demand'),
        h('td', {}, h('button', { class: 'small', disabled: !p.enabled, onclick: (e) => { e.stopPropagation(); runAll(p); } }, 'Run on all')))))),
  ];
};

// ------------------------------------------------------------------ activity
PAGES.activity = async () => {
  const id = S.show.id, j = await get(`/api/shows/${id}/jobs`);
  S.jobs = j;
  const KIND = { scan: 'Read source', copy: 'Offload', refile: 'Refile', inspect: 'Inspect', transcode: 'Transcode' };
  const row = (x) => h('tr', {}, h('td', {}, KIND[x.kind] || x.kind), h('td', {}, x.label, x.message && x.status !== 'running' ? h('div', { class: 'sub' }, x.message) : null),
    h('td', {}, x.status === 'running' ? [h('div', { class: 'bar' }, h('i', { style: `width:${Math.round(x.progress * 100)}%` })), h('div', { class: 'sub' }, Math.round(x.progress * 100) + '% ' + (x.message || ''))]
      : badge(x.status, x.status === 'done' ? 'good' : x.status === 'failed' ? 'bad' : '')),
    h('td', {}, x.status === 'queued' || x.status === 'running' ? h('button', { class: 'small', onclick: guard(async () => { await api('POST', `/api/jobs/${x.id}/cancel`); render(); }) }, 'Stop') : h('span', { class: 'sub' }, (x.finished_at || '').slice(11))));
  return [
    head('Activity', 'Work in progress and recently finished. Offloads run ahead of inspection and transcode, and the queue survives a restart.',
      h('button', { onclick: guard(async () => { await api('POST', `/api/shows/${id}/jobs/clear`); render(); }) }, 'Clear finished')),
    h('h2', {}, `Running and queued (${j.active.filter((x) => x.status === 'running').length} running, ${j.queued} queued)`),
    j.active.length ? h('table', {}, h('tbody', {}, j.active.slice(0, 60).map(row))) : h('div', { class: 'card' }, 'Nothing running.'),
    h('h2', {}, 'Recent'),
    j.recent.length ? h('table', {}, h('tbody', {}, j.recent.map(row))) : h('div', { class: 'dimtext' }, 'Nothing yet.'),
  ];
};

// ------------------------------------------------------------------ live updates
let lastBusy = false;
async function poll() {
  try {
    if (S.show && $('modal').hidden) {
      const r = route(), j = await get(`/api/shows/${S.show.id}/jobs`);
      const busy = j.active.length > 0, changed = busy || lastBusy;
      S.jobs = j; lastBusy = busy; sidebar();
      const typing = document.activeElement && ['INPUT', 'SELECT', 'TEXTAREA'].includes(document.activeElement.tagName);
      if (changed && !typing && ['activity', 'offload', 'recordings', 'overview'].includes(r.page)) await render();
    }
  } catch { /* server away; try again */ }
  setTimeout(poll, 1500);
}

(async () => {
  await render();
  poll();
})();

// Wyvern's panel for Premiere Pro.
//
// Asks Wyvern what a project of the show should hold and brings the open project up to
// it: each recording in a bin for its session and type, a marker wherever inspection
// found something, and each session's timeline, as its editor's folder last has it, in a
// bin with its version in the name. The project is read afresh each time, so only what
// is missing is brought in, only what is still in one of Wyvern's own bins is moved, and
// only what has not been marked is marked. Nothing an editor made is changed.

let ppro = null;
let lacking = '';
try {
  ppro = require('premierepro');
} catch (e) {
  lacking = `Premiere's scripting is not there: ${e.message || e}`;
}

const $ = (id) => document.getElementById(id);
const FIELDS = ['base', 'password', 'from', 'to'];
const CHECKS = ['auto', 'timelines'];
const TAG = (id) => `[wyvern ${id}]`;
const EVERY = 30000;

let busy = false;
// the show chosen, kept here: a list's own value is not to be relied on in a panel
let chosen = { id: '', name: '' };
let listed = [];
let timer = null;

// ------------------------------------------------------------------ settings

function load() {
  const st = JSON.parse(localStorage.getItem('wyvern') || '{}');
  $('base').value = st.base || 'http://127.0.0.1:47600';
  $('password').value = st.password || '';
  $('from').value = st.from || '';
  $('to').value = st.to || '';
  $('timelines').checked = st.timelines !== false;
  $('auto').checked = !!st.auto;
  if (st.show) {
    chosen = { id: st.show, name: st.showName || `Show ${st.show}` };
    listShows([{ id: st.show, name: chosen.name }]);
  }
}

function save() {
  const st = {};
  for (const f of FIELDS) st[f] = String($(f).value || "").trim();
  for (const c of CHECKS) st[c] = $(c).checked;
  st.show = chosen.id;
  st.showName = chosen.name;
  localStorage.setItem('wyvern', JSON.stringify(st));
  return st;
}

// ------------------------------------------------------------------ Wyvern

function base64(s) {
  // UTF-8 by hand: Premiere's panels have no TextEncoder
  const bytes = [];
  for (const ch of s) {
    const c = ch.codePointAt(0);
    if (c < 0x80) bytes.push(c);
    else if (c < 0x800) bytes.push(0xc0 | (c >> 6), 0x80 | (c & 63));
    else if (c < 0x10000) bytes.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
    else bytes.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
  }
  const abc = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  let out = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const n = (bytes[i] << 16) | ((bytes[i + 1] || 0) << 8) | (bytes[i + 2] || 0);
    out += abc[(n >> 18) & 63] + abc[(n >> 12) & 63] + (i + 1 < bytes.length ? abc[(n >> 6) & 63] : '=') + (i + 2 < bytes.length ? abc[n & 63] : '=');
  }
  return out;
}

async function ask(st, path, text) {
  const headers = {};
  if (st.password) headers.Authorization = 'Basic ' + base64('wyvern:' + st.password);
  let res;
  const url = st.base.replace(/\/+$/, '') + path;
  console.log(`Wyvern panel: asking ${url}`);
  try {
    res = await Promise.race([fetch(url, { headers }), new Promise((_, no) => setTimeout(() => no(new Error('no answer in 15 s')), 15000))]);
  } catch (e) {
    throw new Error(`Wyvern is not answering at ${st.base} (${e.message || e})`);
  }
  if (res.status === 401) throw new Error('Wyvern needs its password.');
  if (!res.ok) throw new Error(`Wyvern said ${res.status}: ${(await res.text()).slice(0, 200)}`);
  return text ? res.text() : res.json();
}

async function findShows() {
  state('Asking Wyvern for its shows…');
  try {
    const st = save();
    const shows = await ask(st, '/api/t/shows');
    const keep = shows.find((sh) => String(sh.id) === st.show) || shows[0];
    chosen = keep ? { id: String(keep.id), name: keep.name } : { id: '', name: '' };
    listShows(shows);
    save();
    state(`${shows.length} show${shows.length === 1 ? '' : 's'} in Wyvern.`);
  } catch (e) {
    state(e.message, true);
  }
}

function listShows(shows) {
  listed = shows.map((sh) => ({ id: String(sh.id), name: sh.name }));
  const sel = $('show');
  sel.innerHTML = '';
  listed.forEach((sh, n) => {
    const o = document.createElement('option');
    o.value = sh.id;
    o.textContent = sh.name;
    if (sh.id === chosen.id) o.selected = true;
    sel.appendChild(o);
  });
}

function pickShow(e) {
  const sel = $('show');
  const n = typeof sel.selectedIndex === 'number' && sel.selectedIndex >= 0 ? sel.selectedIndex : -1;
  const v = (e && e.target && e.target.value) || sel.value;
  const sh = listed.find((x) => x.id === String(v)) || listed[n];
  if (sh) chosen = sh;
  save();
}

// ------------------------------------------------------------------ the project

// Wyvern's path for a file, as this computer sees it.
function here(st, p) {
  if (st.from && st.to && p.startsWith(st.from)) return st.to + p.slice(st.from.length);
  return p;
}

// The file to bring a timeline in from. With Wyvern on another computer the files it
// names are where that computer sees them: Wyvern hands over a copy naming them as this
// one does, kept in the panel's own temporary folder.
async function timelineFile(st, t) {
  if (!(st.from && st.to)) return t.path;
  const q = `session=${encodeURIComponent(t.session)}&from=${encodeURIComponent(st.from)}&to=${encodeURIComponent(st.to)}`;
  const text = await ask(st, `/api/shows/${encodeURIComponent(st.show)}/premiere/timeline?${q}`, true);
  const folder = await require('uxp').storage.localFileSystem.getTemporaryFolder();
  const file = await folder.createFile(`${t.name.replace(/[\/:]/g, '-')}.xml`, { overwrite: true });
  await file.write(text);
  return file.nativePath;
}

// Paths compared as macOS may give them back (/tmp is /private/tmp).
function same(p) {
  return (p || '').normalize('NFC').replace(/^\/private\/(tmp|var)\//, '/$1/');
}

// Everything in the project: bins by their trail of names, clips by their file.
async function survey(project) {
  const root = await project.getRootItem();
  const bins = new Map(); // trail joined by '\u0000' -> { folder, item }
  const clips = new Map(); // path -> [{ clip, item, trail }]
  const others = [];
  bins.set('', { folder: root, item: ppro.ProjectItem.cast(root), trail: [] });
  async function walk(folder, trail) {
    const kids = await folder.getItems();
    for (const it of kids || []) {
      let path = '';
      let clip = null;
      try {
        clip = ppro.ClipProjectItem.cast(it);
        path = clip ? await clip.getMediaFilePath() : '';
      } catch (e) {
        clip = null;
      }
      if (clip && path) {
        const k = same(path);
        if (!clips.has(k)) clips.set(k, []);
        clips.get(k).push({ clip, item: it, trail });
        continue;
      }
      let sub = null;
      let items = null;
      try {
        sub = ppro.FolderItem.cast(it);
        items = sub ? await sub.getItems() : null;
      } catch (e) {
        items = null;
      }
      if (Array.isArray(items)) {
        const t = trail.concat(it.name);
        bins.set(t.join('\u0000'), { folder: sub, item: it, trail: t });
        await walk(sub, t);
      } else {
        others.push({ item: it, trail });
      }
    }
  }
  await walk(root, []);
  return { root, bins, clips, others };
}

function run(project, label, fill) {
  let ok = false;
  project.lockedAccess(() => {
    ok = project.executeTransaction((compound) => fill(compound), label);
  });
  return ok;
}

// The bin at a trail of names, made (with the bins above it) when it is not there.
async function binAt(project, view, trail) {
  for (let n = 1; n <= trail.length; n++) {
    const key = trail.slice(0, n).join('\u0000');
    if (view.bins.has(key)) continue;
    const parent = view.bins.get(trail.slice(0, n - 1).join('\u0000'));
    run(project, 'Wyvern: make a bin', (ca) => ca.addAction(parent.folder.createBinAction(trail[n - 1], false)));
    const kids = await parent.folder.getItems();
    const made = (kids || []).filter((k) => k.name === trail[n - 1]).pop();
    if (!made) throw new Error(`Premiere did not make the bin ${trail.join(' / ')}`);
    view.bins.set(key, { folder: ppro.FolderItem.cast(made), item: made, trail: trail.slice(0, n) });
  }
  return view.bins.get(trail.join('\u0000'));
}

function redIndex() {
  const c = ppro.Constants && ppro.Constants.MarkerColor;
  return c && typeof c.RED === 'number' ? c.RED : 1;
}

async function bringUpToDate() {
  if (busy) return;
  busy = true;
  const done = { brought: 0, moved: 0, marked: 0, timelines: 0, missing: [] };
  try {
    state('Asking Wyvern what the project should hold…');
    const st = save();
    if (!st.show) throw new Error('Choose the show (Find).');
    const want = await ask(st, `/api/shows/${encodeURIComponent(st.show)}/premiere`);
    state(`Reading the project: ${want.recordings.length} recordings to look for…`);
    const project = await ppro.Project.getActiveProject();
    if (!project) throw new Error('Open a project in Premiere first.');
    const top = [want.show];
    let view = await survey(project);

    // recordings Premiere does not have, into their bins
    const lacking = new Map();
    for (const r of want.recordings) {
      const p = here(st, r.path);
      if (view.clips.has(same(p))) continue;
      const trail = top.concat(r.session, r.type);
      const k = trail.join('\u0000');
      if (!lacking.has(k)) lacking.set(k, { trail, paths: [] });
      lacking.get(k).paths.push(p);
    }
    for (const { trail, paths } of lacking.values()) {
      const bin = await binAt(project, view, trail);
      const ok = await project.importFiles(paths, true, bin.item, false);
      if (ok === false) done.missing.push(...paths);
      else done.brought += paths.length;
    }
    if (lacking.size) view = await survey(project);

    // recordings filed again: moved, if they are still where Wyvern put them
    const moves = [];
    for (const r of want.recordings) {
      const trail = top.concat(r.session, r.type);
      for (const c of view.clips.get(same(here(st, r.path))) || []) {
        const at = c.trail.join('\u0000');
        if (c.trail[0] !== want.show || c.trail[1] === 'Timelines' || at === trail.join('\u0000')) continue;
        moves.push({ c, trail });
      }
    }
    for (const m of moves) {
      const to = await binAt(project, view, m.trail);
      const from = view.bins.get(m.c.trail.join('\u0000'));
      if (run(project, 'Wyvern: file a recording again', (ca) => ca.addAction(from.folder.createMoveItemAction(m.c.item, to.folder)))) done.moved++;
    }

    // what inspection found, marked once on each clip of the recording
    const red = redIndex();
    for (const r of want.recordings) {
      if (!r.findings.length) continue;
      for (const c of view.clips.get(same(here(st, r.path))) || []) {
        const markers = await ppro.Markers.getMarkers(c.clip);
        const has = markers.getMarkers().map((m) => m.getComments() || '');
        const add = r.findings.filter((f) => !has.some((h) => h.includes(TAG(f.id))));
        if (!add.length) continue;
        run(project, 'Wyvern: mark what was found', (ca) => {
          for (const f of add) {
            ca.addAction(markers.createAddMarkerAction(f.name, 'Comment', ppro.TickTime.createWithSeconds(f.at), ppro.TickTime.createWithSeconds(f.len), `${f.note} ${TAG(f.id)}`));
          }
        });
        done.marked += add.length;
        const after = (await ppro.Markers.getMarkers(c.clip)).getMarkers().filter((m) => add.some((f) => (m.getComments() || '').includes(TAG(f.id))));
        try {
          run(project, 'Wyvern: colour the markers', (ca) => after.forEach((m) => ca.addAction(m.createSetColorByIndexAction(red))));
        } catch (e) {
          log(`The markers stay their usual colour: ${e.message || e}`);
        }
      }
    }

    // each session's timeline, every version in a bin of its own
    if (st.timelines) {
      const tl = top.concat('Timelines');
      for (const t of want.timelines) {
        const key = tl.concat(t.name).join('\u0000');
        if (view.bins.has(key)) continue;
        const bin = await binAt(project, view, tl);
        const before = ((await bin.folder.getItems()) || []).map((k) => k.name);
        const ok = await project.importFiles([await timelineFile(st, t)], true, bin.item, false);
        if (ok === false) {
          done.missing.push(t.path);
          continue;
        }
        const now = (await bin.folder.getItems()) || [];
        const left = before.slice();
        const fresh = now.filter((k) => {
          const n = left.indexOf(k.name);
          if (n >= 0) {
            left.splice(n, 1);
            return false;
          }
          return true;
        });
        let folders = [];
        for (const k of fresh) {
          try {
            const f = ppro.FolderItem.cast(k);
            if (f && Array.isArray(await f.getItems())) folders.push(f);
          } catch (e) {}
        }
        if (fresh.length === 1 && folders.length === 1) {
          run(project, 'Wyvern: name the timeline', (ca) => ca.addAction(folders[0].createRenameBinAction(t.name)));
        } else {
          const mine = await binAt(project, view, tl.concat(t.name));
          run(project, 'Wyvern: gather the timeline', (ca) => fresh.forEach((k) => ca.addAction(bin.folder.createMoveItemAction(k, mine.folder))));
        }
        view.bins.set(key, true);
        done.timelines++;
      }
    }

    const said = [];
    if (done.brought) said.push(`${done.brought} recording${done.brought === 1 ? '' : 's'} brought in`);
    if (done.moved) said.push(`${done.moved} filed again`);
    if (done.marked) said.push(`${done.marked} marker${done.marked === 1 ? '' : 's'}`);
    if (done.timelines) said.push(`${done.timelines} timeline${done.timelines === 1 ? '' : 's'}`);
    if (said.length) log(said.join(', ') + '.');
    if (done.missing.length) log(`Premiere could not bring in:\n  ${done.missing.join('\n  ')}`, true);
    state(`Up to date with ${want.show} at ${new Date().toLocaleTimeString()}: ${want.recordings.length} recordings${want.unreadable ? `, ${want.unreadable} Wyvern cannot read now` : ''}, ${want.timelines.length} timelines.`);
  } catch (e) {
    state(e.message || String(e), true);
  } finally {
    busy = false;
  }
}

// ------------------------------------------------------------------ the panel

function state(text, bad) {
  console.log(`Wyvern panel: ${text}`);
  $('state').textContent = text;
  $('state').className = bad ? 'bad' : '';
  if (bad) log(text, true);
}

function log(text, bad) {
  const d = document.createElement('div');
  d.textContent = `${new Date().toLocaleTimeString()}  ${text}`;
  if (bad) d.className = 'bad';
  $('log').prepend(d);
}

function keepUp() {
  if (timer) clearInterval(timer);
  timer = $('auto').checked ? setInterval(bringUpToDate, EVERY) : null;
}

window.addEventListener('error', (e) => state(`The panel failed: ${e.message || e}`, true));
window.addEventListener('unhandledrejection', (e) => state(`The panel failed: ${(e.reason && e.reason.message) || e.reason}`, true));
load();
state(lacking || 'Ready. Find the show, then bring the project up to date.', !!lacking);
$('shows').addEventListener('click', findShows);
$('now').addEventListener('click', bringUpToDate);
$('auto').addEventListener('change', () => {
  save();
  keepUp();
  if ($('auto').checked) bringUpToDate();
});
for (const f of FIELDS) $(f).addEventListener('change', save);
$('show').addEventListener('change', pickShow);
$('timelines').addEventListener('change', save);
keepUp();

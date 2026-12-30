'use strict';
// Finishing: what is done to recordings once they are safe.
NAV.splice(2, 0, ['Finishing', [['finishing', 'Set-up'], ['graphics', 'Graphics'], ['bysound', 'Place by sound'], ['sound', 'Sound'], ['talks', 'Talks'], ['split', 'Split all-day'], ['outputs', 'Outputs'], ['handoff', 'Hand-off']]]);
LIVE_PAGES.push('bysound', 'sound', 'talks', 'split', 'outputs');
NAV[0][1].splice(1, 0, ['deliverables', 'Deliverables']);
LIVE_PAGES.push('deliverables', 'handoff');

const finishSave = (changes, msg) => guard(async () => { await api('PUT', `/api/shows/${S.show.id}/finish`, changes); toast(msg || 'Saved'); render(); })();

// A drawing of the programme frame with its boxes.
function frameDrawing(frame, boxes, width) {
  const [fw, fh] = frame, k = (width || 420) / fw;
  return h('div', { class: 'framedraw', style: `width:${Math.round(fw * k)}px;height:${Math.round(fh * k)}px` },
    boxes.map((b) => h('div', { class: 'fbox ' + (b.content || ''), style: `left:${b.x * k}px;top:${b.y * k}px;width:${b.w * k}px;height:${b.h * k}px` }, b.name || b.content)));
}

PAGES.finishing = async () => {
  const id = S.show.id, st = (await get(`/api/shows/${id}/finish`)).settings, wins = st.windows || [];
  const BOX = [{ key: 'name', label: 'Name' }, { key: 'content', label: 'Shows', type: 'select', options: [['camera', 'A camera'], ['slides', 'Slides']] },
    { key: 'x', label: 'Left', type: 'number' }, { key: 'y', label: 'Top', type: 'number' }, { key: 'w', label: 'Width', type: 'number' }, { key: 'h', label: 'Height', type: 'number', help: `In pixels of a ${st.frame[0]}×${st.frame[1]} frame.` }];
  const editBox = (w, k) => formDialog(k == null ? 'New box' : 'Box', BOX, w, (v) => api('PUT', `/api/shows/${id}/finish`, { windows: k == null ? [...wins, v] : wins.map((o, i) => (i === k ? v : o)) }),
    k == null ? null : h('button', { class: 'danger', onclick: guard(async () => { await api('PUT', `/api/shows/${id}/finish`, { windows: wins.filter((_o, i) => i !== k) }); closeModal(); render(); }) }, 'Remove'));
  const fromArt = () => formDialog('Boxes from artwork', [{ key: 'path', label: 'Artwork file', placeholder: '/path/to/overlay.png', help: 'A PNG made to sit over the programme, with see-through boxes where the camera and the slides show. The widest box is taken as the slides.' }], {},
    async (v) => { const b = await api('POST', `/api/shows/${id}/finish/boxes`, v); await api('PUT', `/api/shows/${id}/finish`, { frame: b.frame, windows: b.windows }); toast(b.windows.length + ' boxes found'); });
  const inset = h('input', { type: 'number', value: st.inset, style: 'width:80px', onchange: () => finishSave({ inset: Number(inset.value) || 0 }) });
  return [
    head('Finishing set-up', 'How this show\'s programme picture is put together, so that each part of it can be looked at and rebuilt on its own.'),
    h('div', { class: 'row spread' }, h('h2', {}, 'Boxes of the programme picture'), h('div', { class: 'row' }, h('button', { onclick: fromArt }, 'Take from artwork…'), h('button', { class: 'primary', onclick: () => editBox({ content: 'camera' }, null) }, 'Add a box'))),
    h('p', { class: 'dimtext' }, 'Where the camera and the slides sit inside the programme recording. With these set, inspection of a programme recording looks at each box by itself: a slide box that drops to black for a few frames, and a camera box that freezes while the slides carry on. Inspect the programme recordings again after changing them.'),
    wins.length ? h('div', { class: 'row', style: 'align-items:flex-start;gap:24px' },
      frameDrawing(st.frame, wins),
      h('table', { style: 'flex:1' }, h('thead', {}, h('tr', {}, ['Box', 'Shows', 'Left, top', 'Size'].map((t) => h('th', {}, t)))),
        h('tbody', {}, wins.map((w, k) => h('tr', { class: 'click', onclick: () => editBox(w, k) }, h('td', {}, h('b', {}, w.name || w.content)), h('td', {}, w.content === 'camera' ? 'a camera' : 'slides'), h('td', {}, `${w.x}, ${w.y}`), h('td', {}, `${w.w} × ${w.h}`))))))
      : h('div', { class: 'card dimtext' }, 'No boxes yet. Take them from the artwork that sits over the programme, or add them by hand.'),
    h('div', { class: 'card row' }, 'Look this many pixels inside each box, to stay clear of its border', inset),
  ];
};

// ------------------------------------------------------------------ placing recordings by their sound
const clockTime = (t) => (t || '').slice(11, 23);
PAGES.bysound = async () => {
  const id = S.show.id, r = await get(`/api/shows/${id}/finish/sync`), recs = r.recordings;
  const queue = (again) => guard(async () => { const q = await api('POST', `/api/shows/${id}/finish/sync`, { again }); toast(q.queued ? q.queued + ' queued' : 'Nothing left to place'); render(); })();
  const one = (aid) => guard(async () => { await api('POST', '/api/assets/action', { ids: [aid], action: 'sync' }); toast('Queued'); render(); })();
  const placed = recs.filter((a) => (a.sync || {}).confident).length, tried = recs.filter((a) => a.sync).length;
  const row = (a) => {
    const y = a.sync || {}, off = y.clock_error;
    return h('tr', { class: 'click', onclick: () => openAsset(a.id) },
      h('td', {}, h('b', {}, a.file_name), h('div', { class: 'sub' }, [spaceName(a.space_id), a.type, dur(a.duration)].filter(Boolean).join(' · '))),
      h('td', { class: 'mono' }, clockTime(y.clock_start) || (a.rec_start || '').slice(11), y.approx ? h('div', { class: 'sub' }, 'no clock: from the file date') : null),
      h('td', { class: 'mono' }, y.start ? clockTime(y.start) : '—'),
      h('td', { class: 'mono' }, off == null ? '' : (off > 0 ? '+' : '') + off.toFixed(2) + ' s', Math.abs(off) > 1800 ? h('div', { class: 'sub' }, 'an hour out') : null),
      h('td', {}, !a.sync ? h('span', { class: 'dimtext' }, 'not tried') : y.start == null ? badge('no match', 'warn') : badge(y.confident ? 'placed' : 'unsure', y.confident ? 'good' : 'warn'), y.score != null ? h('span', { class: 'dimtext' }, ' ' + y.score) : null),
      h('td', { class: 'sub' }, y.note || (y.against ? `${y.against.name}, sound stream ${y.stream}` : '')),
      h('td', {}, h('button', { class: 'small', onclick: (e) => { e.stopPropagation(); one(a.id); } }, a.sync ? 'Again' : 'Place')));
  };
  return [
    head('Place by sound', 'A camera\'s clock says roughly when a clip started: often seconds out, sometimes an hour. The room\'s sound is on the camera and on the programme recording alike, so each camera and slide recording is matched against the programme\'s sound and given its true start, to a fraction of a frame. A recording that is placed takes the programme\'s time, and with it the right session.',
      h('button', { onclick: () => queue(true) }, 'Place them all again'), h('button', { class: 'primary', disabled: !recs.length, onclick: () => queue(false) }, 'Place what is not placed')),
    h('div', { class: 'tiles' }, [[recs.length, 'camera and slide recordings'], [placed, 'placed by their sound', placed && placed === recs.length ? 'good' : ''], [tried - placed, 'tried without a sure match', tried - placed ? 'warn' : ''], [recs.length - tried, 'not tried yet']]
      .map(([n, l, k]) => h('div', { class: 'tile ' + (k || '') }, h('b', {}, n), h('span', {}, l)))),
    recs.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Recording', 'Its own clock', 'Found at', 'Clock was off by', 'Match', 'Against', ''].map((t) => h('th', {}, t)))), h('tbody', {}, recs.map(row)))
      : h('div', { class: 'card dimtext' }, 'No camera or slide recordings in the show yet.'),
    h('p', { class: 'dimtext' }, `Five minutes of the programme's sound are looked for within two minutes either side of where the clip's clock puts it (fifteen when the clip has no clock of its own), and an hour either way in case the camera was set to another time zone. The match figure is how far the best place stands above the rest: ${r.confident} or more is trusted, chance gives about 1. A clip that cannot be matched keeps its own clock.`),
  ];
};

// ------------------------------------------------------------------ sound chains
// The library of chains is Wyvern's own, shared by every show; a show and its spaces pick from it.
function stepWords(st, kinds) {
  const k = kinds.find((x) => x.kind === st.kind);
  if (!k) return st.kind;
  // the unit is what the label has in brackets, where that is a unit (Hz, dB, ms) and not a range or a name
  const unit = (label) => { const u = (label.match(/\(([^)]*)\)/) || [])[1] || ''; return /^(Hz|dB|ms)$/.test(u) ? ' ' + u : ''; };
  const vals = k.values.map(([key, label, def]) => `${st[key] ?? def}${unit(label)}`);
  return (st.on === false ? '(off) ' : '') + k.name + (vals.length ? ' ' + vals.join(', ') : '');
}
async function chainLibrary(recs) {
  const [list, k] = await Promise.all([get('/api/t/sound_chains'), get('/api/sound_chains/kinds')]);
  const again = () => chainLibrary(recs);
  const body = h('div', {}, h('p', { class: 'dimtext' }, 'The chains voice tracks are made through. They are Wyvern\'s, shared by every show: a show, or a space of it, picks one on its Sound page; the default is used where none is picked. Changing a chain does not remake what was made through it: the Sound page says which voice tracks were made otherwise, and makes them again when asked.'),
    h('table', {}, h('thead', {}, h('tr', {}, ['Chain', 'Steps', 'Ends at', ''].map((x) => h('th', {}, x)))),
      h('tbody', {}, list.map((c) => h('tr', {},
        h('td', {}, h('b', {}, c.name), c.is_default ? [' ', badge('default', 'good')] : null, c.notes ? h('div', { class: 'sub' }, c.notes) : null),
        h('td', { class: 'sub' }, (c.steps || []).map((st) => stepWords(st, k.kinds)).join(' → ') || 'none'),
        h('td', { class: 'mono' }, `${c.target} LUFS, ${c.ceiling} dBFS`),
        h('td', {}, h('div', { class: 'row' },
          h('button', { class: 'small', onclick: () => chainEditor(c, k, recs, again) }, 'Edit'),
          h('button', { class: 'small', onclick: () => chainEditor({ ...c, id: null, name: c.name + ' (copy)', is_default: 0 }, k, recs, again) }, 'Copy'),
          c.is_default ? null : h('button', { class: 'small', onclick: guard(async () => { await api('POST', `/api/sound_chains/${c.id}/default`); toast(`${c.name} is the default`); again(); }) }, 'Make default'),
          c.is_default ? null : h('button', { class: 'small danger', onclick: guard(async () => { await api('DELETE', '/api/t/sound_chains/' + c.id); again(); }) }, 'Delete'))))))));
  modal('Sound chains', body, [h('button', { onclick: () => chainEditor({ id: null, name: '', target: -17, ceiling: -1.5, notes: '', steps: [{ kind: 'highpass', f: 80 }] }, k, recs, again) }, 'New chain'), h('button', { class: 'primary', onclick: () => { closeModal(); render(); } }, 'Done')]);
}
function chainEditor(c0, k, recs, back) {
  const c = JSON.parse(JSON.stringify(c0));
  c.steps = c.steps || [];
  const name = h('input', { value: c.name || '' }), notes = h('input', { value: c.notes || '' });
  const target = h('input', { type: 'number', step: 'any', value: c.target }), ceiling = h('input', { type: 'number', step: 'any', value: c.ceiling });
  const steps = h('div', { class: 'steps' });
  const drawSteps = () => fill(steps, c.steps.map((st, n) => {
    const kind = k.kinds.find((x) => x.kind === st.kind) || { name: st.kind, values: [], help: '' };
    return h('div', { class: 'card', style: 'padding:8px;margin:6px 0' },
      h('div', { class: 'row spread' }, h('label', { class: 'row' }, h('input', { type: 'checkbox', checked: st.on !== false, onchange: (e) => { st.on = e.target.checked; } }), h('b', {}, `${n + 1}. ${kind.name}`)),
        h('div', { class: 'row' }, h('button', { class: 'small', disabled: !n, onclick: () => { c.steps.splice(n - 1, 0, c.steps.splice(n, 1)[0]); drawSteps(); } }, '↑'),
          h('button', { class: 'small', disabled: n === c.steps.length - 1, onclick: () => { c.steps.splice(n + 1, 0, c.steps.splice(n, 1)[0]); drawSteps(); } }, '↓'),
          h('button', { class: 'small danger', onclick: () => { c.steps.splice(n, 1); drawSteps(); } }, '✕'))),
      h('div', { class: 'sub' }, kind.help),
      h('div', { class: 'row', style: 'flex-wrap:wrap;gap:12px' }, kind.values.map(([key, label, def, lo, hi]) => h('label', { class: 'sub' }, label + ' ',
        h('input', { type: 'number', step: 'any', min: lo, max: hi, style: 'width:7em', value: st[key] ?? def, onchange: (e) => { st[key] = e.target.value === '' ? def : Number(e.target.value); } })))));
  }));
  drawSteps();
  const add = h('select', { onchange: (e) => { const kd = k.kinds.find((x) => x.kind === e.target.value); if (kd) { const st = { kind: kd.kind }; kd.values.forEach(([key, , def]) => { st[key] = def; }); c.steps.push(st); drawSteps(); } e.target.value = ''; } },
    h('option', { value: '' }, 'Add a step…'), k.kinds.map((x) => h('option', { value: x.kind }, x.name)));
  const read = () => ({ name: name.value.trim(), notes: notes.value, target: Number(target.value), ceiling: Number(ceiling.value), steps: c.steps });
  // trying it: a stretch of one of the show's recordings, before and after
  const rec = h('select', {}, recs.map((a) => h('option', { value: a.id }, a.file_name + (a.duration ? ` (${dur(a.duration)})` : ''))));
  const start = h('input', { type: 'number', step: 'any', value: 600, style: 'width:6em' });
  const heard = h('div', {});
  const listen = guard(async () => {
    fill(heard, h('span', { class: 'dimtext' }, 'Making 30 s through the chain…'));
    const r = await api('POST', '/api/sound_chains/try', { ...read(), asset_id: Number(rec.value), start: Number(start.value), seconds: 30 });
    const d = r.detail || {};
    fill(heard, h('div', { class: 'row', style: 'gap:16px;flex-wrap:wrap' }, h('div', {}, h('div', { class: 'sub' }, `As recorded (${lufs(d.lufs_in)})`), h('audio', { controls: true, src: r.before })),
      h('div', {}, h('div', { class: 'sub' }, `Through the chain (${lufs(d.lufs_out)}, peak ${d.peak_out == null ? '?' : d.peak_out.toFixed(1)} dBFS)`), h('audio', { controls: true, src: r.after }))));
  });
  modal(c.id ? 'Sound chain: ' + c0.name : 'New sound chain', h('div', {},
    h('div', { class: 'form' }, h('label', {}, 'Name'), name, h('label', {}, 'Notes'), notes,
      h('label', {}, 'Loudness, LUFS'), target, h('div', { class: 'help' }, `Integrated loudness the voice track ends at (${k.target[0]} to ${k.target[1]}). -23 for broadcast in Europe, -16 for the web.`),
      h('label', {}, 'Ceiling, dBFS'), ceiling, h('div', { class: 'help' }, 'No peak goes over this, between samples included.')),
    h('h3', {}, 'Steps'), h('p', { class: 'dimtext' }, 'In order, after the sound has been brought to a working level (-23 LUFS) and before its loudness is set.'), steps, add,
    recs.length ? h('div', { class: 'card', style: 'margin-top:12px' }, h('h3', {}, 'Listen'), h('div', { class: 'row' }, rec, h('label', { class: 'sub' }, 'from ', start, ' s'), h('button', { class: 'small', onclick: listen }, 'Try 30 s')), heard) : null),
  [h('button', { onclick: back }, 'Back'), h('button', { class: 'primary', onclick: guard(async () => { const v = read(); if (c.id) await api('PUT', '/api/t/sound_chains/' + c.id, v); else await api('POST', '/api/t/sound_chains', v); toast('Saved'); back(); }) }, 'Save')]);
}

// ------------------------------------------------------------------ repaired sound and voice tracks
const lufs = (v) => (v == null ? '' : v.toFixed(1) + ' LUFS');
const baseName = (p) => (p || '').split('/').pop();
PAGES.sound = async () => {
  const id = S.show.id, r = await get(`/api/shows/${id}/finish/sound`), recs = r.recordings, st = r.settings;
  const queue = (what, again) => guard(async () => { const q = await api('POST', `/api/shows/${id}/finish/sound`, { what, again }); toast(q.queued ? q.queued + ' queued' : 'Nothing left to do'); render(); })();
  const one = (aid, action) => guard(async () => { await api('POST', '/api/assets/action', { ids: [aid], action }); toast('Queued'); render(); })();
  const settings = () => formDialog('Dropout settings', [
    { key: 'min_ms', label: 'Shortest dropout, ms', type: 'number' }, { key: 'max_ms', label: 'Longest dropout, ms', type: 'number' },
    { key: 'fault_ms', label: 'Length of the fault, ms', type: 'number', help: 'A fault that recurs has one length. Leave at 0 to have it found from the recording; set it when the sound is gated and its dropouts sit among natural pauses.' }],
  { ...st.dropouts },
  (v) => api('PUT', `/api/shows/${id}/finish`, { dropouts: { ...st.dropouts, min_ms: v.min_ms, max_ms: v.max_ms, fault_ms: v.fault_ms || 0 } }));
  const [chosen, chainList] = await Promise.all([get(`/api/shows/${id}/voice/chains`), get('/api/t/sound_chains')]);
  const own = st.voice || {};
  const saveVoice = (v) => guard(async () => { await api('PUT', `/api/shows/${id}/finish`, { voice: { chain: own.chain ?? null, spaces: own.spaces || {}, ...v } }); render(); })();
  const chainOpts = (first) => [['', first], ...chainList.map((c) => [c.id, c.name + (c.is_default ? ' (Wyvern\'s default)' : '')])];
  const pick = (value, first, onchange) => { const s = h('select', { onchange: (e) => onchange(e.target.value === '' ? null : Number(e.target.value)) }, chainOpts(first).map(([v, l]) => h('option', { value: v }, l))); s.value = value == null ? '' : String(value); return s; };
  const stale = chosen.spaces.reduce((n, sp) => n + sp.made_otherwise, 0);
  const chainCard = h('div', { class: 'card' },
    h('div', { class: 'row spread' }, h('h3', {}, 'Voice track chain'), h('div', { class: 'row' }, h('button', { class: 'small', onclick: () => chainLibrary(recs) }, 'Sound chains…'),
      h('button', { class: 'small', disabled: !stale, onclick: () => guard(async () => { const q = await api('POST', `/api/shows/${id}/finish/sound`, { what: 'voice', chain_changed: true }); toast(q.queued ? q.queued + ' queued' : 'Nothing to make again'); render(); })() }, stale ? `Make again the ${stale} made through another chain` : 'All made through the chain chosen'))),
    h('div', { class: 'form' }, h('label', {}, 'This show'), pick(own.chain, `Wyvern's default: ${chosen.default.name}`, (v) => saveVoice({ chain: v })),
      h('div', { class: 'help' }, `Now: ${chosen.show.name} (${chosen.show.from}), ending at ${chosen.show.target} LUFS under ${chosen.show.ceiling} dBFS.`),
      chosen.spaces.map((sp) => [h('label', {}, sp.name), pick((own.spaces || {})[sp.id], 'as the show', (v) => { const spaces = { ...(own.spaces || {}) }; if (v == null) delete spaces[sp.id]; else spaces[sp.id] = v; saveVoice({ spaces }); }),
        h('div', { class: 'help' }, `${sp.chain.name} (${sp.chain.from})` + (sp.made ? ` · ${sp.made} voice track${sp.made === 1 ? '' : 's'} made` + (sp.made_otherwise ? `, ${sp.made_otherwise} through another chain` : '') : ''))])));
  const fixCell = (o) => {
    if (!o) return h('span', { class: 'dimtext' }, 'not looked at');
    if (o.status === 'failed') return [badge('failed', 'bad'), h('div', { class: 'sub' }, o.error)];
    const d = o.detail || {}, n = (d.patched || []).length, cam = d.camera || [], lv = d.level || {};
    // what its camera had to give: sound that came in far too quiet, dead stretches, a break
    const KIND = { 'too quiet': 'the whole of what the camera covers', dead: 'dead sound', break: 'a break in the recording' };
    const camLines = [
      d.sound_replaced ? h('div', {}, badge('sound replaced', 'bad'), h('span', { class: 'sub' }, ` the camera's: the recording came in ${lv.rec_vs_cam_db} dB against its camera, where this space is usually ${lv.usual_db > 0 ? '+' : ''}${lv.usual_db} dB`)) : null,
      !d.sound_replaced && cam.length ? h('div', {}, badge(cam.length + (cam.length === 1 ? ' stretch' : ' stretches') + ' from the camera', 'warn')) : null,
      cam.length ? h('div', { class: 'sub mono' }, cam.slice(0, 8).map((x) => `${tsec(x.at).slice(0, -3)} ${KIND[x.kind] || x.kind}, ${Math.round(x.seconds * 10) / 10} s of ${x.camera} at ${x.gain_db > 0 ? '+' : ''}${x.gain_db} dB`).join(' · ') + (cam.length > 8 ? ' …' : '')) : null,
      !cam.length && lv.rec_vs_cam_db != null ? h('div', { class: 'sub dimtext' }, `${lv.rec_vs_cam_db > 0 ? '+' : ''}${lv.rec_vs_cam_db} dB against its camera` + (lv.usual_db != null ? ` (this space is usually ${lv.usual_db > 0 ? '+' : ''}${lv.usual_db})` : '')) : null,
      d.camera_note ? h('div', { class: cam.length || /dead sound/.test(d.camera_note) ? 'sub' : 'sub dimtext' }, /^No camera recording placed/.test(d.camera_note) ? 'no camera placed by its sound to compare with' : d.camera_note) : null,
    ];
    if (!n) return [cam.length ? null : badge('none found', 'good'), ...camLines];
    return [badge(n + (n === 1 ? ' dropout filled' : ' dropouts filled'), 'warn'),
      h('div', { class: 'sub' }, (d.period ? `a ${d.fault_ms} ms fault about every ${Math.round(d.period)} s · ` : '') + baseName(o.path)),
      h('div', { class: 'sub mono' }, d.patched.slice(0, 12).map((x) => tsec(x.at).slice(0, -3)).join('  ') + (n > 12 ? '  …' : '')), ...camLines];
  };
  const voiceCell = (o) => {
    if (!o) return h('span', { class: 'dimtext' }, 'not made');
    if (o.status === 'failed') return [badge('failed', 'bad'), h('div', { class: 'sub' }, o.error)];
    const d = o.detail || {};
    if (o.status === 'none') return [badge('silent', 'warn'), h('div', { class: 'sub' }, d.note || '')];
    return [badge('made', 'good'), o.chain_changed ? [' ', badge('another chain', 'warn')] : null, h('div', { class: 'sub' }, `${lufs(d.lufs_in)} → ${lufs(d.lufs_out)}, peak ${d.peak_out == null ? '?' : d.peak_out.toFixed(1)} dBFS · from ${d.from}` + (d.chain ? ` · through ${d.chain.name || 'a chain'}` : '')), h('div', { class: 'sub' }, baseName(o.path))];
  };
  const row = (a) => h('tr', { class: 'click', onclick: () => openAsset(a.id) },
    h('td', {}, h('b', {}, a.file_name), h('div', { class: 'sub' }, [spaceName(a.space_id), a.type, dur(a.duration)].filter(Boolean).join(' · '))),
    h('td', { class: 'mono' }, lufs(a.loudness)),
    h('td', {}, fixCell(a.soundfix)), h('td', {}, voiceCell(a.voice && { ...a.voice, chain_changed: a.chain_changed })),
    h('td', {}, h('div', { class: 'row' }, h('button', { class: 'small', onclick: (e) => { e.stopPropagation(); one(a.id, 'soundfix'); } }, 'Repair'), h('button', { class: 'small', onclick: (e) => { e.stopPropagation(); one(a.id, 'voice'); } }, 'Voice'))));
  const fixed = recs.filter((a) => a.soundfix && a.soundfix.status === 'done').length, looked = recs.filter((a) => a.soundfix && a.soundfix.status !== 'failed').length;
  const voiced = recs.filter((a) => a.voice && a.voice.status === 'done').length;
  return [
    head('Sound', 'Two things made from a recording\'s sound, beside it and never over it. Short dropouts, where a few hundredths of a second went missing in the middle of speech, are filled in by carrying the voice on from both sides of the hole. And a voice track: the same sound put through a sound chain (cleaned of rumble and hiss, quiet and loud speakers evened out, and whatever else the chain does) and brought to the chain\'s loudness. Both are the recording\'s length to the sample, so they drop into an edit where its own sound is.',
      h('button', { onclick: settings }, 'Dropout settings…'), h('button', { disabled: !recs.length, onclick: () => queue('soundfix', false) }, 'Repair what is not looked at'), h('button', { class: 'primary', disabled: !recs.length, onclick: () => queue('voice', false) }, 'Make missing voice tracks')),
    chainCard,
    h('div', { class: 'tiles' }, [[recs.length, 'programme and sound recordings'], [looked, 'looked at for dropouts', looked && looked === recs.length ? 'good' : ''], [fixed, 'needed repair', fixed ? 'warn' : ''], [voiced, 'with a voice track', voiced && voiced === recs.length ? 'good' : '']]
      .map(([n, l, k]) => h('div', { class: 'tile ' + (k || '') }, h('b', {}, n), h('span', {}, l)))),
    recs.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Recording', 'Loudness', 'Dropouts', 'Voice track', ''].map((t) => h('th', {}, t)))), h('tbody', {}, recs.map(row)))
      : h('div', { class: 'card dimtext' }, 'No programme recordings in the show yet.'),
    h('p', { class: 'dimtext' }, `A dropout is ${st.dropouts.min_ms} to ${st.dropouts.max_ms} ms of digital silence with sound right before and after it and no other silence within two seconds, or a hole of the fault's own length that falls on the steady rhythm the fault recurs at. Muted microphones and gated pauses are left alone. The voice track is made from the repaired sound where there is some. Files go to ${st.sound_folder} in the show folder.`),
    h('div', { class: 'row' }, h('button', { class: 'small', onclick: () => queue('soundfix', true) }, 'Repair them all again'), h('button', { class: 'small', onclick: () => queue('voice', true) }, 'Make all voice tracks again')),
  ];
};

// what was made before a later change says which part is no longer as it was
const behindWords = (it, what) => (it.behind && it.behind.length ? h('div', { class: 'note warn' }, `This ${what} was made before a change. No longer as they were when it was made: ${it.behind.join('; ')}. Make it again to bring it up to date; the one there now is kept.`) : null);

// ------------------------------------------------------------------ where each talk starts and ends
const sodTime = (t) => (t == null ? '' : [Math.floor(t / 3600), Math.floor(t / 60) % 60, t % 60].map((x) => String(x).padStart(2, '0')).join(':'));
const signed = (n) => (n > 0 ? '+' : n < 0 ? '−' : '±') + dur(Math.abs(n));
const edgeBadge = (e) => (e === 'clean' ? badge('clean', 'good') : e === 'set by hand' ? badge('set by hand', 'info') : e ? badge(e, 'warn') : null);
PAGES.talks = async () => {
  const id = S.show.id, r = await get(`/api/shows/${id}/finish/talks`), ses = r.sessions;
  const find = guard(async () => { await api('POST', `/api/shows/${id}/finish/talks`, {}); toast('Queued'); render(); });
  const byHand = (se) => formDialog('Start and end of ' + (se.title || 'the session'), [
    { key: 'cut_start', label: 'Starts at', placeholder: 'HH:MM:SS', help: 'Time of day. Leave empty to use what the sound says' + (se.bounds && se.bounds.start != null ? ': ' + sodTime(se.bounds.start) + '.' : '.') },
    { key: 'cut_end', label: 'Ends at', placeholder: 'HH:MM:SS', help: se.bounds && se.bounds.end != null ? 'The sound says ' + sodTime(se.bounds.end) + '.' : '' },
    { key: 'cut_note', label: 'Why', placeholder: 'the programme sound stops early; taken from the camera' },
    { key: 'slide_blacks', label: 'Black flashes in the slides', type: 'select', options: [['', 'As found: patched, unless the picture is another one after the black'], ['leave', 'Leave them all: they are the deck\'s own'], ['patch', 'Patch them all: they are faults']],
      help: 'A dropout in the capture comes back to the same slide. A deck that turns its page through black, or a laptop changing what it shows, does not, and is left as it is. Set this when a look at the frames says otherwise.' },
    { key: 'slide_blacks_why', label: 'Why (black flashes)', placeholder: 'looked at on frames: a dark deck showing a black page as it turns' }],
  se, (v) => api('PUT', '/api/t/sessions/' + se.id, v));
  const withRec = ses.filter((x) => x.bounds), found = ses.filter((x) => x.cut), look = found.filter((x) => [x.cut.start_edge, x.cut.end_edge].some((e) => ['at recording edge', 'after dead sound', 'at dead sound'].includes(e)));
  const hand = ses.filter((x) => x.cut_start || x.cut_end), none = withRec.filter((x) => !x.cut);
  // a start the sound does not hold its level from: looked at for the start the session has now
  const early = (se) => { const o = (se.bounds || {}).opening; return o && se.cut && o.of === se.cut.start && o.first_db <= o.usual_db - 8 && (o.steady_at == null || o.late >= 15) ? o : null; };
  const quiet = found.filter(early);
  const row = (se) => {
    const b = se.bounds || {}, c = se.cut, vs = c ? [c.start - tsod(se.start_time), c.end - tsod(se.end_time)] : null;
    return h('tr', { class: 'click', onclick: () => byHand(se) },
      h('td', {}, h('b', {}, se.title), h('div', { class: 'sub' }, [se.date, spaceName(se.space_id), se.speakers].filter(Boolean).join(' · '))),
      h('td', { class: 'mono' }, `${(se.start_time || '').slice(0, 5)}–${(se.end_time || '').slice(0, 5)}`),
      h('td', { class: 'mono' }, c ? sodTime(c.start) : '—', vs ? h('div', { class: 'sub' }, signed(vs[0])) : null),
      h('td', { class: 'mono' }, c ? sodTime(c.end) : '—', vs ? h('div', { class: 'sub' }, signed(vs[1])) : null),
      h('td', { class: 'mono' }, c ? dur(c.end - c.start) : ''),
      h('td', {}, c ? [edgeBadge(c.start_edge), ' ', edgeBadge(c.end_edge), early(se) ? [' ', badge('start may be early', 'warn')] : null] : se.bounds ? badge('not found', 'bad') : h('span', { class: 'dimtext' }, 'no programme recording')),
      h('td', { class: 'sub' }, [se.cut_note, b.note, early(se) ? `the first ten seconds are ${Math.round(early(se).usual_db - early(se).first_db)} dB under the talk's usual level` + (early(se).steady_at == null ? ', which no whole minute after it reaches' : `, which is reached at about ${sodTime(early(se).steady_at)}`) : '', (b.recording_breaks || []).length ? 'the recording breaks at ' + b.recording_breaks.map(sodTime).join(', ') : ''].filter(Boolean).join(' · ')));
  };
  const tsod = (t) => { const p = (t || '').split(':').map(Number); return (p[0] || 0) * 3600 + (p[1] || 0) * 60 + (p[2] || 0); };
  return [
    head('Talks', 'Where each talk really starts and ends, from the programme\'s sound: the main block of continuous sound around the session\'s slot, with pauses bridged and holding slides ruled out. It cannot tell a speaker from walk-in music, so an edge that falls at the very start or end of a recording is marked and wants a look. Click a session to set its start or end by hand.',
      h('button', { class: 'primary', onclick: find }, withRec.length ? 'Find them again' : 'Find them')),
    h('div', { class: 'tiles' }, [[ses.length, 'sessions with a space and a time'], [found.length, 'with a start and an end', found.length ? 'good' : ''], [look.length, 'at a recording\'s edge or against dead sound: look', look.length ? 'warn' : ''], [quiet.length, 'start may be early: listen', quiet.length ? 'warn' : ''], [hand.length, 'set by hand'], [none.length, 'recorded, but no talk found', none.length ? 'bad' : '']]
      .map(([n, l, k]) => h('div', { class: 'tile ' + (k || '') }, h('b', {}, n), h('span', {}, l)))),
    ses.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Session', 'Scheduled', 'Starts', 'Ends', 'Length', 'Edges', 'Notes'].map((t) => h('th', {}, t)))), h('tbody', {}, ses.map(row)))
      : h('div', { class: 'card dimtext' }, 'No sessions with a space, a date and a time yet.'),
    h('p', { class: 'dimtext' }, `A second at or below ${r.settings.quiet_db} dB is silence, as is one more than ${r.settings.rel_db} dB under the talk's own level. Pauses up to ${r.settings.bridge} s do not end a talk, and a block under ${r.settings.min_block} s is not one. A talk may start up to ${Math.round(r.settings.look_before / 60)} minutes before its slot and run ${Math.round(r.settings.look_after / 60)} past it. ${r.holding_slides ? r.holding_slides + ' holding slide(s) are known: while one is in the slide box, it is not the talk.' : 'No holding slides are known: add them under Graphics, and set the slide box under Set-up, to keep break music out of a talk.'} When a talk is cut out, ${r.settings.handle} s are kept either side.`),
  ];
};

// ------------------------------------------------------------------ recordings that ran all day
PAGES.split = async () => {
  const id = S.show.id, r = await get(`/api/shows/${id}/split`), st = r.settings;
  const title = (sid) => (S.sessions.find((x) => x.id === sid) || {}).title || 'session ' + sid;
  const atDay = (g, sec) => { if (!g.lead.start) return sodTime(sec); const t = g.lead.start.slice(11).split(':').map(Number); return sodTime(t[0] * 3600 + t[1] * 60 + t[2] + sec); };
  const go = (g, make) => guard(async () => { await api('POST', `/api/assets/${g.lead.id}/split`, { make }); toast('Queued'); render(); })();
  const setOne = (g, p) => formDialog('Edges of ' + title(p.session_id), [
    { key: 'start', label: 'Starts at', placeholder: 'HH:MM:SS', help: 'Time of day. Empty: leave it as it is (' + atDay(g, p.start) + ', by ' + p.start_by + ').' },
    { key: 'end', label: 'Ends at', placeholder: 'HH:MM:SS', help: 'Empty: leave it as it is (' + atDay(g, p.end) + ', by ' + p.end_by + ').' }], {},
  (v) => api('PUT', `/api/assets/${g.lead.id}/split/piece`, { session_id: p.session_id, start: v.start, end: v.end }));
  const settings = () => formDialog('Splitting all-day recordings', [
    { key: 'look', label: 'Look at', type: 'select', options: [['slides', 'the slides recording'], ['programme', 'the programme'], ['camera', 'a camera']], help: 'Which of the recordings made together the picture is read from. The first one of that kind, or else the recording itself.' },
    { key: 'hear', label: 'Listen to', type: 'select', options: [['programme', 'the programme'], ['audio', 'the sound recorder'], ['camera', 'a camera'], ['slides', 'the slides recording']] },
    { key: 'box', label: 'Box looked at', placeholder: 'slides', help: 'A box of the set-up by its name (or camera / slides), where the background art or the slides are. Empty: the whole frame.' },
    { key: 'quiet_db', label: 'Quiet at or under (dB)', type: 'number' }, { key: 'rel_db', label: 'or under the usual speech by (dB)', type: 'number' },
    { key: 'min_gap', label: 'Shortest changeover (s)', type: 'number' }, { key: 'search', label: 'Look this far from the schedule (s)', type: 'number' },
    { key: 'change', label: 'A new picture changes the box by', type: 'number', help: '0–255, the mean change of the box from one look to the next. A change of background art is 30 or more; a speaker moving is under 10.' },
    { key: 'step', label: 'Seconds between looks', type: 'number' },
    { key: 'ocr', label: 'Read the words on screen', type: 'check', help: r.tesseract ? 'With tesseract. Words of a session\'s title or speakers show that session is on, which keeps a changeover out of a talk still on screen.' : 'Needs tesseract, which is not installed: brew install tesseract.' },
    { key: 'ocr_box', label: 'Box read', placeholder: 'slides', help: 'Where a title card, a lower third or the art with the session\'s name is. Empty: the whole frame.' },
    { key: 'ocr_every', label: 'Read every (s)', type: 'number' }, { key: 'lang', label: 'Language (tesseract)', placeholder: 'eng' },
    { key: 'handle', label: 'Kept either side (s)', type: 'number' }, { key: 'min_piece', label: 'Shortest piece (s)', type: 'number' },
    { key: 'together_s', label: 'Made together: started within (s)', type: 'number' },
    { key: 'folder', label: 'Pieces go to', help: 'Inside the show folder. {daynum} {date} {space} as elsewhere.' }],
  { ...st, ocr: st.ocr ? 1 : 0 }, (v) => api('PUT', `/api/shows/${id}/finish`, { split: { ...v, ocr: !!v.ocr } }));
  const group = (g) => {
    const d = g.plan ? g.plan.detail : null, made = g.made || [];
    const pieces = d ? d.pieces : g.sessions.map((sid) => ({ session_id: sid }));
    const madeOf = (sid) => made.filter((m) => m.session_id === sid);
    return h('div', { class: 'card' },
      h('div', { class: 'row spread' },
        h('div', {}, h('b', {}, g.lead.name), h('div', { class: 'sub' }, [spaceName(g.lead.space_id), g.lead.start ? g.lead.start.replace('T', ' ') : '', dur(g.lead.duration), g.members.length > 1 ? `cut with ${g.members.length - 1} recorded with it: ` + g.members.slice(1).map((m) => m.name).join(', ') : ''].filter(Boolean).join(' · '))),
        h('div', { class: 'row' }, h('button', { onclick: () => go(g, false) }, d ? 'Find again' : 'Find the sessions'), d ? h('button', { class: 'primary', onclick: () => go(g, true) }, made.length ? 'Cut again' : 'Cut the pieces') : null)),
      d ? h('div', { class: 'sub' }, ['listened to ' + (d.used.hear || 'nothing'), d.used.look ? `looked at ${d.used.look} (${d.used.box})` : 'no picture looked at', d.used.words_read != null ? d.used.words_read + ' readings of words' : '', `${d.gaps} changeover(s) in the sound or on screen, ${d.cuts} new picture(s)`].filter(Boolean).join(' · ')) : null,
      h('table', {}, h('thead', {}, h('tr', {}, ['Session', 'Starts', 'Ends', 'Length', 'Found by', 'Pieces', 'Notes'].map((t) => h('th', {}, t)))),
        h('tbody', {}, pieces.map((p) => h('tr', d ? { class: 'click', onclick: () => setOne(g, p) } : {},
          h('td', {}, h('b', {}, title(p.session_id))),
          h('td', { class: 'mono' }, d ? atDay(g, p.start) : '—'), h('td', { class: 'mono' }, d ? atDay(g, p.end) : '—'),
          h('td', { class: 'mono' }, d ? dur(p.end - p.start) : ''),
          h('td', {}, d ? [badge(p.start_by, p.start_by === 'clock' || p.start_by === 'recording edge' ? 'warn' : p.start_by === 'hand' ? '' : 'good'), ' ', badge(p.end_by, p.end_by === 'clock' || p.end_by === 'recording edge' ? 'warn' : p.end_by === 'hand' ? '' : 'good')] : ''),
          h('td', {}, madeOf(p.session_id).map((m) => badge(m.status === 'done' ? 'made' : 'failed', m.status === 'done' ? 'good' : 'bad'))),
          h('td', { class: 'sub' }, (p.notes || []).join(' · ')))))));
  };
  return [
    head('Split all-day recordings', 'A recorder left running all day (an ATEM Mini Extreme ISO writes one file for each input) holds many sessions. Wyvern finds where each one starts and ends from the clock and the schedule, from the sound (a changeover is a stretch in which no one talks), from the picture in a box (a holding slide up, the background art changing) and, if asked, from the words on screen. Every recording made with the one looked at is cut at the same times; the recordings themselves are never changed. Click a session to set an edge by hand: it is kept when the rest is found again.',
      h('button', { onclick: settings }, 'Settings')),
    r.groups.length ? r.groups.map(group) : h('div', { class: 'card dimtext' }, 'No recording runs across two sessions or more of its space. A recording needs a space, a start time and a length (inspect it) to be split.'),
  ];
};

// ------------------------------------------------------------------ the show's artwork
PAGES.graphics = async () => {
  const id = S.show.id, r = await get(`/api/shows/${id}/graphics`), gs = r.graphics, roles = r.roles;
  const G = S.gfx = S.gfx || { role: '', q: '' };
  const roleName = (k) => ((roles.find((x) => x[0] === k) || [])[1] || k).split(':')[0];
  const read = () => pickFolder('', (path) => formDialog('Read ' + path, [{ key: 'role', label: 'These are', type: 'select', options: [['', 'Tell each one from its folder and name'], ...roles.map(([k, l]) => [k, l])] }], {},
    async (v) => said(await api('POST', `/api/shows/${id}/graphics/scan`, { path, role: v.role }))));
  // what a read found: said in a line, and set out when something took the place of something else
  const said = (q) => {
    const passed = q.passed || [];
    toast(`${q.found} found: ${q.added} new, ${(q.changed || []).length} changed, ${(q.same || 0) + (q.updated || 0)} held already${passed.length ? `, ${passed.length} replaced earlier` : ''}`);
    if (!(q.changed || []).length && !passed.length) return;
    setTimeout(() => modal('What changed', h('div', {},
      !(q.changed || []).length ? null : [h('p', {}, `${q.changed.length} piece${q.changed.length > 1 ? 's take' : ' takes'} the place of one the show already held. Nothing was removed: the ones before are still in the list, marked as superseded, and their files are where they were or beside the new ones as OLD.`),
      h('table', {}, h('thead', {}, h('tr', {}, ['New', 'It is', 'For', 'Takes the place of'].map((t) => h('th', {}, t)))),
        h('tbody', {}, q.changed.map((ch) => { const se = S.sessions.find((x) => x.id === ch.session_id); return h('tr', {}, h('td', {}, h('b', {}, ch.name)), h('td', {}, roleName(ch.role)),
          h('td', {}, se ? se.title : ch.space_id ? spaceName(ch.space_id) : 'the whole show'),
          h('td', {}, ch.note ? ch.note : [(ch.replaces || []).join(', '), ch.kept_as ? h('div', { class: 'sub' }, `kept as “${ch.kept_as}”`) : null])); })))],
      (q.again || []).length ? [h('h3', {}, 'Made with the artwork before'),
        h('p', { class: 'sub' }, 'These were made before the change and still carry the earlier artwork. Make them again (Deliverables, Hand-off): what is in an editor\'s folder now is kept beside what is made.'),
        h('ul', {}, q.again.map((a) => h('li', {}, h('b', {}, a.title), ': ', a.made.join(' and '))))] : null,
      passed.length ? [h('h3', {}, 'Replaced earlier, and left that way'),
        h('p', { class: 'sub' }, 'These are the same, byte for byte, as pieces that later ones took the place of, so they are not taken for new: reading an older folder does not undo what came after it. To use one again, tick "and the superseded" over the list, open the piece and choose "Use this one again".'),
        h('ul', {}, passed.map((p) => h('li', {}, h('b', {}, p.name), p.by ? (p.by === p.name ? ': in its place is one of the same name, read later' : `: in its place is ${p.by}`) : '')))] : null)), 50);
  };
  const readPack = () => formDialog('Read a pack that came as a .zip', [{ key: 'path', label: 'The .zip file', placeholder: '/Users/me/Downloads/Graphics.zip', help: 'Its whole path on this computer. It is unpacked into Wyvern\'s own folder (on a Mac with ditto, which copes with accented names) and read from there; the .zip is left as it is.' },
    { key: 'role', label: 'These are', type: 'select', options: [['', 'Tell each one from its folder and name'], ...roles.map(([k, l]) => [k, l])] }], { path: '', role: '' },
  async (v) => { if (!v.path.trim()) throw new Error('Say where the .zip file is.'); said(await api('POST', `/api/shows/${id}/graphics/scan`, { path: v.path, role: v.role })); });
  const boxes = (g) => guard(async () => { const b = await api('POST', `/api/shows/${id}/finish/boxes`, { path: g.path }); await api('PUT', `/api/shows/${id}/finish`, { frame: b.frame, windows: b.windows }); closeModal(); toast(b.windows.length + ' boxes taken: see Set-up'); render(); })();
  const edit = (g) => {
    const f = formDialog(g.name, [
      { key: 'role', label: 'It is', type: 'select', options: roles.map(([k, l]) => [k, l]) },
      { key: 'space_id', label: 'For the space', type: 'select', numeric: true, options: [['', 'every space'], ...S.spaces.map((x) => [x.id, x.name])] },
      { key: 'session_id', label: 'For the session', type: 'select', numeric: true, options: [['', 'every session'], ...S.sessions.map((x) => [x.id, sessionLabel(x)])] }],
    g, (v) => api('PUT', '/api/graphics/' + g.id, v),
    [g.role === 'overlay' ? h('button', { onclick: () => boxes(g) }, 'Take the boxes from it') : null,
      g.superseded_by != null ? h('button', { onclick: guard(async () => { const r = await api('POST', `/api/graphics/${g.id}/again`); closeModal();
        toast(r.replaces.length ? `In use again, in place of ${r.replaces.join(', ')}. Make again anything made with that one.` : 'In use again'); render(); }) }, 'Use this one again') : null,
      h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/graphics/' + g.id); closeModal(); render(); }) }, 'Forget it')]);
    f.grid.prepend(h('img', { src: `/api/graphics/${g.id}/image`, class: 'artbig' }), h('div', { class: 'help mono' }, g.path));
  };
  const q = G.q.toLowerCase();
  const old = gs.filter((g) => g.superseded_by != null), now = gs.filter((g) => g.superseded_by == null);
  // two pieces of one name are told apart by where they lie
  const seen = new Set(), twice = new Set();
  gs.forEach((g) => (seen.has(g.name) ? twice : seen).add(g.name));
  const shown = gs.filter((g) => (G.old || g.superseded_by == null) && (!G.role || g.role === G.role) && (!q || [g.name, spaceName(g.space_id), g.note].join(' ').toLowerCase().includes(q)));
  const sess = (sid) => S.sessions.find((x) => x.id === sid);
  const search = h('input', { placeholder: 'Search', value: G.q, oninput: () => { G.q = search.value; render(); } });
  return [
    head('Graphics', 'The artwork that goes over, under and around the pictures, and the holding slides that stand between sessions. Read a folder of it, or the .zip it came as: each file is given a role from its folder and name, a space where a folder names one, and a session where its name does or where it is numbered in the day\'s running order.',
      h('button', { onclick: readPack }, 'Read a .zip…'), h('button', { class: 'primary', onclick: read }, 'Read a folder…')),
    h('div', { class: 'tiles' }, [['', now.length, 'pieces of artwork'], ...roles.filter(([k]) => now.some((g) => g.role === k)).map(([k]) => [k, now.filter((g) => g.role === k).length, roleName(k).toLowerCase() + 's'])]
      .map(([k, n, l]) => h('div', { class: 'tile click' + (G.role === k ? ' on' : ''), onclick: () => { G.role = k; render(); } }, h('b', {}, n), h('span', {}, l)))),
    gs.length ? [h('div', { class: 'row' }, search, h('span', { class: 'dimtext' }, `${shown.length} shown`),
      old.length ? h('label', { class: 'sub' }, h('input', { type: 'checkbox', checked: !!G.old, onchange: (e) => { G.old = e.target.checked; render(); } }), ` and the ${old.length} superseded (kept, no longer used)`) : null),
      h('table', {}, h('thead', {}, h('tr', {}, ['', 'Artwork', 'It is', 'For', 'Size', 'How it was placed'].map((t) => h('th', {}, t)))),
        h('tbody', {}, shown.slice(0, 400).map((g) => { const se = sess(g.session_id); return h('tr', { class: 'click', onclick: () => edit(g) },
          h('td', {}, h('img', { src: `/api/graphics/${g.id}/image`, class: 'artthumb', loading: 'lazy' })),
          h('td', {}, h('b', {}, g.name), g.superseded_by != null ? [' ', badge('superseded', 'warn'), h('div', { class: 'sub' }, `${(gs.find((x) => x.id === g.superseded_by) || {}).name || 'a later piece'} took its place${g.superseded_at ? ' on ' + g.superseded_at.slice(0, 10) : ''}; kept as ${baseName(g.path)}`)] : null,
            twice.has(g.name) ? h('div', { class: 'sub mono' }, 'in ' + g.path.split(/[\\/]/).slice(-4, -1).join('/')) : null), h('td', {}, roleName(g.role)),
          h('td', {}, se ? [h('div', {}, se.title), h('div', { class: 'sub' }, [se.date, (se.start_time || '').slice(0, 5), spaceName(se.space_id), se.speakers].filter(Boolean).join(' · '))] : g.space_id ? spaceName(g.space_id) : h('span', { class: 'dimtext' }, 'the whole show')),
          h('td', { class: 'mono' }, g.width ? `${g.width}×${g.height}` : '', g.duration ? h('div', { class: 'sub' }, dur(g.duration)) : null),
          h('td', { class: 'sub' }, g.note)); })))]
      : h('div', { class: 'card dimtext' }, 'No artwork yet. Read the folder the designers sent: overlays, title cards, backgrounds, holding slides.'),
  ];
};

// ------------------------------------------------------------------ finished sessions built from their parts
const LAYER_KIND = { colour: 'A flat colour', art: 'Artwork', camera: 'The camera', slides: 'The slides', programme: 'The programme' };
const ART_ROLE = [['background', 'the background'], ['overlay', 'the overlay (over the pictures)'], ['header', 'the header'], ['footer', 'the footer'], ['other', 'other artwork']];
const FROM = [['auto', 'its own recording where there is one, else its box of the programme'], ['iso', 'its own recording only'], ['programme', 'its box of the programme only']];
const FIT = [['cover', 'fill the box, trimming what does not fit'], ['contain', 'all of it inside the box'], ['stretch', 'stretched to the box']];
function layerWords(l, lay) {
  const where = l.box ? `${l.box[2]}×${l.box[3]} at ${l.box[0]}, ${l.box[1]}` : l.kind === 'art' && l.role === 'header' ? 'along the top' : l.kind === 'art' && l.role === 'footer' ? 'along the bottom' : 'the whole picture';
  if (l.kind === 'colour') return ['A flat colour', l.colour || '#000000', 'the whole picture'];
  if (l.kind === 'art') return ['Artwork', (ART_ROLE.find((x) => x[0] === l.role) || [0, l.role])[1], where];
  if (l.kind === 'programme') return ['The programme', 'the programme recording', where];
  return [(LAYER_KIND[l.kind] || l.kind) + (l.input ? `: ${l.input}` : ''), (FROM.find((x) => x[0] === (l.from || 'auto')) || [])[1] + (l.mend ? '; black flashes held over' : ''), where];
}
function playOutput(title, src, path, audioOnly) {
  modal(title, [h(audioOnly ? 'audio' : 'video', { src, controls: true, autoplay: true, class: 'player' }), h('div', { class: 'help mono' }, path)],
    [h('a', { href: src, download: (path || '').split('/').pop(), class: 'btn' }, 'Download'), h('button', { class: 'primary', onclick: closeModal }, 'Close')]);
}
PAGES.outputs = async () => {
  const id = S.show.id, r = await get(`/api/shows/${id}/layouts`);
  const O = S.out = S.out || { layout: null, q: '' };
  const lay = r.layouts.find((x) => x.id === O.layout) || r.layouts[0];
  const start = () => formDialog('New layout', [{ key: 'name', label: 'Name', placeholder: 'Finished session', help: 'It starts with the show\'s boxes (Finishing → Set-up) filled from the camera and slide recordings, under the show\'s artwork. Change it from there.' }], { name: r.layouts.length ? '' : 'Finished session' },
    async (v) => { const n = await api('POST', `/api/shows/${id}/layouts/start`, v); O.layout = n.id; });
  if (!lay) {
    return [head('Outputs', 'Finished sessions built from their parts: a background, the camera in one box and the slides in another, the session\'s own artwork over them, a title card ahead and its sound beneath. Each session is cut to its talk and put together by one written-out ffmpeg command.', h('button', { class: 'primary', onclick: start }, 'New layout')),
      h('div', { class: 'card dimtext' }, 'No layouts yet. Set the boxes of the programme picture under Set-up, read the artwork under Graphics, find the talks under Talks; then make a layout here.')];
  }
  const layers = lay.layers || [], opt = lay.all_options;
  const saveLayers = (ls) => api('PUT', '/api/t/layouts/' + lay.id, { layers: ls });
  const NUM = (k, label, help) => ({ key: k, label, type: 'number', help });
  const BOXF = (need) => [NUM('x', 'Left'), NUM('y', 'Top'), NUM('w', 'Width'), NUM('h', 'Height', `In pixels of the ${lay.width}×${lay.height} picture.` + (need ? '' : ' Leave all four empty for its usual place.'))];
  // the inputs of every theatre's map that are of this kind, by what they are called: a layout is for all of them
  const whichInput = (kind) => {
    const kinds = Object.fromEntries(S.types.map((t) => [t.id, t.content]));
    const names = [...new Map(S.inputs.filter((x) => !x.type_id || kinds[x.type_id] === kind).map((x) => [inputLabel(x).toLowerCase(), inputLabel(x)])).values()];
    for (const l of layers) if (l.kind === kind && l.input && !names.some((n) => n.toLowerCase() === l.input.toLowerCase())) names.push(l.input);
    return names.length ? [{ key: 'input', label: 'Which input', type: 'select', options: [['', 'the first in the input map that covers the talk'], ...names.map((n) => [n, n])], help: 'By what each theatre\'s input map calls it.' }] : [];
  };
  const fieldsFor = (kind) => kind === 'colour' ? [{ key: 'colour', label: 'Colour', placeholder: '#000000' }]
    : kind === 'art' ? [{ key: 'role', label: 'Which artwork', type: 'select', options: ART_ROLE, help: 'The session\'s own where it has one, else its space\'s, else the show\'s: see Graphics.' }, ...BOXF(false), { key: 'fit', label: 'Fitted', type: 'select', options: [['', 'as usual'], ...FIT] }]
      : kind === 'programme' ? [...BOXF(false), { key: 'fit', label: 'Fitted', type: 'select', options: FIT }]
        : [{ key: 'from', label: 'Taken from', type: 'select', options: FROM }, ...whichInput(kind), ...BOXF(true), { key: 'fit', label: 'Fitted', type: 'select', options: FIT },
          ...(kind === 'slides' ? [{ key: 'mend', label: 'Hold the last good frame over the black flashes that inspection found (when taken from the programme)', type: 'check' }] : [])];
  const editLayer = (l, k) => {
    const init = { ...l, x: l.box ? l.box[0] : '', y: l.box ? l.box[1] : '', w: l.box ? l.box[2] : '', h: l.box ? l.box[3] : '' };
    formDialog(k == null ? 'Add: ' + LAYER_KIND[l.kind].toLowerCase() : LAYER_KIND[l.kind], fieldsFor(l.kind), init, (v) => {
      const n = { kind: l.kind };
      for (const f of ['colour', 'role', 'from', 'input', 'fit']) if (v[f]) n[f] = v[f];
      if (v.mend) n.mend = true;
      if ([v.x, v.y, v.w, v.h].every((q) => q !== '' && q != null && !Number.isNaN(Number(q)))) n.box = [v.x, v.y, v.w, v.h].map(Number);
      return saveLayers(k == null ? [...layers, n] : layers.map((o, i) => (i === k ? n : o)));
    }, k == null ? null : h('button', { class: 'danger', onclick: guard(async () => { await saveLayers(layers.filter((_o, i) => i !== k)); closeModal(); render(); }) }, 'Remove'));
  };
  const move = (k, d) => guard(async (e) => { e.stopPropagation(); const ls = layers.slice(); [ls[k], ls[k + d]] = [ls[k + d], ls[k]]; await saveLayers(ls); render(); });
  const settings = () => formDialog('Layout', [
    { key: 'name', label: 'Name' }, NUM('width', 'Width'), NUM('height', 'Height'), NUM('fps', 'Frames a second'),
    { key: 'audio', label: 'Sound', type: 'select', options: [['voice', 'the voice track; else the repaired sound; else the recording\'s own'], ['repaired', 'the repaired sound; else the recording\'s own'], ['programme', 'the recording\'s own']] },
    NUM('card_seconds', 'Title card, seconds', 'The session\'s title card (Graphics) ahead of the talk. 0: none.'), NUM('fade', 'Fade at each end, seconds'),
    NUM('handle', 'Kept either side of the talk, seconds', 'Empty: the show\'s own setting.'),
    { key: 'folder', label: 'Folder', help: 'Under the show\'s storage. {layout} {daynum} {date} {space} {space_code}' }, { key: 'file', label: 'File name', help: '{start} {space_code} {speakers} {title} {session}' },
    { key: 'args', label: 'ffmpeg output options', type: 'textarea' }, { key: 'ext', label: 'File type' }],
  { ...opt, file: opt.name, name: lay.name, width: lay.width, height: lay.height, fps: lay.fps, handle: opt.handle == null ? '' : opt.handle },
  (v) => api('PUT', '/api/t/layouts/' + lay.id, { name: v.name, width: Number(v.width) || 1920, height: Number(v.height) || 1080, fps: Number(v.fps) || 25,
    options: { audio: v.audio, card_seconds: Number(v.card_seconds) || 0, fade: Number(v.fade) || 0, handle: v.handle === '' || v.handle == null ? null : Number(v.handle), folder: v.folder, name: v.file, args: v.args, ext: v.ext } }),
  h('button', { class: 'danger', onclick: () => confirmDialog('Remove this layout?', 'The files already built stay where they are.', 'Remove', async () => { await api('DELETE', '/api/t/layouts/' + lay.id); O.layout = null; }) }, 'Remove'));
  const look = (se) => {
    const pic = h('div', { class: 'previewbox dimtext' }, 'Building one frame…'), words = h('div', { class: 'sub' });
    const at = h('input', { type: 'number', value: 60, style: 'width:90px' });
    const show = guard(async () => {
      fill(pic, 'Building one frame…');
      const q = await fetch(`/api/layouts/${lay.id}/preview?session=${se.id}&at=${Number(at.value) || 0}`);
      if (!q.ok) { fill(pic, h('span', { class: 'bad' }, await q.text())); return; }
      fill(pic, h('img', { src: URL.createObjectURL(await q.blob()), class: 'previewimg' }));
    });
    modal(`${se.title}: a look`, [pic, h('div', { class: 'row' }, 'Seconds into the talk', at, h('button', { onclick: show }, 'Show')), words], h('button', { class: 'primary', onclick: closeModal }, 'Close'));
    show();
    guard(async () => {
      const p = await get(`/api/layouts/${lay.id}/plan?session=${se.id}`);
      fill(words, h('p', {}, `From ${p.from} for ${dur(p.seconds)}${p.card ? `, after ${p.card} s of title card` : ''}.`),
        p.parts.map((x) => h('div', {}, h('b', {}, x.kind === 'sound' ? 'Sound' : x.kind === 'art' ? 'Artwork (' + x.role + ')' : LAYER_KIND[x.kind] || x.kind), ': ', x.kind === 'sound' ? (x.from.join(', ') || 'none') : x.kind === 'art' ? x.from : `${x.from}: ${(x.files || []).join(', ') || 'nothing'}${x.black_flashes_held ? `; ${x.black_flashes_held} black flash(es) held over` : ''}`)),
        p.notes.map((n) => h('div', { class: 'warn' }, n)));
    })();
  };
  const build = (ids, again) => guard(async () => { const q = await api('POST', `/api/shows/${id}/render`, { layout_id: lay.id, session_ids: ids, again }); toast(q.queued + ' queued'); render(); });
  const built = r.built.filter((b) => (b.detail || {}).layout_id === lay.id), of = (sid) => built.find((b) => b.session_id === sid);
  const q = O.q.toLowerCase();
  const ses = r.sessions.filter((se) => !q || [se.title, se.speakers, spaceName(se.space_id), se.date].join(' ').toLowerCase().includes(q));
  const ready = r.sessions.filter((se) => se.cut), done = built.filter((b) => b.status === 'done'), bad = built.filter((b) => b.status === 'failed');
  const search = h('input', { placeholder: 'Search', value: O.q, oninput: () => { O.q = search.value; render(); } });
  const boxes = layers.map((l, k) => l.box ? { x: l.box[0], y: l.box[1], w: l.box[2], h: l.box[3], content: l.kind === 'art' ? 'art' : l.kind, name: layerWords(l, lay)[0] } : null).filter(Boolean);
  const stat = (b) => !b ? null : b.status === 'done' ? badge('built', 'good') : b.status === 'failed' ? badge('failed', 'bad') : b.status === 'running' ? badge('building', 'info') : badge(b.status, '');
  return [
    head('Outputs', 'Finished sessions built from their parts, bottom layer first. Each session is cut to its talk (Talks), every recording is put where its sound placed it on the day\'s clock, and one written-out ffmpeg command makes the file: the same parts give the same file.',
      r.layouts.length > 1 ? h('select', { onchange: (e) => { O.layout = Number(e.target.value); render(); } }, r.layouts.map((x) => h('option', { value: x.id, selected: x.id === lay.id }, x.name))) : null,
      h('button', { onclick: start }, 'New layout'), h('button', { onclick: settings }, 'Settings…'), h('button', { class: 'primary', onclick: build(null, false) }, 'Build every talk not built yet')),
    h('div', { class: 'row', style: 'align-items:flex-start;gap:24px' },
      frameDrawing([lay.width, lay.height], boxes),
      h('div', { style: 'flex:1' },
        h('table', {}, h('thead', {}, h('tr', {}, ['', 'Layer', 'What', 'Where', ''].map((t) => h('th', {}, t)))),
          h('tbody', {}, layers.map((l, k) => { const w = layerWords(l, lay); return h('tr', { class: 'click', onclick: () => editLayer(l, k) }, h('td', { class: 'dimtext' }, k + 1), h('td', {}, h('b', {}, w[0])), h('td', {}, w[1]), h('td', { class: 'mono' }, w[2]),
            h('td', {}, k > 0 ? h('button', { class: 'small', title: 'Lower', onclick: move(k, -1) }, '↑') : null, k < layers.length - 1 ? h('button', { class: 'small', title: 'Higher', onclick: move(k, 1) }, '↓') : null)); }))),
        h('div', { class: 'row' }, h('span', { class: 'dimtext' }, 'Add on top:'), Object.keys(LAYER_KIND).map((k) => h('button', { class: 'small', onclick: () => editLayer({ kind: k, from: 'auto', fit: k === 'slides' ? 'contain' : 'cover' }, null) }, LAYER_KIND[k].toLowerCase()))),
        h('p', { class: 'dimtext' }, `${lay.width}×${lay.height} at ${lay.fps} frames a second. Sound: ${opt.audio === 'voice' ? 'the voice track where there is one' : opt.audio === 'repaired' ? 'the repaired sound where there is one' : 'the recording\'s own'}. ${opt.card_seconds > 0 ? opt.card_seconds + ' s of title card ahead. ' : ''}Written to ${opt.folder}/${opt.name}.${opt.ext}`))),
    h('div', { class: 'tiles' }, [[r.sessions.length, 'sessions'], [ready.length, 'with a talk found', ready.length ? 'good' : ''], [done.length, 'built', done.length ? 'good' : ''], [bad.length, 'failed', bad.length ? 'bad' : '']].map(([n, l, k]) => h('div', { class: 'tile ' + (k || '') }, h('b', {}, n), h('span', {}, l)))),
    h('div', { class: 'row' }, search, h('span', { class: 'dimtext' }, `${ses.length} shown`)),
    h('table', {}, h('thead', {}, h('tr', {}, ['Session', 'Talk', 'Built', 'Notes', ''].map((t) => h('th', {}, t)))),
      h('tbody', {}, ses.map((se) => { const b = of(se.id), d = (b || {}).detail || {};
        return h('tr', {}, h('td', {}, h('b', {}, se.title), h('div', { class: 'sub' }, [se.date, (se.start_time || '').slice(0, 5), spaceName(se.space_id), se.speakers].filter(Boolean).join(' · '))),
          h('td', { class: 'mono' }, se.cut ? [sodTime(se.cut.start), '–', sodTime(se.cut.end), h('div', { class: 'sub' }, dur(se.cut.end - se.cut.start))] : h('span', { class: 'dimtext' }, 'not found: the slot')),
          h('td', {}, stat(b), b && b.status === 'done' ? h('div', { class: 'sub' }, `${dur(d.seconds)} · ${bytes(d.size)}`) : null),
          h('td', { class: 'sub' }, b && b.status === 'failed' ? h('span', { class: 'bad' }, b.error) : (d.notes || []).join(' · ')),
          h('td', { class: 'row' }, h('button', { class: 'small', onclick: () => look(se) }, 'Look'),
            b && b.status === 'done' ? h('button', { class: 'small', onclick: () => playOutput(se.title, `/api/outputs/${b.id}/file`, b.path) }, 'Play') : null,
            h('button', { class: 'small', onclick: build([se.id], true) }, b ? 'Again' : 'Build'))); }))),
  ];
};

// ------------------------------------------------------------------ what there is for each session
const RAG = { good: 'Green', warn: 'Amber', bad: 'Red', none: 'Grey' }, RAGRANK = { bad: 3, warn: 2, good: 1, none: 0 };
const dot = (state, title) => h('span', { class: 'rag ' + (state || 'none'), title: title || RAG[state] || '' });
let CHECKNAMES = null;
async function sessionDetail(row, cols) {
  CHECKNAMES = CHECKNAMES || Object.fromEntries((await get('/api/checks')).map((c) => [c.id, c.name]));
  const rec = (it) => h('button', { class: 'small', onclick: () => { closeModal(); openAsset(it.asset_id); } }, it.name);
  const item = (it) => {
    if (it.what === 'recording') return h('div', { class: 'row' }, rec(it), h('span', { class: 'sub' }, `${it.from}–${it.to}, placed ${it.placed}; ${dur(it.covers)} of the session`), h('button', { class: 'small', onclick: () => playOutput(it.name, `/api/assets/${it.asset_id}/file`, it.name) }, 'Play'));
    if (it.what === 'finding') return h('div', {}, h('div', { class: 'row' }, badge(it.confidence, it.confidence === 'high' ? 'bad' : 'warn'), h('b', {}, CHECKNAMES[it.check] || it.check), h('span', { class: 'sub' }, `${it.at} for ${it.seconds} s${it.window ? ', in the ' + it.window + ' box' : ''}`), rec(it)),
      it.snapshot ? h('img', { class: 'snap', src: '/api/snapshot/' + it.snapshot, title: 'before | during | after' }) : null);
    if (it.what === 'sound') return h('div', { class: 'row' }, h('span', {}, it.of), badge(it.status, it.status === 'failed' ? 'bad' : it.status === 'done' ? 'good' : ''),
      it.detail && it.detail.patched ? h('span', { class: 'sub' }, `${it.detail.patched.length} dropouts of ${it.detail.fault_ms} ms filled`) : null,
      it.detail && it.detail.lufs_out != null ? h('span', { class: 'sub' }, `${lufs(it.detail.lufs_in)} in, ${lufs(it.detail.lufs_out)} out, peak ${it.detail.peak_out} dBTP`) : null,
      it.status === 'done' ? h('button', { class: 'small', onclick: () => playOutput(baseName(it.path), `/api/outputs/${it.output_id}/file`, it.path, true) }, 'Play') : null);
    if (it.what === 'talk') return h('div', { class: 'sub' }, it.start != null ? `Starts ${sodTime(it.start)} (${it.start_edge || 'found'}), ends ${sodTime(it.end)} (${it.end_edge || 'found'}).` : '', it.note ? ' ' + it.note : '', it.found && it.found.note ? ' ' + it.found.note : '',
      it.found && it.found.quiet_below_db != null ? ` Silence is below ${it.found.quiet_below_db} dB.` : '');
    if (it.what === 'artwork') return h('div', {}, h('div', { class: 'row' }, h('img', { src: `/api/graphics/${it.graphic_id}/image`, class: 'artthumb' }), h('span', {}, it.name), h('span', { class: 'sub' }, it.role)),
      it.not_for ? h('div', { class: 'warn sub' }, it.not_for + '. Artwork is for a speaker and a title, not for a slot. If it is right after all, set its session again by hand on the Artwork page.') : null);
    if (it.what === 'output') return h('div', {}, h('div', { class: 'row' }, badge(it.status, it.status === 'failed' ? 'bad' : it.status === 'done' ? 'good' : 'info'), it.detail && it.detail.seconds ? h('span', { class: 'sub' }, `${dur(it.detail.seconds)} · ${bytes(it.detail.size)} · ${it.at || ''}`) : null,
      it.status === 'done' ? h('button', { class: 'small', onclick: () => playOutput(row.title, `/api/outputs/${it.output_id}/file`, it.path) }, 'Play') : null),
    behindWords(it, 'file'), h('div', { class: 'help mono' }, it.path || it.error || ''), ((it.detail || {}).notes || []).map((n) => h('div', { class: 'warn sub' }, n)));
    if (it.what === 'handoff') return h('div', {}, behindWords(it, 'folder'), h('div', { class: 'help mono' }, it.path || it.error || ''), ((it.detail || {}).files || []).map((n) => h('div', { class: 'sub mono' }, n)), ((it.detail || {}).notes || []).map((n) => h('div', { class: 'warn sub' }, n)));
    if (it.what === 'resolve') return h('div', {}, behindWords(it, 'timeline in Resolve'), resolveWords(it));
    return null;
  };
  modal(row.title, h('div', { class: 'detail' },
    h('p', { class: 'sub' }, [row.date, `${(row.start_time || '').slice(0, 5)}–${(row.end_time || '').slice(0, 5)}`, spaceName(row.space_id), row.speakers].filter(Boolean).join(' · '), h('br'), row.talk_found ? `The talk: ${row.from}–${row.to} (${dur(row.seconds)}).` : `The talk has not been found: judged on its slot, ${row.from}–${row.to}.`),
    cols.map((c) => { const cell = row.cells[c.key] || { state: 'none', text: '', items: [] }; return h('div', { class: 'dsec' }, h('div', { class: 'row' }, dot(cell.state), h('b', {}, c.label), h('span', { class: 'sub' }, cell.text || (cell.state === 'none' ? 'nothing' : ''))), (cell.items || []).map(item)); })),
  h('button', { class: 'primary', onclick: closeModal }, 'Close'));
}
PAGES.deliverables = async () => {
  const id = S.show.id, r = await get(`/api/shows/${id}/deliverables`), cols = r.columns;
  const B = S.board = S.board || { q: '', day: '', space: '', state: '', sort: 'when', dir: 1 };
  const q = B.q.toLowerCase();
  const rows = r.sessions.filter((x) => (!B.day || x.date === B.day) && (!B.space || String(x.space_id) === B.space) && (!B.state || x.state === B.state)
    && (!q || [x.title, x.speakers, spaceName(x.space_id), x.date, ...Object.values(x.cells).map((c) => c.text)].join(' ').toLowerCase().includes(q)));
  const key = (x) => B.sort === 'when' ? `${x.date} ${x.start_time} ${spaceName(x.space_id)}` : B.sort === 'session' ? (x.title || '').toLowerCase() : B.sort === 'space' ? spaceName(x.space_id) + x.date + x.start_time : B.sort === 'state' ? RAGRANK[x.state] : RAGRANK[(x.cells[B.sort] || {}).state || 'none'] * 1000 + ((x.cells[B.sort] || {}).text || '').length;
  rows.sort((a, b) => { const ka = key(a), kb = key(b); return (ka < kb ? -1 : ka > kb ? 1 : 0) * B.dir || (`${a.date} ${a.start_time}` < `${b.date} ${b.start_time}` ? -1 : 1); });
  const th = (k, label, help) => h('th', { class: 'sortable' + (B.sort === k ? ' on' : ''), title: help || '', onclick: () => { if (B.sort === k) B.dir = -B.dir; else { B.sort = k; B.dir = k === 'when' || k === 'session' || k === 'space' ? 1 : -1; } render(); } }, label, B.sort === k ? (B.dir > 0 ? ' ▲' : ' ▼') : '');
  const sel = (k, opts) => { const s = h('select', { onchange: () => { B[k] = s.value; render(); } }, opts.map(([v, l]) => h('option', { value: v, selected: B[k] === String(v) }, l))); return s; };
  const days = [...new Set(r.sessions.map((x) => x.date))].sort();
  const count = (st) => r.sessions.filter((x) => x.state === st).length;
  const search = h('input', { placeholder: 'Search sessions, speakers, findings', value: B.q, class: 'grow', oninput: () => { B.q = search.value; const p = search.selectionStart; render().then(() => { const n = document.querySelector('#boardsearch'); if (n) { n.focus(); n.setSelectionRange(p, p); } }); }, id: 'boardsearch' });
  const csv = () => {
    const esc = (v) => '"' + String(v == null ? '' : v).replace(/"/g, '""') + '"';
    const lines = [['Date', 'Start', 'End', 'Space', 'Session', 'Speakers', 'Talk from', 'Talk to', 'Overall', ...cols.flatMap((c) => [c.label, c.label + ' (detail)'])].map(esc).join(',')];
    for (const x of rows) lines.push([x.date, x.start_time, x.end_time, spaceName(x.space_id), x.title, x.speakers, x.from, x.to, RAG[x.state], ...cols.flatMap((c) => { const cell = x.cells[c.key] || {}; return [RAG[cell.state || 'none'], cell.text || '']; })].map(esc).join(','));
    const a = h('a', { href: URL.createObjectURL(new Blob([lines.join('\r\n')], { type: 'text/csv' })), download: `${S.show.name || 'show'} deliverables.csv` }); document.body.append(a); a.click(); a.remove();
  };
  return [
    head('Deliverables', 'Every session and what there is for it. Green: there, and nothing found. Amber: there, but something wants a look. Red: missing or failed. Grey: not expected, or not done yet. Click a column to sort by it, a session to see each recording, finding and file behind its colours.',
      h('button', { onclick: csv }, 'Download as CSV')),
    h('div', { class: 'tiles' }, [['', r.sessions.length, 'sessions'], ['good', count('good'), 'all green'], ['warn', count('warn'), 'want a look'], ['bad', count('bad'), 'missing something']]
      .map(([k, n, l]) => h('div', { class: 'tile click ' + (k || '') + (B.state === k ? ' on' : ''), onclick: () => { B.state = k; render(); } }, h('b', {}, n), h('span', {}, l)))),
    h('div', { class: 'row' }, search, sel('day', [['', 'Every day'], ...days.map((d) => [d, d])]), sel('space', [['', 'Every space'], ...S.spaces.map((x) => [x.id, x.name])]),
      sel('state', [['', 'Every colour'], ['bad', 'Red'], ['warn', 'Amber'], ['good', 'Green'], ['none', 'Grey']]), h('span', { class: 'dimtext' }, `${rows.length} shown`)),
    r.sessions.length ? h('div', { class: 'boardwrap' }, h('table', { class: 'board' },
      h('thead', {}, h('tr', {}, th('state', ''), th('when', 'When'), th('space', 'Space'), th('session', 'Session'), cols.map((c) => th(c.key, c.label, c.help)))),
      h('tbody', {}, rows.map((x) => h('tr', { class: 'click', onclick: () => sessionDetail(x, cols) },
        h('td', {}, dot(x.state)), h('td', { class: 'mono' }, x.date.slice(5), ' ', (x.start_time || '').slice(0, 5)), h('td', {}, spaceName(x.space_id)),
        h('td', { title: x.changed || '' }, h('b', {}, x.title), x.cancelled ? [' ', badge(x.off || 'cancelled', 'warn')] : x.changed ? [' ', badge('changed', 'info')] : null, h('div', { class: 'sub' }, x.speakers)),
        cols.map((c) => { const cell = x.cells[c.key] || { state: 'none', text: '' }; return h('td', { class: 'ragcell', title: cell.text }, dot(cell.state), h('span', { class: 'sub' }, cell.text)); }))))))
      : h('div', { class: 'card dimtext' }, 'No sessions with a space, a date and a time yet.'),
  ];
};

// ------------------------------------------------------------------ what is handed on
const LIBRARY = { current: 'the project library Resolve has open', disk: 'a local project library', server: 'a project server', cloud: 'Blackmagic Cloud' };
const libWords = (d) => !d ? '' : `${d.DbType === 'PostgreSQL' ? 'project server' : 'local library'} “${d.DbName}”${d.IpAddress ? ' at ' + d.IpAddress : ''}`;
// What Resolve said of one session's timeline.
function resolveWords(o) {
  const d = o.detail || {}, t = d.timeline || {};
  if (o.status === 'failed' || o.status === 'unknown') return h('div', { class: 'warn sub' }, o.error || o.status);
  if (o.status !== 'done') return h('div', { class: 'sub' }, o.status);
  return h('div', {},
    h('div', { class: 'sub' }, `Project “${d.project}” (${d.project_was}) in the ${libWords(d.library)}. Timeline “${t.name}”: ${t.status}` + (t.clips ? `, ${t.clips} clips, ${t.markers} markers, ${(t.tracks || {}).video} video and ${(t.tracks || {}).audio} sound tracks` : '') + `; from ${d.source}. ${d.saved ? 'Saved.' : 'NOT saved.'}` + (d.exported ? ` Project file written to ${d.exported}.` : '')),
    readBackWords(t),
    (d.notes || []).map((n) => h('div', { class: 'warn sub' }, n)), h('div', { class: 'help' }, `Resolve ${d.version || ''} · ${o.at || ''}`));
}
// What reading a timeline back from Resolve found: its clips against what was asked for, and its switches.
function readBackWords(t) {
  const b = t.read_back, sw = t.switches || {};
  if (!b) return null;
  const bad = (b.wrong || []).length + (b.more_wrong || 0), off = (sw.not_as_asked || []).length;
  return h('div', { class: bad || off ? 'warn sub' : 'sub' },
    `Read back from Resolve: ${b.as_asked} of ${b.asked} clips are where they were asked to be` + (bad ? `, ${bad} not:` : '.') + ((sw.off || []).length ? ` Switched off: ${sw.off.join(', ')}.` : ''),
    bad ? h('ul', {}, (b.wrong || []).map((w) => h('li', {}, w)), b.more_wrong ? h('li', {}, `and ${b.more_wrong} more`) : null) : null,
    off ? h('div', {}, `Not switched as asked: ${sw.not_as_asked.join(', ')}.`) : null,
    !t.marks ? null : h('div', {}, t.marks.state === 'gone' ? 'The In and Out marks have gone (a restart of Resolve clears them): “Put In/Out marks back” sets them again.'
      : t.marks.state === 'moved' ? 'The In and Out marks are not where Wyvern set them: somebody has moved them, and they are left.'
      : t.marks.set === false ? 'The In and Out marks could not be set round the programme.' : 'The In and Out marks are round the programme.'));
}
PAGES.handoff = async () => {
  const id = S.show.id, r = await get(`/api/shows/${id}/handoff`), ses = r.sessions, st = r.settings;
  const H = S.hand = S.hand || { q: '', status: null };
  const save = (key, v) => api('PUT', `/api/shows/${id}/finish`, { [key]: v });
  const queue = (what, body, word) => guard(async () => { const q = await api('POST', `/api/shows/${id}/${what}`, body); toast(q.queued ? `${q.queued} ${word}` : 'Nothing to do'); render(); });
  const folderSettings = () => formDialog('The editor\'s folders', [
    { key: 'folder', label: 'Where', help: 'Inside the show folder; each session gets a folder of its own under it. {daynum}, {date}, {space} and {space_code} are filled in.' },
    { key: 'media', label: 'The session\'s files', type: 'select', options: [['clone', 'Put them in its folder (clones: no more room is used on the same disk)'], ['none', 'Leave them where they are; the timelines point at them']] },
    { key: 'patches', label: 'Slide patches', type: 'check', help: 'Make a short clip for each burst of black flashes in the slide box: the programme\'s own frames, with the box held on its last good frame.' }],
  st.handoff, (v) => save('handoff', { ...st.handoff, ...v, patches: !!v.patches }));
  // a kind of finding nobody has looked at yet is a place to look, and the editor's notes say so
  const looked = (k) => guard(async () => {
    const seen = (st.handoff.seen || []).filter((x) => x !== k.id);
    if (!k.seen) seen.push(k.id);
    await save('handoff', { ...st.handoff, seen });
    toast(k.seen ? 'Marked as not looked at' : 'Marked as looked at'); render();
  });
  const resolveSettings = () => formDialog('DaVinci Resolve', [
    { key: 'library', label: 'Project library', type: 'select', options: [['current', 'Whichever Resolve has open'], ['disk', 'A local library, by name'], ['server', 'A project server'], ['cloud', 'Blackmagic Cloud']],
      help: 'A library Resolve has not been connected to cannot be opened from here: connect once in Resolve\'s Project Manager. For Blackmagic Cloud, sign in and open the cloud library in Resolve first.' },
    { key: 'library_name', label: 'Library name', help: 'For a local library or a project server: its name as the Project Manager shows it.' },
    { key: 'server', label: 'Server address', placeholder: '10.0.0.20', help: 'For a project server.' },
    { key: 'project', label: 'Project', placeholder: S.show.name, help: 'Empty: the show\'s name. {date}, {daynum} and {space} make a project a day or a room. It is opened if it is there and created if it is not.' },
    { key: 'folder', label: 'Folder in the library', placeholder: '2026/Conferences', help: 'Made if it is not there. Not used for Blackmagic Cloud.' },
    { key: 'template', label: 'Start a new project from', placeholder: '/path/to/house style.drp', help: 'A project file with your settings, bins and grades. Only used when the project does not exist yet.' },
    { key: 'export', label: 'Write a project file to', placeholder: '07_HANDOFF/Resolve', help: 'A folder or a .drp file, for a machine that is not on this library. Inside the show folder unless it starts at the root.' },
    { key: 'cloud_media', label: 'Cloud: media folder', help: 'Blackmagic Cloud projects need a folder on this computer for their media.' },
    { key: 'cloud_collab', label: 'Cloud: collaboration', type: 'check' },
    { key: 'cloud_sync', label: 'Cloud: sync', type: 'select', options: [['none', 'Nothing'], ['proxy', 'Proxies only'], ['all', 'Proxies and originals']] },
    { key: 'replace', label: 'A timeline already there', type: 'check', help: 'Ticked: it is replaced, after the project has been written to a file in Wyvern\'s data folder. Not ticked: it is left as it is, with whatever the editor has done to it. A timeline Wyvern started and did not finish is always cleared and built again.' },
    { key: 'take_over', label: 'May close the project that is open', type: 'check', help: 'Resolve has one project open at a time. Ticked: Wyvern saves and closes whatever is open to open this show\'s project, or to switch project library. Not ticked: it stops and says so, and nothing in Resolve changes.' },
    { key: 'source', label: 'Point Resolve at', type: 'select', options: [['folders', 'The editor\'s folders, where they have been made (patch clips included)'], ['storage', 'The recordings where they are filed (no patch clips)']],
      help: 'A Blackmagic Cloud project that syncs proxies writes a Proxy folder beside every file Resolve is shown. Wyvern leaves those folders out of what it copies and counts.' },
    { key: 'limit_min', label: 'Minutes to wait for one timeline', type: 'number', help: 'A call Resolve swallows never comes back. After this long Wyvern stops waiting and marks the session "not known": the timeline carries a mark that it was not finished, and sending the session again clears it and builds it afresh.' },
    { key: 'python', label: 'Python', placeholder: r.python ? r.python.path : 'python3', help: r.python ? (r.python.own ? 'Resolve\'s own Python was found and is used.' : 'Resolve\'s own Python was not found: this one is told where Resolve\'s scripting module is.') : 'No Python was found on this computer.' }],
  st.resolve, (v) => save('resolve', { ...v, cloud_collab: !!v.cloud_collab, replace: !!v.replace, take_over: !!v.take_over, limit_min: Number(v.limit_min) || 30 }));
  const backupSettings = () => formDialog('One copy of every recording', [
    { key: 'folder', label: 'Where', help: 'Inside the show folder.' },
    { key: 'final', label: 'Days that are final', placeholder: 'Day 1, Day 2', help: 'A final day is never touched again, whatever changes in the schedule. ' + r.days.map((d) => `${d.day} is ${d.date}`).join(', ') + '.' }],
  { folder: st.backup.folder, final: (st.backup.final_days || []).join(', ') }, (v) => save('backup', { folder: v.folder, final_days: v.final.split(',').map((x) => x.trim()).filter(Boolean) }));
  // ---- Final Cut Pro: what is new, sent as it comes
  const fc = st.finalcut || {};
  const finalcutSettings = () => formDialog('Final Cut Pro', [
    { key: 'on', label: 'Keep Final Cut up to date', type: 'check', help: 'Ticked: each recording is sent to Final Cut once it is filed and inspected, as a clip of the show\'s event, with keywords for its session and type and markers where something was found. Only what is new goes each time. A recording that changes after it was sent (filed again, or something new found) is listed here and sent only when asked: Final Cut asks before it takes in a clip it already has.' },
    { key: 'library', label: 'Library', placeholder: '/Users/me/Movies/Show.fcpbundle', help: 'The Final Cut library to keep up to date, on this computer. If there is none there, Final Cut makes one. Empty: Final Cut asks which library each time.' },
    { key: 'timelines', label: 'Send each session\'s timeline', type: 'check', help: 'Each time an editor\'s folder is made, its timeline goes to Final Cut as a project of its own: “v1”, then “v2” when it is made again. Final Cut cannot change a project from outside, so one an editor has worked on is never touched. Folders made before this was ticked send their timelines when it is.' },
    { key: 'send', label: 'Open the updates in Final Cut', type: 'check', help: 'Not ticked, or on a computer without Final Cut: the updates are only written, to be opened there by hand (File > Import > XML), in the order they were made.' },
    { key: 'folder', label: 'Keep the updates in', help: 'Inside the show folder. Every update is a file of its own, kept.' }],
  fc, async (v) => {
    const got = await save('finalcut', { ...fc, ...v, on: !!v.on, timelines: !!v.timelines, send: !!v.send }), f = got.finalcut || {};
    if (f.sent) toast(`${f.sent} timeline${f.sent === 1 ? '' : 's'} of editors' folders already made sent to Final Cut`);
    if (f.waiting) toast(`${f.waiting} folder${f.waiting === 1 ? ' was' : 's were'} made before Wyvern kept their timelines: make ${f.waiting === 1 ? 'it' : 'them'} again to send ${f.waiting === 1 ? 'its timeline' : 'their timelines'}`);
  });
  const fcWords = (o) => {
    const d = o.detail || {};
    const what = o.session_id ? (d.project || o.label) : ([(d.new || []).length ? `${d.new.length} new` : null, (d.changed || []).length ? `${d.changed.length} changed` : null].filter(Boolean).join(', ') || (d.forgotten ? 'everything to be sent again' : 'recordings'));
    return h('tr', {}, h('td', { class: 'nowrap' }, (o.at || '').replace('T', ' ').slice(0, 19)), h('td', {}, o.session_id ? 'Timeline ' : 'Recordings: ', what),
      h('td', {}, o.status === 'done' ? badge(d.forgotten ? 'reset' : d.opened ? 'opened in Final Cut' : 'written', d.opened || d.forgotten ? 'good' : 'info') : o.status === 'failed' ? badge('failed', 'bad') : badge(o.status, 'info'), o.error ? h('div', { class: 'sub' }, o.error) : null),
      h('td', { class: 'sub' }, (o.path || '').split('/').pop()));
  };
  const check = guard(async () => { H.status = { asking: true }; render(); try { H.status = await get(`/api/shows/${id}/resolve/status`); } catch (e) { H.status = { ok: false, error: e.message || String(e) }; } render(); });
  // ---- copies out to drives
  const dv = st.deliver, drivesText = (dv.drives || []).map((d) => `${d.name} | ${d.path} | ${(d.what || ['backup', 'handoff']).join(', ')}`).join('\n');
  const deliverSettings = () => formDialog('Copies out to drives', [
    { key: 'drives', label: 'Drives', type: 'textarea', placeholder: 'Client A | /Volumes/CLIENT A/Show | backup, handoff\nEditor | /Volumes/EDIT 4TB/Show | handoff',
      help: 'A line a drive: a name, the folder on the drive to copy into, and what goes there (backup: the one copy of every recording; handoff: the editor\'s folders). The folder must already be there: a drive that is not plugged in is never written to somewhere else.' },
    { key: 'auto', label: 'Start a copy as soon as something is ready', type: 'check', help: 'Ticked: when the one-copy folder has been brought up to date and proved, or an editor\'s folder has been made, what is new goes to every drive that takes it, without being asked.' },
    { key: 'quiet_s', label: 'Seconds of quiet before writing', type: 'number', help: 'If another program (OffShoot, Finder, a copy of yours) has files open where a copy is going, Wyvern waits until nothing has been open there for this long.' },
    { key: 'small_mb', label: 'Send a changed note again up to (MB)', type: 'number', help: 'A note, a list or a timeline that has changed is sent again. Anything else on a drive that is another size from the file here is left alone and listed.' }],
  { drives: drivesText, auto: dv.auto, quiet_s: dv.quiet_s, small_mb: dv.small_mb }, (v) => save('deliver', {
    drives: String(v.drives || '').split('\n').map((l) => l.split('|').map((x) => x.trim())).filter((p) => p[0] && p[1]).map((p) => ({ name: p[0], path: p[1], what: (p[2] || 'backup, handoff').split(',').map((x) => x.trim().toLowerCase()).filter((x) => ['backup', 'handoff'].includes(x)) })),
    auto: !!v.auto, quiet_s: Number(v.quiet_s) || 0, small_mb: Number(v.small_mb) || 8 }));
  if (!H.deliver || H.deliverFor !== id) { H.deliver = { asking: true }; H.deliverFor = id; get(`/api/shows/${id}/deliver`).then((d) => { H.deliver = d; render(); }).catch((e) => { H.deliver = { error: e.message || String(e) }; render(); }); }
  const again = () => { H.deliver = null; render(); };
  const WHAT = { backup: 'the one copy of every recording', handoff: 'the editor\'s folders' };
  const took = (s) => s >= 3600 ? `${Math.floor(s / 3600)} h ${Math.round((s % 3600) / 60)} min` : s >= 90 ? `${Math.round(s / 60)} min` : `${Math.round(s)} s`;
  const sendTo = (name, what) => guard(async () => { const g = await api('POST', `/api/shows/${id}/deliver/send`, what ? { drive: name, what } : { drive: name }); toast(g.queued ? 'Copy queued' : 'Nothing has been made to send yet'); again(); });
  const checkDrive = (name) => guard(async () => {
    toast('Looking at the drive…');
    const got = await api('POST', `/api/shows/${id}/deliver/check`, { drive: name });
    modal(`Where ${name} stands`, h('div', { class: 'detail', style: 'overflow-wrap:anywhere' }, (got.checks || []).map((c) => h('div', { style: 'margin-bottom:14px' },
      h('b', {}, WHAT[c.what] || c.what), h('div', { class: 'help mono', style: 'white-space:normal;overflow-wrap:anywhere' }, c.dst || ''),
      !c.parts ? h('div', { class: 'sub' }, c.state) : [
        h('div', { class: c.to_go_files ? 'sub' : (c.left || []).length ? 'warn sub' : 'sub good' }, c.to_go_files ? `${c.to_go_files} of ${c.files} files still to go, ${bytes(c.to_go_bytes)}` + (c.eta_s ? `: about ${took(c.eta_s)} at ${Math.round(c.rate / 1e6)} MB/s${c.rate_measured ? ', the rate last measured on this drive' : ', the most its link allows'}` : '') + '.' : (c.left || []).length ? `Nothing more to send: ${c.files - c.left.length} of ${c.files} files are on the drive at their own sizes. ${c.left.length === 1 ? 'One is' : c.left.length + ' are'} there at another size and ${c.left.length === 1 ? 'has' : 'have'} been left alone (below): what is on the drive under ${c.left.length === 1 ? 'that name is' : 'those names are'} not what is here.`
          : `Complete: all ${c.files} files, ${bytes(c.bytes)}, are on the drive at their own sizes.`),
        c.fits === false ? h('div', { class: 'warn sub' }, `It does not fit: ${bytes(c.free)} free on the drive. Nothing will be copied until there is room.`) : null,
        c.link && c.link.words ? h('div', { class: 'warn sub' }, c.link.words) : null,
        h('table', {}, h('tbody', {}, c.parts.map((p) => h('tr', {}, h('td', {}, p.name), h('td', {}, badge(p.state, p.state === 'complete' ? 'good' : p.state === 'not started' ? 'info' : 'warn')),
          h('td', { class: 'sub' }, p.to_go_files ? `${p.to_go_files} of ${p.files} files, ${bytes(p.to_go_bytes)} to go` + (p.eta_s ? `, about ${took(p.eta_s)}` : '') : `${p.files} files, ${bytes(p.bytes)}`),
          h('td', { class: 'sub' }, (p.being_made || []).length ? `${p.being_made.length} folder${p.being_made.length > 1 ? 's' : ''} still being made` : ''))))),
        (c.left || []).length ? h('div', { class: 'warn sub' }, 'On the drive at another size, and left alone:', h('ul', {}, c.left.slice(0, 20).map((l) => h('li', { class: 'mono', style: 'white-space:normal;overflow-wrap:anywhere' }, l)), c.left.length > 20 ? h('li', {}, `and ${c.left.length - 20} more`) : null)) : null]))),
      h('button', { class: 'primary', onclick: closeModal }, 'Close'));
  });
  const sentWords = (o) => {
    const d = o.detail || {}, w = WHAT[d.what] || d.what;
    if (o.job_status === 'queued') return h('div', { class: 'sub' }, badge('queued', 'info'), ` ${w}`);
    if (o.job_status === 'running' || o.status === 'running') return h('div', { class: 'sub' }, badge('copying', 'info'), ` ${w}: ${o.job_message || ''}`);
    if (d.copied == null) return h('div', { class: 'sub' }, badge(o.status === 'cancelled' ? 'stopped' : o.status, o.status === 'failed' ? 'bad' : 'warn'), ` ${w}: ` + (o.status === 'cancelled' ? 'stopped before it finished. Every file that reached the drive under its name is whole; “Where it stands” says what is still to go.' : (o.error || '')) + ` · ${(o.at || '').replace('T', ' ')}`);
    const lists = [[d.new_folders, 'Folders that are new on the drive', ''], [d.set_aside, 'Given their OLD name on the drive, as they were here', ''], [d.replaced, 'Sent again because they had changed, or were there empty', ''], [d.left, 'On the drive at another size, and left alone', 'warn'], [(d.failed || []).map((x) => `${x.file}: ${x.error}`), 'Could not be copied', 'warn'], [d.being_made, 'Passed over, still being made', 'warn']];
    return h('div', { class: 'sub' }, badge(o.status === 'done' ? ((d.left || []).length ? 'sent, some left alone' : 'sent') : o.status, o.status === 'done' ? ((d.left || []).length ? 'warn' : 'good') : o.status === 'failed' ? 'bad' : 'info'),
      ` ${w}: ` + (o.status === 'failed' && !d.files ? (o.error || '') : `${d.copied} copied and read back from the drive (${bytes(d.bytes)}${d.rate ? `, ${Math.round(d.rate / 1e6)} MB/s` : ''}), ${d.there} already there`) + ` · ${(o.at || '').replace('T', ' ')}`,
      lists.filter(([l]) => (l || []).length).map(([l, t, k]) => h('details', { class: k }, h('summary', {}, `${t}: ${l.length}`), h('ul', {}, l.slice(0, 60).map((x) => h('li', { class: 'mono' }, x)), l.length > 60 ? h('li', {}, `and ${l.length - 60} more`) : null))));
  };
  // a drive that has left: what it held when the last copy to it ended, and updates made for it since
  const makeUpdate = (name) => guard(async () => { await api('POST', `/api/shows/${id}/deliver/update`, { drive: name }); toast('Update queued'); again(); });
  // A link that cannot be the transfer's (the clipboard held something else) is questioned in the dialog, which
  // stays open; Save again with the same link notes it as given.
  const markSent = (o) => () => {
    let doubted = null, said = null;
    const f = formDialog(`Update ${o.detail.n} for ${o.detail.drive}: where it went`, [
      { key: 'route', label: 'Sent by', placeholder: 'WeTransfer, a courier, by hand' },
      { key: 'to', label: 'To', placeholder: 'who it went to' },
      { key: 'link', label: 'Link', placeholder: 'the link the transfer gave, if there is one' },
      { key: 'note', label: 'Note' }], {}, async (v) => {
      const link = (v.link || '').trim();
      const r = await api('POST', `/api/outputs/${o.id}/sent`, { ...v, sure: doubted !== null && doubted === link });
      if (said) { said.remove(); said = null; }
      if (r.doubt) {
        doubted = link;
        said = h('div', { class: 'warn', style: 'grid-column: 1 / -1' }, `${r.doubt} Copy the link again and paste it here. If this is the right link, press Save again.`);
        f.grid.appendChild(said);
        throw new Error('Not noted yet: look at the link');
      }
      toast('Noted'); again();
    });
  };
  const updateWords = (o) => {
    const d = o.detail || {}, w = WHAT[d.what] || d.what;
    if (o.job_status === 'queued') return h('div', { class: 'sub' }, badge('queued', 'info'), ` update of ${w}`);
    if (o.job_status === 'running' || o.status === 'running') return h('div', { class: 'sub' }, badge('making', 'info'), ` update of ${w}: ${o.job_message || ''}`);
    if (o.status !== 'done') return h('div', { class: 'sub' }, badge(o.status === 'cancelled' ? 'stopped' : o.status, o.status === 'failed' ? 'bad' : 'warn'), ` update of ${w}: ${o.error || ''}`);
    if (!d.count) return h('div', { class: 'sub' }, badge('nothing to send', 'good'), ` ${w}: nothing has been made or changed since the copy that ended ${((d.basis || {}).at || '').replace('T', ' ')}` + ((d.basis || {}).updates ? ' and the updates since' : '') + ` · looked ${(o.at || '').replace('T', ' ')}`);
    return h('div', { class: 'sub' }, badge(`update ${d.n}`, (d.sent || []).length ? 'good' : 'warn'), ` ${w}: ${d.count} file(s), ${bytes(d.bytes)} (${d.new} new, ${d.count - d.new} in place of the one on the drive) · ${(o.at || '').replace('T', ' ')} `,
      h('button', { class: 'small', onclick: markSent(o) }, 'Sent…'),
      h('div', { class: 'help mono' }, o.path || ''),
      (d.being_made || []).length ? h('div', { class: 'warn' }, `Not in it, still being made: ${d.being_made.join('; ')}`) : null,
      (d.sent || []).length ? d.sent.map((x) => h('div', {}, `Sent${x.route ? ' by ' + x.route : ''}${x.to ? ' to ' + x.to : ''} · ${(x.at || '').replace('T', ' ')}${x.note ? ' · ' + x.note : ''}`, x.link ? h('div', { class: 'mono' }, x.link) : null, x.doubt ? h('div', { class: 'warn' }, `Noted as given. ${x.doubt}`) : null))
        : h('div', { class: 'dimtext' }, 'Not marked as sent yet. The READ ME beside the zip says how it goes onto the drive.'));
  };
  const heldWords = (d) => {
    const last = {};
    for (const o of d.sent) if ((o.detail || {}).held && o.detail.held.at) last[o.detail.what] = o.detail.held;
    const bad = d.sent.filter((o) => (o.detail || {}).held && o.detail.held.error).map((o) => o.detail.held.error);
    return [Object.entries(last).map(([w, x]) => h('div', { class: 'sub' }, `When the last copy of ${WHAT[w] || w} ended the drive held ${x.count} file(s), ${bytes(x.bytes)}: recorded ${(x.at || '').replace('T', ' ')}.`)),
      bad.length ? h('div', { class: 'warn sub' }, bad[bad.length - 1]) : null];
  };
  const tonight = guard(async () => {
    const g = await api('POST', `/api/shows/${id}/deliver/tonight`, {});
    toast(`Queued: the one copy of every recording, then ${g.folders} editor's folder${g.folders === 1 ? '' : 's'}.` + (g.auto ? ' Each goes to the drives as it is ready.' : ' Copies to drives are started by hand.') + (g.waiting ? ` ${g.waiting} late file${g.waiting === 1 ? ' waits' : 's wait'} for a final day.` : ''));
    again();
  });
  // ---- the one copy: a line a day
  const addLate = (day) => guard(async () => {
    const w = await get(`/api/shows/${id}/backup/waiting`), d = (w.days || []).find((x) => x.day === day);
    if (!d || !d.files) { toast(`Nothing waits for ${day}`); return; }
    const n = `${d.files} file${d.files > 1 ? 's' : ''}`;
    modal(`${day} is final. Add what has come in since?`, h('div', { class: 'detail' },
      h('p', {}, `${n} (${bytes(d.bytes)}) would be added. Nothing that is in ${day} now is moved, renamed or written over. The day is proved again afterwards, and stays final.`),
      d.new_folders.length ? h('div', { class: 'sub' }, 'Folders that would be new:', h('ul', {}, d.new_folders.map((f) => h('li', { class: 'mono' }, f)))) : h('div', { class: 'sub' }, 'No folder would be new: the files go into folders that are already there.'),
      h('details', {}, h('summary', {}, 'The files'), h('ul', {}, d.paths.slice(0, 80).map((p) => h('li', { class: 'mono' }, p)), d.paths.length > 80 ? h('li', {}, `and ${d.paths.length - 80} more`) : null))),
    [h('button', { onclick: closeModal }, 'Not now'), h('button', { class: 'primary', onclick: guard(async () => { await api('POST', `/api/shows/${id}/backup/add`, { day, files: d.files }); closeModal(); toast('Queued'); render(); }) }, `Add ${n} to ${day}`)]);
  });
  const postB = (path, body, said) => guard(async () => { await api('POST', `/api/shows/${id}/backup/${path}`, body); toast(said); render(); });
  const showFolder = (se) => {
    const o = se.handoff, d = o.detail || {};
    const view = (name) => guard(async () => { const t = await (await fetch(`/api/outputs/${o.id}/text?name=${encodeURIComponent(name)}`)).text(); modal(name, h('pre', { class: 'filetext' }, t), h('button', { class: 'primary', onclick: closeModal }, 'Close')); });
    modal(se.name, h('div', { class: 'detail' },
      h('div', { class: 'help mono' }, o.path || o.error || o.status),
      (d.notes || []).map((n) => h('div', { class: 'warn sub' }, n)),
      d.tracks ? h('p', { class: 'sub' }, d.tracks.map((t) => `${t.name} (${t.clips})`).join(' · ') + ` · ${d.markers} markers`) : null,
      (d.files || []).map((n) => h('div', { class: 'row' }, h('button', { class: 'small', onclick: view(n) }, 'Read'), h('span', { class: 'mono sub' }, n)))),
    h('button', { class: 'primary', onclick: closeModal }, 'Close'));
  };
  const amber = (o) => { const t = (o.detail || {}).timeline || {}; return (t.not_placed || []).length || ((t.read_back || {}).wrong || []).length || ((t.switches || {}).not_as_asked || []).length; };
  const stat = (o, good) => !o ? h('span', { class: 'dimtext' }, '—') : badge(o.status === 'done' ? good(o) : o.status === 'unknown' ? 'not known' : o.status, o.status === 'done' ? amber(o) ? 'warn' : 'good' : o.status === 'failed' ? 'bad' : o.status === 'unknown' ? 'warn' : 'info');
  // a restart of Resolve can clear the In and Out marks of every timeline: what they were is kept here
  const putMarks = guard(async () => {
    toast('Asking Resolve…');
    const got = await api('POST', `/api/shows/${id}/resolve/marks`, {}), by = {};
    for (const t of got.timelines || []) (by[t.state] = by[t.state] || []).push(t.name);
    const words = { 'put back': 'Had none: put back', there: 'There, as Wyvern set them', 'moved by hand: left alone': 'There, and not where Wyvern set them: left alone', 'not there': 'No such timeline in the project', 'in another project': 'In a project that is not the one open', 'not finished by Wyvern: left alone': 'Not a timeline Wyvern finished: left alone', 'could not be set': 'Could not be set' };
    modal('In and Out marks', h('div', {}, h('div', { class: 'sub' }, `Project “${got.project || 'none open'}”. ${got.put_back} put back` + (got.put_back ? (got.saved ? ', and the project saved.' : ', and Resolve did NOT save the project: save it there.') : '.')),
      Object.entries(by).map(([k, l]) => h('details', { open: k === 'could not be set' || k === 'put back' }, h('summary', {}, `${words[k] || k}: ${l.length}`), h('ul', {}, l.map((x) => h('li', { class: 'mono' }, x)))))),
      h('button', { class: 'primary', onclick: closeModal }, 'Close'));
  });
  const readBack = (se) => guard(async () => {
    toast('Asking Resolve…');
    const got = await api('POST', `/api/sessions/${se.id}/resolve/check`, {}), t = got.timeline || {};
    modal(se.name, h('div', {}, h('div', { class: 'sub' }, t.status === 'not there' ? `There is no timeline “${t.name}” in the project “${got.project}”.` : `Timeline “${t.name}” in “${got.project}”: ${t.status}. ` + (t.built_by === 'built' ? 'Wyvern finished building it.' : t.built_by === 'building' ? 'Wyvern started it and did not finish.' : 'It carries no mark of Wyvern\'s.')), readBackWords(t)),
      h('button', { class: 'primary', onclick: closeModal }, 'Close'));
  });
  const q = H.q.toLowerCase(), shown = ses.filter((x) => !q || [x.title, x.speakers, x.name, x.date, spaceName(x.space_id)].join(' ').toLowerCase().includes(q));
  const row = (se) => h('tr', {},
    h('td', {}, h('b', {}, se.title), chip(se), h('div', { class: 'sub' }, [se.date, (se.start_time || '').slice(0, 5), spaceName(se.space_id), se.speakers].filter(Boolean).join(' · '))),
    h('td', { class: 'mono sub' }, se.name),
    h('td', { class: 'nowrap' }, se.programme ? [stat(se.handoff, (o) => (o.detail.patches ? `made, ${o.detail.patches} patch${o.detail.patches > 1 ? 'es' : ''}` : 'made')), ' ',
      se.handoff && ['done', 'failed'].includes(se.handoff.status) ? h('button', { class: 'small', onclick: () => showFolder(se) }, 'Look') : null, ' ',
      h('button', { class: 'small', onclick: queue('handoff', { session_ids: [se.id] }, 'queued') }, se.handoff ? 'Again' : 'Make')] : h('span', { class: 'dimtext' }, 'no programme recording')),
    h('td', { class: 'nowrap' }, se.programme ? [stat(se.resolve, (o) => ((o.detail || {}).timeline || {}).status || 'built'), ' ',
      se.resolve && ['done', 'failed', 'unknown'].includes(se.resolve.status) ? h('button', { class: 'small', onclick: () => modal(se.name, resolveWords(se.resolve), h('button', { class: 'primary', onclick: closeModal }, 'Close')) }, 'Look') : null, ' ',
      se.resolve && ['done', 'unknown'].includes(se.resolve.status) ? h('button', { class: 'small', title: 'Read the timeline back from Resolve and compare it with what was asked for. Changes nothing.', onclick: readBack(se) }, 'Read back') : null, ' ',
      h('button', { class: 'small', onclick: queue('resolve', { session_ids: [se.id] }, 'queued') }, se.resolve ? 'Again' : 'Send')] : null));
  const rec = ses.filter((x) => x.programme), made = ses.filter((x) => x.handoff && x.handoff.status === 'done'), sent = ses.filter((x) => x.resolve && x.resolve.status === 'done');
  const failed = ses.filter((x) => (x.handoff && x.handoff.status === 'failed') || (x.resolve && ['failed', 'unknown'].includes(x.resolve.status)));
  const chip = (se) => se.cancelled ? [' ', badge(offWords(se), 'warn')] : se.was ? [' ', badge('changed', 'info')] : null;
  const rs = st.resolve, S_ = H.status, b = r.backup, bd = (b || {}).detail || {};
  const where = `${LIBRARY[rs.library] || rs.library}${rs.library_name ? ' “' + rs.library_name + '”' : ''}${rs.server ? ' at ' + rs.server : ''}, project “${rs.project || S.show.name}”${rs.folder ? ' in ' + rs.folder : ''}`;
  return [
    head('Hand-off', 'What goes to whoever finishes the job. Each session gets a folder with its recordings, repaired sound, voice track and artwork, patch clips for the black flashes in its slide box, notes on what was found, and its timeline for Final Cut Pro (which Resolve also reads), for Premiere Pro, and as cut lists. The same timeline can be built straight into a DaVinci Resolve project.',
      h('a', { class: 'btn', href: `/api/shows/${id}/deliverables.xlsx` }, 'Status sheet (.xlsx)')),
    h('div', { class: 'tiles' }, [[rec.length, 'sessions with a programme recording'], [made.length, 'folders made', made.length ? 'good' : ''], [sent.length, 'timelines in Resolve', sent.length ? 'good' : ''], [failed.length, 'failed', failed.length ? 'bad' : '']]
      .map(([n, l, k]) => h('div', { class: 'tile ' + (k || '') }, h('b', {}, n), h('span', {}, l)))),
    r.work_root ? null : h('div', { class: 'warn' }, 'No storage location of this show is mounted on this computer: there is nowhere to write folders.'),
    h('h2', {}, 'The editor\'s folders'),
    h('div', { class: 'card' }, h('div', { class: 'row' },
      h('span', { class: 'grow sub' }, `${r.work_root || ''}/${st.handoff.folder}/<session> · ${st.handoff.media === 'none' ? 'files left where they are' : 'files put in the folder as clones'} · ${st.handoff.patches ? 'slide patches made' : 'no slide patches'}`),
      h('button', { onclick: folderSettings }, 'Settings…'), h('button', { class: 'primary', onclick: queue('handoff', {}, 'folders queued') }, 'Make every folder not made yet'))),
    (r.kinds || []).length ? [h('h2', {}, 'What the detectors found'),
      h('div', { class: 'card' }, h('p', { class: 'sub' }, 'A detector is only as good as what else is in the shot: a deck that builds its page in, the room\'s own screen in a camera shot and a speaker\'s arm have each been reported as faults. Until a person has looked at one of a kind on this job, the editor\'s notes mark that kind as a place to look, not a fault. Look at one (Inspection shows each with its frames), then say so here; folders already made say it once they are made again.'),
        h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Kind'), h('th', {}, 'Found'), h('th', {}, ''), h('th', {}, ''))),
          h('tbody', {}, r.kinds.map((k) => h('tr', {}, h('td', {}, h('b', {}, k.name), h('div', { class: 'sub' }, k.help)), h('td', { class: 'nowrap' }, `${k.n} in ${k.files} recording${k.files === 1 ? '' : 's'}`),
            h('td', {}, k.seen ? badge('looked at', 'good') : badge('nobody has looked', 'warn')),
            h('td', { class: 'nowrap' }, h('button', { class: 'small', onclick: looked(k) }, k.seen ? 'Not looked at after all' : 'I have looked at one')))))))] : null,
    h('h2', {}, 'DaVinci Resolve'),
    h('div', { class: 'card' }, h('div', { class: 'row' },
      h('span', { class: 'grow sub' }, `Timelines go to ${where}. ${rs.replace ? 'A timeline already there is replaced.' : 'A timeline already there is left as it is.'} ${rs.take_over ? 'A project open in Resolve is saved and closed if this one is another.' : 'A project already open in Resolve is never closed.'} One request at a time; each timeline is read back after it is built. Resolve must be running on this computer, with external scripting set to Local.`),
      h('button', { onclick: resolveSettings }, 'Settings…'), h('button', { onclick: check }, 'Check the link'),
      h('button', { title: 'A restart of Resolve can clear the In and Out marks of every timeline. Wyvern keeps what it set, and puts them back on the timelines of the open project that have none. Marks that are there, moved or not, are left.', onclick: putMarks }, 'Put In/Out marks back'), h('button', { class: 'primary', onclick: queue('resolve', {}, 'timelines queued') }, 'Send every session not sent yet')),
    !S_ ? null : S_.asking ? h('p', { class: 'sub' }, 'Asking Resolve…') : S_.ok
      ? h('div', { class: 'sub', style: 'margin-top:10px' }, h('b', {}, `${S_.product} ${S_.version}`), ` answers. It has the ${libWords(S_.library)} open` + (S_.project ? `, with the project “${S_.project}”.` : ', with no project open.'),
        h('div', {}, 'Libraries it knows: ' + (S_.libraries || []).map(libWords).join('; ') + '.'),
        S_.on_battery ? h('div', { class: 'warn' }, 'This computer is on its battery. Sleep or low power stops a long run, and a cloud project that loses its connection hangs Resolve: plug it in before sending many.') : null,
        S_.running_for != null && S_.running_for < 95 ? h('div', { class: 'warn' }, 'Resolve has only just started. Wyvern waits a minute and a half from its launch before asking it for a project: asked sooner, it can stall for good.') : null,
        h('div', { class: 'help' }, 'Asked through ' + S_.python + (S_.page ? ` · Resolve is on its ${S_.page} page` : '')))
      : h('div', { class: 'warn', style: 'margin-top:10px' }, S_.error)),
    h('h2', {}, 'Final Cut Pro'),
    h('div', { class: 'card' }, h('div', { class: 'row' },
      h('span', { class: 'grow sub' }, (fc.on ? 'Kept up to date: each recording goes to Final Cut once it is filed and inspected' + (fc.timelines ? ', and each session\'s timeline as a project when its folder is made' : '') + '. ' : 'Not kept up to date: nothing goes to Final Cut until it is sent. ')
        + `Library: ${fc.library || 'Final Cut asks'}. ` + (fc.send ? 'Opened in Final Cut on this computer; ' : 'Only written; ') + `every update is kept in ${r.work_root ? r.work_root + '/' : ''}${fc.folder}. Final Cut only ever adds: nothing an editor has done is changed.`
        + (r.finalcut_waiting ? ` ${r.finalcut_waiting} waiting.` : '')),
      h('button', { onclick: finalcutSettings }, 'Settings…'),
      h('button', { title: 'Every recording is sent again, as if Final Cut had been told nothing: for a library made afresh.', onclick: () => confirmDialog('Send every recording again?', 'Final Cut is sent every recording of this show, as if it had been told nothing: for a library made afresh. A library that has them already asks whether to replace them.', 'Send', async () => { await api('POST', `/api/shows/${id}/finalcut`, { again: true }); toast('Queued: every recording'); }) }, 'Send everything again'),
      h('button', { class: 'primary', onclick: queue('finalcut', {}, 'update queued') }, 'Send what is new')),
    (() => {
      const td = r.finalcut_todo || {}, n = (td.new || []).length, held = td.held || [];
      const said = [n ? `${n} recording${n === 1 ? '' : 's'} not sent yet` : null, td.inspecting ? `${td.inspecting} waiting for inspection` : null].filter(Boolean).join('; ');
      return [said ? h('div', { class: 'sub', style: 'margin-top:10px' }, said + '.') : null,
        held.length ? h('div', { class: 'warn', style: 'margin-top:10px' }, h('div', {}, `${held.length} recording${held.length === 1 ? ' has' : 's have'} changed since Final Cut was sent ${held.length === 1 ? 'it' : 'them'} (filed again, or something new found): ${held.slice(0, 6).join(', ')}${held.length > 6 ? '…' : ''}.`),
          h('div', { class: 'sub' }, 'Final Cut asks before it takes in a clip it already has. Replace puts in the clip as it now is, and loses what anyone added to that clip in the event (its own markers, keywords, ratings); Keep Both adds it again beside the old one. Edits in projects are not touched either way.'),
          h('button', { class: 'small', onclick: () => confirmDialog('Send the changed recordings?', 'Final Cut will ask whether to replace the clips it has. Replace loses what anyone added to those clips in the event; their use in projects is not touched.', 'Send', async () => { await api('POST', `/api/shows/${id}/finalcut`, { changes: true }); toast('Queued: the changes'); }) }, 'Send the changes')) : null];
    })(),
    (r.finalcut || []).length ? h('table', { style: 'margin-top:10px' }, h('tbody', {}, r.finalcut.map(fcWords))) : null),
    h('h2', {}, 'Premiere Pro'),
    h('div', { class: 'card' }, h('div', { class: 'row' },
      h('span', { class: 'grow sub' }, 'Wyvern\'s panel inside Premiere keeps the open project up to date with this show: each recording in a bin for its session and type, a marker wherever something was found, and each session\'s timeline, every time its folder is made and it has changed, in a bin with its version in the name. A recording filed again moves to its new bin while it is still in one of Wyvern\'s; nothing an editor made is changed. Install it on the computer with Premiere (Premiere Pro 25.6 or later): open the file and Creative Cloud installs it, saying it is not from the Marketplace; then Window › UXP Plugins › Wyvern, with this page\'s address (' + location.origin + ') and the show.'),
      h('button', { onclick: () => { location.href = '/premiere/wyvern.ccx'; } }, 'Download the panel')),
      h('div', { class: 'help', style: 'margin-top:8px' }, 'Premiere keeps open the files of the timelines it has taken in. Wyvern makes an editor\'s folder again only once nothing has files open in it, so while the project is open in Premiere, making that session\'s folder again waits.')),
    h('h2', {}, 'Sessions'),
    h('div', { class: 'row' }, (() => { const i = h('input', { placeholder: 'Search', value: H.q, oninput: () => { H.q = i.value; render(); } }); return i; })(), h('span', { class: 'sub' }, `${shown.length} shown`)),
    ses.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Session', 'Folder and timeline name', 'Editor\'s folder', 'Resolve'].map((t) => h('th', {}, t)))), h('tbody', {}, shown.map(row)))
      : h('div', { class: 'card dimtext' }, 'No sessions with a space, a date and a time yet.'),
    h('h2', {}, 'One copy of every recording'),
    h('div', { class: 'card' }, h('div', { class: 'row' },
      h('span', { class: 'grow sub' }, `${r.work_root || ''}/${st.backup.folder}/<day>/<space>/<session>/<programme, camera…>. ` + (b ? `${bd.files} files: ${bd.added} added, ${bd.moved} moved, ${bd.unchanged} as they were` + (bd.left_in_final_days ? `, ${bd.left_in_final_days} waiting for a final day` : '') + ` (${(b.at || '').replace('T', ' ')}).` : 'Not built yet.')),
      h('button', { onclick: backupSettings }, 'Settings…'), h('button', { onclick: postB('verify', {}, 'Queued: every day is read and compared') }, 'Prove every day'),
      h('button', { class: 'primary', onclick: guard(async () => { await api('POST', `/api/shows/${id}/backup`, {}); toast('Queued'); render(); }) }, b ? 'Bring up to date' : 'Build')),
    b && b.status === 'failed' ? h('div', { class: 'warn', style: 'margin-top:10px' }, b.error) : null,
    Object.keys(bd.days || {}).length ? h('table', { style: 'margin-top:10px' }, h('tbody', {}, Object.keys(bd.days).sort().map((day) => {
      const d = bd.days[day], fin = (st.backup.final_days || []).includes(day), wait = (bd.waiting || {})[day] || 0;
      return h('tr', {}, h('td', { class: 'nowrap' }, h('b', {}, day), fin ? [' ', badge('final', 'good')] : null),
        h('td', {}, badge(d.ok ? 'everything matches' : 'does not match', d.ok ? 'good' : 'bad'), h('div', { class: 'sub' }, `${day}: ${d.words}. Proved ${(d.at || '').replace('T', ' ')}.`),
          wait ? h('div', { class: 'warn sub' }, `${wait} file${wait > 1 ? 's have' : ' has'} come in since ${day} was made final, and ${wait > 1 ? 'wait' : 'waits'} to be added.`) : null,
          ['missing', 'extra', 'differ', 'unchecked'].filter((k) => (d[k] || []).length).map((k) => h('details', { class: k === 'unchecked' ? 'sub' : 'warn sub' }, h('summary', {}, `${{ missing: 'Missing', extra: 'There and not known', differ: 'Not the same as the recording', unchecked: 'Not compared' }[k]}: ${d[k].length}`), h('ul', {}, d[k].slice(0, 60).map((x) => h('li', { class: 'mono' }, x)))))),
        h('td', { class: 'nowrap' }, wait ? h('button', { class: 'small primary', onclick: addLate(day) }, 'Add what has come in…') : null, ' ',
          h('button', { class: 'small', onclick: postB('verify', { day }, `Queued: ${day} is read and compared`) }, 'Prove again'), ' ',
          fin ? h('button', { class: 'small', title: 'The day can be rebuilt and rearranged again. Only do this if nobody has a copy of it yet.', onclick: postB('final', { day, final: false }, `${day} is no longer final`) }, 'Not final')
            : h('button', { class: 'small', disabled: !d.ok, title: d.ok ? 'From now on nothing in this day is moved, renamed or rebuilt; footage that turns up later is added only when you say so.' : 'A day is marked final only when everything matches.', onclick: postB('final', { day, final: true }, `${day} is final`) }, 'Mark final')));
    }))) : null,
    (bd.last || {}).new_folders && bd.last.new_folders.length ? h('details', { class: 'sub', style: 'margin-top:8px' }, h('summary', {}, `Folders that were new in the last run (${(bd.last.at || '').replace('T', ' ')}): ${bd.last.new_folders.length}`), h('ul', {}, bd.last.new_folders.map((f) => h('li', { class: 'mono' }, f)))) : null,
    (bd.unreadable || []).length ? h('details', { class: 'warn sub', style: 'margin-top:8px' }, h('summary', {}, `Filed in “could not be read”: ${bd.unreadable.length}`), h('ul', {}, bd.unreadable.map((f) => h('li', { class: 'mono' }, f)))) : null),
    h('p', { class: 'dimtext' }, 'Each recording is filed once, under the session it mostly covers, with the files its camera wrote beside it; one outside every session goes to “not in a session”, one nothing could be read from to “could not be read”. Copies are clones where the disk can make them, so a second copy takes no room until it is moved to another disk. After every run each day that changed is proved: every recording there once at its own size, nothing else there, and each the same as its recording byte for byte. If the schedule changes, a recording moves inside the copy rather than being copied twice. A day marked final is never rebuilt or rearranged: footage that turns up later waits until you add it, and an add only adds.'),
    h('h2', {}, 'Copies out to drives'),
    h('div', { class: 'card' }, h('div', { class: 'row' },
      h('span', { class: 'grow sub' }, (dv.drives || []).length ? `${dv.drives.length} drive${dv.drives.length > 1 ? 's' : ''}. ` + (dv.auto ? 'A copy starts by itself as soon as something is made and proved.' : 'Copies are started by hand.') + ' Only what a drive lacks is sent; every file is written under a temporary name, flushed to the disk, read back from the disk and compared before it is given its name. One copy at a time to a drive; drives side by side.' : 'No drives yet. Name the drives this show\'s folders go out on, and the folder on each to copy into.'),
      h('button', { onclick: deliverSettings }, 'Settings…'), h('button', { onclick: again }, 'Look again'),
      h('button', { class: 'primary', title: 'In the order it has to be ready: the one copy of every recording is brought up to date and proved, then every editor\'s folder not made yet is made. Nothing else is started.', onclick: tonight }, 'Get tonight\'s folders ready')),
    H.deliver && H.deliver.power && H.deliver.power.battery ? h('div', { class: 'warn' }, `This computer is running on its battery${H.deliver.power.percent != null ? ` (${H.deliver.power.percent}%)` : ''}. A long copy started now can run it flat part-way: plug it in first.`) : null,
    !H.deliver || H.deliver.asking ? ((dv.drives || []).length ? h('p', { class: 'sub' }, 'Looking for the drives…') : null) : H.deliver.error ? h('div', { class: 'warn' }, H.deliver.error)
      : (H.deliver.drives || []).length ? h('table', { style: 'margin-top:10px' }, h('tbody', {}, H.deliver.drives.map((d) => h('tr', {},
        h('td', {}, h('b', {}, d.name), ' ', badge(d.there ? 'there' : 'not there', d.there ? 'good' : 'warn'), h('span', { class: 'sub' }, ' takes ' + (d.what || ['backup', 'handoff']).map((w) => WHAT[w] || w).join(' and ')), h('div', { class: 'help mono' }, d.path),
          d.link && d.link.words ? h('div', { class: 'warn sub' }, d.link.words) : d.link ? h('div', { class: 'sub' }, `${d.link.device}, on a ${d.link.bps >= 1e9 ? d.link.bps / 1e9 + ' Gb/s' : d.link.bps / 1e6 + ' Mb/s'} link`) : null,
          d.sent.length ? d.sent.map(sentWords) : h('div', { class: 'sub dimtext' }, d.there ? 'Nothing sent yet.' : 'The folder is not there: the drive is not plugged in, or the folder has not been made on it.'),
          heldWords(d), (d.updates || []).map(updateWords)),
        h('td', { class: 'nowrap' }, h('button', { class: 'small', title: 'Day by day: complete, not started, or how much is still to go. Writes nothing.', disabled: !d.there, onclick: checkDrive(d.name) }, 'Where it stands'), ' ',
          h('button', { class: 'small primary', disabled: !d.there, onclick: sendTo(d.name) }, 'Send what it lacks'), ' ',
          h('button', { class: 'small', disabled: !d.sent.some((o) => (o.detail || {}).held && o.detail.held.at), title: 'For a drive that has left: a zip of everything made or changed since the last copy to it ended, laid out from the top of the drive so that it merges into the folders there, with a READ ME that says how. Writes nothing to the drive.', onclick: makeUpdate(d.name) }, 'Make an update…')))))) : null),
    h('p', { class: 'dimtext' }, 'A file is on a drive if it is at the same place there with the same size; a name counts as the same however the drive spells its accents and capitals, and the drive\'s own spelling of a folder is the one written into. A large file on the drive at another size is left alone and listed, never written over; a file that is there empty is replaced. Wyvern waits while another program has files open where it is going to write, passes over a folder that is still being made, and comes back for it. A folder is never remade while a copy is inside it.'),
  ];
};

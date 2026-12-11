'use strict';
// Finishing: what is done to recordings once they are safe.
NAV.splice(2, 0, ['Finishing', [['finishing', 'Set-up'], ['bysound', 'Place by sound'], ['sound', 'Sound']]]);
LIVE_PAGES.push('bysound', 'sound');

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

// ------------------------------------------------------------------ repaired sound and voice tracks
const lufs = (v) => (v == null ? '' : v.toFixed(1) + ' LUFS');
const baseName = (p) => (p || '').split('/').pop();
PAGES.sound = async () => {
  const id = S.show.id, r = await get(`/api/shows/${id}/finish/sound`), recs = r.recordings, st = r.settings;
  const queue = (what, again) => guard(async () => { const q = await api('POST', `/api/shows/${id}/finish/sound`, { what, again }); toast(q.queued ? q.queued + ' queued' : 'Nothing left to do'); render(); })();
  const one = (aid, action) => guard(async () => { await api('POST', '/api/assets/action', { ids: [aid], action }); toast('Queued'); render(); })();
  const settings = () => formDialog('Sound settings', [
    { key: 'min_ms', label: 'Shortest dropout, ms', type: 'number' }, { key: 'max_ms', label: 'Longest dropout, ms', type: 'number' },
    { key: 'fault_ms', label: 'Length of the fault, ms', type: 'number', help: 'A fault that recurs has one length. Leave at 0 to have it found from the recording; set it when the sound is gated and its dropouts sit among natural pauses.' },
    { key: 'target', label: 'Voice track loudness, LUFS', type: 'number' }, { key: 'denoise', label: 'Hiss taken off, dB', type: 'number', help: '0 for none.' },
    { key: 'even', label: 'Even out quiet and loud speakers', type: 'check' }, { key: 'limit', label: 'Ceiling, dBFS', type: 'number' }],
  { ...st.dropouts, ...st.voice },
  (v) => api('PUT', `/api/shows/${id}/finish`, { dropouts: { ...st.dropouts, min_ms: v.min_ms, max_ms: v.max_ms, fault_ms: v.fault_ms || 0 }, voice: { ...st.voice, target: v.target, denoise: v.denoise || 0, even: !!v.even, limit: v.limit } }));
  const fixCell = (o) => {
    if (!o) return h('span', { class: 'dimtext' }, 'not looked at');
    if (o.status === 'failed') return [badge('failed', 'bad'), h('div', { class: 'sub' }, o.error)];
    const d = o.detail || {}, n = (d.patched || []).length;
    if (!n) return [badge('none found', 'good')];
    return [badge(n + (n === 1 ? ' dropout filled' : ' dropouts filled'), 'warn'),
      h('div', { class: 'sub' }, (d.period ? `a ${d.fault_ms} ms fault about every ${Math.round(d.period)} s · ` : '') + baseName(o.path)),
      h('div', { class: 'sub mono' }, d.patched.slice(0, 12).map((x) => tsec(x.at).slice(0, -3)).join('  ') + (n > 12 ? '  …' : ''))];
  };
  const voiceCell = (o) => {
    if (!o) return h('span', { class: 'dimtext' }, 'not made');
    if (o.status === 'failed') return [badge('failed', 'bad'), h('div', { class: 'sub' }, o.error)];
    const d = o.detail || {};
    if (o.status === 'none') return [badge('silent', 'warn'), h('div', { class: 'sub' }, d.note || '')];
    return [badge('made', 'good'), h('div', { class: 'sub' }, `${lufs(d.lufs_in)} → ${lufs(d.lufs_out)}, peak ${d.peak_out == null ? '?' : d.peak_out.toFixed(1)} dBFS · from ${d.from}`), h('div', { class: 'sub' }, baseName(o.path))];
  };
  const row = (a) => h('tr', { class: 'click', onclick: () => openAsset(a.id) },
    h('td', {}, h('b', {}, a.file_name), h('div', { class: 'sub' }, [spaceName(a.space_id), a.type, dur(a.duration)].filter(Boolean).join(' · '))),
    h('td', { class: 'mono' }, lufs(a.loudness)),
    h('td', {}, fixCell(a.soundfix)), h('td', {}, voiceCell(a.voice)),
    h('td', {}, h('div', { class: 'row' }, h('button', { class: 'small', onclick: (e) => { e.stopPropagation(); one(a.id, 'soundfix'); } }, 'Repair'), h('button', { class: 'small', onclick: (e) => { e.stopPropagation(); one(a.id, 'voice'); } }, 'Voice'))));
  const fixed = recs.filter((a) => a.soundfix && a.soundfix.status === 'done').length, looked = recs.filter((a) => a.soundfix && a.soundfix.status !== 'failed').length;
  const voiced = recs.filter((a) => a.voice && a.voice.status === 'done').length;
  return [
    head('Sound', 'Two things made from a recording\'s sound, beside it and never over it. Short dropouts, where a few hundredths of a second went missing in the middle of speech, are filled in by carrying the voice on from both sides of the hole. And a voice track: the same sound cleaned of rumble and hiss, quiet and loud speakers evened out, brought to one loudness. Both are the recording\'s length to the sample, so they drop into an edit where its own sound is.',
      h('button', { onclick: settings }, 'Settings…'), h('button', { disabled: !recs.length, onclick: () => queue('soundfix', false) }, 'Repair what is not looked at'), h('button', { class: 'primary', disabled: !recs.length, onclick: () => queue('voice', false) }, 'Make missing voice tracks')),
    h('div', { class: 'tiles' }, [[recs.length, 'programme and sound recordings'], [looked, 'looked at for dropouts', looked && looked === recs.length ? 'good' : ''], [fixed, 'needed repair', fixed ? 'warn' : ''], [voiced, 'with a voice track', voiced && voiced === recs.length ? 'good' : '']]
      .map(([n, l, k]) => h('div', { class: 'tile ' + (k || '') }, h('b', {}, n), h('span', {}, l)))),
    recs.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Recording', 'Loudness', 'Dropouts', 'Voice track', ''].map((t) => h('th', {}, t)))), h('tbody', {}, recs.map(row)))
      : h('div', { class: 'card dimtext' }, 'No programme recordings in the show yet.'),
    h('p', { class: 'dimtext' }, `A dropout is ${st.dropouts.min_ms} to ${st.dropouts.max_ms} ms of digital silence with sound right before and after it and no other silence within two seconds, or a hole of the fault's own length that falls on the steady rhythm the fault recurs at. Muted microphones and gated pauses are left alone. The voice track is made from the repaired sound where there is some. Files go to ${st.sound_folder} in the show folder.`),
    h('div', { class: 'row' }, h('button', { class: 'small', onclick: () => queue('soundfix', true) }, 'Repair them all again'), h('button', { class: 'small', onclick: () => queue('voice', true) }, 'Make all voice tracks again')),
  ];
};

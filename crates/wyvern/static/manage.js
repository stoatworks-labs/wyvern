'use strict';
// Reports of what was recorded and received; the show's own filters on what comes in;
// and corrections, by hand, to what was worked out.
{
  const after = (key, item) => { const list = NAV[0][1], n = list.findIndex((x) => x[0] === key); list.splice(n < 0 ? list.length : n + 1, 0, item); };
  after('deliverables', ['reports', 'Reports']);
  after('import', ['rules', 'Ingest filters']);
  LIVE_PAGES.push('reports');
}

// "1:30:00", "-0:00:21", "90" (seconds), "1h 30m", "-21s": seconds, or NaN when it cannot be read.
/* "1 thing", "3 things" */
function count(n, one, many) {
  return `${n} ${n === 1 ? one : many}`;
}

function parseShift(v) {
  const t = String(v == null ? '' : v).trim().replace('−', '-');
  if (!t) return null;
  const neg = t.startsWith('-'), body = t.replace(/^[+-]/, '').trim();
  let sec;
  if (/^\d+(\.\d+)?$/.test(body)) sec = Number(body);
  else if (/^\d+:\d{1,2}:\d{1,2}(\.\d+)?$/.test(body)) { const p = body.split(':').map(Number); sec = p[0] * 3600 + p[1] * 60 + p[2]; }
  else {
    const m = body.match(/^(?:(\d+(?:\.\d+)?)\s*h)?\s*(?:(\d+(?:\.\d+)?)\s*m)?\s*(?:(\d+(?:\.\d+)?)\s*s)?$/i);
    if (!m || !m[0]) return NaN;
    sec = (Number(m[1]) || 0) * 3600 + (Number(m[2]) || 0) * 60 + (Number(m[3]) || 0);
  }
  return Math.round(neg ? -sec : sec);
}
const shiftWords = (n) => { const a = Math.abs(n); return (n < 0 ? '−' : '+') + Math.floor(a / 3600) + ':' + String(Math.floor(a / 60) % 60).padStart(2, '0') + ':' + String(a % 60).padStart(2, '0'); };
const SHIFT_HELP = 'As h:mm:ss, or with units: 1h, 21s, 1h 2m 3s. Put a minus in front to move it earlier.';
const wideModal = () => $('modal').firstChild.classList.add('wide');
const tick = (label, on, set, title) => { const cb = h('input', { type: 'checkbox', checked: !!on, onchange: () => set(cb.checked) }); return h('label', { class: 'tick', title }, cb, ' ', label); };

// ------------------------------------------------------------------ corrections: recordings
const FIXED_WORDS = { space_id: 'space', type_id: 'type', session_id: 'session', input_id: 'input', rec_start: 'time', include: 'kept in the show' };
// What is set by hand for a recording, each thing with a way to hand it back.
function fixedLine(a, one, correct) {
  const keys = Object.keys(a.fixed || {});
  return h('div', { class: 'row' },
    keys.length ? keys.map((k) => h('span', { class: 'badge info' }, FIXED_WORDS[k] || k, ' ',
      h('span', { class: 'handback', title: 'Hand this back to be worked out', onclick: () => one({ unset: [k] }, 'Worked out again') }, '×'))) : h('span', { class: 'dimtext' }, 'nothing'),
    h('button', { class: 'small', onclick: correct }, 'Correct…'));
}
function noteBox(a, one) {
  const el = h('input', { value: a.note || '', placeholder: 'A note about this recording: it goes in reports', onchange: () => one({ note: el.value }, 'Note saved') });
  return el;
}
// A choice for one thing: leave it, set it to nothing, set it to one of `opts`, or hand it back.
function fixChoice(many, none, opts, back) {
  return h('select', {}, h('option', { value: 'keep' }, many ? 'Leave each as it is' : 'Leave as it is'), opts.map(([v, l]) => h('option', { value: v }, l)),
    h('option', { value: 'none' }, none), h('option', { value: 'back' }, back || 'Work it out again'));
}
// Set by hand what was worked out for recordings: one, or many at once.
function correctRecordings(ids, assets, done) {
  if (!ids.length) return;
  const many = ids.length > 1, a = assets[0] || {};
  const spaces = new Set(assets.map((x) => x.space_id));
  const space = fixChoice(many, 'No space', S.spaces.map((s) => [s.id, s.name]));
  const type = fixChoice(many, 'No type', S.types.map((t) => [t.id, t.code + (t.name ? ' · ' + t.name : '')]));
  const sess = fixChoice(many, 'Not in a session', S.sessions.filter((s) => spaces.size !== 1 || spaces.has(null) || spaces.has(s.space_id)).map((s) => [s.id, sessionLabel(s)]));
  const how = h('select', {}, [['keep', many ? 'Leave each as it is' : 'Leave as it is'], ['start', many ? 'All started at…' : 'It started at…'], ['shift', 'Move by…'], ['day', 'Put on another day, same time of day…'], ['back', 'Work it out again']].map(([v, l]) => h('option', { value: v }, l)));
  const when = h('input', { type: 'datetime-local', step: 1, value: (a.rec_start || '').slice(0, 19) });
  const by = h('input', { placeholder: 'e.g. -1:00:00 or 21s' });
  const day = h('input', { type: 'date', value: (a.rec_start || '').slice(0, 10) });
  const timeHelp = h('div', { class: 'help' });
  const timeBox = h('div', { class: 'row' }, how);
  how.onchange = () => {
    fill(timeBox, how, how.value === 'start' ? when : how.value === 'shift' ? by : how.value === 'day' ? day : null);
    timeHelp.textContent = how.value === 'shift' ? SHIFT_HELP + ' The session is found again at the new time, unless it is set by hand.'
      : how.value === 'back' ? 'From where its sound was found against the programme, else its own clock and the show\'s filters.'
      : how.value === 'keep' ? '' : 'The session is found again at the new time, unless it is set by hand.';
  };
  const noteHow = h('select', {}, [['keep', 'Leave each note as it is'], ['set', 'Set every note to…'], ['clear', 'Clear the notes']].map(([v, l]) => h('option', { value: v }, l)));
  const note = h('input', { value: many ? '' : a.note || '', placeholder: 'Goes in reports' });
  const now = many ? `${ids.length} recordings` : [spaceName(a.space_id) || 'no space', typeCode(a.type_id) || 'no type', (S.sessions.find((s) => s.id === a.session_id) || {}).title || 'no session',
    a.rec_start ? a.rec_start.replace('T', ' ') : 'no time'].join(' · ');
  const save = guard(async () => {
    const body = { ids }, unset = [];
    for (const [key, el] of [['space_id', space], ['type_id', type], ['session_id', sess]]) {
      if (el.value === 'keep') continue;
      if (el.value === 'back') unset.push(key); else body[key] = el.value === 'none' ? null : Number(el.value);
    }
    if (how.value === 'start') { if (!when.value) throw new Error('Give the date and time it started'); body.rec_start = when.value; }
    if (how.value === 'shift') { const n = parseShift(by.value); if (!n) throw new Error('How far to move it? ' + SHIFT_HELP); body.shift = n; }
    if (how.value === 'day') { if (!day.value) throw new Error('Which day?'); body.rec_date = day.value; }
    if (how.value === 'back') unset.push('rec_start');
    if (many ? noteHow.value !== 'keep' : note.value !== (a.note || '')) body.note = many && noteHow.value === 'clear' ? '' : note.value;
    if (unset.length) body.unset = unset;
    if (Object.keys(body).length === 1) throw new Error('Nothing to change: choose what to set');
    const r = await api('POST', '/api/assets/update', body);
    toast((many ? ids.length + ' corrected' : 'Corrected') + (r.refiling ? `; moving ${r.refiling} on storage` : ''));
    closeModal(); await render(); if (done) done();
  });
  modal(many ? `Correct ${ids.length} recordings` : 'Correct ' + a.file_name, h('div', {},
    h('p', { class: 'dimtext' }, many ? 'What is set here is set for every one of them, and stays set whatever the filters, the path or the clock say. Anything left alone stays as it is for each.'
      : ['Now: ', now, '. What is set here stays set, whatever the filters, the path or the clock say.']),
    h('div', { class: 'form' },
      h('label', {}, 'Space'), space, h('label', {}, 'Type'), type, h('label', {}, 'Session'), sess,
      h('div', { class: 'help' }, 'Choosing a session puts the recording in that session\'s space, unless the space is set by hand too.'),
      h('label', {}, 'Recorded'), timeBox, timeHelp,
      h('label', {}, 'Note'), many ? h('div', { class: 'row' }, noteHow, note) : note)),
    [h('button', { onclick: closeModal }, 'Cancel'), h('button', { class: 'primary', onclick: save }, 'Correct')]);
}

// ------------------------------------------------------------------ corrections: decks
function correctDecks(ids, decks, done) {
  if (!ids.length) return;
  const many = ids.length > 1, d = decks[0] || {};
  const sess = fixChoice(many, 'No session', S.sessions.map((s) => [s.id, sessionLabel(s)]), 'Match it again from its name');
  const space = h('select', {}, h('option', { value: 'keep' }, many ? 'Leave each as it is' : 'Leave as it is'), S.spaces.map((s) => h('option', { value: s.id }, s.name)), h('option', { value: 'none' }, 'No space'));
  const kind = h('select', {}, [['keep', many ? 'Leave each as it is' : 'Leave as it is'], ['deck', 'A deck: slides, with versions and checks'], ['media', 'Media: a file to play']].map(([v, l]) => h('option', { value: v }, l)));
  const name = h('input', { value: d.name || '' });
  const noteHow = h('select', {}, [['keep', 'Leave each note as it is'], ['set', 'Set every note to…'], ['clear', 'Clear the notes']].map(([v, l]) => h('option', { value: v }, l)));
  const note = h('input', { value: many ? '' : d.notes || '', placeholder: 'Goes in reports' });
  const save = guard(async () => {
    const body = { ids };
    if (sess.value === 'back') body.auto = true; else if (sess.value !== 'keep') body.session_id = sess.value === 'none' ? null : Number(sess.value);
    if (space.value !== 'keep') body.space_id = space.value === 'none' ? null : Number(space.value);
    if (kind.value !== 'keep') body.kind = kind.value;
    if (!many && name.value.trim() && name.value !== d.name) body.name = name.value.trim();
    if (many ? noteHow.value !== 'keep' : note.value !== (d.notes || '')) body.notes = many && noteHow.value === 'clear' ? '' : note.value;
    if (Object.keys(body).length === 1) throw new Error('Nothing to change: choose what to set');
    await api('POST', '/api/decks/update', body);
    toast(many ? ids.length + ' corrected' : 'Corrected');
    closeModal(); await render(); if (done) done();
  });
  modal(many ? `Correct ${ids.length} decks` : 'Correct ' + d.name, h('div', {},
    h('p', { class: 'dimtext' }, many ? 'What is set here is set for every one of them. Anything left alone stays as it is for each.' : 'What was worked out for this deck when it arrived, to set by hand.'),
    h('div', { class: 'form' },
      many ? null : [h('label', {}, 'Name'), name],
      h('label', {}, 'Session'), sess, h('div', { class: 'help' }, 'Its folder on storage moves with it.'),
      h('label', {}, 'Space'), space, h('div', { class: 'help' }, 'For content that is in no session. A session\'s deck is in its session\'s space.'),
      h('label', {}, 'It is'), kind,
      h('label', {}, 'Note'), many ? h('div', { class: 'row' }, noteHow, note) : note)),
    [h('button', { onclick: closeModal }, 'Cancel'), h('button', { class: 'primary', onclick: save }, 'Correct')]);
}

// ------------------------------------------------------------------ ingest filters
let RULECAT = null;
const ruleCat = async () => RULECAT || (RULECAT = await get('/api/rules/catalogue'));
const plainWords = (t) => t.replace(/\s*\(.*\)$/, '').toLowerCase();
function condWords(c, cat) {
  const f = cat.fields.find((x) => x.id === c.field), op = cat.ops.find((x) => x.id === c.op);
  if (!f || !op) return 'not finished';
  return [c.field === 'tag' ? `the tag “${c.key || '?'}”` : plainWords(f.label), plainWords(op.label), op.takes === 'number' ? c.value : op.takes ? `“${c.value == null ? '' : c.value}”` : null, c.op === 'between' ? 'and ' + c.value2 : null].filter(Boolean).join(' ');
}
function actionWords(r, cat) {
  const a = r.actions || {}, out = [];
  if (a.exclude) out.push('leave it out of the show');
  if (a.space_id) out.push('space: ' + (spaceName(a.space_id) || 'one that has gone'));
  if (a.type_id) out.push('type: ' + (typeCode(a.type_id) || 'one that has gone'));
  if (a.session_id) { const s = S.sessions.find((x) => x.id === a.session_id); out.push('session: ' + (s ? s.title : 'one that has gone')); }
  if (a.time_source) out.push('clock: ' + plainWords((cat.clocks.find((x) => x.id === a.time_source) || { label: a.time_source }).label));
  if (a.shift) out.push('move its time ' + shiftWords(a.shift));
  if (r.stop) out.push('then stop');
  return out.join(' · ') || 'nothing yet';
}
function editRule(rule, cat, order) {
  const id = S.show.id, r = JSON.parse(JSON.stringify(rule));
  r.conditions = r.conditions || []; r.actions = r.actions || {};
  const rec = r.strand !== 'presentation', acts = r.actions;
  const fields = cat.fields.filter((f) => (rec ? f.recording : f.presentation));
  const opsFor = (f) => cat.ops.filter((o) => (f && f.type === 'number' ? !['contains', 'lacks', 'starts', 'ends', 'like', 'unlike'].includes(o.id) : o.takes !== 'number'));
  const name = h('input', { value: r.name || '', placeholder: rec ? 'What it is for: e.g. Room BC camera clock is an hour fast' : 'What it is for: e.g. Leave out the speaker headshots' });
  const all = h('select', {}, h('option', { value: 1 }, 'every one of these is so'), h('option', { value: 0 }, 'any one of these is so'));
  all.value = r.match_all === 0 ? 0 : 1;
  const conds = h('div', { class: 'conds' }), result = h('div', {});
  const draw = () => fill(conds, r.conditions.map((c, n) => {
    const f = fields.find((x) => x.id === c.field), ops = opsFor(f), op = ops.find((o) => o.id === c.op) || ops[0];
    c.op = op.id;
    const fs = h('select', { onchange: () => { c.field = fs.value; draw(); } }, fields.map((x) => h('option', { value: x.id }, x.label))); fs.value = c.field;
    const os = h('select', { onchange: () => { c.op = os.value; draw(); } }, ops.map((o) => h('option', { value: o.id }, o.label))); os.value = c.op;
    const key = c.field === 'tag' ? h('input', { value: c.key || '', placeholder: 'tag name, e.g. com.apple.quicktime.model', oninput: () => (c.key = key.value) }) : null;
    const val = op.takes ? h('input', { class: 'grow', value: c.value == null ? '' : c.value, placeholder: op.takes === 'number' ? 'a number' : op.id === 'like' || op.id === 'unlike' ? 'e.g. ROOMBC*.MP4 | *_proxy.*' : f && f.type === 'number' ? 'a number; several separated by |' : 'text; several separated by |', oninput: () => (c.value = val.value) }) : null;
    const val2 = c.op === 'between' ? h('input', { value: c.value2 == null ? '' : c.value2, placeholder: 'and a number', oninput: () => (c.value2 = val2.value) }) : null;
    return h('div', { class: 'row cond' }, fs, key, os, val, val2, h('button', { class: 'small', title: 'Take this condition away', onclick: () => { r.conditions.splice(n, 1); draw(); } }, '×'));
  }), h('button', { class: 'small', onclick: () => { r.conditions.push({ field: fields[0].id, op: 'contains', value: '' }); draw(); } }, 'Add a condition'));
  draw();
  const pick = (key, blank, opts) => { const el = h('select', { onchange: () => (acts[key] = el.value === '' ? null : Number(el.value)) }, h('option', { value: '' }, blank), opts.map(([v, l]) => h('option', { value: v }, l))); el.value = acts[key] == null ? '' : acts[key]; return el; };
  const exclude = h('input', { type: 'checkbox', checked: !!acts.exclude, onchange: () => (acts.exclude = exclude.checked) });
  const clock = h('select', { onchange: () => (acts.time_source = clock.value || null) }, h('option', { value: '' }, 'As the show says'), cat.clocks.map((x) => h('option', { value: x.id }, x.label))); clock.value = acts.time_source || '';
  const shift = h('input', { value: acts.shift ? shiftWords(acts.shift).replace('+', '') : '', placeholder: 'e.g. -1:00:00 or 21s' });
  const stop = h('input', { type: 'checkbox', checked: !!r.stop });
  const on = h('input', { type: 'checkbox', checked: r.enabled !== 0 });
  const notes = h('input', { value: r.notes || '' });
  const read = () => {
    const n = parseShift(shift.value);
    if (Number.isNaN(n)) throw new Error('The time to move it by cannot be read. ' + SHIFT_HELP);
    acts.shift = rec && n ? n : null;
    if (!rec) { acts.type_id = null; acts.time_source = null; }
    return { ...r, show_id: id, name: name.value.trim(), match_all: Number(all.value), actions: Object.fromEntries(Object.entries(acts).filter(([, v]) => v != null && v !== false && v !== '')), stop: stop.checked ? 1 : 0, enabled: on.checked ? 1 : 0, notes: notes.value };
  };
  const tryIt = guard(async () => {
    const t = await api('POST', `/api/shows/${id}/rules/try`, read());
    fill(result, t.problems.map((p) => h('div', { class: 'note' }, p)),
      h('div', { class: 'note info' }, `It matches ${t.matched} of the ${t.of} ${rec ? 'recordings' : 'files'} already in the show` + (t.names.length ? ': ' + t.names.join(', ') + (t.matched > t.names.length ? ', and ' + (t.matched - t.names.length) + ' more' : '') : '') + '.'));
    return t;
  });
  const save = guard(async () => {
    const body = read();
    if (!body.name) throw new Error('Give the filter a name');
    const t = await tryIt();
    if (!t || t.problems.length) return;
    if (r.id) await api('PUT', '/api/t/ingest_rules/' + r.id, body); else await api('POST', '/api/t/ingest_rules', { ...body, sort_order: order });
    closeModal(); toast(rec ? 'Saved. It is read as files come in; use “Apply to what is already here” for the rest.' : 'Saved. It is read the next time a source is read.'); render();
  });
  modal(r.id ? 'Filter' : rec ? 'A filter for recordings' : 'A filter for content', h('div', {},
    h('div', { class: 'form' }, h('label', {}, 'Name'), name),
    h('h3', {}, 'When'), h('div', { class: 'row', style: 'margin-bottom:8px' }, 'A file is matched when', all), conds,
    h('h3', {}, 'Then'),
    h('div', { class: 'form' },
      h('label', {}, 'Leave it out'), h('div', {}, exclude, h('span', { class: 'dimtext' }, rec ? ' It is listed under Excluded and not copied. A file already copied is never left out.' : ' It is not brought into the show at all.')),
      h('label', {}, 'Space'), pick('space_id', 'As worked out', S.spaces.map((s) => [s.id, s.name])),
      rec ? [h('label', {}, 'Type'), pick('type_id', 'As worked out', S.types.map((t) => [t.id, t.code + (t.name ? ' · ' + t.name : '')]))] : null,
      h('label', {}, 'Session'), pick('session_id', 'As worked out', S.sessions.map((s) => [s.id, sessionLabel(s)])),
      rec ? [h('label', {}, 'Read its time from'), clock, h('label', {}, 'Move its time by'), shift, h('div', { class: 'help' }, SHIFT_HELP + ' For a camera whose clock was wrong.')] : null,
      h('label', {}, 'Then stop'), h('div', {}, stop, h('span', { class: 'dimtext' }, ' Filters further down the list are not read for a file this one matches.')),
      h('label', {}, 'In use'), h('div', {}, on),
      h('label', {}, 'Notes'), notes),
    result),
    [r.id ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/ingest_rules/' + r.id); closeModal(); render(); }) }, 'Remove') : null,
      h('button', { onclick: tryIt }, 'Try it'), h('button', { onclick: closeModal }, 'Cancel'), h('button', { class: 'primary', onclick: save }, 'Save')]);
  wideModal();
}
PAGES.rules = async () => {
  const id = S.show.id, [rules, cat] = await Promise.all([get('/api/t/ingest_rules?show_id=' + id), ruleCat()]);
  const tried = Object.fromEntries(await Promise.all(rules.map(async (r) => [r.id, await api('POST', `/api/shows/${id}/rules/try`, r).catch(() => null)])));
  const apply = guard(async () => {
    const r = await api('POST', `/api/shows/${id}/rules/apply`);
    const said = [r.placed_differently && r.placed_differently + ' placed differently', r.retimed && r.retimed + ' with another time', r.left_out && r.left_out + ' left out', r.brought_back && r.brought_back + ' brought back', r.refiling && r.refiling + ' moving on storage'].filter(Boolean);
    toast(`${r.looked_at} recordings read again: ` + (said.join(', ') || 'nothing changed')); render();
  });
  const section = (strand, title, lead) => {
    const list = rules.filter((r) => r.strand === strand), rec = strand === 'recording';
    const move = (n, d) => guard(async () => {
      const next = list.slice(); [next[n], next[n + d]] = [next[n + d], next[n]];
      await Promise.all(next.map((r, k) => (r.sort_order === k ? null : api('PUT', '/api/t/ingest_rules/' + r.id, { sort_order: k }))));
      render();
    })();
    return [
      h('div', { class: 'row spread' }, h('h2', {}, title), h('button', { class: 'primary', onclick: () => editRule({ strand, enabled: 1, match_all: 1, conditions: [{ field: 'name', op: 'like', value: '' }], actions: {} }, cat, list.length) }, 'Add a filter')),
      h('p', { class: 'dimtext', style: 'max-width:90ch' }, lead),
      list.length ? h('table', {}, h('thead', {}, h('tr', {}, ['', 'On', 'Filter', 'When', 'Then', rec ? 'Recordings it matches now' : 'Files it matches now'].map((t) => h('th', {}, t)))),
        h('tbody', {}, list.map((r, n) => {
          const t = tried[r.id], cb = h('input', { type: 'checkbox', checked: r.enabled !== 0, onclick: (e) => e.stopPropagation(), onchange: guard(async () => { await api('PUT', '/api/t/ingest_rules/' + r.id, { enabled: cb.checked ? 1 : 0 }); render(); }) });
          return h('tr', { class: 'click' + (r.enabled === 0 ? ' dim' : ''), onclick: () => editRule(r, cat, n) },
            h('td', { class: 'nowrap' }, h('button', { class: 'small', disabled: n === 0, title: 'Read it earlier', onclick: (e) => { e.stopPropagation(); move(n, -1); } }, '↑'), ' ',
              h('button', { class: 'small', disabled: n === list.length - 1, title: 'Read it later', onclick: (e) => { e.stopPropagation(); move(n, 1); } }, '↓')),
            h('td', {}, cb), h('td', {}, h('b', {}, r.name), r.notes ? h('div', { class: 'sub' }, r.notes) : null),
            h('td', {}, (r.conditions || []).map((c, k) => h('div', {}, k ? h('span', { class: 'dimtext' }, r.match_all === 0 ? 'or ' : 'and ') : null, condWords(c, cat)))),
            h('td', {}, actionWords(r, cat)),
            h('td', {}, t ? [t.problems.length ? badge('cannot be used', 'bad') : `${t.matched} of ${t.of}`, h('div', { class: 'sub' }, t.problems.length ? t.problems.join(' ') : t.names.slice(0, 4).join(', ') + (t.matched > 4 ? '…' : ''))] : ''));
        }))) : h('div', { class: 'card dimtext' }, 'None yet.'),
    ];
  };
  return [
    head('Ingest filters', 'This show\'s own rules about the files coming in: which to leave out, and which space, type or session a file is for when its folder and its clock do not say, or say it wrong. A filter looks at a file\'s name, where it sat on the source, and its metadata. They are read from the top; where two set the same thing the later one wins. Anything a person sets by hand wins over every filter.',
      h('button', { onclick: apply, title: 'Read the filters over every recording already in the show. What is set by hand stays as it is.' }, 'Apply to what is already here')),
    section('recording', 'Recordings', 'Read for each file as a card or folder is read on the Offload page, and again whenever a recording is sorted. A filter can also say which of a file\'s clocks to trust, or move its time, for a camera whose clock was wrong: the session is then found at the corrected time.'),
    section('presentation', 'Content', 'Read for each file as an intake source is read. A filter can leave a file out, or say which session or space it is for. Files added by hand on the Decks page are not filtered.'),
  ];
};

// ------------------------------------------------------------------ reports
const REPORT_PRESETS = [['Day › Space › Session', ['day', 'space', 'session']], ['Space › Day › Session', ['space', 'day', 'session']], ['Day › Session', ['day', 'session']], ['Space › Type', ['space', 'type']], ['Type › Day', ['type', 'day']], ['One list', []]];
PAGES.reports = async () => {
  const id = S.show.id;
  if (!S.rep || S.rep.show !== id) S.rep = { show: id, kind: 'recordings', levels: ['day', 'space', 'session'], days: null, spaces: null, frames: 3, empty_sessions: true, findings: true, checksums: true, finished: true, graphics: false, left_out: false, pdf: true, title: '', outline: null };
  const P = S.rep, data = await get(`/api/shows/${id}/reports`);
  const redraw = () => { P.outline = null; render(); };
  const kindName = (k) => (data.kinds.find((x) => x.id === k) || {}).name || k;
  const kind = h('select', { onchange: () => { P.kind = kind.value; redraw(); } }, data.kinds.map((k) => h('option', { value: k.id }, k.name))); kind.value = P.kind;
  const level = (n) => {
    const el = h('select', { onchange: () => { const next = P.levels.slice(); next[n] = el.value; P.levels = [...new Set(next.filter(Boolean))]; redraw(); } },
      h('option', { value: '' }, n ? 'nothing more' : 'nothing: one list'), data.levels.filter((l) => l.id === P.levels[n] || !P.levels.includes(l.id)).map((l) => h('option', { value: l.id }, l.name)));
    el.value = P.levels[n] || ''; return el;
  };
  const same = (a, b) => a.length === b.length && a.every((x, k) => x === b[k]);
  const some = (key, all, label) => all.map(([v, l]) => tick(l, !P[key] || P[key].includes(v), (on) => {
    const now = new Set(P[key] || all.map((x) => x[0])); on ? now.add(v) : now.delete(v);
    P[key] = now.size === all.length ? null : all.map((x) => x[0]).filter((x) => now.has(x));
    if (P[key] && !P[key].length) { P[key] = null; toast('With no ' + label + ' chosen, every one is in the report'); }
    redraw();
  }));
  const frames = h('select', { onchange: () => { P.frames = Number(frames.value); } }, [[1, 'One picture of each'], [3, 'Three pictures of each'], [5, 'Five pictures of each']].map(([v, l]) => h('option', { value: v }, l))); frames.value = P.frames;
  const defTitle = kindName(P.kind) + (P.levels.length ? ' by ' + P.levels.join(', ') : '');
  const title = h('input', { value: P.title, placeholder: defTitle, style: 'width:100%', oninput: () => (P.title = title.value) });
  const recs = P.kind !== 'content', content = P.kind !== 'recordings';
  const body = () => ({ title: P.title, kind: P.kind, levels: P.levels, days: P.days || [], spaces: P.spaces || [], frames: P.frames, empty_sessions: P.empty_sessions, findings: P.findings, checksums: P.checksums,
    finished: recs && P.finished, graphics: content && P.graphics, left_out: recs && P.left_out, pdf: P.pdf && !!data.pdf_with });
  const look = guard(async () => { P.outline = await api('POST', `/api/shows/${id}/reports/outline`, body()); render(); });
  const make = (opts) => guard(async () => { const r = await api('POST', `/api/shows/${id}/reports`, opts); toast(`Making “${r.title}”`); render(); })();
  const walk = (groups) => h('ul', {}, groups.map((g) => h('li', {}, h('span', { class: 'gt' }, g.title), g.sub ? [' ', h('span', { class: 'dimtext' }, g.sub)] : null, ' ',
    h('span', { class: 'sub' }, [g.words, g.nothing ? count(g.nothing, 'note of what is missing', 'notes of what is missing') : null].filter(Boolean).join(' · ') || 'nothing'), g.groups.length ? walk(g.groups) : null)));
  const o = P.outline;
  const size = (r, what) => { const n = ((r.detail || {}).sizes || {})[what]; return n ? ' ' + bytes(n) : ''; };
  const rows = data.reports.map((r) => {
    const d = r.detail || {}, opt = d.options || {}, files = d.files || {}, busy = r.status === 'queued' || r.status === 'running';
    return h('tr', {},
      h('td', {}, h('b', {}, r.label), h('div', { class: 'sub' }, [kindName(opt.kind), (opt.levels || []).length ? 'by ' + opt.levels.join(', ') : 'one list', (opt.days || []).length ? opt.days.join(', ') : null,
        (opt.spaces || []).length ? opt.spaces.map(spaceName).join(', ') : null, count(opt.frames || 3, 'picture of each', 'pictures of each')].filter(Boolean).join(' · '))),
      h('td', {}, d.words || '', d.nothing ? h('div', { class: 'sub' }, count(d.nothing, 'session with nothing to show', 'sessions with nothing to show')) : null),
      h('td', { class: 'nowrap' }, busy ? [h('div', { class: 'bar' }, h('i', { style: `width:${Math.round((r.progress || 0) * 100)}%` })), h('div', { class: 'sub' }, r.message || 'waiting its turn')]
        : r.status === 'failed' ? badge('failed', 'bad') : [(r.at || '').replace('T', ' ').slice(0, 16), d.seconds != null ? h('div', { class: 'sub' }, `took ${dur(d.seconds)}`) : null]),
      h('td', {}, r.status === 'done' ? h('div', { class: 'row' }, h('a', { class: 'btn small primary', href: `/api/reports/${r.id}/html`, target: '_blank' }, 'Open'),
        files.pdf ? h('a', { class: 'btn small', href: `/api/reports/${r.id}/pdf`, target: '_blank' }, 'PDF' + size(r, 'pdf')) : null, h('a', { class: 'btn small', href: `/api/reports/${r.id}/csv` }, 'CSV')) : null,
        r.error ? h('div', { class: 'note bad' }, r.error) : null, (d.notes || []).map((n) => h('div', { class: 'sub' }, n)),
        files.html ? h('div', { class: 'sub mono' }, files.html) : null),
      h('td', { class: 'nowrap' }, busy ? null : [h('button', { class: 'small', title: 'Make it again as things stand now, with the same choices', onclick: () => make(opt) }, 'Again'), ' ',
        h('button', { class: 'small danger', onclick: () => confirmDialog('Remove report', `Remove “${r.label}”? Its page, PDF and CSV are deleted from the reports folder.`, 'Remove', () => api('DELETE', '/api/reports/' + r.id)) }, 'Remove')]));
  });
  const settings = () => formDialog('Report settings', [{ key: 'folder', label: 'Folder', help: 'Inside the show\'s folder on its working storage.' },
    { key: 'browser', label: 'Browser for PDFs', placeholder: 'the first one found', help: 'The whole path of a Chrome, Chromium, Edge or Brave to print PDFs with. Empty: the first one found on this computer.' }], data.settings, (v) => api('PUT', `/api/shows/${id}/finish`, { reports: v }));
  return [
    head('Reports', 'A record of the event to hand over or file: every recording, every piece of content, or both, each with pictures of it, where it is filed and what is known about it. A report is one page that holds its own pictures, with a PDF and a CSV of the same.',
      h('button', { onclick: settings }, 'Settings…')),
    h('div', { class: 'card' },
      h('div', { class: 'form' },
        h('label', {}, 'Report on'), kind,
        h('label', {}, 'In order of'), h('div', {}, h('div', { class: 'row' }, level(0), P.levels.length >= 1 ? ['then', level(1)] : null, P.levels.length >= 2 ? ['then', level(2)] : null, P.levels.length >= 3 ? ['then', level(3)] : null),
          h('div', { class: 'row', style: 'margin-top:8px' }, REPORT_PRESETS.map(([l, v]) => h('button', { class: 'small' + (same(v, P.levels) ? ' primary' : ''), onclick: () => { P.levels = v.slice(); redraw(); } }, l)))),
        data.days.length > 1 ? [h('label', {}, 'Days'), h('div', { class: 'row' }, some('days', data.days.map((d) => [d, dayName(d).replace(/ \d{4}$/, '')]), 'day'))] : null,
        S.spaces.length > 1 ? [h('label', {}, 'Spaces'), h('div', { class: 'row' }, some('spaces', S.spaces.map((s) => [s.id, s.name]), 'space'))] : null,
        h('label', {}, 'Pictures'), h('div', { class: 'row' }, frames, h('span', { class: 'dimtext' }, 'Frames from through a recording, slides from through a deck, the shape of the sound of a sound file.')),
        h('label', {}, 'With'), h('div', { class: 'row' },
          tick('sessions with nothing to show', P.empty_sessions, (v) => { P.empty_sessions = v; redraw(); }, 'A line under each session that has no recording, or no deck, saying so'),
          tick('what the checks found', P.findings, (v) => (P.findings = v)), tick('checksums', P.checksums, (v) => (P.checksums = v)),
          recs ? tick('finished files', P.finished, (v) => { P.finished = v; redraw(); }, 'Outputs built from the recordings') : null,
          recs ? tick('recordings left out', P.left_out, (v) => { P.left_out = v; redraw(); }, 'Recordings excluded from the show, marked as such') : null,
          content ? tick('artwork', P.graphics, (v) => { P.graphics = v; redraw(); }, 'The show\'s graphics: holding slides, overlays, title cards') : null,
          data.pdf_with ? tick('a PDF', P.pdf, (v) => (P.pdf = v), 'Printed with ' + data.pdf_with) : null),
        h('label', {}, 'Title'), title),
      h('div', { class: 'row', style: 'margin-top:14px' }, h('button', { class: 'primary', onclick: () => make(body()) }, 'Make the report'), h('button', { onclick: look }, 'See what will be in it'),
        h('span', { class: 'dimtext' }, data.pdf_with ? '' : 'No Chrome, Chromium, Edge or Brave was found on this computer, so there will be no PDF: open the page and print it from any browser.')),
      o ? h('div', { class: 'outline' }, h('div', {}, h('b', {}, o.title), ' ', h('span', { class: 'dimtext' }, [count(o.items, 'thing', 'things'), o.words, o.nothing ? count(o.nothing, 'session with nothing to show', 'sessions with nothing to show') : null].filter(Boolean).join(' · '))), walk(o.groups)) : null),
    h('h2', {}, 'Reports made'),
    data.reports.length ? h('table', {}, h('thead', {}, h('tr', {}, ['Report', 'In it', 'Made', 'Files', ''].map((t) => h('th', {}, t)))), h('tbody', {}, rows)) : h('div', { class: 'card dimtext' }, 'None yet.'),
    h('p', { class: 'dimtext' }, data.folder ? ['They are written to ', h('span', { class: 'mono' }, data.folder), '. A report made again under the same title takes the place of the last.'] : 'No storage of this show is mounted on this computer to write to: reports are kept in Wyvern\'s own data folder.'),
  ];
};

'use strict';
// Input maps: for each space, what each input of its multicorder or ISO recorder is, by
// the name in its files; and a look at where files of given names would go.
{
  const list = NAV[1][1];
  list.splice(list.findIndex((x) => x[0] === 'recorders') + 1, 0, ['inputs', 'Input map']);
}
const inputLabel = (x) => (x.label || '').trim() || x.name.split(',')[0].trim();
const inputOf = (id) => (S.inputs || []).find((x) => x.id === id);

function editInput(x, spaceId, order) {
  formDialog(x ? 'Input' : `Add an input: ${spaceName(spaceId)}`, [
    { key: 'name', label: 'Name in the file', placeholder: 'Cam 1', help: 'As the recorder writes it, without the number of the file. Spaces, dashes and capitals make no difference: Cam 1 is also CAM_01, and never Cam 11. Several with commas: Cam 1, Camera 1.' },
    { key: 'type_id', label: 'It is', type: 'select', numeric: true, options: optTypes('Work it out') },
    { key: 'label', label: 'Call it', placeholder: 'Wide', help: 'For {input} in file names, and for its track in an editor\'s timeline. Empty: its name in the file.' },
  ], x || { type_id: (S.types.find((t) => t.content === 'camera') || {}).id }, (v) => (x ? api('PUT', '/api/t/inputs/' + x.id, v) : api('POST', '/api/t/inputs', { ...v, show_id: S.show.id, space_id: spaceId, sort_order: order })),
  x ? h('button', { class: 'danger', onclick: guard(async () => { await api('DELETE', '/api/t/inputs/' + x.id); closeModal(); render(); }) }, 'Remove') : null);
}

const inTry = { text: '', path: '', space_id: null, got: null };
PAGES.inputs = async () => {
  const id = S.show.id, rows = await get('/api/t/inputs?show_id=' + id);
  S.inputs = rows;
  const of = (sp) => rows.filter((x) => x.space_id === sp.id);
  const apply = guard(async () => {
    const r = await api('POST', `/api/shows/${id}/rules/apply`);
    toast(`${r.looked_at} recordings read again: ${r.placed_differently || 'none'} placed differently` + (r.refiling ? `, ${r.refiling} moving on storage` : '')); render();
  });
  const copyTo = (sp) => formDialog(`Copy a map to ${sp.name}`, [{ key: 'from', label: 'From', type: 'select', numeric: true, options: S.spaces.filter((o) => o.id !== sp.id && of(o).length).map((o) => [o.id, `${o.name} (${count(of(o).length, 'input', 'inputs')})`]), help: 'What this space already has stays as it is.' }], {},
    async (v) => { const r = await api('POST', `/api/shows/${id}/inputs/copy`, { from: v.from, to: sp.id }); toast(`${count(r.copied, 'input', 'inputs')} copied` + (r.left.length ? `; already here, left: ${r.left.join(', ')}` : '')); });
  const move = (list, n, d) => guard(async (e) => {
    e.stopPropagation();
    const next = list.slice(); [next[n], next[n + d]] = [next[n + d], next[n]];
    await Promise.all(next.map((x, k) => (x.sort_order === k ? null : api('PUT', '/api/t/inputs/' + x.id, { sort_order: k }))));
    render();
  });
  const card = (sp) => {
    const list = of(sp);
    return h('div', { class: 'card', style: 'margin-bottom:12px' },
      h('div', { class: 'row spread' }, h('b', {}, sp.name), h('div', { class: 'row' },
        S.spaces.some((o) => o.id !== sp.id && of(o).length) ? h('button', { class: 'small', onclick: () => copyTo(sp) }, 'Copy from…') : null,
        h('button', { class: 'small', onclick: () => editInput(null, sp.id, list.length ? Math.max(...list.map((x) => x.sort_order)) + 1 : 0) }, 'Add an input'))),
      list.length ? h('table', { style: 'margin-top:8px' }, h('thead', {}, h('tr', {}, ['Name in the file', 'It is', 'Called', ''].map((t) => h('th', {}, t)))),
        h('tbody', {}, list.map((x, n) => h('tr', { class: 'click', onclick: () => editInput(x, sp.id) }, h('td', { class: 'mono' }, x.name), h('td', {}, typeCode(x.type_id) || h('span', { class: 'dimtext' }, 'worked out')), h('td', {}, inputLabel(x)),
          h('td', { class: 'nowrap' }, h('button', { class: 'small', title: 'Earlier', disabled: n === 0, onclick: move(list, n, -1) }, '↑'), ' ', h('button', { class: 'small', title: 'Later', disabled: n === list.length - 1, onclick: move(list, n, 1) }, '↓')))))) : h('div', { class: 'dimtext', style: 'margin-top:6px' }, 'No inputs: its files are sorted by the words in their path.'));
  };
  // ---- a look at some names
  const text = h('textarea', { class: 'mono', rows: 5, style: 'width:100%', value: inTry.text, placeholder: 'Cam 1_0007.mov\nShow CAM 2 01.mp4', oninput: () => { inTry.text = text.value; } });
  const path = h('input', { class: 'mono grow', value: inTry.path, placeholder: 'or a folder to read the names from', oninput: () => { inTry.path = path.value; } });
  const space = fieldInput({ type: 'select', options: optSpaces('as the path says') }, inTry.space_id);
  space.onchange = () => { inTry.space_id = space.value === '' ? null : Number(space.value); };
  const out = h('div', {});
  const show = () => {
    const g = inTry.got;
    if (!g) return fill(out);
    const lost = g.files.filter((x) => x.kind !== 'other' && !x.input_id).length, clash = g.files.filter((x) => x.clash).length;
    fill(out,
      h('p', {}, count(g.files.length, 'file', 'files'), ' ', lost ? badge(`${lost} in no map`, 'warn') : g.files.length ? badge('all in a map', 'good') : null, ' ', clash ? badge(count(clash, 'name', 'names') + ' used twice', 'bad') : null),
      h('table', {}, h('thead', {}, h('tr', {}, ['File', 'Space', 'Input', 'Type', 'Number', 'Would be filed as'].map((t) => h('th', {}, t)))),
        h('tbody', {}, g.files.map((x) => h('tr', { title: x.note || '' }, h('td', { class: 'mono' }, x.file),
          h('td', {}, spaceName(x.space_id) || badge('?', 'warn')), h('td', {}, x.input_id ? inputLabel(inputOf(x.input_id) || { name: '?' }) : x.kind === 'other' ? '' : badge('in no map', 'warn')),
          h('td', {}, typeCode(x.type_id) || badge('?', 'warn')), h('td', { class: 'mono' }, x.number || h('span', { class: 'dimtext' }, 'none')),
          h('td', { class: 'mono' }, x.dest, x.status === 'duplicate' ? h('div', {}, badge('already in the show')) : x.status === 'excluded' ? h('div', {}, badge('left out by a filter')) : x.clash ? h('div', {}, badge(`same name as ${x.clash}`, 'bad')) : null))))),
      h('p', { class: 'dimtext' }, g.more ? 'Only the first 500 were looked at. ' : '', g.timed ? 'The day is taken from each file\'s date; at offload it is read from the recording itself.' : 'Names say nothing of the day or time: these are shown as if recorded at 10:00 on the first day.', ' Filters that look inside a file, and sessions, are not tried here. Nothing has been copied.'));
  };
  const look = guard(async () => { inTry.got = await api('POST', `/api/shows/${id}/inputs/preview`, { text: inTry.text, path: inTry.path, space_id: inTry.space_id }); inTry.show = id; show(); });
  if (inTry.show !== id) { inTry.got = null; inTry.space_id = null; space.value = ''; }
  if (inTry.got) setTimeout(look, 0); // the map may have changed since
  return [
    head('Input map', 'What each input of a multicorder or ISO recorder is, theatre by theatre. The name in the file says which input it was; the map says what that is, and where it goes. The number the recorder gave the file is kept as it is.',
      h('button', { onclick: apply, title: 'Sort what is already in the show again, with the maps and the filters. What is set by hand stays as it is.' }, 'Apply to what is already here')),
    S.spaces.length ? S.spaces.map(card) : h('div', { class: 'card' }, 'No spaces yet. Add them under Spaces & schedule.'),
    h('h2', {}, 'Try some names'),
    h('div', { class: 'card' }, text, h('div', { class: 'row', style: 'margin-top:8px' }, path, h('button', { onclick: () => pickFolder(inTry.path, (p) => { inTry.path = p; path.value = p; look(); }) }, 'Choose…')),
      h('div', { class: 'row', style: 'margin-top:8px' }, 'Space, if the path does not say', space, h('button', { class: 'primary', onclick: look }, 'Show where they go')), out),
  ];
};

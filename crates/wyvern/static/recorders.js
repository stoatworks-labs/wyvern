'use strict';
// Recorder setup: every machine that records at the show, what it should name its
// recordings, what is left to do to it, and its cards: formatted, marked, handed out.
{
  NAV[1][1].unshift(['recorders', 'Recorders']);
}
const REC_FORMATS = [['', 'As its maker says'], ['exfat', 'exFAT'], ['fat32', 'FAT32'], ['hfs', 'Mac OS Extended (Journaled)']];
let REC_KINDS = null;
const recKinds = async () => REC_KINDS || (REC_KINDS = await get('/api/recorders/kinds'));
const lasts = (sec) => sec == null ? '' : sec >= 3600 ? `${Math.floor(sec / 3600)} h ${Math.floor(sec / 60) % 60} min left` : `${Math.floor(sec / 60)} min left`;

async function editRecorder(r) {
  const kinds = await recKinds(), id = S.show.id;
  const f = formDialog(r ? 'Recorder' : 'Add a recorder', [
    { key: 'name', label: 'Name', placeholder: 'e.g. HyperDeck 1' },
    { key: 'kind', label: 'What it is', type: 'select', options: kinds.map((k) => [k.id, k.label]) },
    { key: 'address', label: 'Network address', placeholder: '192.168.1.20', help: 'For a HyperDeck or an ATEM.' },
    { key: 'space_id', label: 'Space', type: 'select', numeric: true, options: optSpaces('Not set') },
    { key: 'type_id', label: 'Records', type: 'select', numeric: true, options: optTypes('Work it out') },
    { key: 'name_template', label: 'Recording name', placeholder: '{space}_{recorder}', help: 'May use {show}, {space}, {type} and {recorder}. It is cut to what the recorder takes.' },
    { key: 'card_format', label: 'Card format', type: 'select', options: REC_FORMATS },
    { key: 'notes', label: 'Notes', type: 'textarea' },
  ], r || { kind: 'hyperdeck' }, (v) => (r ? api('PUT', '/api/t/recorders/' + r.id, v) : api('POST', '/api/t/recorders', { ...v, show_id: id })),
  r ? h('button', { onclick: () => confirmDialog('Remove this recorder?', `${r.name} is taken off the list. Its recordings are not touched.`, 'Remove', () => api('DELETE', '/api/t/recorders/' + r.id)) }, 'Remove') : null);
  const says = h('div', { class: 'help' });
  f.els.card_format.after(says);
  const show = () => {
    const k = kinds.find((x) => x.id === f.els.kind.value) || {};
    f.els.address.disabled = !k.network;
    fill(says, k.card, k.card_source ? h('div', { class: 'dimtext' }, 'From: ' + k.card_source) : null);
  };
  f.els.kind.addEventListener('change', show); show();
}

function clockDialog(r) {
  const now = new Date(), pad = (n) => String(n).padStart(2, '0');
  const at = h('input', { class: 'mono', value: `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())} ${pad(now.getHours())}:${pad(now.getMinutes())}:00` });
  const save = (body) => guard(async () => { await api('POST', `/api/recorders/${r.id}/clock`, body); closeModal(); render(); });
  modal(`The clock of ${r.name}`, h('div', {},
    h('p', {}, 'If its clock is right, say so. If it cannot be set, type a time it is about to show, and press the button as it shows it: the times of its recordings are then put right at offload.'),
    h('div', { class: 'form' }, h('label', {}, 'It shows'), at)),
  [h('button', { onclick: closeModal }, 'Cancel'), h('button', { onclick: save({ right: true }) }, 'It is right'), h('button', { class: 'primary', onclick: () => save({ shown: at.value.trim() })() }, 'It shows this now')]);
}

// The cards in this computer, to format for a recorder or only to mark.
async function cardDialog(r) {
  const kinds = await recKinds(), k = kinds.find((x) => x.id === r.kind) || {};
  const list = h('div', {}, 'Looking at the cards…');
  let busy = false;
  const eject = h('input', { type: 'checkbox', checked: true });
  const done = guard(async (d, body) => {
    if (busy) return;
    busy = true;
    fill(list, `Formatting ${d.name} for ${r.name}…`);
    try {
      const x = await api('POST', `/api/recorders/${r.id}/format`, { disk: d.disk, print: d.print, size: d.size, lose: d.unsaved, unknown: d.unknown, eject: eject.checked });
      toast(`Formatted as ${x.made.format} and marked as ${r.name}'s` + (x.made.ejected === true ? ': it can be taken out' : ''));
      if (typeof x.made.ejected === 'string') toast('Formatted and marked, but not ejected: ' + x.made.ejected, true);
      render();
    } finally { busy = false; await look(); }
  });
  const ask = (d) => {
    const loses = d.unsaved || d.unknown;
    const typed = h('input', { placeholder: d.name });
    const go = h('button', { class: 'primary', disabled: loses, onclick: () => done(d) }, 'Format');
    typed.oninput = () => { go.disabled = typed.value.trim() !== d.name.trim(); };
    fill(list, h('div', { class: 'card' },
      h('p', {}, h('b', {}, `Format ${d.name} (${bytes(d.size)}) for ${r.name}?`), ' Everything on it goes, and cannot be brought back.'),
      d.unsaved ? h('div', { class: 'note' }, h('b', {}, count(d.unsaved, 'file on it is', 'files on it are') + ' not proved safe in Wyvern'), ': ' + d.examples.join(', ') + (d.unsaved > d.examples.length ? '…' : '')) : null,
      d.unknown ? h('div', { class: 'note' }, 'What is on it could not all be read, so Wyvern cannot say what would be lost.') : null,
      loses ? h('div', { class: 'form' }, h('label', {}, 'To lose it, type the card\'s name'), typed) : h('p', {}, d.files ? `All ${count(d.files, 'file', 'files')} on it are safe in Wyvern.` : 'There is nothing on it.'),
      h('div', { class: 'row', style: 'justify-content:flex-end' }, h('button', { onclick: () => look() }, 'Back'), go)));
  };
  const markOnly = (v, replace) => guard(async () => {
    try { await api('POST', `/api/recorders/${r.id}/mark`, { path: v.path, replace }); } catch (e) {
      if (!replace && /is marked as/.test(e.message)) return fill(list, h('div', { class: 'card' }, h('p', {}, e.message + '.'), h('div', { class: 'row' }, h('button', { onclick: () => look() }, 'Back'), h('button', { class: 'primary', onclick: markOnly(v, true) }, `Make it ${r.name}'s`))));
      throw e;
    }
    toast(`${v.name} is marked as ${r.name}'s`); render(); await look();
  });
  const look = guard(async () => {
    const [c, fs] = await Promise.all([get('/api/cards'), get('/api/meta')]);
    fill(list,
      h('h3', {}, 'Format and mark'),
      !c.supported ? h('p', { class: 'dimtext' }, 'Cards are formatted by Wyvern on a Mac only. Format it in the recorder, then mark it below.')
        : c.disks.length ? h('table', {}, h('tbody', {}, c.disks.map((d) => h('tr', {},
          h('td', {}, h('b', {}, d.name || 'No name'), h('div', { class: 'sub' }, `${bytes(d.size)} · ${d.disk}`)),
          h('td', {}, d.recorder ? h('div', { class: 'sub' }, `marked as ${d.recorder}'s`) : null,
            d.refused ? h('span', { class: 'dimtext' }, 'Not formatted here: ' + d.refused) : d.unknown ? badge('cannot be read', 'warn') : d.unsaved ? badge(count(d.unsaved, 'file', 'files') + ' not safe', 'bad') : badge(d.files ? 'all safe' : 'empty', 'good')),
          h('td', {}, d.refused ? null : h('button', { class: 'small', onclick: () => ask(d) }, 'Format…')))))) : h('p', { class: 'dimtext' }, 'No card or drive is plugged in to the computer Wyvern runs on.'),
      c.supported ? h('label', { class: 'tick' }, eject, ' Eject it when it is done') : null,
      h('h3', {}, 'Only mark'),
      h('p', { class: 'dimtext' }, 'For a card the recorder formatted. Writes one small file, WYVERN.TXT, and touches nothing else.'),
      h('div', { class: 'row' }, (c.supported ? c.disks.filter((d) => !d.refused).flatMap((d) => d.mounts.map((m) => ({ path: m, name: m.split('/').pop() }))) : fs.volumes).map((v) => h('button', { class: 'small', onclick: markOnly(v, false) }, '⏏ ' + v.name))));
  });
  modal(`Cards for ${r.name}`, h('div', {}, h('p', {}, k.card), k.card_here ? null : h('div', { class: 'note' }, 'Try one card formatted here in the recorder before you do them all.'), list),
    [h('button', { onclick: () => { if (!busy) look(); } }, 'Look again'), h('button', { onclick: closeModal }, 'Close')]);
  wideModal();
  look();
}

PAGES.recorders = async () => {
  const id = S.show.id;
  const [rows, kinds] = await Promise.all([get(`/api/shows/${id}/recorders`), recKinds()]);
  const post = (r, what, body, said) => guard(async () => { const x = await api('POST', `/api/recorders/${r.id}/${what}`, body || {}); if (said) toast(said(x)); render(); });
  const all = guard(async () => {
    toast('Asking each of them…');
    await Promise.allSettled(rows.filter((r) => r.network).map((r) => api('POST', `/api/recorders/${r.id}/check`)));
    render();
  });
  const ready = rows.filter((r) => !r.left.length).length;
  const one = (r) => {
    const read = r.reading || {}, on = read.ok && read.recording;
    return h('div', { class: 'card' },
      h('div', { class: 'row spread' },
        h('div', {}, h('b', {}, r.name), ' ', r.left.length ? badge('not ready', 'warn') : badge('ready', 'good'), ' ', on ? badge('● recording', 'bad') : null,
          h('div', { class: 'sub' }, [(kinds.find((k) => k.id === r.kind) || {}).label, r.space_id ? spaceName(r.space_id) : 'no space set', r.network ? r.address : null].filter(Boolean).join(' · '))),
        h('div', { class: 'row' },
          r.network ? [h('button', { class: 'small', onclick: post(r, 'check') }, 'Check'),
            r.want && read.ok && read.name !== r.want ? h('button', { class: 'small primary', disabled: on, onclick: post(r, 'name', {}, (x) => `${r.name} now names its recordings ${x.reading.name}`) }, 'Set its name') : null,
            read.ok ? h('button', { class: 'small', onclick: on ? () => confirmDialog('Stop recording?', `${r.name} is recording. This stops it.`, 'Stop it', () => api('POST', `/api/recorders/${r.id}/record`, { on: false })) : post(r, 'record', { on: true }, () => `${r.name} is recording`) }, on ? 'Stop…' : 'Record') : null] : null,
          h('button', { class: 'small', onclick: guard(() => cardDialog(r)) }, 'Cards…'), h('button', { class: 'small', onclick: guard(() => editRecorder(r)) }, 'Edit'))),
      r.left.length ? h('div', { class: 'dimtext', style: 'margin:6px 0' }, 'Left: ' + r.left.join('; ')) : null,
      r.want ? h('div', { style: 'margin:6px 0' }, 'Recordings named ', h('span', { class: 'mono' }, r.want), r.cut ? h('span', { class: 'dimtext' }, ' (cut to fit)') : null, r.same_name ? [' ', badge('another has the same name', 'warn')] : null) : null,
      read.ok ? h('div', { class: 'sub' }, [read.model, read.input ? 'input ' + read.input : null, ...(read.media || []).map((m) => `${m.name || 'disk'}: ${m.ready ? lasts(m.seconds) || 'ready' : m.status}`), 'checked ' + String(read.at).slice(11, 16)].filter(Boolean).join(' · ')) : null,
      h('div', { style: 'margin-top:8px' }, r.steps.map((x) => h('div', { class: 'row' }, tick(x.text, x.done, (v) => post(r, 'tick', { step: x.id, on: v })()),
        x.id === 'clock' ? h('button', { class: 'small', onclick: () => clockDialog(r) }, 'Clock…') : null,
        x.id === 'clock' && r.clock_error ? h('span', { class: 'dimtext' }, `${shiftWords(Math.abs(r.clock_error)).slice(1)} ${r.clock_error > 0 ? 'fast' : 'slow'}: put right at offload`) : null))),
      r.notes ? h('div', { class: 'sub' }, r.notes) : null);
  };
  return [
    head('Recorders', 'Every machine that records at the show: which room it is in, what it names its recordings, and whether it is ready. Its cards are formatted and marked here, and Wyvern knows whose they are when they come back.',
      rows.some((r) => r.network) ? h('button', { onclick: all }, 'Check all') : null, h('button', { class: 'primary', onclick: guard(() => editRecorder(null)) }, 'Add a recorder')),
    rows.length ? [h('p', {}, badge(`${ready} of ${rows.length} ready`, ready === rows.length ? 'good' : 'warn')), rows.map(one)] : h('div', { class: 'card' }, 'No recorders yet. Add each one that will record.'),
  ];
};

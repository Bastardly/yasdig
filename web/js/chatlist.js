import { $, esc, getJSON } from './dom.js';
import { gridMarks, star, wireStars } from './gridmark.js';
import { byName, listBar } from './listtools.js';

// ---- The Chats dialog -------------------------------------------------------
//
// The Assistant panel's chat select is fine for the last few chats and no use
// for the fortieth "What does CFG do?" (asked for, 2026-12-15: chats could
// only be deleted one at a time). *Chats…* opens this: the panel's tab's chats
// as a list, a search row over their words, and the work-item grid's tools —
// the star, *Click to delete*, and *Delete all* — through `gridmark.js`, the
// one place on the page that removes files.
//
// Current lists both shelves, starred chats flagged, as `/chats` does; a
// starred chat lives in user/favorite_chats/ and is out of reach of a delete
// here (`ids()`), as a starred work item is. Close server's *Clear agent
// chats* (Settings) is the same rule on the way out.
//
// The search reads `/chats-text` — the title, what was typed, the agent's
// replies and prompts — fetched when the dialog opens, never on the panel's
// polls. One dialog for both panels: `openChats` says whose it is this time.

let chats = []; // the tab's chats, from `/chats`
let words = new Map(); // id → searchable text
let shown = [];
let owner = null; // { pane, current(), open(id), changed() }
let seq = 0;

const when = (ms) => new Date(ms).toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric' });

const bar = listBar({
  host: 'chbar',
  key: 'chats',
  text: (c) => `${c.title} ${words.get(c.id) ?? ''}`,
  filters: [{
    id: 'kept',
    label: 'chats',
    options: (list) => [['starred', 'Starred'], ['unstarred', 'Not starred']]
      .filter(([v]) => list.some((c) => (v === 'starred') === !!c.favorite)),
    test: (c, v) => (v === 'starred') === !!c.favorite,
  }],
  sorts: [
    ['used', 'Last used', null],
    ['newest', 'Newest first', (a, b) => b.created_ms - a.created_ms],
    ['oldest', 'Oldest first', (a, b) => a.created_ms - b.created_ms],
    ['title', 'By title', (a, b) => byName(a.title, b.title) || b.updated_ms - a.updated_ms],
  ],
  onChange: () => { narrow(); draw(); },
});

const marks = gridMarks({
  grid: 'chgrid',
  mode: 'chmode',
  // What is shown and not starred: a search narrows Delete all to it.
  ids: () => shown.filter((c) => !c.favorite).map((c) => c.id),
  reload: () => load(true),
  err: (msg) => { $('cherr').textContent = msg; },
  onMode: () => mark(),
  actions: [{
    value: 'delete',
    button: 'chdelete',
    mark: 'sel',
    label: (n) => `Delete ${n} selected`,
    route: () => '/chats/delete',
    key: 'ids',
    all: {
      button: 'chdeleteall',
      noun: 'chat',
      label: (n) => (bar.active() ? `Delete ${n} shown, unstarred`
        : n ? `Delete all ${n} unstarred` : 'Delete all unstarred'),
    },
  }],
});

function narrow() {
  shown = bar.apply(chats);
  marks.prune(shown.map((c) => c.id));
}

// A row: the chat's newest picture (its title's first letter where it has
// none) and the title beside it, on two lines. A list rather than tiles
// (asked for, 2026-12-15): a title is a sentence, and under a thumbnail it ran
// into the next tile's.
function tile(c) {
  const pic = c.thumb
    ? `<img class="chatthumb" src="/chats/${esc(c.id)}/thumb.png?v=${c.updated_ms}" alt="" loading="lazy">`
    : `<span class="castletter chatthumb" aria-hidden="true">${esc((c.title || '?').trim().charAt(0).toUpperCase())}</span>`;
  return `<span class="tile"><button type="button" class="chatrow" data-id="${esc(c.id)}" title="${esc(c.title)}">${pic}
    <span class="chatcap"><b>${esc(c.title)}</b><span class="sub">${when(c.updated_ms)}</span></span></button>${
    star(!!c.favorite)}</span>`;
}

function draw() {
  const el = $('chgrid');
  el.innerHTML = shown.length ? shown.map(tile).join('')
    : `<p class="sub">${chats.length ? 'No chat matches the search.' : 'No chats on this tab yet.'}</p>`;
  for (const b of el.querySelectorAll('button[data-id]')) {
    b.addEventListener('click', () => pick(b.dataset.id));
  }
  wireStars(el, {
    of: (btn) => {
      const id = btn.previousElementSibling.dataset.id;
      return { favorite: !!chats.find((c) => c.id === id)?.favorite, body: { ids: [id] } };
    },
    add: '/favorite-chats/add',
    remove: '/favorite-chats/remove',
    reload: () => load(true),
    err: (msg) => { $('cherr').textContent = msg; },
  });
  mark();
}

function mark() {
  const open = owner?.current();
  for (const b of $('chgrid').querySelectorAll('button[data-id]')) {
    marks.mark(b, b.dataset.id);
    b.classList.toggle('active', b.dataset.id === open);
  }
  marks.sync();
}

function pick(id) {
  if (marks.toggle(id)) {
    mark();
    return;
  }
  $('chatsdlg').close();
  owner?.open(id);
}

// `changed`: a star or a delete moved something, which the panel's select
// shows too.
async function load(changed = false) {
  const mine = ++seq;
  let list = [];
  let text = [];
  try {
    [list, text] = await Promise.all([getJSON('/chats'), changed ? null : getJSON('/chats-text')]);
  } catch (e) {
    $('cherr').textContent = 'Could not load the chats: ' + (e.message || e);
  }
  if (mine !== seq) return;
  chats = (Array.isArray(list) ? list : []).filter((c) => (c.context ?? 'image') === owner?.pane);
  if (Array.isArray(text)) words = new Map(text.map((t) => [t.id, t.text]));
  narrow();
  draw();
  if (changed) owner?.changed();
}

// Open the dialog for one panel: `pane` is its tab, `current()` the chat it
// shows, `open(id)` shows another, `changed()` re-reads its select.
export function openChats(o) {
  owner = o;
  $('cherr').textContent = '';
  // Marks belong to the last opening; start in open mode.
  const open = document.querySelector('input[name=chmode][value=open]');
  if (!open.checked) {
    open.checked = true;
    open.dispatchEvent(new Event('change'));
  }
  $('chatsdlg').showModal();
  load();
}

export function initChatList() {
  bar.init();
  marks.init();
  $('chclose').addEventListener('click', () => $('chatsdlg').close());
  $('chatsdlg').addEventListener('click', (e) => {
    if (e.target === $('chatsdlg')) $('chatsdlg').close();
  });
}

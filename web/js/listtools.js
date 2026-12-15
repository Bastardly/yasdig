import { $, esc } from './dom.js';

// ---- Search, filter and sort, above a list ---------------------------------
//
// One row above a grid or list: a search box, a select per filter, a sort
// select and an "N of M" count. Every list on the page is already loaded
// whole (a few hundred entries at most), so this narrows in the browser — no
// server search, no results list; the grid itself is the result.
//
// A factory in `gridmark.js`'s shape: closures until `init()`, which draws the
// row into `host` and wires it. Each list declares what it searches and how it
// sorts:
//
//   key      names the list in localStorage (`yasdig.sort.<key>`)
//   text     item → the string the search box matches, case ignored; every
//            word typed must appear somewhere in it
//   filters  [{ id, label, options(items) → [[value, label]], test(item, value) }]
//            — a select each, "All <label>" first. Options are re-read from
//            the items on every `apply`, so a model appears once it has a
//            picture and goes when its last one is deleted.
//   sorts    [[id, label, compare]], the first the default — the list's own
//            order, which every list had before this existed
//   onChange runs when the person changes anything in the row
//
// **Only the sort is remembered** (asked for, 2026-12-15). Search text and
// filters start empty on every load: a grid that comes back half-empty the
// next day, with nothing saying why, is the thing to avoid. Mind's galaxy UI
// landed on the same rule for its search.
//
// **No sort may use a mark** (favourite, recommended): starring a tile must
// never move it out from under the cursor (`recommend-without-reordering`).
//
// What a filter hides is out of reach of the grid's actions too: the owner
// passes the *shown* items to `gridMarks`' `ids()`, so *Delete all* becomes
// "Delete N shown" and a search for "cat" can't empty the shelf.
export function listBar({ host, key, text, filters = [], sorts, onChange }) {
  const storeKey = `yasdig.sort.${key}`;
  let query = '';
  const picked = Object.fromEntries(filters.map((f) => [f.id, '']));
  let sort = sorts[0][0];
  // What the last `apply` was given and returned, for the count.
  let total = 0;
  let shown = 0;

  const words = () => query.toLowerCase().split(/\s+/).filter(Boolean);
  const filtering = () => filters.some((f) => picked[f.id] !== '');

  function matches(item) {
    const w = words();
    if (w.length) {
      const hay = text(item).toLowerCase();
      if (!w.every((x) => hay.includes(x))) return false;
    }
    return filters.every((f) => picked[f.id] === '' || f.test(item, picked[f.id]));
  }

  // The filter selects' options follow the items; a picked value that has
  // gone (its last item deleted) drops back to "All", or the grid would sit
  // empty under a filter the select can no longer show.
  function fillFilters(items) {
    for (const f of filters) {
      const sel = $(host).querySelector(`select[data-filter="${f.id}"]`);
      if (!sel) continue;
      const opts = f.options(items);
      if (picked[f.id] !== '' && !opts.some(([v]) => v === picked[f.id])) picked[f.id] = '';
      const html = `<option value="">All ${esc(f.label)}</option>`
        + opts.map(([v, l]) => `<option value="${esc(v)}">${esc(l)}</option>`).join('');
      if (sel.dataset.html !== html) { sel.innerHTML = html; sel.dataset.html = html; }
      sel.value = picked[f.id];
      // A filter with one choice or none has nothing to narrow.
      sel.hidden = opts.length < 2 && picked[f.id] === '';
    }
  }

  function syncCount() {
    const el = $(host).querySelector('[data-count]');
    if (el) el.textContent = active() ? `${shown} of ${total}` : '';
    const all = $(host).querySelector('[data-showall]');
    if (all) all.hidden = !filtering();
  }

  function active() {
    return words().length > 0 || filtering();
  }

  return {
    // The items to draw, narrowed and in order. Never mutates `items`.
    apply(items) {
      fillFilters(items);
      const cmp = (sorts.find(([id]) => id === sort) ?? sorts[0])[2];
      const out = items.filter(matches);
      if (cmp) out.sort(cmp);
      total = items.length;
      shown = out.length;
      syncCount();
      return out;
    },

    // Whether anything is narrowing the list: the owner's "Delete all" turns
    // into "Delete N shown" on it.
    active,

    init() {
      try {
        const saved = localStorage.getItem(storeKey);
        if (sorts.some(([id]) => id === saved)) sort = saved;
      } catch { /* a private window: the default order holds */ }
      $(host).innerHTML = `
        <input type="search" data-search placeholder="Search" aria-label="Search">
        ${filters.map((f) => `<select data-filter="${esc(f.id)}" aria-label="${esc(f.label)}" hidden></select>`).join('')}
        <button type="button" class="btn" data-showall hidden title="Clear the filters; the search stays">Show all</button>
        ${sorts.length > 1 ? `<select data-sort aria-label="Sort">${sorts.map(([id, l]) =>
          `<option value="${esc(id)}"${id === sort ? ' selected' : ''}>${esc(l)}</option>`).join('')}</select>` : ''}
        <span class="meta" data-count></span>`;
      const box = $(host).querySelector('[data-search]');
      box.addEventListener('input', () => { query = box.value; onChange(); });
      // Escape clears the box, as a browser's own search fields do in most
      // engines — said here so it holds in the ones that don't.
      box.addEventListener('keydown', (e) => {
        if (e.key === 'Escape' && box.value) {
          e.stopPropagation();
          box.value = '';
          query = '';
          onChange();
        }
      });
      for (const sel of $(host).querySelectorAll('select[data-filter]')) {
        sel.addEventListener('change', () => { picked[sel.dataset.filter] = sel.value; onChange(); });
      }
      $(host).querySelector('[data-showall]').addEventListener('click', () => {
        for (const f of filters) picked[f.id] = '';
        onChange();
      });
      $(host).querySelector('[data-sort]')?.addEventListener('change', (e) => {
        sort = e.target.value;
        try {
          localStorage.setItem(storeKey, sort);
        } catch { /* not remembered; still applied */ }
        onChange();
      });
    },
  };
}

// ---- Shared pieces for picture lists ---------------------------------------

// Case-insensitive, then by bytes: the server's `config::name_order`.
export const byName = (a, b) => a.localeCompare(b, undefined, { sensitivity: 'base' }) || (a < b ? -1 : a > b ? 1 : 0);

// The sorts a grid of pictures offers. `when` reads an item's time; the
// listing's own order is newest first, so that is the default.
export const pictureSorts = (when) => [
  ['newest', 'Newest first', (a, b) => when(b) - when(a)],
  ['oldest', 'Oldest first', (a, b) => when(a) - when(b)],
  ['model', 'By model', (a, b) => byName(a.template || '', b.template || '') || when(b) - when(a)],
  ['size', 'Largest first', (a, b) => (b.width * b.height) - (a.width * a.height) || when(b) - when(a)],
  ['aspect', 'Widest first', (a, b) => aspect(b) - aspect(a) || when(b) - when(a)],
];
const aspect = (p) => (p.height ? p.width / p.height : 1);

// The "Model" filter: every model a picture in the list was made with.
export const modelFilter = {
  id: 'model',
  label: 'models',
  options: (items) => [...new Set(items.map((p) => p.template).filter(Boolean))]
    .sort(byName).map((m) => [m, m]),
  test: (p, m) => p.template === m,
};

import { $, esc, getJSON, post } from './dom.js';
import { S, escErr } from './state.js';
import { setBusy, setIdle, onIdle } from './busy.js';
import { cancelPost, guardClose, lookKey, onPassResult, onViewerResult, setLook, showFullSize, setViewerImage } from './viewer.js';
import { gridMarks, star, wireStars } from './gridmark.js';
import { listBar, modelFilter, pictureSorts } from './listtools.js';
import { passRunning } from './jobs.js';
import { openOutputClip } from './clipview.js';
import { playSound } from './sounds.js';

// ---- Outputs ----------------------------------------------------------------
//
// work/output/ as a gallery. Every other tab reads that directory for something
// to start *from*; this one is for looking at what is already finished, and for
// grading it.
//
// The tab is deliberately the grid and nothing else: click a tile and the viewer
// opens on it, arrow keys step through the gallery with the dialog left up. It
// offers no Refine and no Hi-res, and that is the point rather than an omission —
// a saved output is `display`, with its grade and its RCAS already in the pixels,
// so a diffusion over one is exactly what invariant 1 exists to prevent. See
// `Engine::open_output`, which says the same thing from the other end.

// ---- Shared: the output grid ------------------------------------------------

// Everything in one gallery, newest first: `outputs` is work/output/,
// `favorite-outputs` is user/favorite_outputs/ — the route's first segment, the
// way the work-item grid's shelf is. `[]` on failure rather than a throw:
// three callers draw a grid from this and an empty one reads correctly as
// "nothing to pick", which is also what a fresh install has.
export async function fetchOutputs(gallery = 'outputs') {
  try {
    const list = await getJSON(`/${gallery}`);
    return Array.isArray(list) ? list : [];
  } catch {
    return [];
  }
}

// One tile, drawn the same wherever an output is shown, from either gallery.
// The thumbnail is always the `/outputs` route: the server finds a stem in
// whichever gallery holds it, so a favourite needs no route of its own.
//: this tab, and the
// picker dialog behind every "Start from" slot (`source-slot.js`). It was
// written out three times before, which is three chances for the declared height to drift from
// what `.wigrid` actually draws — and when it does, the strip reflows as the
// thumbnails decode.
//
// No `width`/`height` from the server, unlike the work-item grid: an output's
// thumbnail is generated on first request, so there is nothing to report about
// its size until it exists. The aspect from the sidecar reserves the space, and
// a sidecar-less image (`0`) falls back to a square.
// A stem whose picture was saved over this session, and when: the tile's URL
// carries it, so the browser fetches the new thumbnail instead of reusing the
// old one under the same name. The server routes on the path alone.
const edited = new Map();

// `star`, when given, is `wireStars`' options: each tile gets the favourite
// star. The picker behind "Start from" passes none — choosing is its only job.
export function outputGrid(el, list, { height = 200, empty = '', onPick, star: stars }) {
  el.innerHTML = list.map((o) => {
    // A sound has no picture: a note and its length, square.
    if (o.audio) {
      const tile = `<button type="button" data-stem="${esc(o.stem)}" class="soundtile" title="${esc(o.stem)}&#10;a sound"
        style="width:${height}px;height:${height}px"><span class="soundmark" aria-hidden="true">♪</span>
        <span class="soundlen">${(o.seconds ?? 0).toFixed(1)} s</span></button>`;
      return stars ? `<span class="tile">${tile}${star(o.favorite)}</span>` : tile;
    }
    const w = o.height ? Math.round(height * o.width / o.height) : height;
    // A saved clip has no size or seed in its listing, and a play mark.
    const tip = o.video ? `${esc(o.stem)}&#10;a clip` : `${esc(o.prompt || o.stem)}&#10;${o.width}×${o.height} · seed ${o.seed}${
      o.template ? ` · ${esc(o.template)}` : ''}`;
    const tile = `<button type="button" data-stem="${esc(o.stem)}"${o.video ? ' class="vidtile"' : ''}
      title="${tip}">
      <img src="/outputs/${esc(o.stem)}/thumb.png${edited.has(o.stem) ? `?v=${edited.get(o.stem)}` : ''}" alt="" loading="lazy"
        ${o.video ? '' : `width="${w}" `}height="${height}">${o.video ? '<span class="playmark" aria-hidden="true">▶</span>' : ''}</button>`;
    return stars ? `<span class="tile">${tile}${star(o.favorite)}</span>` : tile;
  }).join('') || empty;
  for (const b of el.querySelectorAll('button[data-stem]')) {
    b.addEventListener('click', () => onPick(b.dataset.stem));
  }
  if (stars) wireStars(el, stars);
}

// ---- The tab ----------------------------------------------------------------

// Which gallery the grid shows, as the first segment of its routes. See
// `Gallery` in `src/workitems.rs`, and `shelf` in workitems.js, which this is
// one directory along.
let gallery = 'outputs';
// Bumped per `loadOutputs`; only the newest answer may draw.
let loadSeq = 0;
const onFavorites = () => gallery === 'favorite-outputs';

// The gallery's whole listing, and `outputs`: what the search row leaves of
// it, in its order. `outputs` is what the grid draws, what Delete reaches and
// what ← / → step through, so a search narrows all three alike.
let listed = [];
let outputs = [];

const KINDS = [['image', 'Pictures'], ['video', 'Clips'], ['audio', 'Sounds']];
const kindOf = (o) => (o.video ? 'video' : o.audio ? 'audio' : 'image');
const bar = listBar({
  host: 'obar',
  key: 'outputs',
  text: (o) => `${o.stem} ${o.prompt ?? ''} ${o.template ?? ''} ${o.video || o.audio ? '' : o.seed}`,
  filters: [modelFilter, {
    id: 'kind',
    label: 'kinds',
    options: (list) => KINDS.filter(([k]) => list.some((o) => kindOf(o) === k)),
    test: (o, k) => kindOf(o) === k,
  }],
  sorts: pictureSorts((o) => o.created_ms),
  onChange: () => {
    const open = outputs[index]?.stem;
    narrow(open);
    drawGrid();
  },
});

// Re-run the search row, keep the open image's place by name, and drop marks
// on what it hid: a mark nobody can see must not ride along in a delete.
function narrow(open) {
  outputs = bar.apply(listed);
  index = open ? outputs.findIndex((o) => o.stem === open) : -1;
  del.prune(outputs.map((o) => o.stem));
}
// Which tile is open in the viewer, and the only cursor the arrow keys move.
// -1 when nothing has been opened yet.
let index = -1;
// An open is a job on the serialized display worker, so a held arrow key has to coalesce
// the way a slider drag does (see runPost): while one is in flight the latest
// target is remembered and fired once, rather than eight of them queueing up and
// then playing back as a slideshow after the key is released.
let opening = false;
let queued = null;

// Marking, the buttons and the requests, shared with the work-item grid.
// These are the two places on the page that remove a file, and a fix to one that
// missed the other would be a fix that only half worked. The same two actions
// too: keep (a copy into user/favorite_outputs/) and delete, which follows the
// gallery.
const del = gridMarks({
  grid: 'ogrid',
  mode: 'omode',
  // On Current, only what lives in work/output/: a starred image is in
  // user/favorite_outputs/, out of reach of a delete here until un-starred.
  ids: () => outputs.filter((o) => onFavorites() || !o.favorite).map((o) => o.stem),
  reload: loadOutputs,
  err: (msg) => { $('oerr').textContent = msg; },
  onMode: () => markGrid(),
  // Keeping one is the tile's star (`wireStars`), not a mode here.
  actions: [{
    value: 'delete',
    button: 'odelete',
    mark: 'sel',
    label: (n) => `Delete ${n} selected`,
    route: () => `/${gallery}/delete`,
    key: 'stems',
    all: {
      button: 'odeleteall',
      noun: 'saved image',
      label: (n) => (bar.active() ? `Delete ${n} shown, unstarred`
        : n ? `Delete all ${n} unstarred` : 'Delete all unstarred'),
      // Not on Favorites: emptying that in one press is what it exists to
      // prevent. The same rule as the work-item shelf.
      when: () => !onFavorites(),
    },
  }],
});

// Flip which gallery the grid reads. The mode goes back to open (marks belong
// to the gallery they were made on), and the image open in the viewer stays
// open, since it is a copy in scratch either way.
function setGallery(next) {
  gallery = next;
  $('ocurrent').classList.toggle('active', !onFavorites());
  $('ofavorites').classList.toggle('active', onFavorites());
  $('owhere').textContent = (onFavorites() ? 'user/favorite_outputs/' : 'work/output/')
    + ' — click one to open it in the viewer, then ← / → to step';
  const open = document.querySelector('input[name=omode][value=open]');
  if (!open.checked) {
    open.checked = true;
    open.dispatchEvent(new Event('change'));
  }
  loadOutputs();
}

export async function loadOutputs() {
  // Which image is open, by name rather than by number: a save lands at the
  // head of a newest-first list and shifts every index below it, and a refresh
  // can drop an entry entirely. `-1` if it has gone.
  const open = outputs[index]?.stem;
  // The gallery can be flipped mid-flight, and the loser of that race must not
  // draw one gallery's tiles under the other's buttons.
  const from = gallery;
  // And an older load on the same gallery must not land after a newer one.
  const mine = ++loadSeq;
  const list = await fetchOutputs(from);
  if (from !== gallery || mine !== loadSeq) return;
  listed = list;
  narrow(open);
  drawGrid();
}

function drawGrid() {
  outputGrid($('ogrid'), outputs, {
    empty: listed.length ? '<p class="sub">Nothing here matches the search.</p>' : onFavorites()
      ? '<p class="sub">No favorites yet — star an image on Current to keep it.</p>'
      : '<p class="sub">Nothing in work/output/ yet — press "Save to output" '
        + 'under an image on the Image tab, or upload one with Start from.</p>',
    onPick: pick,
    // Starring moves the image to user/favorite_outputs/ and un-starring moves
    // it back; it stays in Current's grid either way, and keeps its stem, so
    // the viewer and the thumbnail routes find it by name wherever it is.
    star: {
      of: (btn) => {
        const stem = btn.previousElementSibling.dataset.stem;
        const o = outputs.find((x) => x.stem === stem);
        return { favorite: !!o?.favorite, body: { stems: [stem] } };
      },
      add: '/favorite-outputs/add',
      remove: '/favorite-outputs/remove',
      reload: loadOutputs,
      err: (msg) => { $('oerr').textContent = msg; },
    },
  });
  markGrid();
}

// In delete mode a click only *marks*, exactly as it does in the work-item grid:
// nothing goes until the button above the grid is pressed. Otherwise it opens.
function pick(stem) {
  if (del.toggle(stem)) {
    markGrid();
    return;
  }
  // A saved clip plays in the clip dialog; Refine & adjust is for pictures.
  const o = outputs.find((x) => x.stem === stem);
  if (o?.video) {
    openOutputClip(stem);
    return;
  }
  // A sound plays where it is.
  if (o?.audio) {
    playSound(stem);
    return;
  }
  openAt(outputs.findIndex((o) => o.stem === stem));
}

function markGrid() {
  const stem = outputs[index]?.stem;
  for (const b of $('ogrid').querySelectorAll('button[data-stem]')) {
    del.mark(b, b.dataset.stem);
    // The image the viewer is on. Bone rather than red — the two marks mean
    // opposite things and land on the same tiles.
    b.classList.toggle('active', b.dataset.stem === stem);
  }
  del.sync();
}

// Open one in the viewer, live: the server mints a fresh `image_id` for it, which
// is the only thing that makes the sliders work — `/adjust` addresses a retained
// `Pending`, never a filename.
async function openAt(i) {
  if (i < 0 || i >= outputs.length) return;
  // No check for a run on the Image tab: opening is on the display lane and
  // the viewer's image has a slot of its own (`Slot::Output`), so a run
  // landing images meanwhile neither delays this nor replaces it.
  if (opening) { queued = i; return; }
  // A debounced or in-flight `/adjust` belongs to the image being left. Without
  // this, letting go of a slider and pressing → immediately lands the old
  // image's re-filter on top of the new one.
  cancelPost();
  opening = true;
  savedKey = null;
  const wasOpen = $('lightbox').open;
  index = i;
  markGrid();
  $('oerr').textContent = '';
  setBusy('lbsave', 'Opening…');
  // Not while the next picture opens: `index` already names it, and the save
  // would be of the one still retained. `setIdle('lbsave')` re-enables it
  // through the `onIdle` hook below.
  $('lbsavechanges').disabled = true;
  try {
    // The Image tab's model stands in for one the sidecar doesn't name (an
    // upload), so the dialog's passes have something to run on.
    const data = await post('/outputs/open', { stem: outputs[i].stem, model: $('template').value || null });
    S.imageId = data.image_id;
    S.currentSrc = `data:image/png;base64,${data.image_base64}`;
    // Both of these are `Filters::NONE` for an output — the picture already
    // carries whatever was applied when it was saved, so 0 means "as saved" and
    // Reset means "back to the file on disk".
    shownSize = `${data.width}×${data.height}`;
    setLook(data);
    savedKey = lookKey();
    $('postms').textContent = '';
    // `showFullSize` clears this, but swapping the image inside an open dialog
    // doesn't — so the previous image's failure would sit under the new one.
    $('lberr').textContent = '';
    $('lbsaved').textContent = `${outputs[i].stem} · ${data.width}×${data.height}`;
    // Opening the dialog and swapping the image it holds are different things,
    // and only the first may call showModal. Both re-centre, because what
    // arrived is a different picture rather than a re-filter of this one.
    if (wasOpen) setViewerImage(S.currentSrc); else showFullSize(S.currentSrc);
  } catch (e) {
    S.imageId = null;
    const msg = String(e.message || e);
    $('oerr').textContent = msg;
    if ($('lightbox').open) $('lberr').textContent = msg;
  } finally {
    opening = false;
    setIdle('lbsave');
    if (queued !== null) { const next = queued; queued = null; openAt(next); }
  }
}

// The size on screen, so a new state of the same size keeps the view.
let shownSize = '';

// The edit as it was when the picture opened or was last saved (`lookKey`);
// `null` while one is opening, which asks nothing.
let savedKey = null;
// Whether leaving this picture may go ahead: at once when its edit is saved,
// else on the user's word. Closing and ←/→ leave it.
function mayLeave() {
  if (S.pane !== 'outputs' || S.imageId === null || savedKey === null || lookKey() === savedKey) return true;
  return confirm('This picture has changes that are not saved. Leave without saving them?\n\n'
    + 'Cancel, then Save changes or Save as new output, to keep them.');
}

// Clamped rather than wrapped: running off the end of a gallery and reappearing
// at the other one loses your place in it.
function step(d) {
  // Over the saved clips, which Refine & adjust can't open.
  let i = index + d;
  while (i >= 0 && i < outputs.length && (outputs[i].video || outputs[i].audio)) i += d;
  if (i < 0 || i >= outputs.length) return;
  // `index` is already the in-flight target while one is opening, so a second
  // press computes the one after it and coalesces rather than repeating.
  // Not while a pass runs on this picture: its answer is for the one open.
  if (i !== index && !passRunning() && mayLeave()) openAt(i);
}

// Keep the edit as a new file beside the original. `free_stem` suffixes the
// name, so this never touches the picture it was opened from — that is
// Save changes' job, below.
async function saveEdit() {
  if (S.imageId === null) return;
  setBusy('lbsave', 'Saving…');
  $('lberr').textContent = '';
  try {
    const key = lookKey();
    const data = await post('/save-output', { image_id: S.imageId });
    savedKey = key;
    $('lbsaved').textContent = `saved → ${data.path}`;
    // The edit is now a tile of its own, at the head of the grid. `loadOutputs`
    // keeps the image being edited open across the refresh.
    await loadOutputs();
  } catch (e) {
    escErr(String(e.message || e));
    $('lberr').textContent = String(e.message || e);
  } finally {
    setIdle('lbsave');
  }
}

// Save the edit over the picture it was opened from (`/outputs/overwrite`).
// Safe to press twice: the viewer holds a copy of the file as it was opened and
// the sliders re-filter that, so a second save replaces the first rather than
// grading on top of it — and Reset, then Save changes, puts the original back.
// That copy goes when another picture is opened, which is what the line says.
async function saveChanges() {
  if (S.imageId === null) return;
  const stem = outputs[index]?.stem;
  setBusy('lbsavechanges', 'Saving…');
  $('lberr').textContent = '';
  try {
    const key = lookKey();
    await post('/outputs/overwrite', { image_id: S.imageId });
    savedKey = key;
    if (stem) edited.set(stem, Date.now());
    $('lbsaved').textContent = `saved over ${stem} — Reset and save again to undo, until you move on`;
    await loadOutputs();
  } catch (e) {
    $('lberr').textContent = String(e.message || e);
  } finally {
    setIdle('lbsavechanges');
  }
}

// Declarations only above this line; everything that touches the DOM is here.
export function initOutputs() {
  bar.init();
  del.init();
  $('orefresh').addEventListener('click', loadOutputs);
  $('ocurrent').addEventListener('click', () => setGallery('outputs'));
  $('ofavorites').addEventListener('click', () => setGallery('favorite-outputs'));
  $('lbsave').addEventListener('click', saveEdit);
  $('lbsavechanges').addEventListener('click', saveChanges);
  guardClose(mayLeave);

  // On `document`, because a modal <dialog>'s keydown still bubbles out of it —
  // and because the same listener then covers the grid behind it.
  //
  // The guard that matters is the last one: an <input type=range> consumes Left
  // and Right natively, and that is the right behaviour for it. So a focused
  // slider keeps its arrows and everything else gets the gallery's. Clicking the
  // picture is how you hand them back.
  document.addEventListener('keydown', (e) => {
    if (S.pane !== 'outputs') return;
    if (!$('lightbox').open) return;
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
    if (/^(INPUT|TEXTAREA|SELECT)$/.test(e.target?.tagName)) return;
    e.preventDefault();
    step(e.key === 'ArrowRight' ? 1 : -1);
  });

  // A crop, a scale, a pass, a step back in the dialog: the same picture, a
  // new state of it. The file isn't touched until Save changes or Save as new.
  const landed = (data) => {
    const same = data.image_id === S.imageId && shownSize === `${data.width}×${data.height}`;
    S.imageId = data.image_id;
    S.currentSrc = `data:image/png;base64,${data.image_base64}`;
    shownSize = `${data.width}×${data.height}`;
    setLook(data);
    $('lbsaved').textContent = `${outputs[index]?.stem ?? ''} · ${data.width}×${data.height}`;
    setViewerImage(S.currentSrc, same);
  };
  onViewerResult('outputs', landed);
  // A pass's answer, only onto the picture it ran on, still open here.
  onPassResult('outputs', (data, id) => {
    if (S.pane === 'outputs' && $('lightbox').open && S.imageId === id) landed(data);
  });

  // Save is only pressable once something is open, which IDLE_LABELS can't know.
  onIdle(() => {
    $('lbsave').disabled = S.imageId === null;
    $('lbsavechanges').disabled = S.imageId === null;
  });

  loadOutputs();
}

import { $, esc, getJSON, post, setPlayIcon } from './dom.js';
import { fetchCast } from './cast.js';
import { KIND_LABEL, onCastChanged, openCastEditor } from './casteditor.js';
import { available, exportClip, FORMATS } from './export.js';
import { queueChanged, soonJobs, stopJob } from './jobs.js';
import { loraPicker } from './loras.js';
import { chooseSound } from './source-slot.js';
import { askForSound } from './sounds.js';
import { FADE, about, beatAt, clock, nextStep, pictureFor, redrawn, screenAt, shownPic, standing } from './storytime.js';

// ---- The Story tab --------------------------------------------------------------
//
// A written story made into a narrated picture story (`src/tale/`). The left
// column is the story and what it is made with; its one amber button does the
// next thing, and stops twice for the person: at the cast, and before the long
// draw. The rest is the player, the cast and the pictures.
//
// The server's record is the truth: every change is a post whose answer is the
// whole story, drawn again. The cards are kept and filled rather than rebuilt,
// so a picture landing never takes the box being typed in.

// Enough for a 0.3 s fade to be seven steps; at 12 it was visibly four.
const FPS = 24;
let t = null; // the open story, as the server last said
let list = [];
let models = [];
let options = { voices: [], agent: null };
let library = [];
let visible = false;
let seq = 0;

const MODEL_KEY = 'yasdig.story.model';
const FADE_KEY = 'yasdig.story.fade';
const OPEN_KEY = 'yasdig.story.open';
const recall = (k) => { try { return localStorage.getItem(k); } catch { return null; } };
const remember = (k, v) => { try { localStorage.setItem(k, v ?? ''); } catch { /* private window */ } };
const say = (e) => { $('sterr').textContent = e ? String(e.message || e) : ''; };
const picUrl = (b, p, tail = '') => `/stories/${t.id}/pics/${b.id}-${p.n}${tail}.jpg`;

const modelFamily = () => models.find((m) => m.name === $('stmodel').value)?.family ?? null;

// The Image tab's picker, kept in the story. Its `onChange` also fires on a
// plain redraw, so `saveLoras` compares with what the rows last held.
const storyLoras = loraPicker({ rows: 'stloras', add: 'stloraadd', family: modelFamily, onChange: () => saveLoras() });
let lorasHeld = '[]';

function saveLoras() {
  const now = JSON.stringify(storyLoras.get());
  if (now === lorasHeld) return;
  lorasHeld = now;
  if (t) act('save', { loras: storyLoras.get() });
}

function drawLoras() {
  // A 32-bit number on the server: 0.8 comes back as 0.800000011920929.
  const want = (t?.loras ?? []).map((l) => ({ name: l.name, strength: Math.round(l.strength * 1000) / 1000 }));
  if (t && JSON.stringify(want) !== lorasHeld) {
    // Held first: `set` redraws, and that isn't the person's change.
    lorasHeld = JSON.stringify(want);
    const lost = want.filter((l) => !storyLoras.exists(l.name));
    storyLoras.set(want);
    if (lost.length) say(`Not in models/loras/ any more: ${lost.map((l) => l.name).join(', ')}`);
  }
  const turbo = storyLoras.turboFor(modelFamily());
  $('stturbo').hidden = !turbo;
  $('stturbo').textContent = turbo ? `${turbo.label} is used as well, for speed.` : '';
}

// ---- Talking to the server ---------------------------------------------------

// Posts go one after another: two quick edits must land in the order made.
let line = Promise.resolve();
function send(what, body = {}) {
  const id = t?.id;
  const run = async () => {
    const got = await post(`/stories/${what}`, { id, ...body });
    if (got.beats && t?.id === got.id) take(got);
    return got;
  };
  const mine = line.then(run, run);
  line = mine.catch(() => {});
  return mine;
}

// `send`, its failure said on the tab. Answers whether it worked.
async function act(what, body) {
  say('');
  try {
    await send(what, body);
    if (['run', 'approve-cast', 'reread', 'rewrite'].includes(what)) soonJobs();
    return true;
  } catch (e) {
    say(e);
    return false;
  }
}

function take(got) {
  if (t && t.id === got.id && got.rev < t.rev) return; // an older read, late
  t = got;
  draw();
}

const form = () => ({
  title: $('sttitle').value, text: $('sttext').value, style: $('ststyle').value, model: $('stmodel').value,
  aspect: $('staspect').value, pace: $('stpace').value, loras: storyLoras.get(), voice_model: $('stvoice').value, language: $('stlang').value,
});

// The open story, made from the form when there is none yet.
let making = null;
async function ensure() {
  if (t) return;
  making ??= post('/stories/new', form()).then((got) => {
    t = got;
    remember(OPEN_KEY, t.id);
    draw();
    return loadList();
  }).finally(() => { making = null; });
  await making;
}

async function refresh() {
  if (!visible || !t) return;
  const mine = ++seq;
  const id = t.id;
  try {
    const got = await getJSON(`/stories/${id}`);
    if (mine === seq && t?.id === id) take(got);
  } catch { /* the next move of the queue reads it again */ }
}

async function loadList() {
  list = await getJSON('/stories').catch(() => []);
  $('stpick').innerHTML = `<option value="">New story</option>${list.map((s) =>
    `<option value="${esc(s.id)}">${esc(s.title || 'Untitled')} · ${s.beats ? `${s.drawn}/${s.beats} pictures` : 'not read yet'}</option>`).join('')}`;
  $('stpick').value = t?.id ?? '';
}

async function open(id) {
  stopStory();
  dropSound();
  say('');
  try {
    t = id ? await getJSON(`/stories/${encodeURIComponent(id)}`) : null;
  } catch (e) {
    t = null;
    say(e);
  }
  at = 0;
  remember(OPEN_KEY, t?.id);
  $('stcast').replaceChildren();
  $('stbeats').replaceChildren();
  if (!t) {
    for (const k of ['sttitle', 'sttext', 'ststyle']) $(k).value = '';
    lorasHeld = '[]';
    storyLoras.set([]);
  }
  $('stpick').value = t?.id ?? '';
  draw();
}

export async function loadStory() {
  visible = true;
  const [m, o, c] = await Promise.all([
    getJSON('/models').catch(() => []), getJSON('/stories/options').catch(() => options), fetchCast(), loadList(),
  ]);
  models = m.filter((x) => !x.fill && x.exists);
  options = o;
  library = c.filter((e) => !e.draft);
  $('stmodel').innerHTML = models.map((x) => `<option value="${esc(x.name)}">${esc(x.name)} · ${esc(x.family_label)}${
    x.references ? ' (follows cast pictures)' : ''}</option>`).join('') || '<option value="">No image model installed</option>';
  $('stvoice').innerHTML = options.voices.map((v) => `<option value="${esc(v.name)}">${esc(v.label)}</option>`).join('')
    || '<option value="">None installed: Models → Voice models</option>';
  // Known before a story's are put in the rows, or they'd be dropped as gone.
  await storyLoras.reload();
  const last = recall(MODEL_KEY);
  const first = models.find((x) => x.name === last) ?? models.find((x) => x.references) ?? models[0];
  if (!t) $('stmodel').value = first?.name ?? '';
  if (t) refresh();
  else if (list.some((s) => s.id === recall(OPEN_KEY))) await open(recall(OPEN_KEY));
  draw();
}

// ---- Drawing the tab -----------------------------------------------------------

// A box shows the server's words unless the person is in it.
function fill(el, v) {
  if (el && document.activeElement !== el && el.value !== v) el.value = v;
}

function drawLanguages() {
  const langs = options.voices.find((v) => v.name === $('stvoice').value)?.languages ?? [];
  const key = JSON.stringify(langs);
  if ($('stlang').dataset.key !== key) {
    $('stlang').dataset.key = key;
    $('stlang').innerHTML = langs.map(([c, n]) => `<option value="${esc(c)}">${esc(n)}</option>`).join('');
  }
  $('stlangrow').hidden = langs.length < 2;
  if (t?.language && langs.some(([c]) => c === t.language)) $('stlang').value = t.language;
}

function draw() {
  if (t) {
    for (const [id, k] of [['sttitle', 'title'], ['sttext', 'text'], ['ststyle', 'style']]) fill($(id), t[k]);
    for (const [id, k] of [['stmodel', 'model'], ['staspect', 'aspect'], ['stpace', 'pace'], ['stvoice', 'voice_model']]) {
      if (t[k] && [...$(id).options].some((o) => o.value === t[k])) $(id).value = t[k];
    }
  }
  drawLoras();
  drawLanguages();
  const words = $('sttext').value.split(/\s+/).filter(Boolean).length;
  $('stwords').textContent = words ? `${words} words, ${t?.total ? clock(t.total) : `about ${Math.max(1, Math.round(words / 150))} min`} read aloud` : '';
  $('stspeaker').textContent = t?.speaker || 'The voice model’s own';
  $('stspeakernone').hidden = !t?.speaker;
  const run = t?.run ?? null;
  for (const id of ['sttext', 'stpace', 'stvoice', 'stlang', 'stspeakerpick', 'stspeakerup', 'stspeakernone', 'stdelete']) $(id).disabled = !!run;
  $('stdelete').hidden = !t;

  const next = nextStep(t ?? { text: $('sttext').value });
  // Reading and finding end in a review, so nothing is offered before it; a
  // redraw under way is no reason to keep the long draw waiting.
  const steps = run && ['cast', 'beats'].includes(run.what);
  $('stgo').hidden = !next || (!!run && (steps || next.what !== 'draw'));
  $('stgo').textContent = next?.label ?? '';
  $('stgo').disabled = !next?.act;
  $('sthint').textContent = run ? '' : next?.hint ?? 'Every picture is drawn. Mark the ones worth more and run Hi-res on them, or download the story as it is.';
  $('ststop').hidden = !run;
  $('strun').textContent = run ? (run.now || 'Waiting for its turn…') : '';
  $('stnote').textContent = run ? '' : t?.note ?? '';
  $('stnoagent').hidden = !!options.agent;

  drawCast(run);
  drawBeats(run);
  drawPlayer();
}

// Cards under `host`, one per item by key, kept across draws.
function cards(host, items, key, make, update) {
  const had = new Map([...host.children].map((el) => [el.dataset.key, el]));
  let prev = null;
  for (const it of items) {
    const k = String(key(it));
    let el = had.get(k);
    if (el) had.delete(k);
    else {
      el = document.createElement('article');
      el.className = 'stcard';
      el.dataset.key = k;
      el.innerHTML = make(it);
    }
    const spot = prev ? prev.nextSibling : host.firstChild;
    if (spot !== el) host.insertBefore(el, spot);
    update(el, it);
    prev = el;
  }
  for (const el of had.values()) el.remove();
}

const part = (el, name) => el.querySelector(`[data-p="${name}"]`);

function drawCast(run) {
  $('stcastcard').hidden = !t?.cast_found;
  if (!t?.cast_found) return;
  $('stcastsum').textContent = t.cast_ok ? 'approved' : 'waiting for you';
  const saved = library.filter((e) => !t.cast.some((m) => m.cast_id === e.id));
  $('stcastadd').innerHTML = `<option value="">Add…</option><option value="+">Someone new</option>${
    saved.map((e) => `<option value="${esc(e.id)}">${esc(e.name)}, from your cast</option>`).join('')}`;
  $('stcastadd').disabled = !!run;
  cards($('stcast'), t.cast, (m) => m.name, () => `
    <img data-p="pic" alt="">
    <div class="stnopic" data-p="nopic">No picture yet</div>
    <div class="btnrow sttries" data-p="tries">
      <button type="button" class="btn" data-do="prev" aria-label="Earlier try">‹</button>
      <span class="sub" data-p="which"></span>
      <button type="button" class="btn" data-do="next" aria-label="Later try">›</button>
    </div>
    <input type="text" data-p="name" data-do="rename" aria-label="Name">
    <select data-p="kind" data-do="kind" aria-label="Kind">${Object.entries(KIND_LABEL).map(([k, v]) => `<option value="${k}">${v}</option>`).join('')}</select>
    <textarea rows="4" data-p="look" data-do="look" aria-label="Look"></textarea>
    <div class="btnrow">
      <button type="button" class="btn" data-do="redraw">Draw again</button>
      <button type="button" class="btn" data-do="usenew">Use new picture</button>
      <button type="button" class="btn" data-do="keepold">Keep old</button>
      <button type="button" class="btn" data-do="edit">Edit in Cast…</button>
      <button type="button" class="btn" data-do="remove">Remove</button>
    </div>`, (el, m) => {
    const pic = part(el, 'pic');
    pic.hidden = !m.picture;
    if (m.picture && pic.getAttribute('src') !== m.picture) pic.src = m.picture;
    part(el, 'nopic').hidden = !!m.picture;
    part(el, 'tries').hidden = m.tries.length < 2;
    part(el, 'which').textContent = `${m.tries.indexOf(m.shown) + 1} of ${m.tries.length}`;
    fill(part(el, 'name'), m.name);
    fill(part(el, 'look'), m.look);
    part(el, 'kind').value = m.kind;
    // One from the library is changed in its own editor: other stories and
    // prompts use it too.
    const on = standing(run, 'member', m.name);
    part(el, 'name').disabled = !!run || !m.draft;
    for (const p of ['kind', 'look']) part(el, p).disabled = !m.draft;
    const fresh = !m.draft && m.shown != null; // redrawn, not yet chosen
    for (const d of ['usenew', 'keepold']) el.querySelector(`[data-do="${d}"]`).hidden = !fresh;
    el.querySelector('[data-do="redraw"]').textContent = on === 'waiting' ? 'Waiting · Cancel' : on ? 'Drawing… once more?' : m.picture ? 'Draw again' : 'Draw';
    el.querySelector('[data-do="edit"]').hidden = m.draft || fresh;
    // Who is in the story holds still while it is worked on; drawing one
    // doesn't keep the others waiting to be asked for.
    for (const d of ['edit', 'remove']) el.querySelector(`[data-do="${d}"]`).disabled = !!run;
    for (const d of ['usenew', 'keepold']) el.querySelector(`[data-do="${d}"]`).disabled = !!on;
  });
}

function drawBeats(run) {
  const beats = t?.beats ?? [];
  $('stbeatscard').hidden = !beats.length;
  if (!beats.length) return;
  const drawn = beats.filter((b) => b.pics.length).length;
  $('stbeatsum').textContent = `${beats.length} pictures, ${(t.total / beats.length).toFixed(1)} s each on average · ${drawn} drawn`;
  const marked = beats.filter((b) => b.marked && b.pics.length);
  const drafts = beats.filter((b) => shownPic(b)?.kind === 'draft');
  for (const [id, word] of [['sthires', 'Hi-res'], ['stenlarge', 'Enlarge']]) {
    const n = marked.length || drafts.length;
    const time = id === 'sthires' ? about(t.hires_ms, n) : '';
    $(id).textContent = `${word} ${marked.length ? `the ${n} marked` : `all ${n}`}${time ? ` (${time})` : ''}${id === 'sthires' ? '…' : ''}`;
    $(id).disabled = !n || t.stale;
  }
  const picked = beats.filter((b) => b.marked).length;
  $('strewrite').textContent = picked ? `Rewrite the ${picked} marked` : 'Rewrite all descriptions';
  $('strewrite').disabled = !!run || t.stale;
  const again = redrawn(beats);
  // With nothing drawn yet it would be the main button's twin.
  $('stredraw').hidden = !drawn;
  $('stredraw').textContent = picked ? `Redraw the ${picked} marked` : `Redraw all ${beats.length}`;
  $('stredraw').disabled = t.stale || again.some((b) => !b.prompt);
  cards($('stbeats'), beats, (b) => b.id, () => `
    <button type="button" class="stthumb" data-do="play" title="Play from here">
      <img data-p="pic" alt="" loading="lazy"><span class="stnopic" data-p="nopic">Not drawn</span></button>
    <div class="sthead"><span class="meta" data-p="time"></span>
      <span class="btnrow sttries" data-p="tries">
        <button type="button" class="btn" data-do="prev" aria-label="Earlier picture">‹</button>
        <span class="sub" data-p="which"></span>
        <button type="button" class="btn" data-do="next" aria-label="Later picture">›</button></span>
      <label class="checks"><input type="checkbox" data-p="mark" data-do="mark"> Mark</label></div>
    <p class="stsaid" data-p="said"></p>
    <textarea rows="4" data-p="prompt" data-do="prompt" aria-label="What the picture shows"
      placeholder="Not written yet"></textarea>
    <div class="stwho" data-p="who"></div>
    <div class="btnrow">
      <button type="button" class="btn" data-do="redraw"></button>
      <button type="button" class="btn" data-do="hires">Hi-res</button>
      <select data-do="more" data-p="more" aria-label="More for this picture">
        <option value="">More…</option>
        <option value="join">Join to the picture before</option>
        <option value="split">Split in two</option>
        <option value="rewrite">Write its description again</option>
        <option value="reread">Read these words again</option>
        <option value="output">Save picture to Outputs</option>
      </select>
    </div>`, (el, b) => {
    const p = shownPic(b);
    const pic = part(el, 'pic');
    const src = p ? picUrl(b, p, '-t') : null;
    pic.hidden = !p;
    if (src && pic.getAttribute('src') !== src) pic.src = src;
    part(el, 'nopic').hidden = !!p;
    const k = beats.indexOf(b);
    const end = beats[k + 1]?.start ?? t.total;
    const kind = { hires: ' · hi-res', enlarged: ' · enlarged' }[p?.kind] ?? '';
    part(el, 'time').textContent = `${k + 1} · ${clock(b.start)} · ${(end - b.start).toFixed(1)} s${kind}`;
    part(el, 'tries').hidden = b.pics.length < 2;
    part(el, 'which').textContent = `${b.pics.indexOf(p) + 1}/${b.pics.length}`;
    part(el, 'said').textContent = b.text;
    fill(part(el, 'prompt'), b.prompt);
    part(el, 'mark').checked = b.marked;
    const who = t.cast.map((m) => `<label class="checks"><input type="checkbox" data-do="who" value="${esc(m.name)}"${
      b.cast.includes(m.name) ? ' checked' : ''}> ${esc(m.name)}</label>`).join('');
    if (part(el, 'who').dataset.html !== who) {
      part(el, 'who').dataset.html = who;
      part(el, 'who').innerHTML = who;
    }
    const again = el.querySelector('[data-do="redraw"]');
    const drawing = standing(run, 'draw', b.id);
    again.textContent = drawing === 'waiting' ? 'Waiting · Cancel' : drawing ? 'Drawing… once more?' : p ? 'Redraw' : 'Draw';
    again.disabled = drawing !== 'waiting' && (!b.prompt || t.stale);
    const pass = ['hires', 'enlarge'].map((w) => [w, standing(run, w, b.id)]).find(([, s]) => s) ?? [];
    const hires = el.querySelector('[data-do="hires"]');
    hires.dataset.pass = pass[1] === 'waiting' ? pass[0] : '';
    hires.textContent = pass[1] === 'waiting' ? `${pass[0] === 'hires' ? 'Hi-res' : 'Enlarge'} waiting · Cancel` : pass[1] ? 'Working on it…' : 'Hi-res…';
    hires.disabled = pass[1] !== 'waiting' && (!!pass[1] || !p || t.stale);
    part(el, 'more').disabled = !!run;
  });
}

// ---- The player ------------------------------------------------------------------
//
// The narration is the clock and the picture follows it. The sound is fetched
// whole: this server answers no byte ranges, so a browser can't seek in it.

const audio = () => $('staudio');
let at = 0; // the playhead, kept here while no sound is loaded
let soundKey = '';
let soundUrl = null;
let loading = null;
let raf = 0;

function dropSound() {
  if (soundUrl) URL.revokeObjectURL(soundUrl);
  soundUrl = null;
  soundKey = '';
  audio()?.removeAttribute('src');
}

async function ready() {
  const key = `${t.id}:${t.sound}`;
  if (soundKey === key) return;
  loading ??= (async () => {
    const r = await fetch(`/stories/${t.id}/narration.wav`);
    if (!r.ok) throw new Error('the narration could not be read');
    const blob = await r.blob();
    dropSound();
    soundUrl = URL.createObjectURL(blob);
    soundKey = key;
    audio().src = soundUrl;
    audio().currentTime = at;
  })().finally(() => { loading = null; });
  await loading;
}

function drawPlayer() {
  const on = !!t?.beats.length;
  $('stplayer').hidden = !on;
  if (!on) return;
  // New words under the playhead: the sound that was loaded is another one.
  if (soundKey && soundKey !== `${t.id}:${t.sound}`) {
    stopStory();
    dropSound();
  }
  $('stseek').max = t.total;
  at = Math.min(at, t.total);
  $('stdl').disabled = !!exporting || t.stale || !t.beats.some((b) => b.pics.length);
  show();
}

const fade = () => ($('stfade').checked ? FADE : 0);
const urlOf = (got) => (got ? picUrl(got.beat, got.pic) : '');

// Two layers: `base`, and `over` it at `mix`. A picture already in a layer
// stays there and only changes places, since a new `src` on the one in view
// would blink; the spare layer loads the `next` picture before its cue.
function screen(base, over, mix, next) {
  const layers = [$('stshow'), $('stshow2')];
  const holds = (url) => layers.find((l) => url && l.dataset.url === url);
  const put = (l, url) => {
    if (!l || l.dataset.url === url) return l;
    l.dataset.url = url;
    if (url) l.src = url; else l.removeAttribute('src');
    return l;
  };
  const a = holds(base) ?? put(layers.find((l) => l !== holds(over)), base);
  const b = layers.find((l) => l !== a);
  put(b, over || (next !== base ? next : '') || '');
  a.hidden = !base;
  b.hidden = !b.dataset.url;
  a.style.zIndex = 0;
  a.style.opacity = 1;
  b.style.zIndex = 1;
  b.style.opacity = over ? mix : 0;
  // The invisible one mustn't take the clicks' cursor or the eye's.
  b.style.pointerEvents = over ? '' : 'none';
}

function show() {
  if (!t?.beats.length) return;
  const k = beatAt(t.beats, at);
  const { from, to, mix } = screenAt(t.beats, at, fade());
  const src = urlOf(from);
  screen(src, urlOf(to), mix, urlOf(pictureFor(t.beats, Math.min(k + 1, t.beats.length - 1))));
  $('stshownone').hidden = !!src;
  if (document.activeElement !== $('stseek') || !audio().paused) $('stseek').value = at;
  $('sttime').textContent = `${clock(at)} / ${clock(t.total)}`;
  $('stcaption').textContent = t.beats[k].text;
  const id = String(t.beats[k].id);
  for (const el of $('stbeats').children) el.classList.toggle('active', el.dataset.key === id);
}

function tick() {
  if (audio().paused) return;
  at = audio().currentTime;
  show();
  raf = requestAnimationFrame(tick);
}

async function play(from = null) {
  if (!t?.beats.length) return;
  if (from !== null) at = from;
  try {
    await ready();
    if (from !== null || at >= t.total - 0.1) audio().currentTime = from ?? 0;
    await audio().play();
  } catch (e) {
    if (e.name !== 'AbortError') say(e);
  }
}

export function stopStory() {
  cancelAnimationFrame(raf);
  audio()?.pause();
}

export function hideStory() {
  visible = false;
  stopStory();
}

// ---- Download --------------------------------------------------------------------

let exporting = null;

async function drawFormats() {
  const ok = await available(1024, 576, FPS);
  const kept = $('stfmt').value;
  // No GIF or AVI: minutes of either is a file nobody can send or open.
  const can = FORMATS.filter((f) => ok.has(f.id) && !['gif', 'avi'].includes(f.id));
  $('stfmt').innerHTML = can.map((f) => `<option value="${f.id}">${esc(f.label)}</option>`).join('')
    || '<option value="">This browser can’t encode video</option>';
  if (can.some((f) => f.id === kept)) $('stfmt').value = kept;
}

async function download() {
  const f = FORMATS.find((x) => x.id === $('stfmt').value);
  if (!f) return;
  const story = t;
  const beats = story.beats;
  const soft = fade();
  // The largest picture's size, so a hi-res one isn't thrown away; the
  // drafts are enlarged to it. All are one shape.
  const big = beats.map(shownPic).filter(Boolean).reduce((a, b) => (b.width > a.width ? b : a));
  exporting = new AbortController();
  $('stdlstop').hidden = false;
  drawPlayer();
  say('');
  try {
    const { blob, note } = await exportClip({
      fmt: f.id, fps: FPS, frames: Math.ceil(story.total * FPS), width: big.width, height: big.height,
      frameUrl: (k) => {
        const { from, to, mix } = screenAt(beats, k / FPS, soft);
        const url = (got) => `/stories/${story.id}/pics/${got.beat.id}-${got.pic.n}.jpg`;
        return to ? { url: url(from), over: url(to), mix } : url(from);
      },
      audioUrl: `/stories/${story.id}/narration.wav`, signal: exporting.signal,
      onProgress: (n, all) => { if (n % 24 === 0 || n === all) $('stdlnote').textContent = `Encoding ${Math.round((n / all) * 100)}%`; },
    });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = `${(story.title || 'story').replace(/[^\p{L}\p{N}]+/gu, '-').replace(/^-|-$/g, '') || 'story'}.${f.ext}`;
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(a.href), 60000);
    $('stdlnote').textContent = [`${(blob.size / 1e6).toFixed(1)} MB`, note].filter(Boolean).join(' · ');
  } catch (e) {
    $('stdlnote').textContent = '';
    if (e.name !== 'AbortError') say(e);
  } finally {
    exporting = null;
    $('stdlstop').hidden = true;
    drawPlayer();
  }
}

// ---- What the buttons do -----------------------------------------------------------

async function go() {
  const label = $('stgo').textContent;
  try {
    await ensure();
    await line; // an edit just made is saved first
    // The form as it stands: a default never touched was never sent.
    if (!t.run) await send('save', form());
  } catch (e) {
    say(e);
    return;
  }
  const next = nextStep(t);
  // Only what the button said: a text edit can have moved the next step on.
  if (!next?.act || next.label !== label) return;
  if (await act(next.act, next.what ? { what: next.what } : {})) loadList();
}

async function castClick(el, what) {
  const m = t.cast.find((x) => x.name === el.dataset.key);
  if (!m) return;
  if (what === 'redraw') {
    const waiting = standing(t.run, 'member', m.name) === 'waiting';
    await act(waiting ? 'unqueue' : 'run', { what: 'member', name: m.name });
  }
  else if (what === 'usenew' || what === 'keepold') await act('member-settle', { name: m.name, keep_new: what === 'usenew' });
  else if (what === 'remove') {
    if (confirm(`Take ${m.name} out of this story?${m.draft ? '\n\nThe pictures drawn of it here are deleted.' : ''}`)) await act('member', { name: m.name, remove: true });
  } else if (what === 'prev' || what === 'next') {
    const n = m.tries[m.tries.indexOf(m.shown) + (what === 'next' ? 1 : -1)];
    if (n !== undefined) await act('member', { name: m.name, pick: n });
  } else if (what === 'edit') {
    openCastEditor(m.cast_id, {}, (e) => act('member', { name: m.name, cast_id: e.id }));
  }
}

async function beatDo(el, what, target) {
  const b = t.beats.find((x) => String(x.id) === el.dataset.key);
  if (!b) return;
  const beat = b.id;
  if (what === 'play') play(b.start);
  else if (what === 'redraw') {
    if (standing(t.run, 'draw', beat) === 'waiting') await act('unqueue', { what: 'draw', beat });
    else await act('run', { what: 'draw', beats: [beat] });
  } else if (what === 'hires') {
    if (target.dataset.pass) await act('unqueue', { what: target.dataset.pass, beat });
    else openHires([b], [beat]);
  }
  else if (what === 'prev' || what === 'next') {
    const p = b.pics[b.pics.indexOf(shownPic(b)) + (what === 'next' ? 1 : -1)];
    if (p) await act('beat', { beat, shown: p.n });
  } else if (what === 'mark') await act('beat', { beat, marked: target.checked });
  else if (what === 'prompt') await act('beat', { beat, prompt: target.value });
  else if (what === 'who') {
    await act('beat', { beat, cast: [...el.querySelectorAll('[data-do="who"]:checked')].map((c) => c.value) });
  } else if (what === 'more') {
    const pick = target.value;
    target.value = '';
    if (pick === 'join' || pick === 'split' || pick === 'reread') await act(pick, { beat });
    else if (pick === 'rewrite') {
      await act('rewrite', { beats: [beat] });
    } else if (pick === 'output' && await act('output', { beat })) $('stdlnote').textContent = 'Saved to Outputs';
  }
}

async function pass(what) {
  const marked = t.beats.filter((b) => b.marked && b.pics.length).map((b) => b.id);
  await act('run', { what, beats: marked });
}

// ---- The Hi-res dialog -----------------------------------------------------------
//
// Opens with what this story last used. A blank box is the model's own number,
// which its placeholder says, so another model brings its own.

let hiresFor = { beats: [], ids: [] };

const num = (id) => ($(id).value.trim() === '' ? null : Number($(id).value));
const hiresForm = () => ({
  model: $('sthmodel').value, scale: num('sthscale') ?? 2, steps: num('sthsteps'), strength: num('sthstrength'), cfg: num('sthcfg'),
});

// `ids` empty is every picture still a draft: the server picks them.
function openHires(beats, ids) {
  hiresFor = { beats, ids };
  const h = t.hires;
  const short = (v) => (v === null ? '' : String(Math.round(v * 1000) / 1000)); // 32-bit on the server
  $('sthmodel').innerHTML = `<option value="">The one it was drawn with</option>${
    models.filter((m) => m.name !== t.model).map((m) => `<option value="${esc(m.name)}">${esc(m.name)} · ${esc(m.family_label)}</option>`).join('')}`;
  $('sthmodel').value = models.some((m) => m.name === h.model) ? h.model : '';
  for (const [id, k] of [['sthscale', 'scale'], ['sthsteps', 'steps'], ['sthstrength', 'strength'], ['sthcfg', 'cfg']]) $(id).value = short(h[k]);
  $('stherr').textContent = '';
  drawHires();
  $('sthiresdlg').showModal();
}

function drawHires() {
  const n = hiresFor.beats.length;
  const f = hiresForm();
  const m = models.find((x) => x.name === (f.model || t.model));
  $('sthsteps').placeholder = m ? m.hires_steps || m.steps : '';
  $('sthstrength').placeholder = m?.hires_strength ?? '';
  $('sthcfg').placeholder = m ? m.hires_cfg_scale ?? m.cfg_scale : '';
  const b = hiresFor.beats[0];
  const from = b.pics.find((p) => p.n === shownPic(b).from) ?? shownPic(b);
  const same = ['model', 'scale', 'steps', 'strength', 'cfg'].every((k) => (typeof f[k] === 'number' ? Math.abs(f[k] - t.hires[k]) < 1e-4 && t.hires[k] !== null : f[k] === t.hires[k]));
  const time = same ? about(t.hires_ms, n) : '';
  $('sthsize').textContent = [
    `${from.width} × ${from.height} becomes ${Math.round(from.width * f.scale)} × ${Math.round(from.height * f.scale)}.`,
    n > 1 ? (time ? `${n} pictures take ${time}.` : `Try it on one picture first: that also shows how long ${n} take.`) : time && `Takes ${time}.`,
  ].filter(Boolean).join(' ');
  $('sthlora').hidden = !f.model || !t.loras.length;
  $('sthgo').textContent = n > 1 ? `Run Hi-res on ${n} pictures` : 'Run Hi-res';
}

async function runHires() {
  const bad = ['sthscale', 'sthsteps', 'sthstrength', 'sthcfg'].map($).find((el) => !el.checkValidity());
  if (bad) {
    bad.reportValidity();
    return;
  }
  $('sthgo').disabled = true;
  try {
    await send('run', { what: 'hires', beats: hiresFor.ids, hires: hiresForm() });
    soonJobs();
    $('sthiresdlg').close();
  } catch (e) {
    $('stherr').textContent = String(e.message || e);
  } finally {
    $('sthgo').disabled = false;
  }
}

function hiresAll() {
  const marked = t.beats.filter((b) => b.marked && b.pics.length);
  openHires(marked.length ? marked : t.beats.filter((b) => shownPic(b)?.kind === 'draft'), marked.map((b) => b.id));
}

async function redraw() {
  const again = redrawn(t.beats);
  const time = about(t.draft_ms, again.length);
  if (!again.some((b) => b.marked)
    && !confirm(`Draw all ${again.length} pictures again?${time ? ` It takes ${time}.` : ''}\n\nThe ones you have stay behind the ‹ ›.`)) return;
  await act('run', { what: 'draw', beats: again.map((b) => b.id) });
}

async function rewrite() {
  const marked = t.beats.filter((b) => b.marked).map((b) => b.id);
  if (!confirm(`Write ${marked.length ? `the ${marked.length} marked descriptions` : 'every description'} again?\n\n`
    + 'Your own edits to them are replaced. Pictures already drawn stay until you redraw them.')) return;
  await act('rewrite', { beats: marked });
}

async function setVoice(stem, label = null) {
  try {
    await ensure();
  } catch (e) {
    say(e);
    return;
  }
  await act('voice', { stem, label });
}

export function initStory() {
  $('stpick').addEventListener('change', () => open($('stpick').value || null));
  $('stdelete').addEventListener('click', async () => {
    if (!confirm(`Delete “${t.title || 'Untitled'}”?\n\nIts narration and every picture go with it. Cast saved to your Cast tab stays.`)) return;
    if (!await act('delete')) return;
    await open(null);
    loadList();
  });
  for (const [id, k] of [['sttitle', 'title'], ['sttext', 'text'], ['ststyle', 'style'], ['stmodel', 'model'],
    ['staspect', 'aspect'], ['stpace', 'pace'], ['stvoice', 'voice_model'], ['stlang', 'language']]) {
    $(id).addEventListener('change', async () => {
      if (k === 'model') {
        remember(MODEL_KEY, $(id).value);
        storyLoras.refresh();
        drawLoras();
      }
      if (k === 'voice_model') drawLanguages();
      if (!t) {
        // Made on the first words, not on a look at the settings.
        if (k === 'text' || k === 'title') await ensure().catch(say);
        return;
      }
      const body = { [k]: $(id).value };
      // Another voice model reads other languages.
      if (k === 'voice_model') body.language = $('stlang').value;
      if (await act('save', body) && k === 'title') loadList();
    });
  }
  $('stloras').addEventListener('change', saveLoras);
  storyLoras.init();
  $('sttext').addEventListener('input', () => {
    if (!t) draw();
  });
  $('stgo').addEventListener('click', go);
  $('ststop').addEventListener('click', () => { if (t?.run) stopJob(t.run.job); });
  $('stspeakerpick').addEventListener('click', () => chooseSound((stem, extra) => {
    // A cast member's pick is their picture's stem unless it is the voice.
    setVoice(extra?.voice ?? stem, extra?.cast?.name ?? null);
  }));
  $('stspeakerup').addEventListener('click', () => askForSound((s) => setVoice(s.stem, 'Your recording'), say));
  $('stspeakernone').addEventListener('click', () => setVoice(null));

  $('stcast').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-do]');
    if (b) castClick(b.closest('.stcard'), b.dataset.do);
  });
  $('stcast').addEventListener('change', (e) => {
    const field = { rename: 'rename', kind: 'kind', look: 'look' }[e.target.dataset.do];
    if (field) act('member', { name: e.target.closest('.stcard').dataset.key, [field]: e.target.value });
  });
  $('stcastadd').addEventListener('change', async () => {
    const pick = $('stcastadd').value;
    $('stcastadd').value = '';
    if (pick === '+') {
      let n = 1;
      while (t.cast.some((m) => m.name === `New ${n}`)) n++;
      await act('member', { rename: `New ${n}` });
    } else if (pick) await act('member', { cast_id: pick });
  });
  $('stbeats').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-do]');
    if (b) beatDo(b.closest('.stcard'), b.dataset.do, b);
  });
  $('stbeats').addEventListener('change', (e) => {
    if (e.target.dataset.do) beatDo(e.target.closest('.stcard'), e.target.dataset.do, e.target);
  });
  $('strewrite').addEventListener('click', rewrite);
  $('stredraw').addEventListener('click', redraw);
  $('sthires').addEventListener('click', hiresAll);
  $('sthgo').addEventListener('click', runHires);
  $('sthcancel').addEventListener('click', () => $('sthiresdlg').close());
  for (const id of ['sthmodel', 'sthscale', 'sthsteps', 'sthstrength', 'sthcfg']) $(id).addEventListener('input', drawHires);
  $('stenlarge').addEventListener('click', () => pass('enlarge'));

  $('stplay').addEventListener('click', () => (audio().paused ? play() : audio().pause()));
  $('stshow').addEventListener('click', () => (audio().paused ? play() : audio().pause()));
  audio().addEventListener('play', () => { setPlayIcon($('stplay'), true); raf = requestAnimationFrame(tick); });
  audio().addEventListener('pause', () => setPlayIcon($('stplay'), false));
  setPlayIcon($('stplay'), false);
  $('stseek').addEventListener('input', () => {
    at = Number($('stseek').value);
    if (soundUrl) audio().currentTime = at;
    show();
  });
  $('stdl').addEventListener('click', download);
  $('stdlstop').addEventListener('click', () => exporting?.abort());
  $('stshow2').addEventListener('click', () => (audio().paused ? play() : audio().pause()));
  $('stfade').checked = recall(FADE_KEY) !== '0';
  $('stfade').addEventListener('change', () => {
    remember(FADE_KEY, $('stfade').checked ? '1' : '0');
    show();
  });
  drawFormats();
  queueChanged.subscribe(refresh);
  onCastChanged(async () => {
    library = (await fetchCast()).filter((e) => !e.draft);
    refresh();
  });
}

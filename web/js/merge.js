import { $, esc, getJSON, post } from './dom.js';
import { setBusy, setIdle, cancelRun } from './busy.js';
import { soonJobs } from './jobs.js';
import { filesWritten } from './getmodels.js';
import { loraPicker } from './loras.js';

// ---- Merge ------------------------------------------------------------------
//
// A panel of the Models tab (`#panel-gm-merge`, its rail button under Convert):
// two image models into a new file, or three for Add difference. The server
// does the arithmetic (`src/merge.rs`) and every check; the page only offers
// what `/merge-models` listed, keeps B and C to A's family, and says in words
// what the method does and what an input or a result type costs in quality.
//
// Its third method, *Bake in LoRAs*, is one model and the LoRA picker instead
// of B, C and the slider: `/bake`, sd-cli's convert with the tags
// (`merge::plan_bake`).

let mfiles = [];
let mtypes = [];
let mrunning = false;
// The name follows the picks until someone types in it.
let nameTouched = false;

const gb = (bytes) => (bytes / 1e9).toFixed(2) + ' GB';
const stem = (f) => { const d = f.lastIndexOf('.'); return d < 0 ? f : f.slice(0, d); };
const file = (id) => mfiles.find((f) => f.id === id) || null;
const addDiff = () => $('mmode').value === 'add_difference';
const baking = () => $('mmode').value === 'bake';
const quantizedType = (ty) => ty && ty !== 'f16' && ty !== 'bf16';

// The Image tab's picker, a third instance: rows in `#mloras`, greyed to the
// model's family, every edit re-syncing the name and the button.
const picker = loraPicker({
  rows: 'mloras',
  add: 'mloraadd',
  family: () => file($('ma').value)?.family ?? null,
  onChange: () => sync(),
});

// What the method does, under the form. The question Forge's form never
// answered was which way round A and B are; this says it each time.
const HELP = {
  weighted_sum: 'Result = A × (1 − α) + B × α. The slider is how much of B you get: '
    + '0 keeps A, 1 is B, 0.5 is halfway. Swapping A and B is the same as moving the '
    + 'slider to 1 − α (0.3 becomes 0.7). The one difference: whatever only A has, '
    + 'such as its built-in VAE and text encoders, is taken from A unchanged.',
  add_difference: 'Result = A + α × (B − C). B − C is what B learned on top of C, the '
    + 'model it was trained from: a style, a subject. A gets α of it; 1 adds all of it. '
    + 'Here the order matters: A receives, B gives, C is taken away. If C isn\'t really '
    + 'B\'s base, the difference is mostly noise.',
  bake: 'Writes a copy of the model with the LoRAs merged into its weights, at the '
    + 'strengths given, so it runs as a plain model: no LoRA to pick, and no LoRA work '
    + 'when it loads or at each step. For a LoRA you always use, such as a house style '
    + 'or a turbo LoRA. The original is left as it is. While it works it holds the whole '
    + 'model in memory (an SDXL about 7 GB, Qwen-Image 2.1 about 15 GB), and it says '
    + 'before starting if that won\'t fit.',
};

export async function loadMergeModels() {
  let data;
  try {
    data = await getJSON('/merge-models');
  } catch (e) {
    $('merr').textContent = String(e.message || e);
    return;
  }
  mfiles = data.files || [];
  mtypes = data.types || [];
  const keepA = $('ma').value;
  $('mtype').innerHTML = mtypes.map((t) => `<option value="${esc(t)}">${esc(t)}</option>`).join('');
  const usable = mfiles.filter((f) => !f.refused);
  if (usable.length < (baking() ? 1 : 2)) {
    $('ma').innerHTML = baking()
      ? '<option value="">No image model to bake into</option>'
      : '<option value="">Merging needs two image models of one family</option>';
    $('mb').innerHTML = '';
    $('mgo').disabled = true;
    sync();
    return;
  }
  // A refused file is listed greyed out with its reason, not dropped: "my
  // model isn't in the list" (an INT8 convrot Krea 2, asked about) is worse to
  // puzzle over than a line saying why it can't be used.
  const fams = [...new Set(mfiles.map((f) => f.family_label))];
  $('ma').innerHTML = fams.map((g) => `<optgroup label="${esc(g)}">${
    mfiles.filter((f) => f.family_label === g).map(option).join('')}</optgroup>`).join('');
  $('ma').value = usable.some((f) => f.id === keepA) ? keepA : usable[0].id;
  pickA();
}

function option(f) {
  if (f.refused) {
    return `<option value="${esc(f.id)}" disabled title="${esc(f.refused)}">${esc(f.file)} — `
      + `${esc(f.dtype)}, can't be used: ${esc(f.refused.split(':')[0])}</option>`;
  }
  return `<option value="${esc(f.id)}">${esc(f.file)} — ${gb(f.bytes)} ${esc(f.dtype)}</option>`;
}

// A was picked: B and C are A's family only, and the type starts at A's.
function pickA() {
  const a = file($('ma').value);
  const same = a ? mfiles.filter((f) => !f.refused && f.family === a.family && f.id !== a.id) : [];
  for (const id of ['mb', 'mc']) {
    const keep = $(id).value;
    $(id).innerHTML = same.length
      ? same.map(option).join('')
      : `<option value="">No other ${esc(a?.family_label ?? '')} model</option>`;
    if (same.some((f) => f.id === keep)) $(id).value = keep;
  }
  // C defaults to something other than B when there is one.
  if ($('mc').value === $('mb').value && same.length > 1) {
    $('mc').value = same.find((f) => f.id !== $('mb').value).id;
  }
  if (a) $('mtype').value = mtypes.includes(a.dtype) ? a.dtype : 'f16';
  picker.refresh();
  sync();
}

// The model's name and the first LoRA's, file names without folder or extension.
function bakeName() {
  const a = file($('ma').value);
  const first = picker.get()[0];
  if (!a || !first) return '';
  const lora = stem(first.name.split('/').pop());
  return `${stem(a.file)}-${lora}${picker.get().length > 1 ? '-and-more' : ''}`;
}

function defaultName() {
  if (baking()) return clean(bakeName());
  const a = file($('ma').value);
  const b = file($('mb').value);
  if (!a || !b) return '';
  const pct = Math.round(Number($('malpha').value) * 100);
  return clean(`${stem(a.file)}-${addDiff() ? 'plus' : 'x'}-${stem(b.file)}-${pct}`);
}

// The server's whitelist: letters, digits, space and - _ . ( ) +.
function clean(name) {
  return name.replace(/[^A-Za-z0-9 \-_.()+]/g, '-').replace(/^[.\s]+/, '').slice(0, 120).trim();
}

function sync() {
  const mode = $('mmode').value;
  const alpha = Number($('malpha').value);
  $('mcrow').hidden = !addDiff();
  $('mbrow').hidden = baking();
  $('malpharow').hidden = baking();
  $('mlorarow').hidden = !baking();
  $('malabel').textContent = baking() ? 'Model' : 'Model A';
  if (!mrunning) $('mgo').textContent = baking() ? 'Bake' : 'Merge';
  $('mhelp').textContent = HELP[mode];
  $('malphalabel').textContent = addDiff() ? 'How much of the difference' : 'How much of B';
  $('malphaval').textContent = addDiff()
    ? `${alpha.toFixed(2)} × (B − C)`
    : `${Math.round((1 - alpha) * 100)}% A · ${Math.round(alpha * 100)}% B`;
  if (!nameTouched) $('mname').value = defaultName();

  if (baking()) {
    syncBake();
    return;
  }

  // Quality, said before the button is pressed rather than after.
  const picked = [['A', 'ma'], ['B', 'mb'], ...(addDiff() ? [['C', 'mc']] : [])]
    .map(([k, id]) => [k, file($(id).value)]).filter(([, f]) => f);
  const lines = picked.filter(([, f]) => f.unpack).map(([k, f]) =>
    `${k} (${f.file}) is stored as ${f.dtype}, so it's unpacked to f16 first. That can't `
    + `bring back what ${f.dtype} lost; merge from an f16 or bf16 copy if you have one.`);
  const ty = $('mtype').value;
  if (ty && ty !== 'f16' && ty !== 'bf16') {
    lines.push(ty === 'q8_0'
      ? 'Saved as q8_0: the merge is written as f16 and then quantized, close to lossless.'
      : `Saved as ${ty}: the merge is written as f16 and then quantized, which loses some `
        + 'detail. q8_0 keeps nearly all of it, at about twice the size.');
  }
  $('mwarn').hidden = !lines.length;
  $('mwarn').textContent = lines.join(' ');

  const a = file($('ma').value);
  const b = file($('mb').value);
  const c = addDiff() ? file($('mc').value) : null;
  $('mgo').disabled = mrunning || !a || !b || (addDiff() && (!c || c.id === b.id));
}

// The bake's half of `sync`: what the source and the result type cost, what a
// turbo LoRA still asks of the settings, and whether there's anything to bake.
function syncBake() {
  const a = file($('ma').value);
  const ty = $('mtype').value;
  const lines = [];
  if (a?.unpack) {
    lines.push(`${a.file} is stored as ${a.dtype}: the LoRAs are added to its weights `
      + `unpacked to f16, which can't bring back what ${a.dtype} lost.`);
  }
  if (quantizedType(ty)) {
    lines.push(ty === 'q8_0'
      ? 'Saved as q8_0: baked at full precision, then quantized, close to lossless.'
      : `Saved as ${ty}: baked at full precision, then quantized, which loses some `
        + 'detail. q8_0 keeps nearly all of it, at about twice the size.');
  }
  const turbo = a && picker.turboFor(a.family);
  if (turbo && picker.has(turbo.name)) {
    lines.push(`${turbo.label} is a speed LoRA: the baked model still wants its `
      + `${turbo.turbo.steps} steps and CFG ${turbo.turbo.cfg_scale}. Set them in its `
      + 'per-model settings, since the Turbo switch won\'t know it.');
  }
  $('mwarn').hidden = !lines.length;
  $('mwarn').textContent = lines.join(' ');
  $('mgo').disabled = mrunning || !a || picker.get().length === 0;
}

async function startMerge() {
  if (mrunning) return;
  mrunning = true;
  $('merr').textContent = '';
  $('mresult').innerHTML = '';
  $('mstop').hidden = false;
  $('mstop').disabled = false;
  $('mstop').textContent = 'Stop';
  if (baking()) {
    await startBake();
    return;
  }
  setBusy('mgo', 'Merging…', 'merge');
  try {
    const pending = post('/merge', {
      mode: $('mmode').value,
      a: $('ma').value,
      b: $('mb').value,
      c: addDiff() ? $('mc').value : null,
      alpha: Number($('malpha').value),
      type: $('mtype').value,
      name: $('mname').value.trim(),
    });
    soonJobs();
    const r = await pending;
    const mins = (r.ms / 60000).toFixed(1);
    $('mresult').innerHTML =
      `<div class="meta spaced"><b>Done in ${mins} min.</b><br>${esc(r.out)} · <b>${gb(r.bytes)}</b> ${esc(r.ty)}<br>`
      + `${r.merged} tensors merged (${(r.coverage * 100).toFixed(1)}% of A's weights)`
      + `${r.copied ? `, ${r.copied} kept from A as they were` : ''}.<br>`
      + (r.unpacked.length ? `Unpacked first: ${r.unpacked.map(esc).join(', ')}.<br>` : '')
      + 'It is in Installed, beside model A, and in the Image tab\'s model list.</div>';
    nameTouched = false;
    filesWritten();
  } catch (e) {
    failed(e);
  } finally {
    done();
  }
}

function failed(e) {
  const msg = String(e.message || e);
  $('merr').textContent = msg.includes('cancelled by request')
    ? 'Stopped. Nothing was written.'
    : msg.includes('removed from the job queue')
      ? 'Removed from the queue before it started.'
      : msg;
}

function done() {
  mrunning = false;
  $('mstop').hidden = true;
  setIdle('mgo');
  sync();
}

async function startBake() {
  setBusy('mgo', 'Baking…', 'bake');
  try {
    const pending = post('/bake', {
      model: $('ma').value,
      loras: picker.get(),
      type: $('mtype').value,
      name: $('mname').value.trim(),
    });
    soonJobs();
    const r = await pending;
    const mins = (r.ms / 60000).toFixed(1);
    $('mresult').innerHTML =
      `<div class="meta spaced"><b>Done in ${mins} min.</b><br>${esc(r.out)} · <b>${gb(r.bytes)}</b> ${esc(r.ty)}<br>`
      + (r.lora_note ? `${esc(r.lora_note)}<br>` : '')
      + 'It is in Installed, beside the model, and in the Image tab\'s model list. '
      + 'Don\'t pick the same LoRAs on it again, or they count twice.</div>';
    nameTouched = false;
    filesWritten();
  } catch (e) {
    failed(e);
  } finally {
    done();
  }
}

export function initMerge() {
  $('mgo').addEventListener('click', startMerge);
  $('mstop').addEventListener('click', () => cancelRun('mstop', baking() ? 'bake' : 'merge'));
  $('ma').addEventListener('change', pickA);
  for (const id of ['mb', 'mc', 'mtype']) $(id).addEventListener('change', sync);
  // Bake needs one model, the merges two: the list's empty message differs.
  $('mmode').addEventListener('change', loadMergeModels);
  // A strength typed or a LoRA swapped inside a row: the name follows.
  for (const ev of ['input', 'change']) $('mloras').addEventListener(ev, () => sync());
  picker.init();
  $('malpha').addEventListener('input', sync);
  $('mname').addEventListener('input', () => { nameTouched = $('mname').value.trim() !== ''; });
  loadMergeModels();
}

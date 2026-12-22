// Exercise the real save handlers with controlled display replies. No canvas,
// timers or GPU needed. The Outputs grid stays empty throughout.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { S, clearPane } from './state.js';
import { render, restoreImage, saveOutput } from './image.js';
import { initOutputs } from './outputs.js';
import { closeViewer, lookKey, schedulePost, sendMask, setLook, settleEdits } from './viewer.js';

const elements = new Map();
function el(id) {
  if (!id || id === 'sum-lb-tone') return null;
  if (!elements.has(id)) elements.set(id, {
    value: 0, dataset: {}, listeners: {},
    querySelectorAll: () => [], querySelector() { return this; },
    addEventListener(type, fn) { this.listeners[type] = fn; },
    classList: { add() {}, remove() {}, toggle() {} }, close() {},
  });
  return elements.get(id);
}
globalThis.document = {
  getElementById: el, querySelectorAll: () => [], querySelector: () => ({ value: 'open' }),
  addEventListener() {},
};
const reply = (data) => ({ ok: true, json: async () => data });
globalThis.fetch = async () => reply([]);
initOutputs();

const picture = (key) => ({
  image_id: 42, work_id: 'pic', image_base64: key, edit_key: key,
  width: 64, height: 64, at: 0, history: ['Generated'],
  filters: { lightness: 0 }, brushes: {}, timings: { fsr_ms: 1 },
});

function server(handle) {
  const calls = [];
  globalThis.fetch = async (path, opts) => {
    if (path === '/outputs') return reply([]);
    const body = JSON.parse(opts.body);
    calls.push([path, body]);
    return reply(await handle(path, body));
  };
  return calls;
}

test('Save to output drains both a slider drag and new input during the wait', async () => {
  render({ ...picture('original'), edits_protected: true });
  assert.match(el('lbrecovery').textContent, /Save to output/);
  let release;
  const calls = server(async (path, body) => {
    if (path === '/save-output') return { path: 'copy.png' };
    if (body.lightness === 0.25) await new Promise((resolve) => { release = resolve; });
    return { ...picture('adjusted-' + body.lightness), filters: { lightness: body.lightness } };
  });
  el('lightness').value = 0.25;
  schedulePost();
  assert.equal(lookKey(), null);
  const saving = saveOutput();
  await Promise.resolve();
  el('lightness').value = 0.5;
  schedulePost();
  release();
  await saving;
  assert.deepEqual(calls.map(([path]) => path), ['/adjust', '/adjust', '/save-output']);
  assert.deepEqual(calls.at(-1)[1], { image_id: 42, edit_key: 'adjusted-0.5' });

  clearPane('image');
  S.pane = 'outputs';
  S.imageId = null;
  S.currentSrc = null;
  setLook({ ...picture('other'), image_id: 43 });
  assert.equal(el('lbrecovery').textContent, '');
  clearPane('outputs');
  S.pane = 'image';
  restoreImage();
  assert.equal(S.currentSrc, 'data:image/png;base64,adjusted-0.5');
  assert.equal(Number(el('lightness').value), 0.5);
  assert.equal(lookKey(), 'adjusted-0.5');
});

test('Outputs saves wait for edits and only the submitted revision counts as saved', async () => {
  S.pane = 'outputs';
  S.imageId = 42;
  setLook(picture('start'));
  let prompts = 0;
  globalThis.confirm = () => { prompts++; return false; };
  const mask = () => ({ tool: 'blur', mask: 'first', amount: 0.5 });
  const calls = server((path, body) => {
    if (path === '/adjust') return picture('graded');
    if (path === '/brush') return { ...picture(body.mask), brushes: { blur: 0.5 } };
    return { path: 'copy.png' };
  });
  schedulePost();
  sendMask('blur', mask);
  await el('lbsavechanges').listeners.click();
  assert.deepEqual(calls.map(([path]) => path), ['/adjust', '/brush', '/outputs/overwrite']);
  assert.deepEqual(calls.at(-1)[1], { image_id: 42, edit_key: 'first' });
  assert.equal(closeViewer(), true);
  sendMask('blur', () => ({ ...mask(), mask: 'repainted' }));
  assert.equal(closeViewer(), false);
  await settleEdits();
  assert.equal(closeViewer(), false);
  await el('lbsave').listeners.click();
  assert.deepEqual(calls.at(-1), ['/save-output', { image_id: 42, edit_key: 'repainted' }]);
  assert.equal(closeViewer(), true);
  setLook({ ...picture('another-branch'), brushes: { blur: 0.5 } });
  assert.equal(closeViewer(), false);
  assert.equal(prompts, 3);
});

test('a later adjustment stays unsaved when the earlier save finishes', async () => {
  S.pane = 'outputs';
  S.imageId = 42;
  setLook(picture('before'));
  let release;
  globalThis.confirm = () => false;
  const calls = server((path) => path === '/outputs/overwrite'
    ? new Promise((resolve) => { release = resolve; })
    : picture('after'));
  const saving = el('lbsavechanges').listeners.click();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(el('lbsave').disabled, true);
  schedulePost();
  await settleEdits();
  release({ path: 'before.png' });
  await saving;
  assert.equal(calls[0][1].edit_key, 'before');
  assert.equal(lookKey(), 'after');
  assert.equal(closeViewer(), false);
});

test('a failed stroke blocks saving until it is retried or cleared', async () => {
  S.pane = 'outputs';
  S.imageId = 42;
  setLook(picture('start'));
  const calls = server((path, body) => body.mask ? { error: 'failed stroke' } : picture('cleared'));
  sendMask('blur', () => ({ tool: 'blur', mask: 'invalid' }));
  schedulePost();
  await el('lbsave').listeners.click();
  assert.deepEqual(calls.map(([path]) => path), ['/brush', '/adjust']);
  assert.match(el('lberr').textContent, /failed stroke/);
  sendMask('blur', () => ({ tool: 'blur', mask: null }));
  await el('lbsave').listeners.click();
  assert.deepEqual(calls.at(-1), ['/save-output', { image_id: 42, edit_key: 'cleared' }]);
});

test('switching pictures cancels queued edits and the save waiting for them', async () => {
  S.pane = 'image';
  S.imageId = 42;
  setLook(picture('start'));
  const calls = server(() => picture('old'));
  schedulePost();
  const saving = saveOutput();
  S.imageId = 43;
  setLook({ ...picture('different'), image_id: 43 });
  await saving;
  assert.deepEqual(calls, []);
  assert.equal(lookKey(), 'different');
});

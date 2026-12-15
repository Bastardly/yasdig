import { test } from 'node:test';
import assert from 'node:assert/strict';
import { byName, listBar, modelFilter, pictureSorts } from './listtools.js';

// `apply` touches its row only through `querySelector`; a host with none is
// a row not drawn yet, which is all the narrowing maths needs.
globalThis.document = { getElementById: () => ({ querySelector: () => null }) };

const items = [
  { id: 'a', prompt: 'A red Cat on a mat', template: 'sdxl', seed: 7, width: 512, height: 512, created_ms: 3 },
  { id: 'b', prompt: 'a dog', template: 'Flux', seed: 42, width: 1024, height: 512, created_ms: 1 },
  { id: 'c', prompt: 'cat and dog', template: 'apple', seed: 9, width: 768, height: 1024, created_ms: 2 },
];

const bar = () => listBar({
  host: 'x', key: 't', text: (w) => `${w.prompt} ${w.template} ${w.seed}`,
  filters: [modelFilter], sorts: pictureSorts((w) => w.created_ms), onChange() {},
});

test('nothing typed keeps the list and its default order, newest first', () => {
  const b = bar();
  assert.deepEqual(b.apply(items).map((w) => w.id), ['a', 'c', 'b']);
  assert.equal(b.active(), false);
});

test('apply never reorders what it was given', () => {
  const copy = [...items];
  bar().apply(copy);
  assert.deepEqual(copy, items);
});

test('model names sort as read, case ignored', () => {
  assert.deepEqual(['sdxl', 'Flux', 'apple'].sort(byName), ['apple', 'Flux', 'sdxl']);
});

test('the model filter offers each model once, by name', () => {
  assert.deepEqual(modelFilter.options([...items, items[0]]).map(([v]) => v), ['apple', 'Flux', 'sdxl']);
  assert.ok(modelFilter.test(items[1], 'Flux'));
  assert.ok(!modelFilter.test(items[1], 'flux'));
});

test('each picture sort puts the expected one first', () => {
  const first = (id) => [...items].sort(pictureSorts((w) => w.created_ms).find(([s]) => s === id)[2])[0].id;
  assert.equal(first('oldest'), 'b');
  assert.equal(first('model'), 'c');
  assert.equal(first('size'), 'c');
  assert.equal(first('aspect'), 'b');
});

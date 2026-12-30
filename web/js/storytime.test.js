import { test } from 'node:test';
import assert from 'node:assert/strict';
import { about, beatAt, clock, nextStep, pictureFor, redrawn, screenAt, standing } from './storytime.js';

const beat = (start, n = 0) => ({ start, prompt: 'p', shown: n, pics: n ? [{ n }] : [] });

test('a moment is in the beat that began last', () => {
  const b = [beat(0), beat(3), beat(7)];
  assert.deepEqual([0, 2.9, 3, 6, 7, 99].map((t) => beatAt(b, t)), [0, 0, 1, 1, 2, 2]);
  assert.equal(beatAt([], 1), 0);
});

test('an undrawn beat shows the picture before it, or the first after', () => {
  const b = [beat(0), beat(1, 4), beat(2), beat(3, 1)];
  assert.deepEqual([0, 1, 2, 3].map((k) => pictureFor(b, k).beat.start), [1, 1, 1, 3]);
  assert.equal(pictureFor([beat(0)], 0), null);
});

test('a fade ends on the cut, and only between two pictures', () => {
  const b = [beat(0, 1), beat(3, 2), beat(6)];
  assert.equal(screenAt(b, 2.6).to, null);
  const mid = screenAt(b, 2.85);
  assert.ok(Math.abs(mid.mix - 0.5) < 1e-9 && mid.from.beat === b[0] && mid.to.beat === b[1]);
  assert.deepEqual([screenAt(b, 3).from.beat, screenAt(b, 3).to], [b[1], null]);
  assert.equal(screenAt(b, 5.9).to, null, 'the undrawn one keeps this picture up');
  assert.equal(screenAt(b, 2.85, 0).to, null, 'switched off');
  assert.equal(screenAt([beat(0)], 0).from, null);
});

test('redraw takes the undrawn as well, unless some are marked', () => {
  const b = [beat(0, 1), beat(1), { ...beat(2), marked: true }];
  assert.equal(redrawn(b.slice(0, 2)).length, 2);
  assert.deepEqual(redrawn(b).map((x) => x.start), [2], 'a marked one needn\'t be drawn yet');
});

test('a picture on its way is known, and not offered again', () => {
  const run = { todo: [{ what: 'draw', beat: 1, begun: true }, { what: 'hires', beat: 1 }, { what: 'member', beat: 0, member: 'Bob' }] };
  assert.equal(standing(run, 'draw', 1), 'now');
  assert.equal(standing(run, 'hires', 1), 'waiting');
  assert.equal(standing(run, 'draw', 2), null);
  assert.equal(standing(run, 'member', 'Bob'), 'waiting');
  assert.equal(standing(null, 'draw', 1), null);
  run.todo.push({ what: 'draw', beat: 1 });
  assert.equal(standing(run, 'draw', 1), 'waiting', 'once more after this one');
  const t = { text: 'x', cast: [], cast_found: true, cast_ok: true, stale: false, run, beats: [{ ...beat(0), id: 1, prompt: 'p' }, { ...beat(3), id: 2, prompt: 'p' }] };
  assert.equal(nextStep(t).label, 'Draw 1 picture');
});

test('times read as a person says them', () => {
  assert.equal(clock(65.9), '1:05');
  assert.equal(about(10000, 180), 'about 30 min');
  assert.equal(about(null, 180), '');
  assert.equal(about(60000, 180), 'about 3.0 h');
});

test('the main button walks the two reviews in order', () => {
  const t = { text: '', cast: [], cast_found: false, cast_ok: false, beats: [], stale: false };
  assert.equal(nextStep(t).act, null);
  t.text = 'Bob bought a boat.';
  assert.equal(nextStep(t).what, 'cast');
  t.cast_found = true;
  t.cast = [{ name: 'Bob', picture: null }];
  assert.equal(nextStep(t).what, 'cast');
  t.cast[0].picture = 'x';
  assert.equal(nextStep(t).act, 'approve-cast');
  t.cast_ok = true;
  assert.equal(nextStep(t).what, 'beats');
  t.beats = [beat(0, 1), beat(3)];
  assert.equal(nextStep(t).label, 'Draw 1 picture');
  t.stale = true;
  assert.equal(nextStep(t).what, 'beats');
  t.stale = false;
  t.beats[1] = beat(3, 1);
  assert.equal(nextStep(t), null);
});

// The Story tab's pure half: which beat and picture a moment shows, how long
// a run will take, and what the main button does next. Tested by
// `storytime.test.js`.

// The beat being read at `t` seconds, by index. Beats are in order.
export function beatAt(beats, t) {
  let lo = 0;
  let hi = beats.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (beats[mid].start <= t) lo = mid; else hi = mid - 1;
  }
  return Math.max(0, lo);
}

export const shownPic = (b) => b?.pics?.find((p) => p.n === b.shown) ?? b?.pics?.[b.pics.length - 1] ?? null;

// What is on screen during beat `k`: its picture, else the last one before it
// that has one, else the first after — so a half-drawn story plays through.
export function pictureFor(beats, k) {
  for (let i = k; i >= 0; i--) if (shownPic(beats[i])) return { beat: beats[i], pic: shownPic(beats[i]) };
  for (let i = k + 1; i < beats.length; i++) if (shownPic(beats[i])) return { beat: beats[i], pic: shownPic(beats[i]) };
  return null;
}

// What Redraw is for: the marked pictures, else all of them. The undrawn too:
// "all" that left them out stopped a story short of its end.
export function redrawn(beats) {
  const marked = beats.filter((b) => b.marked);
  return marked.length ? marked : beats;
}

// Where a picture stands in the run's list: 'now', 'waiting' or null. `which`
// is a beat's id or a cast member's name. Waiting wins: that one can be taken
// back.
export function standing(run, what, which) {
  const mine = (run?.todo ?? []).filter((d) => d.what === what && (what === 'member' ? d.member : d.beat) === which);
  if (mine.some((d) => !d.begun)) return 'waiting';
  return mine.length ? 'now' : null;
}

// How long one picture takes to become the next.
export const FADE = 0.3;

// What is on screen at `t`: `from`, and over it `to` at `mix` while one
// becomes the other. The fade ends on the cut, so a picture is whole when its
// words begin, and so is the one a click on its card jumps to.
export function screenAt(beats, t, fade = FADE) {
  const k = beatAt(beats, t);
  const from = pictureFor(beats, k);
  const next = beats[k + 1];
  const left = next ? next.start - t : Infinity;
  if (!from || !(left < fade)) return { from, to: null, mix: 0 };
  const to = pictureFor(beats, k + 1);
  return to.pic === from.pic ? { from, to: null, mix: 0 } : { from, to, mix: 1 - left / fade };
}

export const clock = (s) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, '0')}`;

// "about 25 min", from the pictures already drawn; nothing without one.
export function about(ms, n) {
  if (!ms || !n) return '';
  const s = (ms * n) / 1000;
  if (s < 90) return `about ${Math.max(5, Math.round(s / 5) * 5)} s`;
  const m = s / 60;
  return m < 90 ? `about ${Math.round(m)} min` : `about ${(m / 60).toFixed(1)} h`;
}

// What the main button does next, or null when everything asked for is made.
// `act` is the route, with `what` for a run.
export function nextStep(t) {
  if (!t || !t.text.trim()) return { label: 'Find the cast', act: null, hint: 'Paste a story to begin.' };
  if (!t.cast_found) return { label: 'Find the cast', act: 'run', what: 'cast', hint: 'Reads the story for its people, places and things, and draws the new ones.' };
  if (!t.cast_ok) {
    if (t.cast.some((m) => !m.picture)) return { label: 'Draw the rest of the cast', act: 'run', what: 'cast', hint: 'Someone in the cast has no picture yet.' };
    return { label: 'Approve cast, read the story', act: 'approve-cast', hint: 'Check the cast first: every picture follows it. New members are saved to your Cast tab.' };
  }
  if (!t.beats.length) return { label: 'Read the story', act: 'run', what: 'beats', hint: '' };
  if (t.stale) return { label: 'Read and cut again', act: 'run', what: 'beats', hint: 'The story, its voice or how often pictures change is new. Only new words are read, and pictures whose words are the same are kept.' };
  if (t.beats.some((b) => !b.prompt)) return { label: 'Write the missing pictures', act: 'run', what: 'beats', hint: 'Some pictures have no description yet.' };
  const left = t.beats.filter((b) => !b.pics.length && !standing(t.run, 'draw', b.id)).length;
  if (left) {
    const time = about(t.draft_ms, left);
    return { label: `Draw ${left} picture${left > 1 ? 's' : ''}`, act: 'run', what: 'draw',
      hint: `${time ? `Takes ${time}. ` : ''}Check the words and the test pictures first; you can still change any of them later.` };
  }
  return null;
}

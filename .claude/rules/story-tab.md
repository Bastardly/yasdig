---
paths:
  - "src/tale/**"
  - "web/js/tale.js"
  - "web/js/storytime.js"
---

# The Story tab

A written story → a narrated picture story. `src/tale/`: `beats.rs` (pure: lines, word
times, cuts), `mod.rs` (the record and its store), `write.rs` (what the agent's model is
asked), `run.rs` (a step per ticket), `routes.rs`. Not `src/story.rs`, which is the Video
tab's storyboard. The person's decisions: it **stops for review twice** (after the cast,
before the long draw), a picture a **paragraph** by default (2026-12-29, after
trying 3–4 s), or an **average** of 3–4 s that may hold longer (`Pace`), and pictures are drawn
**cheap, then escalated**.

- **The voice comes first and the pictures are laid over it.** Lines are read whole and
  never cut to fit a picture: narrated stills speak per shot and pause between, which at
  3.5 s a picture would chop every sentence.
- **`beats::words` and `run::lay` must agree on the gaps** (`LINE_GAP`, `PARAGRAPH_GAP`):
  one times the words, the other writes `narration.wav`. Word times inside a line are
  estimated by letters; only a line's length is measured.
- **`Tale.read` is every line read, `Tale.lines` is what `narration.wav` says.** A line's
  file name hashes its words, voice and take, so an edit re-reads only what changed.
  `stale()` compares the two.
- **A beat's `id` is for good; its index is not.** Joins and re-cuts move indexes, so
  runs, files and routes name ids.
- **"Running" is asked of the queue**, never of `Tale.run` alone, or a removed waiting job
  would lock the story. `handle_stop_job` and the worker's panic arm both call
  `tale::ended`.
- **A run is pushed inside the write that records it**, so `run::step` reads with
  `load_settled`, or the worker can see the story before its run.
- **`Run.todo` takes more while it runs** (`Tale::enqueue`), so the write that finds it
  empty is the one that clears `Tale.run` (`go_on`): cleared any later, a redraw asked for
  in between was lost. For the same reason `ended` names the job it speaks for. A mark is
  taken off when queued and given back by `halt` if the picture was never made.
- **Each `Todo` carries its own `HiresSet`**; `Tale.hires` is only what the dialog opens
  with, and which passes `hires_ms` is timed from.
- **Story pictures leave Current** (`run::draw` deletes the work item after copying it).
  A pass reopens the raw draft through `Display::open_file`, never a shown JPEG
  (invariant 1).
- **`Tale.loras` go on through `agent::with_loras`**, never straight into the settings: any
  `loras` list stops `with_turbo`, and the model would lose its few-step LoRA unannounced.
- The page seeks a **blob** of the narration: the server answers no byte ranges.
- Export repeats one URL over many frames; `export.js`'s `frameReader` fetches each once.
- **What a picture must say is a required field of `write::beat_schema`, not a rule in the
  prompt.** Asked in prose, a 95-picture story left the place out of most close-ups and
  never ticked a place's cast entry, so its look never reached the picture. `Answer` is
  the checklist; `Answer::written` puts the description together and binds the place.
- **A change of `pace` puts drawn beats in `Tale.aside`**, matched by their words on the way
  back. `serde` reads a missing pace as `Quick`: what every story from before it was cut at.
- **The fade ends on the cut** (`storytime.js` `screenAt`), shared by the player and the
  export; centred on it, a click on a card would land half-way through.

# Command line and HTTP API

yasdig is a local web server; the page is one client of these routes, and anything else on your machine can be another.

## Command-line tools

Seven subcommands, all of which skip the server. `agent-check` asks an agent model
seven fixed things through the Assistant's real instructions — draw, count, answer
without drawing, propose a session, propose a comparison, write checks, judge a test
picture — and says which it got right: what that model can be trusted with, and whether
an edit to a skill in `user/skills/` made it better or worse (the seeds are fixed, so
two runs agree). `llm-selftest` runs one agent turn —
the driver, its sandbox, the GPU and the reply grammar — with an agent model (its name,
or `-` for the first installed) and, given a picture, asks it to describe it; it prints
the reply, whether it was the asked-for JSON, and the load, read and write times. `upscale` runs the initial enlarge
exactly as a generate would, with a model — a name in the upscaler dir or a path — and
needs no checkpoint (sd-cli only for an ESRGAN), so it is the fast way to try a new
upscaler file; at a whole-number factor it also prints the consistency check described
under [Upscalers](guide.md#upscalers). The last three touch only the GPU — no sd.cpp, no
checkpoint, no model weights — which makes them the quick way to check the Vulkan side
in isolation.

```sh
yasdig doctor [models.toml]      # run the startup checks and report, without starting
yasdig upscale in.png out.png <model> [factor=2.0] [models.toml]  # the model enlarge alone
yasdig fold-scales <file.gguf>...  # fold a scaled-fp8 GGUF's scales into its weights
yasdig llm-selftest [agent|-] [picture.png] [models.toml]  # one agent turn, no server
yasdig agent-check [agent|-] [models.toml]  # 20 scored turns, 12 Enhance calls, 3 two-part and 1 three-part Enhance cases: what this agent model gets right
yasdig fsr in.png out.png [upscale=2.0] [sharpness=0.35] [clarity=0.0]  # no colour knobs: UI only
yasdig fsr-selftest [out.png]    # synthesize patterns and check the filters
yasdig sr-selftest               # the upscaler shaders against CPU references, plus speed
```

From a source checkout, put them after `--`: `cargo run --release -- doctor`.

Each post-process stage is skipped when it would be a no-op — EASU at scale 1.0, the
grade with all nine knobs at 0, clarity at 0.0 — so `yasdig fsr in.png out.png 1.0 0.5`
is an exact sharpen-only pass, and `yasdig fsr in.png out.png 1.0 0.0 0.0` is a
byte-exact copy. That is also what **Output upscale** means by `1`: not a small enlarge,
but no EASU pass at all, which is how you see the pixels the checkpoint actually drew.

`fsr-selftest` verifies the output dimensions, asserts that every filter at 0 really is
a byte-exact copy (the promise above), checks each of the nine colour knobs
one at a time — that it reaches the GPU at all, and that lightness, contrast, saturation
and temperature run in the direction they claim — and then measures how much each detail
filter moves each spatial frequency, at three image sizes, because those two size their
band from the image rather than the pixel grid and that is the claim worth checking. It
needs a Vulkan device and nothing else.


## API

- `GET /` — the web UI.
- `GET /templates` (alias: `GET /models`) — JSON list of the registry, templates and
  discovered checkpoints alike. Built fresh on every call, so a newly-dropped checkpoint
  appears without a restart. Each entry carries `name`, `description`, `discovered`,
  `exists`, `family` (`sd1`, `sd2`, `sdxl`, `z_image`) and `family_label`, `tuned` (it
  has per-model settings), `missing` (every file standing between it and a run, at the
  path it is expected at — empty when `exists`), `parts` (one entry per separate file
  the family runs with: `slot` — `vae`, `llm` —, `label`, `optional` — may it be left
  empty, true on a single-file checkpoint —, `current` and `current_path` — what the
  model runs with now, as a name relative to the models dir and as the path a work
  item's sidecar records —, `auto` — what the scan picks with nothing chosen, `null` on
  a checkpoint, meaning its own — and `options`, every file that fits the slot as
  `{name, path}`, already filtered for the family), `base_width` / `base_height`, `out_width` / `out_height`, and the profile's
  `steps`, `cfg_scale`, `sampler`, `scheduler`, `upscale_factor`, `upscaler`, `refine_steps`,
  `refine_strength`, `refine_cfg_scale`, `hires_steps`, `hires_strength`, `hires_cfg_scale`,
  `source_strength`, `hires_max_side`, `sharpness`, `clarity` — which is
  what lets the UI pre-fill its controls when you pick a model. `hires_max_side` is
  published because *Image to image*'s working-size control starts there, and a
  second answer to "how large can this card afford to diffuse" computed in JavaScript
  would be a second answer free to disagree. The two pass CFGs are
  `null` when the profile doesn't set one; that is deliberately distinguishable from the
  same number as `cfg_scale`, because unset *follows* the base CFG rather than matching
  it once.
- `GET /model-settings` — every model's per-model layer: `{"models": [{name,
  family_label, base, over, parts, parts_over}]}`, where `base` is what the model starts at *without* its
  own settings (the Per model card's placeholders), `over` is what
  `user/model-settings.toml` holds for it, `parts` is the same slot list `/models`
  serves and `parts_over` the files saved for it (slot → name). A broken file answers 200 with an `error`.
- `POST /model-settings` — `{"model": name, "values": {knob: value | null}, "parts":
  {slot: name | null}}`, both optional. `parts` names a file relative to the models dir,
  which must be one the scan found and one that fits the slot; a name equal to what the
  scan would pick anyway is not stored. A missing
  key is left alone, `null` removes that setting, a value sets it — and then everything
  equal to `base` is dropped, so only real differences are stored. Any setting a model
  can have (not `prompt`, `negative`, `hires_scale` or `variables`); an unknown key is
  a 400 rather than a silent no-op. Answers with the same shape as the GET.
- `POST /generate` — **queues a run** and answers `{ "job": 7 }` at once; the images
  arrive through `GET /jobs` and `GET /jobs/latest` below. Only `prompt` and
  `template` are required:
  ```json
  { "prompt": "…", "template": "sdxl-turbo", "negative": null, "seed": -1 }
  ```
  `references` — output stems, at most 4, for a model that takes reference images
  (Flux.2 and FLUX.3 Klein) — are named in the prompt as image 1, image 2; `[]` is none, and a
  model that doesn't take them refuses any.
  `cast` — `[{ "id": "…", "words": true, "picture": false }]`, entries from
  `GET /cast` in the order their looks lead: each `words` pick's look goes before the
  prompt as a paragraph of its own (the image's stored `prompt` is that composed text,
  `typed_prompt` the one sent), each `picture` pick's picture (a character's turnaround
  when it has one) is a reference ahead of `references`, counted in the same 4 and only
  on a model that takes them. Retained with the image; `/img2img` takes it too, words
  only. A pick whose entry is gone or not saved is refused.
  The run itself: `count` images (default 1, at most 1000), or `"loop": true` to keep
  going until stopped; a pinned `seed` advances by one per image. There is one loop at
  a time: a `"loop": true` request while one is queued or running replaces its
  settings from its next image (same job, count kept) and answers
  `{ "job": id, "updated": true }`. With `"update_only": true` it never starts a loop,
  and answers `{ "job": null, "updated": false }` when there is none. `after` is the
  *After each generation* fold — each pass `null` to skip it, `model` empty or absent
  for the checkpoint that made the image, and the escalation knobs below apply to
  both passes:
  ```json
  { "count": 4, "loop": false,
    "after": { "hires": { "upscale": 2, "model": null },
               "refine": { "model": "sd_xl_base_1.0" }, "save": true } }
  ```
  Anything the generate itself refuses — an unknown model, an empty prompt — is found
  when the run reaches the worker and is reported as a `notice` on `/jobs`.
  Every generation setting may also be overridden per-request; each is optional, and
  omitting one uses the model's profile value:
  ```json
  { "steps": 20, "cfg_scale": 5.0, "sampler": "euler", "scheduler": "auto",
    "width": 768, "height": 768, "upscale_factor": 2.0, "upscaler": "4x-UltraSharp.pth",
    "refine_steps": 2, "refine_strength": 0.3, "hires_steps": 8, "hires_strength": 0.3,
    "sharpness": 0.35, "clarity": 0.0,
    "loras": [{ "name": "detail.safetensors", "strength": 0.8 }],
    "parts": { "vae": "vae/sdxl_vae.safetensors" } }
  ```
  `parts` is what the **Models** fold picked: slot → a file relative to the models
  dir, or `null` to empty the slot (only on a single-file checkpoint, which then uses
  its own). An absent slot keeps the model's. A name the scan didn't find, or a file
  that doesn't fit the slot — a Flux VAE for an SDXL — is refused before anything
  runs. Retained with the image, like `loras`. `/img2img` takes it too.
  `upscaler` is a file name in the upscaler dir, or `""` for FSR — absent keeps the
  profile's. A name that isn't on disk is a `500` naming what is.
  `loras` is the one list here, and absent is not the same as empty: omitting the key
  keeps whatever the profile has, `[]` clears it. `name` is the path relative to the
  LoRA dir, extension included; `strength` is any finite number (1 is as trained,
  negative subtracts). A name that isn't on disk is a
  `500` with the available names in it rather than a render that quietly lacks it. They
  are retained with the image, so `/refine` and `/hires` run the same adapters — and
  they are *not* an escalation knob, so a `model` swap in one of those bodies replaces
  them along with the rest of the profile.
  The overrides are applied to the profile *before* it is retained with the image, so a
  later `/refine` or `/hires` starts from the settings that generated it — the four
  escalation knobs can then be moved per pass, see below. Omitting
  `refine_cfg_scale` or `hires_cfg_scale` leaves it *unset* rather than pinning it, so
  that pass keeps following whatever `cfg_scale` this request used. `sharpness` and
  `clarity` are the exception, because they aren't generation settings: they set the
  image's starting filters, `/adjust` moves them from there, and every later pass resets
  them. The web UI leaves both out for that reason. The nine colour knobs aren't here
  at all — they are not per-model, so they start at 0 on every image and only `/adjust`
  sets them. `seed` defaults to `-1` (pick one).
  Each image, as `GET /jobs/latest` serves it (and as `/refine`, `/hires` and the
  reopen routes answer):
  ```json
  { "image_base64": "…", "width": 1536, "height": 1536, "seed": 12345,
    "refine_passes": 0, "hires_passes": 0,
    "image_id": 3, "work_id": "1758104523000-12345",
    "can_hires": true,
    "filters": { "sharpness": 0.35, "clarity": 0.0, "lightness": 0.0, "contrast": 0.0,
                 "highlights": 0.0, "shadows": 0.0, "saturation": 0.0, "hue": 0.0,
                 "temperature": 0.0, "tint": 0.0 },
    "filters_start": { "sharpness": 0.35, "clarity": 0.0, "…": 0.0 },
    "prompt": "A lovely crab wearing a blue hat",
    "timings": { "gen_ms": 0, "upscale_ms": 0, "fsr_ms": 0, "refine_ms": 0, "hires_ms": 0 } }
  ```
  `upscale_ms` is an ESRGAN model's share of the enlarge, reduce included, and `0` when
  EASU did it. `timings.lora_note`, when present, is a LoRA sd.cpp warned about — part of it
  not applied, or tensors skipped for the wrong shape — in words, then sd.cpp's counts.
  Only sd.cpp's own warnings make one; a suspicion goes to the server's console. `image_id` addresses the retained intermediates; `can_hires` says whether that
  image is still inside the hi-res budget (whether a pass has steps is the request's
  `refine_steps`/`hires_steps`, so the client decides that); `filters` reports all ten display filters as
  actually applied, which is what the UI's sliders reflect, and `filters_start` reports
  where they would start on a new image from the same model — the two differ after an
  escalation, which carries the colour grade across, and `filters_start` is what the
  viewer's **Reset** goes back to. `work_id` is the archived
  generation this descends from — it outlives the process, unlike `image_id`, and is
  `null` only if the archive write failed. `prompt` is the text that was actually
  conditioned, with every [`{variable}`](guide.md#prompt-variables) already drawn — it is
  what the work item records, and what a later `/refine` or `/hires` of this image
  runs with.
- `POST /png-settings` — a PNG's bytes, as-is (like `/upload`, but the original file,
  since a canvas re-encode strips text chunks). Answers the settings it carries,
  matched against what is installed: `{source, notes, item?, params?}`. `source` is
  `yasdig` (`item`, the shape a work item restores from: prompt, negative, typed
  prompts, seed, template and a `profile` of the Image tab's knobs — no paths),
  `a1111` (`params`: only the fields its `parameters` text named — prompt, negative,
  seed, steps, cfg_scale, sampler, scheduler, width, height, template, loras), or
  `none`. `notes` says what couldn't be applied: a model or LoRA not installed, a
  sampler sd.cpp hasn't got, a ComfyUI graph. A 400 for a body that isn't a PNG.
  Answered on the connection thread, with the 32 MiB body limit.
- `POST /upload` — a route with a **binary body**: a PNG, sent as-is with
  `Content-Type: image/png`. No multipart, no base64 — `Request.body` is bytes
  already, and skipping the envelope is a third off the wire. It lands in
  `work/output/` under a minted stem and answers
  `{ "stem": "…", "width": 1024, "height": 768 }`. The stem is minted rather than
  taken from the filename because `valid_id` — the traversal guard for every
  `/outputs/{stem}` route — is a whitelist of alphanumerics and `-`, which almost
  no real filename satisfies. PNG only: the page re-encodes whatever you gave it in
  a canvas first, so the format support tracks your browser's rather than a Rust
  crate's feature list. Answered on the connection thread, and it is the one path
  `http.rs` gives a large body limit (32 MiB; anything over is a `413`).
- `POST /upload-audio` — a **binary body** too: a 16-bit PCM WAV (`Content-Type:
  audio/wav`), kept in `work/output/` as `{stem}.wav` for an H3 shot to follow.
  2–15 seconds (MiniMax's limit for one reference sound), else a 400 saying so.
  Answers `{ "stem": "…-sound", "seconds": 4.2 }`. The page decodes any format the
  browser plays and sends 32 kHz stereo. It is listed by `/outputs` with
  `audio: true` and `seconds`, served at `GET /outputs/{stem}/sound.wav`, and deleted
  and starred like a picture. Same 32 MiB limit.
- `POST /img2img` — one img2img pass over an image already in `work/output/`.
  `prompt`, `template` and `source` are required; the rest are the same per-request
  overrides `/generate` takes, minus `width`/`height` (sd.cpp derives the size from
  the init image) — `steps` and `cfg_scale` are this pass's own — plus:
  ```json
  { "prompt": "…", "template": "sdxl-turbo", "source": "1758104523000-0-import",
    "source_strength": 0.55, "max_side": 2048 }
  ```
  `max_side` is a ceiling — a source already inside it is used untouched, and a
  larger one is scaled down (Lanczos3) first; omitted, it is the model's
  `hires_max_side`. The source is validated on the connection thread, so a stale
  pick is an immediate `400` rather than one that arrives after the render in
  flight. Queued like `/generate` — `count`, `loop` and `after` included — so the
  escalations follow it unchanged, and each result is archived as a work item with
  the source stem recorded on it.
- `GET /jobs` — the queue, running entry first:
  ```json
  { "jobs": [{ "id": 7, "kind": "generate", "label": "sdxl-turbo", "done": 1,
               "total": 4, "state": "running", "skipping": false }],
    "latest_seq": 12, "changed": 31, "notices": [{ "seq": 9, "message": "…" }],
    "progress": { "busy": true, "phase": "sampling", "step": 7, "steps": 20, "rate": "1.23s/it" } }
  ```
  `kind` is `generate`, `img2img`, `refine`, `hires`, `video`, `enlarge`, `convert`, `merge` or `bake`;
  `total` is `null` for a loop; `state` is `running`, `stopping` or `queued`;
  `skipping` is true while the image in flight is being cancelled by `/jobs/skip`.
  `latest_seq` moves whenever a job publishes an image — fetch it from
  `GET /jobs/latest`. `changed` moves on every change to the queue (a job queued,
  started, past a step or an image, relabelled, ended, failed or stopped, an image
  published) — compare it, never read meaning into it. `notices` are the last few failed runs, which have no request
  of their own to fail. Answered on the connection thread.
- `GET /jobs/latest` — the newest image any job made, in the shape above; `404` before
  the first.
- `POST /jobs/stop` — `{ "id": 7 }`. A waiting job is removed (a request waiting on it
  gets an error); a running run finishes the image in flight and ends; any other
  running job is killed. Answers `{ "stopped": "removed" | "stopping" | "cancelled" }`.
- `POST /jobs/skip` — `{ "id": 7 }`, the *Cancel generation* button. Kills the image a
  running run has in flight and goes on to the run's next image; the cancelled image
  counts, so a pinned seed walks past it. Answers `{ "skipped": true }`, or `400` for a
  job that isn't a running run, or in the moment between two passes of one image.
- `POST /refine` — `{ "image_id": 3 }`. img2img over the retained image at its current
  size, no rescale. Optional `refine_prompt` (`/hires`: `hires_prompt`) is what the
  pass is asked for; blank or absent uses the image's own prompt, which the image
  keeps either way. `/generate` and `/img2img` take the same two for their
  after-each passes. Optional `references` (output stems, at most 4) are pictures the
  pass follows, on a model that takes them; refused otherwise. Never sent by an
  after-each pass.
- `POST /redraw` — `{ "image_id": 3, "mask": "<base64 PNG or data: URL>", "prompt":
  "a red scarf", "strength": 0.5, "feather": 16 }`. Redraws where the mask is white.
  The mask must be the image's own size; the rest is optional (blank prompt = the
  image's own, strength 0.5, `feather` — edge softness in image pixels, 0–128 —
  16), and `references` as on `/refine`. Queued ahead of everything not yet running, like `/refine`, and answers in its
  shape, with `timings.redraw_ms`.
- `POST /edit` — `{ "image_id": 3, "prompt": "make it night", "references": ["…"] }`.
  Changes the image by instruction on a model that takes references: the image itself
  is reference 1, `references` (output stems, at most 3) follow it. `prompt` is
  required. `"expand": {"left": 256, "right": 256}` (any of `left`/`top`/`right`/
  `bottom`, each at most 512) redraws it in that grown shape — *Edit and rescale*. A
  history step, queued and answered like `/refine`.
- `POST /extend` — `{ "image_id": 3, "expand": {"left": 256, "right": 256},
  "prompt": null, "feather": 16 }`. Grows the canvas on those sides (each at most 512)
  and draws past the old edges with the installed FLUX.1 Fill model; 400 naming Get
  models when there is none. Blank prompt = continue the background, `feather` as
  `/redraw`'s (floored at 24 here). A history step, queued and answered like
  `/refine`, with `timings.redraw_ms`.
- `POST /upscale` — `{ "image_id": 3, "factor": 2, "upscaler": "4x-UltraSharp.pth" }`.
  Enlarges the retained image with no diffusion: FSR when `upscaler` is absent, `null`
  or empty, otherwise that model from the upscalers dir. `factor` is more than 1 and
  at most 4; the size is `fsr::out_size` whichever ran. A history step, queued and
  answered like `/refine`, with `timings.upscale_ms`.
- `POST /history/goto` — `{ "image_id": 3, "index": 1 }`. Make that step of the
  image's history the live one. Every result carries `history` (each step's label,
  oldest first) and `at` (the step on screen). A `publish`, no diffusion — answered on
  the display lane, so it never waits behind a render.
- `POST /history/view` — `{ "image_id": 3, "index": 0 }`. That step as the page would
  show it now — through the display filters currently applied — as `{ image_base64,
  width, height }`. Changes nothing; the before half of Compare.
- `GET /history/{image_id}/{index}.png` — a step's 256 px thumbnail, made on first
  request.
- `POST /hires` — `{ "image_id": 3, "upscale": 2 }`. FSR-upscale toward
  `upscale ×` the current size (1–4, default 1), img2img at up to `hires_max_side`, then
  a final FSR upscale if the target is beyond that budget.

  Both queue ahead of everything not yet running — so during a batch they run between
  two of its images — wait their turn, and answer in `/jobs/latest`'s shape. They can
  be chained in either order, any
  number of times; `/hires` stops being available once the image is past
  `hires_max_side`, `/refine` does not.

  Both also accept the knobs that describe the pass itself, which override what the
  image was generated with — this is what lets you render once and then try the same
  image at several refine strengths:
  ```json
  { "model": "sd_xl_base_1.0", "refine_steps": 4, "refine_strength": 0.35,
    "hires_steps": 8, "hires_strength": 0.3, "refine_cfg_scale": 2.5 }
  ```
  `model` runs the pass on a *different* checkpoint — a registry name from
  `/models`, or absent/empty for the one the image was made with. It belongs here
  for the same reason the others do: it describes a pass that hasn't happened yet.
  The swap is wholesale, so the named model's refine/hi-res steps, strengths,
  CFGs, `hires_max_side`, `weight_type` and `extra_args` all come with it,
  and the explicit fields in this body are then applied on top. The profile the
  pass actually ran with is what is retained, so `can_hires` and the
  filter starting points in the reply describe the model that ran.

  Each is optional and an omitted one keeps the retained value, so a bare
  `{ "image_id": 3 }` behaves exactly as it always has. The two pass CFGs are
  the fields where sending `null` differs from leaving it out: `null` *unsets* it, so the
  pass goes back to following `cfg_scale`. The base settings — `steps`, `cfg_scale`,
  `sampler`, `width`, `height` — are deliberately not accepted here: they describe a
  txt2img that has already run, and nothing they could say would change the image in
  hand. Change those and press **Generate**.
- `POST /adjust` — `{ "image_id": 3, "sharpness": 0.5, "saturation": -0.2 }`. Re-runs
  the display filters on the retained image. Every filter named in the `filters` object
  above is accepted here, flat; all are optional, and an omitted one keeps its current
  value, so adjusting one knob is a one-field request. No diffusion runs, so this
  returns in milliseconds — it is what the viewer's sliders call, and it is safe to call
  repeatedly because the image it filters is always the unfiltered one. The new values
  belong to that image and last until the next pass over it — `/refine` and `/hires`
  reset `sharpness` and `clarity` to the model's values and carry the nine colour knobs
  across. Same response shape as `/generate`, with the time reported in `fsr_ms`.
  `area` sets the image's one area with a look of its own: `{ "shape": "rect" |
  "ellipse" | "whole", "x0", "y0", "x1", "y1" (fractions of the frame), "feather"
  (0..0.5 of the short side), "invert", "filters": { …the same keys… }, "colors",
  "brushes" }`, applied over the whole picture's filters inside the selection —
  shape × colour. `colors` is `{ "hue", "lightness", "saturation", "feather" }`, each
  channel `null` (any) or `{ "a", "b", "c", "d" }`: fully selected from b to c, easing
  (smoothstep) to nothing at a and d, in OKLCh — hue in degrees (unwrapped: `a` in 0..360, the rest may run past
  360), lightness and saturation 0..100. `feather` (0..1, default 0) blurs the colour
  selection in the picture, σ up to 2% of the short side. `"brushes": true` limits the brushes to the
  selection. Absent keeps it, `null` removes it. Every result
  carries `area` (or `null`).
- `POST /brush` — `{ "image_id": 3, "tool": "dodge", "amount": 0.4, "mask":
  "data:image/png;base64,…" }`. Paints with one brush tool (`blur`, `sharpen`, `dodge`,
  `burn`, `saturate`, `desaturate`, `restore`): `mask` is the tool's whole mask at the
  image's size, its alpha the weight; `"mask": null` clears the tool; no `mask` sets
  only the `amount` (0..1). `restore` paints a History step back in, before the
  filters: `from` names the step (default the one before; not the one on screen), and
  a new step drops its strokes. Results carry `restore_from`. Display lane; same response shape as `/adjust`. Every result
  carries `brushes`, `{ tool: amount }` for each tool holding strokes, and
  `GET /brush/{image_id}/{tool}.png` serves a tool's mask back.
- `POST /apply` — `{ "image_id": 3 }`. *Apply adjustments*: the image as shown (filters
  and area in it) becomes the image itself, as a history step labelled with what
  moved; the filters and area reset to none and the slider start points to 0. Passes
  after it work on the adjusted picture. `400` when nothing is set; display lane,
  `409` when a pass replaced the image first.
- `POST /crop` — `{ "image_id": 3, "x": 64, "y": 0, "width": 768, "height": 768 }`, in
  the image's pixels. Crops the retained image as a history step (so `/history/goto`
  undoes it and a later pass works on the crop). Width and height are rounded down to
  a multiple of 8, must be at least 64, inside the picture, and not all of it. The
  filters are kept and an area is mapped into the new frame. Display lane, like
  `/adjust`; `409` when a pass replaced the image first.
- `POST /text` — `{ "image_id": 3, "layer": "data:image/png;base64,…", "label": "Hello" }`.
  The Refine & adjust dialog's Text panel: `layer` is a transparent PNG at the
  picture's size, laid over the picture *as it looks* (the filters, area and brushes
  baked first, as `/apply` does) as a history step named `Text: "…"` from `label`'s
  first 40 characters. The look starts again from zero. Display lane; `409` when a
  pass replaced the image first.
- `POST /resize` — `{ "image_id": 3, "factor": 0.5 }`. Scales the retained image
  *down* (Lanczos, no diffusion) as a history step; `factor` is between 0 and 1, and
  each side is rounded down to a multiple of 8 and must stay at least 64. Up is
  `/upscale`. The detail filters restart as after an upscale; an area is kept (it is in
  fractions) and brush masks are resized when read. Display lane, like `/crop`; `409`
  when a pass replaced the image first.
- `POST /save-output` — `{ "image_id": 3 }`. Copies the image on screen, filters and
  all, into `work/output/`. Returns `{ "path": "work/output/…png" }`.
- `POST /outputs/overwrite` — `{ "image_id": 3 }`, the Outputs viewer's *Save changes*:
  writes the image on screen back over the saved picture it was opened from, in
  `work/output/` and in your favourites if it is there too, keeping the file's date so
  the grid keeps its order. If the two PNGs differ, use `/save-output` to keep
  both originals. Only for an image opened through `/outputs/open` (a 400
  otherwise). Returns `{ "path": … }`.

  Both save routes accept an optional `edit_key` alongside `image_id`. Pass the
  opaque string from the displayed result after all adjustments and strokes
  finish. If that image now has a different step, mask or look, the save
  returns HTTP 409 without writing. Omitting the key saves the current state.
- `POST /download-image` — `{ "image_id": 3 }`, the viewer's *Download*: the image on
  screen as `/save-output` would write it (settings in the PNG when
  `embed_png_settings` is on), but written nowhere. Returns `{ "image_base64", "name" }`,
  the name `yasdig-<stem>.png` — the file's own stem for a picture opened from Outputs.
- `GET /workitems` — every archived generation, newest first. Each carries `id`,
  `created_ms`, `prompt`, `negative`, `seed`, `template`, `width` / `height`,
  `thumb_width` / `thumb_height`, `source` (the `work/output/` stem an
  image-to-image generation was diffused from, `null` for a txt2img), and a
  `profile` object holding the full resolved
  settings the image was generated with — per-request overrides already applied, and
  the pass CFGs still `null` if they were left unset. That is what lets the UI
  restore an item's controls without a second request. Lists both
  shelves: a favourite is still a work item, and `favorite: true` says it lives in
  `user/favorite/` (its star is filled, and its routes are `/favorites/…`). An id on
  both shelves is listed once, as the favourite.
- `GET /workitems/{id}/thumb.png` — the thumbnail. An id is digits and `-` only;
  anything else is `404`.
- `POST /workitems/open` — `{ "id": "1758104523000-12345" }`. Copies the archived image
  back into the working set and returns the `/generate` shape with a fresh `image_id`,
  so the escalations and the sliders work on it immediately. No diffusion runs.
  When `edits_protected` is true, the server opened the original because it could
  not restore its edit history. New edits stay in scratch. Use `/save-output`
  to keep the result. The same applies to `/favorites/open`.
- `POST /workitems/delete` — `{ "ids": ["…", "…"] }`. Returns `{ "deleted": 2 }`.
- `POST /favorites/add` — `{ "ids": ["…", "…"] }`. Moves those work items — image,
  thumbnail, sidecar and edits — into `user/favorite/`, out of reach of `Delete all` and the
  clear on close. Returns `{ "favorited": 2 }`. They stay in `GET /workitems`.
- `POST /favorites/remove` — the same body. Moves them back to `work/workitems/`.
- `GET /favorites`, `GET /favorites/{id}/thumb.png`, `POST /favorites/open`,
  `POST /favorites/delete` — `/favorites` lists that shelf alone; the other three are
  the routes above over `user/favorite/`. Same shapes, same ids, same guard.
  `delete` deletes the files; un-starring is `remove`.
- `POST /favorite-outputs/add` — `{ "stems": ["…"] }`. Moves those saved images into
  `user/favorite_outputs/`, keeping their stems and file times. Returns
  `{ "favorited": 1 }`. `POST /favorite-outputs/remove` moves them back.
  `GET /favorite-outputs` lists that gallery alone in the `/outputs` shape, and
  `POST /favorite-outputs/delete` deletes from there only. There is no open or thumbnail route of their own: a stem names one
  picture in either gallery, so `/outputs/open`, `/outputs/{stem}/thumb.png` and a
  `source` on `/img2img` or `/video` find a favourite by stem as well.

  The add and remove routes for both work items and outputs try every entry.
  If any move fails, HTTP 409 includes the successful count in `favorited` and
  an `error` naming the failed entries. A retry fills in missing files.
  Conflicting copies are kept on both shelves.
- `GET /health` — `{ "ok": true, "build": "…" }`, answered on the connection thread
  even mid-render. The page polls it every 2 s and shows a banner after two misses;
  a different `build` than the page first saw means the server was restarted.
- `GET /progress` — what the worker is doing right now:
  `{ "busy": true, "label": "hi-res", "phase": "sampling", "step": 7, "steps": 20,
  "rate": "1.23s/it" }`, or `{ "busy": false }` when nothing is running. `phase` is
  `loading` while sd-cli reads weights and `sampling` once it is denoising — worth
  distinguishing, because a model that streams from RAM can spend minutes on the first
  and "step 0 of 20" is the wrong thing to show for all of them. `rate` is sd-cli's own
  text, unit and all. While a txt2img or img2img pass samples, the busy body also
  carries `"preview": 7` — the newest complete live preview — or `null` before the
  first one; `GET /jobs` embeds the same object as its `progress`.
- `GET /preview/{n}.png` — that preview, as a PNG at 1/8 of the render's size. Older
  frames are deleted as newer ones complete, so a 404 for an `n` that is no longer the
  newest is normal; ask for the number the last poll reported.
- `POST /cancel` — stops the run in flight, returning `{ "cancelled": true }` if there
  was one. This kills the `sd-cli` process, which is the only cancellation it offers;
  the pass was writing to a scratch file that is cleaned up on failure either way, so
  the image on screen is never a half-written one. The cancelled request itself comes
  back as an error whose message ends in `cancelled by request`.
- `POST /shutdown {clear}` — the *Close server* button. Stops the run in flight, and
  with `"clear": true` deletes what the three `clear_*_on_close` settings in the *saved*
  `user/settings.toml` ask for (absent or anything else deletes nothing), answers `{ "closed": true, "cleared": { "workitems": 0, "outputs": 3, "videos": 0 } }`
  and exits, freeing the port.
- `GET /loras` — every file in the LoRA dir, recursive: `name` (what a request puts in
  `loras[].name`), `label` (the same without its extension, for a picker), `bytes`,
  `usable`, `note` — why not, when `usable` is false — and what it was trained for:
  `base`, as a name (`SDXL`, `Flux.1`), and `families`, every family it fits in the
  spelling `/models` uses for a model's (`sdxl`, `flux`, `flux_schnell`, …). A list
  rather than one family because the rule is more than equality: a Flux.1 LoRA fits
  dev and schnell. `families` empty is a LoRA for something that is no image family
  here (a Wan or Flux.2 dev one) and fits no model; `base` empty is a LoRA nothing
  identified, and `families` then lists them all. Unusable entries are listed
  rather than filtered out, because "my LoRA isn't in the list" is a much worse thing to
  debug than "my LoRA is in the list and says why". Filesystem only: it answers on the
  connection thread, and costs one header read per file.
- `GET /upscalers` — every model file in the upscaler dir: `name` (what `/generate`
  puts in `upscaler`), `label`, `bytes`, `arch` (`ESRGAN`, `Compact`, `SPAN`,
  `SwinIR-M`, `HAT`, `unknown`, …) and `supported`. The architecture is read from the
  tensor names — a safetensors header, or a `.pth`'s pickle — never the weights, so it
  answers on the connection thread. See [Upscalers](guide.md#upscalers).
- `GET /outputs` — every image in `work/output/`, newest first: `stem`, `created_ms`,
  `width` / `height`, `prompt`, `seed`, `template`, and `favorite`. Lists both
  galleries, as `/workitems` does: `favorite: true` is an image in
  `user/favorite_outputs/`. Uploads are in here too, with an
  empty prompt and `template: "(imported)"` — one pool, because at the moment you are
  choosing a source image the difference is not interesting. Keyed by filename **stem**, not by
  work item id — several saves come out of one generation (`{id}-s{step}`, plus a `-2`
  suffix when that name is taken), so only the filename is unique. A PNG whose sidecar
  has gone missing is still listed with zeroed dimensions and an empty prompt: the file
  on disk is the thing you saved, and a picker that hid it would be lying.
- `GET /outputs/{stem}/thumb.png` — generated on the first request and cached, because
  output PNGs are full resolution and everything saved before thumbnails existed has to
  appear too.
- `POST /outputs/delete` — `{ "stems": ["…", "…"] }`. Returns `{ "deleted": 2 }`.
  Removes each PNG with its sidecar and thumbnail. A list rather than a single stem
  for the reason the work-item delete is one, and "delete all" is this request with
  every stem in it rather than a route of its own — which is what keeps the id
  whitelist the only guard the route needs.
- `POST /outputs/open` — `{ "stem": "1758104523000-12345-s0", "model": "sdxl-base" }`.
  Copies a saved image back into the working set and returns the `/generate` shape with
  a fresh `image_id`, so the sliders and the passes (`/refine`, `/redraw`, `/edit`,
  `/extend`, `/upscale`, `/resize`) work on it. No diffusion runs to open it. `model`
  (optional) stands in when the sidecar names no installed model (an upload); without
  one it still opens, and `/image/model` can pick one. Its passes answer their own
  request and are never published as the Image tab's latest result.
  Unlike the other `/outputs` routes this one goes through the GPU queue, because it
  ends in a filter pass. `filters` and `filters_start` both come back neutral: the file
  already carries whatever was applied when it was saved, so 0 means "as saved". A PNG
  with no sidecar opens too, with default settings.
- `POST /image/model` — `{ "image_id": 3, "model": "sdxl-base" }`. Makes that the model
  the image's passes run on (the profile is replaced, the pixels untouched) and answers
  in the `/generate` shape, `model` included. Not a fill-only model.
- `GET /video-models` — every video model: the ones found by scanning `models/video/`
  plus the `[[video]]` table, built fresh per call so a finished download shows up
  without a restart. Each entry is the config verbatim plus what the
  page would otherwise have to re-derive from `family`: `size_multiple`, `frame_grid`
  (`{multiple, offset, min, round_up}`), `forced_fps`, `is_moe`, `features` (what it can do,
  which the Assistant reads too: `continues`, `references`, `sounds`, `audio`, `narrated`,
  `films`, `about`, and `prompt_chars`, the most characters a part's prompt may run to with
  its scene's description, `null` with no limit — LTX's is 3200), `missing` (the component
  files not on disk), `duration`, and `parts`: one row per separate file its family runs
  with (`VideoFamily::slots`), in `/models`' `parts` shape — `slot`, `label`, `optional`,
  `current`, `auto` and `options`, every file under the models dir that fits. Served rather than reimplemented in the page on
  purpose — the page rounds the frame count to show a duration and the command builder
  rounds it to run the model, and two implementations of `4k+1` are how those start
  disagreeing.
- `GET /convert-models` — `{types, files}` for Models → Convert. `types` is the weight
  types `--type` accepts, each with its real bits-per-weight (`q4_K` is 4.5, `q6_K` is
  6.5625 — not the round numbers the names suggest); `files` is every model file either
  models dir holds that `-M convert` can be pointed at, each with the role read from its
  header, the `sd-cli` flag that role implies, its dominant stored type, and a predicted
  output size **per type**. Served rather than computed in the page for the same reason
  `frame_grid` is: the rule for what gets quantized is sd.cpp's, and a second copy of it
  in JavaScript would be a second copy free to disagree.
- `POST /convert` — `{source, type}`. `source` must be one of the ids `/convert-models`
  published; that is the traversal guard, and it is a whitelist in the same spirit as
  `workitems::valid_id` — the client chooses from what the server offered, it never names
  a path. Validation happens on the connection thread so a bad type or an existing output
  comes back as a 400 immediately rather than after waiting out whatever render is in
  flight. The conversion itself queues on the worker: no GPU is involved, but it
  saturates the cores and the disk for minutes and must not do that underneath a render.
  Going through the worker is also what gives it `/progress` and `/cancel` for free.
- `GET /merge-models` — `{types, files}` for Models → Merge. `types` is what a result can
  be saved as: `f16` and `bf16`, written by the merge itself, then Convert's quantized
  types, which sd-cli makes from an f16 stage. `files` is every image model on disk with
  its `family` (only one family merges), `dtype`, `unpack` (stored as something the merge
  doesn't read — a q-type, fp8, ComfyUI INT8 — so it is unpacked to f16 first) and
  `refused` (why it can't be merged: a packed 4-bit file).
- `POST /merge` — `{mode, a, b, c, alpha, type, name}`. `mode` is `weighted_sum`
  (`A + α(B − A)`) or `add_difference` (`A + α(B − C)`, which needs `c`); `alpha` is 0–1;
  `a`/`b`/`c` are ids `/merge-models` published; `name` is a file name (letters, digits,
  space, `-_.()+`), written beside A as `.safetensors` (f16/bf16) or `.gguf`. Planned on
  the connection thread like `/convert` — wrong family, taken name or too little free disk
  is a 400 at once — then queued as a `merge` job. Answers
  `{out, bytes, ty, ms, merged, copied, coverage, unpacked}`; `coverage` is the share of
  A's float weights that had a same-named, same-shaped tensor in B (and C), and under
  half is refused. Stop works throughout: it kills an sd-cli step, and the merge checks
  between tensors (`progress.phase` is `merging`, `step`/`steps` in hundreds of MB).
- `POST /bake` — `{model, loras, type, name}`: LoRAs baked into a copy of one model.
  `model` is a `/merge-models` id, `loras` is `[{name, strength}]` as on `/generate`
  (1 to 8 of them, strength non-zero and within ±4, each fitting the model's family),
  `type` and `name` as for `/merge`. Refused at once, as a 400, when the memory sd-cli
  would hold the model in isn't free, naming both figures. Queued as a `bake` job;
  answers `{out, bytes, ty, ms, lora_note}`, where `lora_note` is sd.cpp's own warning
  when a LoRA didn't fully apply, else `null`. Stop kills it; nothing half-written stays.
- `GET /catalog` — the Models tab: `{curl, finished, models_dir, upscaler_dir,
  video_dir, entries, videos, upscalers}`. Each
  entry is a recommended set from `src/catalog.toml` (`id`, `family`, `family_label`,
  `label`, `note`, `bytes`) with its `files`, each carrying `slot`, `slot_label`, `dest`
  (under the models dir), `bytes`, `page` (its Hugging Face repository, where its
  licence is — derived from the URL) and a `state`: `have` (with `name`, the file that fills
  it — any file whose header fits the slot, not only `dest`), `missing`, `queued`,
  `downloading` or `partial` (with `got`, the `.part` file's length), `failed` (with
  `why`), or `wrong` (`dest` exists and is something else, which is never overwritten).
  `finished` counts files landed since start; the page reloads its models when it moves.
  `upscalers` has the same shape, one file each, with `family` `"upscaler"`, `slot_label`
  the architecture (`ESRGAN`, `Compact`, `SPAN`), `dest` under the upscaler dir, and
  `have` only when that file is there and reads as that architecture. `videos` is the video models' sets in the `entries` shape, `dest`
  under the video dir, `slot` a `VideoFamily::slots` key, `"model"` or the A14B's
  `"high_noise"`; a part counts as had only from the video dir, which is where discovery
  assembles a video model from.
- `POST /downloads/start`, `/downloads/cancel`, `/downloads/clear` — `{entry}`, a catalog
  id and nothing else: the page never names a URL or a path. Start queues the entry's
  files that nothing on disk fills yet; cancel drops queued ones and kills running
  curls, **keeping** their `.part` so start resumes them — `{entry, file}` cancels only
  that file (its index in the card, the summary's `file`); clear deletes the `.part`
  files nothing is writing. Three files download at once. Answered on the connection
  thread — downloads have their own lane, not the GPU queue. An unknown id is a 400.
- `GET /installed` — every model file yasdig sees, for the Models tab's *Installed*:
  `{groups: [{id, title}], items: [{id, group, name, label, bytes, modified_ms, what, families}]}`.
  `id` is `<root>/<path>`, root one of `models`, `video`, `loras`, `upscalers`,
  `agents` — the only way the page names a file. `group` is `checkpoints`, `video`,
  `loras`, `encoders`, `vaes`, `upscalers`, `agents` or `other` (what can't be used,
  with why in `what`); `families` are labels of every family it serves. A file both
  the image and video scans find is one item. An agent is one item for its model and
  projector. Items are by group, then by `label` with case ignored. `modified_ms` is the
  file's modification time (0 when unknown).
- `POST /installed/delete {id}` — deletes the item's file(s) and `.part`, never a
  folder; answers `{note}` (anything left to say, e.g. a `models.toml` entry naming
  it). A 400 for an id not in a fresh listing, while any job is queued or running,
  while its download is busy, or a file another program holds (Windows). Its settings
  in `user/model-settings.toml` follow: the deleted model's tables parked, renamed
  survivors' tables moved to their new names, part pins naming it removed.
- `GET /model-notes` — `{id: text}`, every note. `POST /model-notes {id, text}` saves
  one (blank removes it; at most 20 000 characters); `id` must have an Installed id's
  shape. `/models`, `/video-models` and `/loras` carry `note_id`, the model file's
  Installed id (`null` outside every model folder).
- `GET /downloads` — what is queued, running or failed, without a disk scan:
  `{finished, got, bytes, files: [{entry, file, label, state, got, bytes, why?}]}`,
  `state` one of `downloading`, `queued`, `failed`; `got`/`bytes` totals leave failed
  files out. `finished` counts completed files since start, the page's cue to reload
  its model lists. `POST /downloads/dismiss {entry, file}` forgets a failed file (its `.part`
  stays).
- `POST /video` — `model` and `shots` (at least one) are required; everything else
  optional:
  ```json
  { "model": "wan2.2-ti2v-5b", "negative": null,
    "source": "1758104523000-12345-s3",
    "width": 832, "height": 480, "fps": 24,
    "steps": 20, "cfg_scale": 6.0, "high_noise_steps": 8, "high_noise_cfg_scale": 3.5,
    "flow_shift": 3.0, "sampler": "euler", "vae_tiling": true,
    "parts": { "vae": "video/vae/wan2.2_vae.safetensors", "audio_vae": null },
    "shots": [
      { "prompt": "she turns to the door", "seed": -1, "frames": 33 },
      { "prompt": "she walks out", "seed": 1234, "frames": 49 },
      { "prompt": "she comes back in", "seed": -1, "cut": true, "references": ["1758104523000-12345-s3"] }
    ],
    "every": "a red-haired woman, a rainy street" }
  ```
  One sd-cli run per shot, each with its own `seed` (-1 or absent picks one) and
  `frames` (absent is the model's; rounded to the family's grid). Each shot after the
  first is rendered from the previous one's last frame (only on families that chain:
  TI2V-5B, A14B, H3), up to 20 in all — or, with `cut: true`, starts fresh: from a
  `keyframe` (a `work/output/` stem; any family that chains; a cut without one starts from its words),
  or, on MiniMax H3, from its words and up to four `references` (`work/output/` stems;
  `references: true` on `/video-models`). Never both, and references never beside a first
  frame: sd.cpp refuses H3's references beside a keyframe, so shot 1 takes them only with
  no `source`. A shot may also carry up to three `audio` stems (sounds from
  `/upload-audio`), one `--ref-audio` each, where `references` may go and on a model with
  its audio VAE (`sounds: true` on `/video-models`); 15 s in all. Shot 1's starting picture is `source`, never a `keyframe`. Every shot is conditioned on `"{every}. {its own text}"` — never on
  another shot's text — and `every`'s variables roll once, off shot 1's seed. An empty
  shot is refused by its number.
  On MiniMax H3 a shot may also say `cast` (names), `lines` (`[{who, words, language?,
  voiceover?}]`, `who` a name or `narrator`), `sound`, `music`, `subjects` (`[{name,
  look?}]`, who each of `references` shows, in order) and `voices` (whose voice each of
  `audio` is, `""` no one's, in order). With any of them filled the shot is conditioned on
  MiniMax's prompt layout instead, `every` inside it: speech as `<d>[Language] …</d>`
  with a speaker ID per name by first line across the clip (kept on an extend), who
  stays silent, `N/A` for no sound or music, and on a shot with references or sounds
  each `<Subject N>` and `<Audio N>` defined. Recorded on the clip's segments.
  On a narrated-stills model (`narrated: true` on `/video-models`, family `narrated`) a
  shot is a picture and the words a voice reads over it: shot 1's picture is `source`,
  every later shot's its `keyframe` (each required), the shot's text is read as typed
  (`every` and `negative` are not used), `frames` is ignored — a shot lasts as long as its
  speech plus 0.5 s — and `audio` holds at most one stem, the voice to speak in (a shot
  without one reads in `narrator`, the default voice: an output sound's stem, `""` for
  none; on `/videos/extend` too, with `language`, else the clip's). `language` is one of the model's `languages`
  codes (`[[code, name]]`, the voice model's own list, default `en`); one it doesn't read is
  refused when the clip is spoken. One speak run reads every shot; Stop ends it.
  `parts` picks the model's separate files, by name under the models dir as `/video-models`
  lists them; `null` leaves out an optional one (H3's audio VAE, VACE's CLIP-Vision), and
  an absent key keeps the model's own.
  `source` is a `work/output/` stem to use as the first frame; absent or empty runs plain
  text-to-video. `negative` absent inherits the model's (Wan's own published one);
  `negative: ""` means no negative at all. The overrides land on a *clone* of the config
  entry, which is then stored in the clip's sidecar, so a clip is reproducible from its
  own record. Takes **minutes** — poll `/progress`. Response:
  ```json
  { "clip": { "id": "…", "frames": 33, "fps": 24, "width": 832, "height": 480, "audio": false, … },
    "gen_ms": 214000, "note": null }
  ```
  `clip.segments` is one record per shot, `{text, conditioned, seed, start, frames,
  cut?, references?, keyframe?, audio?}` (typed text, what sd-cli was told, its seed, its first frame in the
  clip, how many frames sd-cli made — a continuing shot adds one fewer, its first being
  the seam — and whether it was a cut, with references or from a picture); `clip.prompt`/`clip.seed` are
  shot 1's; `clip.every` the typed
  *Every shot*. `note` says why a long clip has fewer shots than asked for (a Stop, or a
  shot that failed after others), and which LoRA sd.cpp left out (as `timings.lora_note`). Nothing is written to `work/output/` — that is
  `/videos/save`. A model with a soundtrack (MiniMax H3 with its audio VAE) is generated
  into an AVI by sd-cli — the only way it keeps the sound — and split into the frames
  and `audio.wav`, so `clip.audio` is true.
  `clip.width`, `height` and `frames` are measured from the frames on disk rather than
  echoed from the request, because sd.cpp aligns a size up and a frame count down and
  only warns about it.
- `GET /videos` — Current: every clip, newest first, starred ones included with
  `favorite: true`; each carries its full sidecar including the resolved model under
  `video`.
- `GET /favorite-clips` — the starred clips alone (`user/favorite_clips/`).
- `POST /favorite-clips/add`, `/favorite-clips/remove` — `{ "ids": ["…"] }`. Star or
  un-star: each moves the clip's folder between `work/videos/` and
  `user/favorite_clips/`. Its id and every `/videos/{id}/…` URL stay the same.
- `POST /favorite-clips/delete` — `{ "ids": ["…"] }`, from the favourites only.
- `GET /videos/{id}/thumb.png` — the first frame, `THUMB_HEIGHT` tall.
- `GET /videos/{id}/frames/{n}.png` — one frame, numbered from 0. The page fetches all of
  them and plays the sequence on a canvas. A non-numeric `{n}` is `404`, not the
  thumbnail.
- `GET /videos/{id}/audio.wav` — the clip's soundtrack, for one that has one.
- `GET /videos/{id}/clip.avi` — the clip as one video file, as an attachment: sd-cli's
  own AVI for a clip with sound, otherwise its frames encoded on first request and kept
  in the clip's folder.
- `POST /videos/enlarge` — `{ "id": "…", "upscale": 2.0, "sharpness": 0.0, "clarity": 0.0 }`.
  FSR over every frame of the original into a new version inside the clip
  (`{id}/v{n}/`, served at `/videos/{id}/v{n}/frames/{k}.png`). Returns
  `{ "clip": {…}, "version": 1, "ms": 1820 }`. Filters only — it never re-diffuses,
  for the reason under "Video" above. With `"ltx": { "model": "…", "strength": 0.45,
  "steps": 8 }` it is instead LTX's latent ×2 and refine, a shot at a time over all
  its frames at once (any clip, any family; `steps` only for a model without a fixed
  refine schedule); the version records it as `ltx`. Stop kills it. With `"version": n`
  it is written as version `n` (refused when the shot has one): a Video is enlarged a
  shot at a time, every shot into one `n`.
- `GET /videos/{video}/joined.wav` — a Video's generated shots' sound as one track, in
  storyboard order: each shot's sound at exactly its frames, silence under a silent one.
  404 when no shot has sound.
- `GET /videos/{video}/joined.avi`, `/videos/{video}/v{n}/joined.avi` — the Video (or
  its enlarged version `n`) as one AVI, as an attachment, encoded per request. 400,
  naming the shots, when they can't be joined: another size or frame rate, sound at
  another rate, or a version that doesn't cover every shot.
- `POST /videos/extend` — `{ "id": "…", "keep": 2, "shots": [{ "prompt": "…", "seed": -1,
  "frames": 33 }], "every": "…", "negative": "…" }` changes the clip in place: its first
  `keep` shots are kept (at least 1 — changing shot 1 is a new clip), the rest cut, then
  `shots` are drawn after them, in `/video`'s shape, on the model and settings the clip
  recorded. `keep` = the clip's shot count adds shots (*Extend clip*), a smaller one
  redraws from shot `keep + 1` (*Redo from shot k*), and a smaller one with no `shots`
  cuts (the × on the last shot). Every row is checked before a frame is cut. Queued;
  answers like `/video`, `note` saying what a Stop or a failure kept. Enlarged versions
  are removed, since they no longer cover the clip.
- `POST /videos/save` — `{ "id": "…", "version": 0 }`. The version into `work/output/`,
  as `{id}[-v{n}].avi` (or a frames folder with `video_save = "frames"`). Answers
  `{ "saved": "…" }`. With a Video's id, the Video joined as `joined.avi` has it; its
  frames folder is numbered across every shot and carries `audio.wav`.
- `POST /videos/plan` — `/video`'s body, plus an optional `id`: the clip saved as it
  stands without generating — a record with no frames, `"rendered": false`, listed by
  `/videos` like any clip. With `id`, saved over that plan (refused over a generated
  clip). Nothing is rolled or checked against the files; that waits for Generate.
  Answers `{ "clip": {…} }`. `/video` with the plan's `id` renders into it, keeping the
  id; a render that fails leaves the plan as it was.
- `POST /videos/draft` — `{ "id": "…", "draft": {…} }` keeps a clip's unsent edits
  beside it (`draft.json`, the page's own shape; `null` drops them). `/videos` carries
  each clip's `draft`.
- `POST /videos/delete` — `{ "ids": ["…"] }`. Removes each clip's whole directory from
  `work/videos/`; a starred clip is out of its reach.

### The cast

Saved characters, places and props (`user/cast/{id}/`, `src/cast.rs`). Every route but
`/cast/draw` reads or writes files and answers at once; a draw queues (kind `cast`) and
answers when its try is drawn.

- `GET /cast` — `[{id, name, kind, look, image_model, seed?, draft, tries:
  [{n, seed, sheet, model, prompt}], rev, picture, sheet, voice}]`, saved entries by
  name, then drafts. `kind` is `character`, `place` or `thing` (shown as *Prop*);
  `picture`/`sheet`/`voice` say which files it has; `rev` moves on every write.
- `GET /cast/{id}` — one entry, the same shape.
- `GET /cast/{id}/picture.png`, `sheet.png`, `thumb.png`, `voice.wav`, and
  `/cast/{id}/tries/{n}.png` (`{n}-sheet.png` beside a try drawn with a turnaround).
- `POST /cast/new` — `{name, kind, look, image_model}`: a draft, its folder
  made, so the tries of a new entry have somewhere to go.
- `POST /cast/draw` — `{id, name, kind, look, image_model, turnaround}`: one
  try into the entry's `tries/`, drawn from the look sent (the entry's own fields
  change only on save). `turnaround` on a character with a model
  that takes references draws a 2:1 sheet first and the picture from it. Answers the
  entry.
- `POST /cast/save` — `{id?, name, kind, look, image_model, picture?, voice?}`.
  `picture`: `{"try": n}`, `{"output": "stem"}`, or `{"outputs": {"picture": "stem",
  "sheet": "stem"}}` (a picture with its turnaround — a film member's); outputs are
  copied in; absent keeps the one there. `voice`: `{"output": "stem"}` (a `.wav` output) or `"remove"`. Empties
  `tries/` and clears `draft`. No `id` saves a new entry. Refused with a 400 when the
  name is empty, another saved entry has it (case aside), or it would have no picture.
- `POST /cast/discard` — `{id}`: a draft is deleted, a saved entry loses its tries.
- `POST /cast/delete` — `{ids: ["…"]}`: each entry's folder.
- `POST /cast/output` — `{id, which}` (`picture`, `sheet` or `voice`) → `{stem}`: an
  output copy of a saved entry's file, for what can only name an output (a film
  member, a shot's references and sounds). Made once and reused while it is in either
  gallery; deleted from Outputs, it is copied again under a new stem. 404 when the entry
  has no such file.

### Stories

The Story tab's (`user/stories/{id}/`, `src/tale/`). Every route answers at once; the
work is queued (kind `story`), a step at a time. A POST answers the whole story unless
noted, and 400 with the reason when it can't be done. While a story's job is on the
queue, what it works from (text, voice, who is in the cast, cuts) can't be changed.

- `GET /stories` — `[{id, title, created_ms, beats, drawn, cover}]`, newest first.
- `GET /stories/options` — `{voices: [{name, label, languages}], agent}`.
- `GET /stories/{id}` — the story: its settings, `cast`, `beats` (each with `start`
  seconds, `text`, `prompt`, `cast`, `pics`, `shown`, `marked`), `total` seconds, `stale`
  (the text or voice changed since it was read), `run` while it is worked on, `note` (why
  the last run ended early), `draft_ms` and `hires_ms` (the middle time of a picture;
  Hi-res by the settings in `hires`).
- `GET /stories/{id}/narration.wav`, `/stories/{id}/pics/{beat}-{n}.jpg` and `-t.jpg`
  (thumbnail).
- `POST /stories/new`, `/stories/save` — any of `title, text, style, model, loras, aspect,
  pace (`paragraph` or `quick`),
  voice_model, language` (`save` with `id`).
- `POST /stories/voice` — `{id, stem?, label?}`: a sound in Outputs to read in; none is
  the model's own voice.
- `POST /stories/run` — `{id, what, beats?, name?}`. `what`: `cast`, `member` (one more
  try of `name`), `beats` (read, cut, describe, three test pictures), `draw`, `hires` or
  `enlarge`; no `beats` is every picture it fits. `hires` takes
  `hires: {model, scale, steps, strength, cfg}` (null or an empty model is the model's
  own), kept in the story. All but `cast` and `beats` are added to a run under way.
- `POST /stories/unqueue` — `{id, what, beat?, name?}`: takes a waiting picture off the
  run's `todo`.
- `POST /stories/member` — `{id, name, rename?, look?, kind?, pick?, cast_id?, remove?}`;
  an empty `name` adds one.
- `POST /stories/member-settle` — `{id, name, keep_new}`: a saved member redrawn by
  `member` takes the try shown as its cast picture, or drops its tries.
- `POST /stories/approve-cast` — `{id}`: saves the drafts to the cast and queues `beats`.
- `POST /stories/beat` — `{id, beat, prompt?, cast?, shown?, marked?}`.
- `POST /stories/join`, `split`, `reread` — `{id, beat}`: join to the one before, cut in
  two, read its sentences again.
- `POST /stories/rewrite` — `{id, beats?}`: those descriptions (or all) written again.
- `POST /stories/output` — `{id, beat}` → `{stem}`: the picture, copied to Outputs.
- `POST /stories/delete` — `{id}` → `{deleted}`. Unsaved cast drafts go with it.

### The agent

The Assistant panels' chats (`work/chats/{id}/`, starred ones in `user/favorite_chats/`),
each the Image or the Video tab's (`context`). Every
route but `/agent/send` (and a `/chats/film` edit that leaves a picture to draw) reads or
writes files and answers at once; that one queues a *leg* on the job queue (kind `agent`) and answers `{ "job": id }` — the reply arrives in
the chat, whose `rev` moves on every write.

- `GET /agents` — `{ models: [{name, label, arch, vision, bytes, fits, n_ctx, note}],
  driver, vram, dir, default, knobs: [{key, label, help}], actions: [{key, label, help}],
  max_batch, max_rounds }`: the agent models in the agents dir, paired by folder, whether
  this build has the driver, the agent a new chat starts with, and the table Settings →
  Agent draws its whitelist from (`[agent]` in `user/settings.toml`).
- `GET /chats` / `GET /favorite-chats` — `[{id, title, updated_ms, created_ms, favorite,
  state, thumb, context}]`, newest change first; Current lists starred ones too.
  `context` is `"image"` or `"video"`: the tab whose panel holds it (a chat from before
  the panels is the Image tab's, or the Video tab's when it has a film).
- `GET /chats-text` — `[{id, text}]` for every chat on either shelf: the title, what
  the person typed and the agent's replies and prompts, capped at 8,000 bytes. What the
  Chats dialog searches; a route of its own so `/chats`, which the panels re-read
  often, stays small.
- `POST /chats/new` — `{ template, agent?, video?, context?, settings? }`: a chat on that
  model. `context` (default `image`) is the panel; an Image chat's `settings` are the
  Image tab's controls as a `/generate` body, which its rounds draw with — without them,
  its model's saved defaults (and its catalog Turbo LoRA when installed). A Video chat
  makes films, and only a Video chat does; its `settings` are the Generation panel (a
  `/video` body without its shots), which its film's Video is made with. `agent` absent
  is Settings' default; `video` is the Video tab's model, which a storyboard is written
  for. Answers `{ chat, toolkit }`.
- `POST /chats/settings` — `{ id, settings }`: an Image chat's settings replaced by the
  Image tab's controls as they are now (a `/generate` body), allowed while the agent
  works — the next round or turn draws with them. The same settings (numbers alike
  whatever their spelling) are no write. `409` on a Video chat.
- `GET /chats/{id}` — `{ chat, toolkit, favorite }`: the chat as stored, and the knob table
  resolved for it under Settings → Agent — each knob's `allowed`, limits, `locked` reason
  and value, the passes, the models it could pick, `locks`, the film's `video` model
  `{name, family, label, chains, about, references, sounds, width, height, frames, fps}`
  (from the model's `features`, as `/video-models` serves them), `film_off`, why no film
  can be made in it (`null` when one can), `film_pick`, the installed models that can
  when only the tab's model is in the way (a "film" then waits on `chat.session.pick`),
  and `videos`, every installed video model in that shape. A Video chat's `chat.film` names its own Video
  (`film.video`), which every story turn, Enhance and board picture writes — plans for
  shots not generated, drafts for generated ones — and which is read back before every
  turn and `/chats/film` edit; its `shots` are parts, each with its `shot` id and
  `theirs` when the person wrote or changed it. A story reply's scenes carry `id`, a
  shot is `{id, keep, parts}`, and a part is its words or `{"keep": true}`.
- `POST /chats/cast` — `{ id, cast, name, kind, look }`: the person's edits in the cast
  editor bound to the chat, onto the member it is making (`chat.cast`, whose `id` must be
  `cast`); what the agent changes on its next turn. A chat's `cast` is `{id, name, kind,
  look}` and `cast_rev` moves when the agent writes it; a try it draws is a message
  `{role: "cast", n, ms, id, name, try_n, image}`.
- `POST /chats/board` — `{ id, video?, settings?, video_id? }`: `video` is the Video tab's model, which decides
  whether a shot starts from a first frame or follows the cast's pictures; the film's
  Video is written again for it. `settings` (the Generation panel) and `video_id` (the
  Video open on the tab) as on `/agent/send`. Answers the chat, with `warning` when that write
  failed. `409` while the agent is working on the chat.
- `GET /chats/{id}/live` — the reply being written while a turn runs: `{ seq, text,
  phase, step, steps }`, or `{ seq: null }`.
- `GET /chats/{id}/thumb.png`, `GET /chats/{id}/img/{name}.png` — the chat's own copies
  of its pictures; names are `[a-z0-9-]+.png`.
- `POST /chats/agent` — `{ id, agent }`; `POST /chats/rename` — `{ id, title }`.
- `POST /agent/send` — `{ chat, text, images: [{kind: "item"|"output", id}], video?,
  settings?, video_id? }`: a chat turn — an Image chat's `settings` written in first, as
  `/chats/settings` does, a Video chat's kept as its Generation panel, and `video` as its
  model, **only when `video_id` (the Video open on the tab) is the film's** or it has none
  yet; from another Video the kept panel is cleared and the film's Video's own records
  stand. A Video chat with no film takes the saved Video `video_id` names as its film,
  every shot read back as the person's — whose reply may talk, draw, describe an attached picture as a prompt, propose a
  session or a comparison (`chat.session.proposal`, which waits for `/agent/session`), or write a film's storyboard (a story
  turn follows in the same job; its pictures wait for `/chats/film {draw: true}`). `video` is the Video tab's model now. At most four pictures, copied into the
  chat. `409` while the agent is working on the chat.
- `POST /chats/film` — `{ id, every?, member?, name?, look?, picture?, shot?, shot_id?, text?,
  cast?, cut?, lines?, sound?, music?, voice?, redraw_keyframe?, no_keyframe?, draw?, image_model?, from_cast?,
  settings?, video_id? }`: an edit of the storyboard (`settings`/`video_id` as on `/agent/send`) — `from_cast`, a saved
  cast entry's id, adds it as a member (its look, and its picture, sheet and voice as
  the person's, never drawn again; refused when the film has its name or six members);
  the look every shot shares, cast member `member`'s name, look or picture (`{kind: "output", id}`, or `null`
  to have it drawn again), part `shot`'s words, cast (names) or cut — `shot_id`, a Video shot's id, names its part 1 instead. A reworded shot's
  keyframe is dropped, as is one sent with `redraw_keyframe: true` (a row's *Draw
  again*); `no_keyframe: true` starts shot `shot` from its words with none drawn
  (`false` draws one again); on H3, `lines` (`[{who, words, language?, voiceover?}]`, `who` a
  cast name or `narrator`), `sound` and `music` are what shot `shot` says, sounds like and
  is scored with (empty sound is silence, empty music none), and `voice` cast member
  `member`'s voice (a sound output's stem, or `null` for none) — sent with each shot they
  speak in that starts fresh from the cast's pictures, as H3's voice-timbre reference;
  `image_model` is the installed model the pictures still missing are
  drawn with (one that takes references gives characters a turnaround sheet). `draw: true` queues
  a leg that draws what the cast is missing — with `frames: true` (*Draw the first
  frames*) then the first frames missing or drawn with a cast picture since changed;
  `frames: false` is *Draw the cast*, absent the cast while it lacks one, else the
  frames. Both are optional. `409` while the agent is working on the chat. The shots
  themselves are edited through `/chats/board`.
- `POST /enhance` — `{ kind?: "video", model, text, every?, first?, scene?, before?, cut?, picture?,
  seconds?, cast?, looks?: [[name, look]], lines?, sound?, music?, agent? }`: the words
  rewritten in full for `model` (an image registry name, or with `kind: "video"` a
  video model) by the agent's model (`agent`, else Settings' default), with the
  family's `enhance-*` guide. `every` is the clip's look; `first` is shot 1, `scene` the
  last cut before this shot, `before` the shot before it (the one it goes on from, or on
  a `cut` cuts from), `then_continues` that the next shot goes on from this one (so it
  ends with its people in view, if it has any), `next` the next shot of the scene, which a
  shot's last part leads into — what a later shot keeps to, shed in that order when the agent's
  context is short; `picture` the output stem it starts from (shown to a model with
  vision), `cast` who is in it (looks from `looks`, else the saved cast). Queued as a
  button press (kind `enhance`; Stop kills it); answers `{prompt, sound?}` — `sound` an
  H3 shot's sound line, only when it sent none. `400` on empty text or a model not
  installed.
- `POST /agent/undo` — `{ chat, change }`: put an applied change's settings back, if they
  still hold what it set (else `409`). Recorded as a change of yours.
- `POST /agent/session` — `{ chat, start, draw_one?, show?, rounds?, count? }`: answer the
  proposed session. `start: true` begins it (a plan turn first) and answers `{job}`;
  with `rounds`/`count` it runs at those sizes (clamped; one given, the other is the
  default) rather than the plan's; with `draw_one` the proposal's `prompt` is set and
  drawn once instead (`409` when it has none); with `show` a comparison is drawn one
  picture per value on the same seed, nothing judged, the setting put back after (`409`
  on an improvement). `false` drops it with a note and
  answers the chat. `409` with no proposal, or while the agent is working on the chat.
  A new `/agent/send` drops an unanswered one.
- `POST /agent/film-model` — `{ chat, video }`: a button on the film-model card
  (`chat.session.pick`, set when a "film" was asked for and the Video tab's model can't
  make one): `video` becomes the chat's model and the story turn runs on it; answers
  `{job}`. `400` when the model isn't installed whole, `409` when it isn't on the card,
  there is no card, or the agent is working on the chat. A new `/agent/send` drops it.
- `POST /agent/again` — `{ chat, count? }`: draw the chat's settings again on new seeds,
  `count` pictures (1), with no agent turn; answers `{job}`. `409` with no round yet, a
  blank prompt, or while the agent is working on the chat.
- `POST /agent/rethink` — `{ chat }`: *Just do it* on a rework card — its prompt set as the
  agent's change (undoable) and drawn once on new seeds, with no agent turn; answers `{job}`.
  `409` with no card waiting or while the agent is working. A new `/agent/send` drops it.
- `POST /agent/stop` — `{ chat }`: end the chat's leg, killing a reply or a render in flight.
- `POST /chats/delete` / `POST /favorite-chats/delete` — `{ ids }`, one shelf each.
  `/favorite-chats/add` and `/favorite-chats/remove` move chats between the two. A chat
  the agent is working on is refused (`409`).

The archive listing, the thumbnail and the delete never touch the GPU, so they answer
immediately even while a render is in flight. `/progress` and `/cancel` do the same for
a sharper reason: they are *about* the render in flight, so answering them through the
job queue would mean progress that arrives only once the render has finished, and a Stop
that becomes possible only when there is nothing left to stop. The whole video family
splits the same way: `/video`, `/videos/extend` and `/videos/enlarge` are GPU work and queue, and
everything else about a clip is filesystem-only and doesn't — which matters most here,
since a clip holds the worker for minutes and the frame player is fetching 33 PNGs.

Errors are `{"error": "…"}`. Anything addressed by `image_id` fails with `400` — the id
has expired (only the newest image per place it is shown stays warm, in
`work/current/`, which is cleared on restart), or that pass isn't available for the
image; either way it's client-side staleness, and the image is left intact to retry.
Since every generation is archived, an expired id is recovered by reopening the work
item rather than by regenerating — the page does that by itself for an image with no
escalation in it. Malformed JSON is `400`, and `503` means the GPU worker is gone.
`POST /adjust` answers `409` when a pass on the same image finished while the re-filter
ran: the image is still there, just newer, and the page drops the stale answer.

Every route refuses with `403` a request from another website: a non-GET whose `Origin`
is present and isn't `http://` plus its own `Host`, or any request whose `Host` isn't a
loopback name or `startup.toml`'s host (not checked when bound to `0.0.0.0`). Clients
that send no `Origin` — curl, scripts — are unaffected. A request line or header line
over 8 KB, more than 100 headers, or a request not fully sent within 30 seconds is
dropped; a body over its route's limit answers `413`.

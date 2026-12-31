# Changelog

What changed in each release of yasdig. Each release's executables are on the
[Releases page](https://github.com/Bastardly/yasdig/releases).

## 0.18.1 — 2026-12-31

### Security

- **A stronger sandbox on Linux.** sd-cli and the Assistant's model run in a sandbox, so
  a booby-trapped model file can't harm the rest of your computer. Two gaps could have
  let one out; both are closed, and updating is recommended. The sandboxed programs can
  no longer create symlinks, and can open only the graphics card's devices and a few
  basic ones for writing. Model folders you linked yourself still work.
- They also can't type into the terminal Yasdig was started from, send messages to
  local services, or change a file's permissions or owner.
- **If the sandbox's file rules can't be set up** on a Linux that supports them, the run
  stops and says why, instead of going on without them.
- **On Windows**, Yasdig now warns at startup when it couldn't check that the sandbox's
  network block works.

## 0.18.0 — 2026-12-30

### Added

- **A Story tab**: paste a story and get a narrated video of it. A voice reads it word
  for word, and the pictures fade from one to the next with every paragraph,
  or every 3–4 seconds. It finds the characters and places,
  draws them for you to approve, describes every picture, and shows three before the long
  draw. Drafts are small and quick; mark the good ones for Hi-res (with its own settings) or Enlarge, and download
  an MP4 or WebM at any stage.

## 0.17.1 — 2026-12-22

### Fixed

- **Save waits for your last edit.** You can move a slider or paint a stroke
  and click Save straight away. If an edit fails, Yasdig stops the save
  and shows the error.
- **Outputs warns before you leave unsaved changes**, including a second
  stroke at the same strength, a different crop at the same point in History,
  or changes made while a save was finishing.
- **Switching back to Image** brings back the adjusted picture and its sliders
  together.
- **Two saves at once** now keep separate files, each with its own settings.
- **Moving pictures to or from Favorites** can be retried after an interruption.
  Yasdig copies missing files, including edit history, before removing the
  original. If the copies disagree, it keeps both and tells you which move failed.
- **Unreadable edit history stays intact.** Yasdig opens the original with a
  warning and pauses automatic saving for that work item. Use **Save to output**
  to keep any new changes before moving on.

## 0.17.0 — 2026-12-15

### Added

- **Search, filter and sort above your pictures**: the work items' Current and
  Favorites, and the Outputs tab, have a search row. It matches the prompt, the model
  and the seed. You can filter by model, by who made it (you or the Assistant), and on
  Outputs by pictures, clips or sounds. Sort by date, model, size or shape. While a
  search is on, **Delete all** becomes **Delete N shown** and deletes only what you can
  see. On Outputs, ← / → step through only what is shown. The sort you pick is
  remembered; the search and filters start empty on each visit.
- **The Video tab's Current and Favorites** have the same row: search by title, a
  shot's words or the model, filter by model or by whether anything is generated yet,
  sort by date or title.
- **The Cast tab** has a search row too, by name, look or how they speak. It sorts by
  name by default, or by newest or oldest.
- **Chats…** in the Assistant panel lists every chat on that tab with its newest
  picture. Find one by anything said in it, and delete many at once: *Click to delete*,
  **Delete all unstarred**, or **Delete N shown** under a search. Starred chats are
  kept.
- **The Models tab**: each Installed panel has a search row (name, what it is, family)
  and sorts by name, size or newest. **Find a model** above the rail narrows the
  families to download, and **Fits this GPU** keeps only those that fit your card.

### Changed

- **The LoRA picker lists only the LoRAs that fit the model.** The rest are hidden
  rather than greyed out, and a last line counts them and points to Models ›
  Installed. The list is sorted by name.
- **Model lists sort by the name you see**, ignoring case. Installed used to sort by
  the file's path under the models folder, which looked random.

## 0.16.0 — 2026-12-10

### Added

- **Ideogram 4.6** (a new image family): a 9B model that edits from reference
  pictures, follows long compositions and letters well, in 12 steps. It takes
  References and the viewer's **Edit**, and shares Qwen-Image 2.1's text encoder and
  the Flux.2 VAE. The Models tab has two cards: Q8_0 for a 24 GB card and Q4_K_M for
  a 16 GB one. Ideogram 4 is recognised and named, but not run.
- **Layout boxes for Ideogram 4.6**: the Layout stage MOSS-Image has now works with
  Ideogram 4.6 too, written in Ideogram's own JSON schema. A cast character's description
  goes into the box that names it (or the one character box), rather than over the
  whole scene.

### Changed

- **Picking another model keeps the image size** you set, rather than resetting it
  to the model's own.
- **The Models tab shows progress** for Convert, Merge and Bake (and any other job)
  in a status card, as the Image and Video tabs do.
- **stable-diffusion.cpp updated** (to `50caf6d`, past its move to DGL workflows),
  the groundwork for Ideogram 4.6. Enlarging an LTX clip and the reference image size
  cap keep working through yasdig's own patches.
- **Wan 2.2's high-noise expert now uses the same CFG and sampler as the rest of the
  run**: stable-diffusion.cpp no longer takes separate ones.

## 0.15.0 — 2026-12-03

### Added

- **Out of GPU memory names what else is on the card** (Linux): programs of yours
  holding over 0.5 GB of it, such as another app's language model, with how much each
  holds. Closing them is often the whole fix.
- **Bake in LoRAs** (Models → Merge, a third method): write a copy of a model with
  LoRAs merged into its weights, so a LoRA you always use (a house style, a turbo
  LoRA) no longer has to be picked, and costs nothing when the model loads or at
  each step. It reads the model a piece at a time, as Stream from SSD does, so it
  peaks at a few GB whatever the model's size (Krea 2: 5.9 GB). The result can be
  saved as any type Merge offers.
- **ComfyUI INT8 models convert, merge and bake.** Files like Comfy-Org's
  `*_int8_convrot` releases used to be refused. yasdig now unpacks them itself: it
  undoes the rotation they are stored with, which brings back the original weights
  up to the INT8 rounding. So Convert makes a GGUF from them (q8_0 keeps what INT8
  kept, at about the same size), and Merge and Bake in LoRAs take them. Packed 4-bit
  files (W4A8) still can't be.

### Fixed

- **A converted, merged or baked model shows in the Image tab's list at once.** It
  used to wait for a page reload.
- **Merge lists a model it can't use**, greyed out with the reason (a packed 4-bit
  file), instead of leaving it out of the list.
- **A LoRA that only partly applied said so again.** Since 0.13.0 the note that
  sd.cpp applied only some of a LoRA's tensors, or skipped some, didn't reach the
  page, because sd.cpp's log lines had changed shape.

## 0.14.0 — 2026-12-02

### Added

- **Merge** (Models → Merge, under Convert): make a new model out of two you have, as
  A1111 and Forge's checkpoint merger does. *Weighted sum* blends A and B; *Add
  difference* adds what B learned on top of its base model C to A. The help under the
  form says what each slider position means and why the order of A and B matters. Works
  on image models, two of one family at a time; quantized files (q8_0, q4_K,
  fp8) are unpacked to f16 first, with a note on what that costs, and the result can
  be saved as f16, bf16 or any of Convert's GGUF types. Two SDXL checkpoints merge in
  about 20 seconds.

### Changed

- VirusTotal's results are no longer shown on yasdig.com's download dialog, in the
  release notes or as a README badge. Every release is still scanned, but a single
  engine's machine-learning guess read as "a trojan" to anyone who didn't know how
  those guesses work. The SHA-256 and GitHub's build attestation are still there for
  checking a download, on the dialog and in each release's notes.

## 0.13.1 — 2026-11-25

v0.13.0 again, with its files: that release's build finished, but nothing was
attached to it. Nothing in the program changed.

## 0.13.0 — 2026-11-25

### Added

- **MiniMax H3 Image.** MiniMax's image model, distilled to 6 steps, with two cards on
  the Models tab: INT8 (21 GB on the card) and W4A8 (13 GB). It takes reference
  images and can **Edit**; name references `<Picture 1>`, `<Picture 2>` in the
  prompt. Its text encoder is MiniMax H3 video's, so if you have that card, only
  the transformer and VAE are downloaded. It streams from the SSD by default.

### Changed

- **stable-diffusion.cpp updated** to `9e7eed7` (2026-11-22), which brings H3 Image.

### Fixed

- **The out-of-memory box names the stage it failed in** when the text encoder runs
  out (it said "while loading the model"), and no longer suggests System RAM for a
  model too big for the card's window onto RAM.

## 0.12.0 — 2026-11-23

### Added

- **Steer a running session.** While the Assistant improves a picture, you can type
  into the chat: "a sword, not an axe". It takes your point as a check from the next
  round on, drops any check your words overturn, restates the goal, and draws again.
- **Ideas before a rework.** Ask for something wholesale ("reimagine it", "far more
  dramatic") and the Assistant answers with a few key ideas and the prompt they make.
  **Just do it** draws it (undoable), or say what you'd change. A change to one thing
  is still simply drawn, keeping the rest of your prompt.
- **See the answer.** A question a picture answers ("what does CFG do?") gets an
  answer and a comparison card. Its new **Just show me** draws one picture per value
  on the same seed, side by side, with nothing judged, and puts the setting back
  after. It's on every comparison card.

### Changed

- **A cast member's look is written once.** When yasdig adds a picked member's look
  to the prompt itself (on the Image tab, on MiniMax H3's subjects, and now on LTX 2.5,
  where a part's cast looks lead its prompt), Enhance and the Assistant name them
  instead of describing them again, and keep anything you changed about them.
- **The Assistant stays on your model for CFG.** It no longer treats a model whose
  usual CFG is 1 (Flux, Krea 2, Klein) as unable to take CFG, so it doesn't switch
  you to another model to show it. CFG comparisons stay close to the model's own
  value, in steps that show: 1 on SD and SDXL, 0.3 on the newer models.

### Fixed

- **Enhance on a shot's later parts** goes on from the part before, instead of
  starting the shot over from its opening.

## 0.11.3 — 2026-11-14

0.11.1's and 0.11.2's releases failed to build, so neither shipped downloads; 0.11.3
is 0.11.1 plus this fix.

### Fixed

- On Windows, the Assistant's built-in notes no longer take more of its budget than
  on Linux (Windows line endings were counted), and a note you write in Notepad
  reads the same as one written anywhere else.

## 0.11.1 — 2026-11-14

### Added

- **How a character speaks.** A cast character has a **How they speak** box ("a man of
  sixty, low and dry"), and a film's speaking characters get one from the Assistant.
  Enhance writes it in beside their look in every part, so the same person sounds
  alike from shot to shot on LTX. On MiniMax H3, a character with a voice recording
  is voiced from the recording instead.
- **Who is in it on LTX and Wan.** A shot's first part can now name cast members on
  any video model, not only H3: type a name or *Add cast…*, and Enhance writes in
  their look and voice.

### Changed

- **The Help tab is now yasdig.com's guide.** The tab row's **Guide ↗** opens
  [yasdig.com/guide](https://yasdig.com/guide/) in a new tab — the same pages, plus
  Video, kept in one place. Tooltips that pointed to Help point there, and the footer's
  *Licences* opens the licence notices directly.

### Fixed

- A shot's prompt no longer gets a double full stop where the scene description
  already ends a sentence.

## 0.11.0 — 2026-11-14

### Added

- **Video 2.0: a storyboard.** A video is now scenes, a scene is shots, and a shot is
  parts. A **scene** is one place and time, with a description and negative every shot
  in it shares. A **shot** is one camera run, with a cut between two shots. A **part**
  is one run of the model, going on from the last frame of the part before. The
  **Storyboard** panel shows them all, each shot marked generated, changed, outdated or
  not generated, and opens the Shot, Scene and Generation panels. **Generate video**,
  **Generate scene** and **Generate shot** draw only what isn't done.
- **The stage plays the whole video**, shot after shot, each with its own sound, with
  a strip of shots under the scrubber. The video dialog's Download, *Save to output*
  and Enlarge work on the whole video: one file, every shot joined, its sound in step.
  Enlarge makes one version across the shots, and offers to finish the shots a version
  doesn't cover.
- **Flow shift for this shot**, under its parts: one shot can override the video's
  flow shift.
- **The Assistant works on a video you made yourself**: open it and start a new chat
  beside it, and the chat takes that video as its film.
- **Enhance sees the storyboard**: a part is written to match the scene's first part,
  its shot's first part and the part before it, and a shot's last part leads into the
  next shot. On H3 it fills an empty *Spoken* with the lines your words ask for.
- **A prompt length count on each LTX part**, out of 3200 characters. Past about 1024
  tokens LTX ignores the prompt altogether.
- **yasdig.com has a Video guide**, at `/guide/video/`. The Help tab links to the
  site's guide.
- `agent-check` has fifteen cases: films keep to the length asked, and the agent
  changes the shot you name, fills a shot you added and leaves your part alone.

### Changed

- **The Assistant's films are written straight into a video** of their own on the
  storyboard, with no board to send across. If the video's model can't make a film,
  the chat asks which installed model to use, its recommendation marked, and writes
  nothing until you pick; it no longer swaps models behind your back.
- **Clips from earlier versions are converted** the first time this version starts:
  each becomes a video, split into shots at its cut marks.
- **The model, size, frame rate and Hi-res belong to the whole video**, so its shots
  join. There is no Unlock button. Once a shot is generated, changing one of them asks
  first, saying the shots already made would need generating again; Cancel puts the
  value back. A generated scene's description and negative ask the same way.
- **A narrated shot is one picture**, part 1's, with every part read over it; a
  new picture is a new shot.
- **The agent keeps what you change in its film.** It sees the storyboard as you left
  it on every turn, and names shots the way the storyboard numbers them. A part you
  wrote stays yours unless you ask: a shot of yours it leaves out is kept, and the chat
  names any part of yours a rewrite dropped. A film's settings are its own video's,
  whichever video is open when you send.

### Fixed

- **Opening a film's chat could switch a hand-made video's model.**
- **Enhance put two strangers into an empty street.** It now adds no one your words
  don't put there.
- **The agent could set the Image tab's prompt to the word "null".**
- **A narrated line without a full stop** began with a held vowel.

### Known issue

- **LTX-2.5 distilled sometimes ignores the prompt** on some pairs of seed and length,
  and draws something unrelated, such as a kitchen. This is a fault in
  stable-diffusion.cpp
  ([#2220](https://github.com/leejet/stable-diffusion.cpp/issues/2220)). Give the shot
  a new seed, or change its length by one step, and generate it again.

## 0.10.3 — 2026-11-12

### Added

- **Copy details** in the out-of-memory box: the whole error log onto the clipboard in
  one press, for a bug report.
- **Video models in Settings → Per model**, in the same list as the image models, each
  with its own settings and their defaults: size, frames, steps, CFG, sampler, memory,
  the negative prompt and the model's parts — high-noise ones on Wan A14B, Hi-res on
  LTX, language and voice on narrated stills. Saving there is the Video tab's
  *Save as defaults*.
- **yasdig.com** has a page per feature, the app's Help as a guide, and the app's rail
  (a menu on phones).

### Changed

- **The Assistant's chat reads as a chat**: your messages in a blue bubble on the right,
  the agent's in a green one on the left, and its Notes easier to read.

### Fixed

- **A picture made with a VAE or text encoder you have since deleted** can be refined,
  hi-res'd, redrawn and edited again — by you or the Assistant — without regenerating
  it: it uses the file that fits the model now. Reopened, its select shows that file;
  one left on a missing file, because nothing installed fits, has a red border.
- **Enhance no longer adds prompt variables.** It keeps the ones your words use and
  writes no others — a made-up `{name}` used to fail the next Generate, and a real one
  you didn't ask for rolled a different word into every picture.
- **The Shots panel's sideways scrollbar** stays in view when a shot is taller than the
  panel; the strip scrolls both ways, and its + stays at the top right.
- Per model's video models were squeezed into a strip at the bottom of the panel with a
  scrollbar of their own, and could only be cleared there.

## 0.10.2 — 2026-11-11

### Added

- **The Assistant knows your prompt variables.** It is told their names and words,
  keeps a `{name}` when it rewrites a prompt, and a session's judge is told which word
  each picture rolled. A name it makes up loses its braces instead of failing the round.
- **A proposed session shows the prompt it would start with**, and **Draw one** draws
  that prompt once without the session. *Rounds* and *Pictures per round* can be set
  on the card.
- **Again**, under the newest round of a chat: the same settings on new seeds, with no
  agent turn.
- `agent-check` has nine cases: a variable kept in a rewritten prompt, and a cast member.

### Changed

- **A chat reads shorter**: a change the agent made is one line that opens, as are a
  session's checks; a turn's token counts are under its Notes.

### Fixed

- The Assistant said "I drew…" about a cast member before the picture existed.

## 0.10.1 — 2026-11-10

### Fixed

- v0.10.0 did not build for Windows, so it was never published; this is that release.
  Everything listed under 0.10.0 below is new here.

## 0.10.0 — 2026-11-10

### Added

- **Narrated stills**, a kind of clip on the Video tab: one row per picture (an output,
  a cast member's or an upload) with the words a voice reads over it, in the voice of a
  2–15 s recording you pick as the clip's default voice — a sound in Outputs or a cast
  member's voice — and any row can have a voice of its own. Each picture stays up as long as its words take. English, or 23 languages. Redo a
  row with a new seed for another reading; Extend, Download and Save to output as with
  any clip.
- **Voice models** on the Models tab, run by llama.cpp like the Assistant's models:
  Chatterbox Turbo (English, the most natural reader), Chatterbox Multilingual (23
  languages) and Qwen3-TTS 1.7B (ten languages, flatter). About 2–3 GB on the card.
- `yasdig agent-check [agent]`: seven fixed requests put to an Assistant model through
  its real instructions, scored — which of drawing, counting, comparing, writing checks
  and judging a picture that model gets right.

### Changed

- The Assistant's llama.cpp is now a later commit (past v0.9.0), for Chatterbox.
- **Linux: the programs that load models can no longer write outside yasdig's folders**
  (Landlock, kernel 5.13+), beside having no network. Their GPU shader cache moves to
  `work/gpu-cache/`, so the first run after this compiles its shaders again. They can't
  connect to local services either (the desktop's D-Bus could be asked to start a
  program outside the sandbox); if a graphics driver needs that and the card isn't
  found, the run stops and says so instead of falling back to the CPU, and *Block local
  connections* under Settings → General → Advanced lifts that one rule.
- **Opened to the network** (`host = "0.0.0.0"`), the page now answers only to an IP
  address, a one-word name, a `.local` name, or a name listed in `names` under
  `[server]` in `startup.toml` — a website could otherwise point a name of its own at
  it. If you reach yasdig as `something.lan`, add that name.
- The page is served with a content security policy: only yasdig's own scripts run on
  it, whatever text a model file, a PNG or the Assistant puts on screen.
- An Assistant reply that was cut off for length is tried once more with room for the
  longest reply its format allows, instead of failing the turn; Enhance tries again too.
- The Assistant is shown what it did in its earlier turns (drew, proposed a comparison),
  not only what it said.

### Fixed

- Asked about "this prompt" in a new chat ("which CFG works best for this prompt?"), the
  Assistant could ask for the prompt instead of using the one already set.
- The page's files were sent with one malformed header line (a bare line feed).
- A clip past 1000 frames played and saved its frames out of order (frame 1000 sorted
  before 101).

## 0.9.0 — 2026-11-08

### Changed

- **Get models is now Models**, and its introduction is two sentences.
- **Convert is in the Models tab**, under Tools in the rail: the file, the weight
  type and the button. The Convert tab is gone.
- **Three files download at once**, so a card's small files no longer wait behind its
  big one. Cancel can stop a single file.

### Added

- **A Downloads button in the top bar**, beside Jobs, on every tab: how far along the
  downloads are and how much is left, and a list with a Cancel per file, and Retry or
  Dismiss on a failed one.
- **The Models tab is a workspace**: a rail of families by category, each opening a
  panel of its cards, so two families can be read side by side. Video families show
  their *Recommended* mark too.
- **Installed**, at the top of the Models tab's rail: every model file you have,
  grouped — checkpoints, video models, LoRAs, text encoders, VAEs, upscalers, agent
  models, and what can't be used — each with its size and the families it serves.
  **Delete** removes a file after a confirm naming what uses it; saved settings and
  pinned parts follow.
- **Notes on models**: a blue *i* beside each installed file, and beside the model and
  LoRAs picked on the Image and Video tabs, opens your own note on it, saved as you
  type. It is filled in once a note exists.

## 0.8.0 — 2026-11-08

### Added

- **Enhance** beside the Image tab's prompt and on every Video shot: the agent's model
  writes your few words out in full for the model you picked — looks, place, light and
  framing for a picture; action, motion and camera for a shot, and on LTX every sound
  (who speaks, in what voice, what is heard), which LTX otherwise guesses. On H3 the
  Spoken, Sound and Music fields stay apart, and an empty Sound gets a line. Ctrl+Z in
  the box puts your words back.
- **Enhanced shots belong to one clip**: a later shot is written knowing shot 1, the
  scene it is in and the shot before, and keeps their place, light and people unless
  its words change them — a cut too. **Enhance every shot** does the rows in order, each
  matching the ones before, and the Assistant's storyboards are enhanced the same way.
- **The Assistant's storyboards are written out in full**: after it writes a film, each
  new or changed shot is enhanced for the film's video model before the rows appear.
  It keeps its own short words for the next rewrite, so a shot it didn't change keeps
  its long text, and the first frames are still drawn from the short words.
- **Save a clip without generating it.** The Video tab's **Save** keeps every shot,
  *Every shot*, the negative, the model, its parts, LoRAs and settings as a clip marked
  **Not generated** in Current. Open it any time; it saves itself as you change it, and
  **Generate clip** draws it into the same tile. Star it like any clip. A new clip is
  saved the same way the moment you press Generate, so it is in Current, marked
  *Generating…*, while it renders.
- Shot edits you haven't drawn yet are kept with the clip on the server, not in the
  browser, so they survive a reload and show in another browser.
- **LTX-2.3 and LTX-2.5 video**, with sound: Get models has a card for each (the
  distilled checkpoints, 8 steps at CFG 1), and every part is recognised from its
  file. The Generation panel's **Hi-res ×2** runs LTX's own latent upscaler: draw
  small, refine at twice the size, in one run. Curly quotes, dashes and ellipses in
  an LTX prompt are sent as plain ASCII.
- **LTX-2.5's card fetches a 9 GB Q4_K_M text encoder** instead of the 26 GB
  bf16: on the bf16, 2.5 could ignore the prompt and draw a man talking to camera,
  where a quantized copy drew what was asked, same seed. A bf16 from an earlier
  download can be converted to q8_0 on the Convert tab instead; either is used from
  then on, and the Video tab says so while 2.5 runs on the bf16.
- **Enlarge any clip with LTX**: the clip dialog's Enlarge has an **LTX** choice
  beside FSR once an LTX model is installed. Each shot is redrawn at twice its size
  from its own words, all its frames at once, so the new detail doesn't flicker —
  Wan and H3 clips too. The sound stays the clip's.
- **The page says when the server is gone.** If yasdig stops answering (closed in
  another tab, crashed, or the computer slept), a red banner appears within a few
  seconds, also over an open dialog, and goes away by itself when yasdig is back.
  If it came back as a different build, the banner offers **Reload**.

### Fixed

- The Assistant's films use your saved cast only when you ask: by name, or "use my
  cast". A clip of a camel and a parrot no longer brings in your other characters.
- Cast pictures and voices go on a shot only where the video model follows them (H3).
  On Wan and LTX a cast member is their name, which the prompt and the first frames
  use; the chips no longer show a picture the model never sees.
- A shot that goes on from the one before has no *Who is in it*: it starts from the
  last frame, with whoever that shows, so a name there did nothing. Switching a shot to
  Continue clears it, and the Assistant cuts to bring someone in.
- A shot that goes on carries only the last frame, so someone whose face left it came
  back as a stranger. The Assistant now ends a shot the next one goes on from with its
  people in view, and cuts when someone must leave, turn away or be framed out; Enhance
  writes such a shot to end with every face visible.
- On H3 a shot starts from its first frame or follows cast pictures, never both: a cast
  member added to a shot with a first frame is named, not pictured, and the page says
  so. Before, the frame was dropped without a word.
- The Assistant's storyboards give each shot its own length, as long as its action
  takes: someone walking into frame and kneeling gets about 5 s, not a second. The
  Assistant is told how long common actions take, and a shot is never shorter than its
  words need (each action it chains counts). A shot runs up to **Settings → Video →
  Longest storyboard shot**, 5 s by default, the length the models are made for —
  before, the Video tab's starting length (1.4 s on LTX) capped every shot.

## 0.7.1 — 2026-11-04

### Changed

- **Shots side by side**: the Video tab's Shots panel shows each shot as a card in a
  strip that scrolls sideways, left to right as the clip plays, and the panel resizes
  in both directions — widen it to see more shots at once. A round amber **+** at the
  strip's right edge adds a shot. Shot 1 and every cut are a shade brighter, since the
  shots after them go on from them. *Every shot* and the negative prompt fold away
  under **For every shot**, and no longer stretch across a wide panel.
- **Who is in it** on a shot is cast chips with their pictures: type a name, or
  **Add cast…** — on a shot that starts fresh that brings their picture as a reference
  and their voice as a sound. A chip's × takes them off that shot.
- A shot's **Start from image** is a label over *Choose…* and *Upload…*, and
  *References…*/*Sounds…* have a row of their own, so the buttons no longer squeeze
  onto three lines with MiniMax H3.
- The Image tab's Prompts panel: **Cast**, **References** and **Settings from a PNG**
  each have a heading over plain buttons, like *Image to image*.

### Fixed

- An uploaded PNG keeps the settings it carries, so *Settings from a PNG* works on it
  in Outputs. With *Settings inside saved PNGs* off, they are taken out on the way in.

## 0.7.0 — 2026-11-03

### Added

- **Cast**: characters, places and props saved under a name — Elias, Dark Ruins, the
  Magic Sword — each with how they look in words, a picture, and for a character a
  turnaround sheet and a voice. A new **Cast** tab lists them, filtered by kind; the
  cast editor makes them. Write the look starting with the name and press **Draw**:
  on a model that follows reference pictures (the Kleins) a character gets a turnaround
  sheet first — front, three-quarter, side and back — and the picture is drawn from it,
  so the two are one person. **Draw again** keeps every try in a strip; **Save** keeps
  the one you picked. A picture of your own works too, and Refine & adjust has
  **Save as cast…**. Kept in `user/cast/`, which *Close server* never clears.
- **The cast in a picture**: the Image tab's Prompts panel has a **Cast** row. Pick
  someone and name them in plain words — *"Elias lights a cigar while looking at
  Sally"*. **Words** puts their look before your prompt, a paragraph each; **Picture**
  makes their picture (or turnaround) a reference, on a model that takes them. A name
  you write that is in your cast is offered. Reopening a picture puts the cast back, and
  a PNG carries it by name.
- **The cast in a clip**: every *Choose…* for a picture or a sound has a **Cast** source.
  A character picked into a shot's References brings their voice as that shot's sound,
  voicing them, and their name. Without a film, the Video tab's Cast panel is the clip's
  cast: **Add from cast…** puts someone on every shot that starts fresh. MiniMax H3 is
  the model that follows references and voices.
- **The cast in a film**: a film's Cast panel has **Add from cast…** and, on each
  member, **Save to cast…**. A storyboard the Assistant writes uses your cast by name —
  the look word for word, the pictures and the voice with it, never drawn again.
- **The Assistant makes cast members**: ask for one (*"make me a character: Elias, a
  weathered cowboy"*) and it writes the name and look and draws a try, and the cast
  editor opens on it. Ask for a change (*"make his hat red"*) and it draws another try;
  your own edits to the words in the editor are what it changes. It never saves.
  Settings → Agent → *Make cast members* turns it off.

### Changed

- What the Assistant is doing — waiting for the GPU, drawing, writing a storyboard —
  shows in amber at the foot of the chat while it lasts.

## 0.6.1 — 2026-11-01

### Changed

- Releases scan only the Linux download with VirusTotal. The unsigned Windows
  program was flagged as unknown by an engine or two on every release, which said
  nothing about the file; its SHA-256 and build attestation are still published.
- Help no longer has a topic on the agent: the Assistant panels explain
  themselves, and the guide covers Settings → Agent and custom skills.

## 0.6.0 — 2026-10-31

The Assistant arrived in 0.5.5, which should have been 0.6.0
for a change that size; the numbers move on from here rather than renaming
releases people have downloaded.

### Changed

- The Assistant runs on llama.cpp v0.8.0.

## 0.5.6 — 2026-10-31

### Changed

- The Assistant writes a prompt with several people as one paragraph per person and
  place, then one for the scene, with a blank line between them. Flux, Krea, Qwen and
  MOSS keep people apart far better that way, and each paragraph is one thing to edit.
  Each person gets the details a picture needs (eyes, hair, skin, clothes and their
  colours) that fit the scene — a soldier in a trench is muddy — and a creature its
  colour and its size against the others. What you wrote always wins. A film's first
  frames are put together the same way. A bigger agent model follows this best:
  Ministral 14B did it every time, the 4B models often don't.

## 0.5.5 — 2026-10-31

### New

- **The Assistant: a local agent that sees your pictures.** A panel on the Image and
  Video tabs' rails: a chat with a small language model that runs on your own GPU, like
  the image models — nothing leaves the machine. On the Image tab it works with the
  tab's own settings: it starts from what the boxes say, you see what it changes change
  there, a box you change while it works is what it draws with next, and its pictures
  land on the stage. Each tab keeps its own chats, picked at the top of the panel. One
  *Send*: it writes and rewrites prompts, draws, describes
  a picture as a prompt in the style the current model wants (tags for SDXL, sentences
  for Flux and the rest), and, when you want something got right, a round improved or an
  attached picture matched ("find the best prompt for this"), offers a **session**, which
  runs only once you press *Start* (or *No thanks*): it writes yes/no checks, draws a round, judges every picture against them, adjusts a
  setting or two and goes again — as many rounds of as many pictures as you say.
- **A video shot can cut to an image**: a *Cut* in the Shots panel can *Start from
  image* — a keyframe from your outputs, or an upload — on TI2V-5B, A14B and H3. That is
  how a Wan clip changes scene; H3 cuts can still follow references instead. Shot 1's
  *Start from image*, under its prompt, is the clip's first frame, which used to be in
  the Generation panel. The Shots panel can be dragged wider as well as taller.
- **Sounds for MiniMax H3**: a shot that can follow references can follow up to three
  sounds too (*Sounds…*), a voice to speak in or a sound to match, named in its prompt
  as `<Audio 1>`. Upload any sound the browser plays; it is kept in Outputs as a WAV,
  where its tile plays it. Get models also has H3's **Ref2VA** file, the weights
  MiniMax made for following references.
- **H3 shots say what is spoken, heard and scored**: on MiniMax H3 each row of the Shots
  panel also has *Who is in it*, *Spoken* (who says which line, or a voiceover with
  closed lips), *Sound* and *Music* — none unless you write one. yasdig writes them into
  the prompt layout MiniMax's own guide sets out, so H3 no longer invents a narrator or
  a score, and says who stays silent: after the last line the speaker closes their lips
  and nothing more is said, and a shot with no lines says no one speaks, since H3 filled
  the unspoken end of a shot with a sentence of its own. A reference picture can be
  named (who it shows) and a sound made someone's voice, which H3 then speaks their
  lines in. A row with none of these filled is sent as typed.
- **A storyboard for a short movie**: ask the Video tab's Assistant for a film of a story, an idea, or
  the people in your pictures ("this is Mara"), and it writes a storyboard for the Video
  tab's model (or picks the model, when it may) — the cast with how each looks, and the
  shots. The shots *are* the Shots rows and the cast is the **Cast** panel, while the chat
  is open: every name, look, picture and shot is yours to change there, and the agent
  sees your changes as you see its. Pictures are optional:
  *Draw the cast*, in the Cast panel, draws a picture of each, and *Draw the first frames*
  the pictures its cuts start from on Wan, saved to Outputs. Redraw someone and
  the first frames they are in are drawn again on the next press. The agent picks the
  model that draws them; on one that follows reference pictures (the Kleins) each
  character first gets a turnaround sheet — front, three-quarter, side and back in one
  picture — and every later picture of them follows it. Each row holds the first frame,
  the cast's pictures as references (and any you add) and what is said, heard and
  scored, and the Video tab sends what its model takes — references and voices on H3,
  first frames on Wan — so switching model loses nothing. Generate clip, Extend and
  Redo work as for any clip; opening another clip leaves the storyboard, and *Back to the
  storyboard* returns. The agent doesn't make the clip itself, and says so.
  "Make shot 2 at night" or "Leo says something kinder" changes the board, keeping the
  pictures, words, seeds and lengths that still fit. A shot that goes on from
  the one before can only keep who that shot showed, so one that brings someone in — or
  back — is made a cut, which starts from their picture. On H3 each shot also says what
  is spoken, heard and scored, and a character can be given a **voice** (*Voice* on
  their card: a sound from Outputs, or an upload), which goes with their lines on the
  shots that start fresh from the cast. Settings → Agent's *Make movies* turns it off.
- **Comparisons**: ask "which CFG works best?" or "which model draws hands better?" and it
  offers a comparison; on *Start* it draws one round per value on the same seeds, judges them, counts per value the
  pictures that passed every check, answers from the counts, and sets the winner with an
  Undo.
  Its pictures land in Current like any other, and a click on one
  opens it on the Image tab. A single picture shows at the panel's width; *Large
  pictures* does that for every round.
- **You decide what it may touch**, in Settings → Agent: a tick per setting — prompt,
  negative prompt, CFG, size and model at first — and per pass on a keeper (Hi-res,
  Refine, Edit). With Model ticked it may use any installed model, and the one you name.
  Every change it makes has its reason and an Undo. Models that run
  without CFG lock CFG and the negative prompt.
- **Agent models in Get models**, from 4 GB (Qwen3.5 4B) to 19 GB (Gemma 4 26B A4B), and
  any llama.cpp model with its vision projector in a folder under `models/agents/`.
- **Skills**: short notes the agent gets with each reply — how yasdig works, how each
  model family wants its prompts. Add your own in `user/skills/`.
- `yasdig llm-selftest` runs one agent reply without the server, for checking a model.

### Changed

- The executable carries a second program, the agent's driver (built from llama.cpp),
  in the same network sandbox as sd-cli.
- CFG scale tops out at 30 everywhere.
- When sd-cli runs out of GPU memory, the console says how much of the card is still in
  use once it has exited, and how much of that the server itself holds.

### Fixed

- The Wan 2.2 TI2V-5B GGUF from Get models read as "could not be read": one of its
  tensors has five dimensions, which the header reader refused. It now folds them as
  sd.cpp does.
- A source checkout on Windows found no sd-cli: `models.toml` names it without `.exe`.
- Building from source on Windows no longer needs Visual Studio: MSYS2's MinGW works
  too (`docs/building.md`).

## 0.5.4 — 2026-10-24

### Fixed

- **A LoRA that worked could be reported as having no effect** (MOSS-Image's 8-step
  LoRA, and possibly others on unquantized models). The note on a picture or clip now
  appears only when sd.cpp itself reports that part of a LoRA wasn't applied or didn't
  fit. What yasdig can only suspect is printed in the server's console instead.
- **Log lines printed during a progress bar are read again.** sd.cpp writes them onto
  the same line as the bar, and yasdig took the whole line as progress. This could
  also lose some loading-time and stage timings.

## 0.5.3 — 2026-10-22

### New

- **The picture and the clip say what a click does.** A small line just above the
  Image tab's picture ("Click to refine and adjust") and the Video tab's clip ("Click to
  enlarge, compare and save"), in the type of the version number under the logo.

## 0.5.2 — 2026-10-22

### New

- **Turbo for MiniMax H3.** The H3 card also fetches drbaph's 8-step DMD LoRA for the
  pruned H3 files, and the Video tab gets the Image tab's *Turbo* switch: 8 steps at
  CFG 1 instead of 20. H3 LoRAs are now recognised as such and offered for H3 only.

- **A LoRA that didn't take now says so.** sd.cpp renders without a LoRA that doesn't fit
  the model, and says so only in its log. yasdig now reads those lines and shows a note
  on the picture or clip — what happened in plain words first ("The LoRA “x” had no
  effect: none of it fits this model…"), then sd.cpp's own count of what it applied.

### Fixed

- **An H3 LoRA sd.cpp would silently ignore is now greyed out with the reason.**
  larryvrh's original H3 turbo names its tensors without the `diffusion_model.` prefix,
  so it loaded, matched nothing, and rendered the clip unchanged.

## 0.5.1 — 2026-10-21

### New

- **On Windows, sd-cli now runs without network access too**, in an AppContainer:
  Windows' own app sandbox, which needs no admin rights. It can't reach the internet,
  the local network or this computer's own ports, and can open only yasdig's own
  folders. The first run checks the block holds, and `doctor` says so.
  To turn it off on a computer where sd-cli can't run that way, set `enabled = false`
  under `[sandbox]` in `startup.toml`.

## 0.5.0 — 2026-10-21

### New

- **The version is shown under the YASDIG wordmark**, so you can see which one is
  running.
- **Video tab**:
  - **Current and Favorites**, the Image tab's two panels, replace *Clips*. The star
    on a tile moves a clip to `user/favorite_clips/`, where *Delete all unstarred*
    and Close server's clear never reach it.
  - **The Shots panel** (was Prompts): *Every shot*, the negative, then the shots,
    each with its own **seed, frame count and prompt**. After a render each row shows
    the seed it was drawn with, so a clip can be drafted at a few steps and then made
    again at more with the same seeds.
  - **Extend clip and Redo from shot k, in the Shots panel.** With a clip on the
    stage, the shots it already has are ticked green. Change a shot's seed, length or
    words and *Redo from shot k* keeps the shots before it and draws the rest again;
    add a row and *Extend clip* draws it onto the end. The × on the clip's last shot
    cuts it off and keeps its text. The clip dialog's Extend panel and *Continue this
    clip* are gone.
  - **New clip**, above *Generate clip*: empties the stage and the shots to start
    another clip, leaving the one you were working on in Current. *Generate clip*
    stays pressable while a clip renders and queues the next one.
  - A new shot starts with the seed and length of the one above it, and a new clip's
    first shot with a random seed of its own rather than -1.
  - **Shots you add or change on a clip are kept** when you open another clip and
    come back (and across a reload), until they are drawn.
  - **Every shot**: words put in front of every shot (the characters, the place, the
    look), with its variables rolled once so a rolled character stays the same.
  - **Cut shots with reference pictures (MiniMax H3).** A shot can start fresh
    instead of going on from the last frame, and follow up to four reference
    pictures, so a face that leaves and comes back matches. A cut doesn't join the
    frame before it: sd.cpp can't give H3 references and a starting frame at once.
  - **Download in MP4, WebM, AV1 or GIF**, from the clip dialog's new Download panel
    (for clips saved to Outputs too), encoded by the browser, with *Under 10 MB* for
    Discord and a half-size option. It replaces the AVI-only Download buttons.

### Changed

- **The seed has a die beside its reset**, on the Image tab and on each video
  shot: a random seed, kept. Reset, the dice and the clip players' Play/Pause are
  icons now.
- **The seed and References are at the top of the Image tab's Prompts panel**,
  beside the words they go with, instead of in Generation.
- **A message in the status card can be dismissed** with its ×, so a note or an error
  no longer sits over a button until the next job.
- **Each shot of a long clip is conditioned on its own text.** The old Prompt (now
  shot 1) used to go in front of every shot, so an action or a line spoken in it happened
  again in every shot. Clips made before this open with their old Prompt in *Every
  shot*, which redraws them the way they were made.
- **A clip reaches Outputs only by *Save to output*** in the clip dialog. Every clip
  used to be written there as it finished. *Save clips as* now says what that save
  writes, and *Clear videos* on close no longer deletes clips saved to output.
- **Clips don't play by themselves** when they finish or are opened, and opening the
  clip dialog stops the clip on the stage, so only one plays at a time.

## 0.4.0 — 2026-10-21

### New

- **The Video tab is no longer a nightly feature**: it shows for everyone, Get models
  lists the video models, and Settings → *Nightly features* is gone (its *Save clips
  as* is under *Video*).
- **Video tab**:
  - **LoRAs**, picked as on the Image tab from `models/loras/`. Only the ones that fit
    the video model are offered: Wan LoRAs are read by their size, so a TI2V-5B LoRA
    never reaches a 14B. On the Wan 2.2 A14B pair each LoRA says which expert it
    patches (both, low noise or high noise). A reopened clip puts its LoRAs back.
  - **Long clips, in shots.** The Prompts panel's *Shots* list makes a clip one
    segment per shot, each going on from the previous shot's last frame: the Prompt
    is the scene, a shot what happens next, and five shots of 3 s make 15 s (up to
    20 shots). On TI2V-5B, A14B and H3, whose first frame can be given. Stopping —
    or a shot failing — after the first keeps the shots already made. *Continue this
    clip* in the clip dialog sets up a new clip that starts with one and goes on
    from its last frame. Only one frame carries across a seam, so motion can change
    direction there.
  - **Extend a clip a shot at a time**, with no plan up front: the clip dialog's
    *Extend* panel takes what happens next and adds it to the clip from its last
    frame, with the clip's own prompt and settings. If it comes out wrong,
    *Regenerate last shot* draws it again with a new seed (and new text, if you
    changed it), and *Undo last shot* takes it off. The Shots list still makes
    several in one go.
  - **The clip dialog.** Click the clip on the stage to open it full size, as a
    picture opens Refine & adjust. *Enlarge* makes a new version of it (FSR on every
    frame, sharpness and clarity), *History* lists the original and each version —
    click one to play it, *Compare* splits the frame between it and the original —
    and *Save to output* writes the version on screen to the output folder. The Clip
    panel is gone; Enlarge no longer writes into the output folder by itself.
  - **Clips in Outputs.** A saved clip shows in the Outputs tab with a play mark and
    opens in the clip dialog, where it plays with its sound. It can be starred and
    deleted like a picture, and is never offered as a picture to start from.
  - **Save as defaults for this model**, as on the Image tab: a video model opens
    with the size, frames, steps, CFG, sampler, shift, memory, negative prompt and
    parts you saved for it (only what differs from where it would start), and the
    model list marks it *tuned*. *Clear* forgets them, and Settings → *Per model*
    lists the video models that have some, each with its own *Clear*.
  - **A live preview** while a clip renders: every frame of it, looping in the
    status card. It is sd.cpp's cheap preview at the model's latent resolution, so
    it shows the composition and motion forming, blurry by nature.
  - **The seed** has the Image tab's line in the rail and a Reset button, width and
    height have a swap button, and the size boxes snap to what the model will run.

- **stable-diffusion.cpp runs without network access on Linux.** Models are
  downloaded from strangers, and the C++ that reads them is where a crafted file
  could do harm, so sd-cli (and anything it starts) can't open an internet
  connection. `yasdig doctor` says it's on; `YASDIG_NO_SANDBOX=1` turns it off for
  a kernel that can't run it.

### Fixed

- **Video tab**: finishing a clip no longer resets the settings to the
  model's defaults, and another clip can be opened — and a new one set up from it —
  while one is rendering.

## 0.3.0 — 2026-10-20

### New

- **MOSS-Image.** OpenMOSS's 5B model, Base and SFT, with two Get models cards for the
  SFT: Comfy-Org's official INT8 file (5.4 GB, which sd.cpp runs as INT8) and the BF16
  original (10.2 GB). The Convert tab lists an INT8 file but won't convert it, since
  its weights are stored rotated. It renders 50 steps at CFG 3, as its model card does. It needs a fourth
  file beside the model, encoder and VAE: Qwen3.5's `tokenizer.json`, which the card
  fetches and the Models panel lists as *Tokenizer*. Its Qwen3.5-9B encoder is never
  offered to Flux.2 Klein 9B, or Klein's Qwen3-8B to it, although both are 4096 wide.
- **Get models is grouped**: image models and upscalers (and video models, with the
  nightly Video tab on) each under a heading, in the list and in its menu.
- **Qwen-Image 2.1.** Qwen's 7B model, with its own VAE and Qwen3-VL-8B as the
  encoder, and a Get models card that also fetches Comfy-Org's turbo LoRA: with
  **Turbo** on it renders 8 steps at CFG 1 on the model's fixed turbo schedule,
  instead of 40 at CFG 6. Its turbo LoRA is recognised as a Qwen-Image 2.1 one, not a
  Qwen-Image one. Read its licence (Qwen's research licence) before you use it.
- **Iris-3B and Iris-3B Turbo.** Sperid Labs' small model, which draws in pixels with
  no VAE: just the model and Krea 2's Qwen3-VL-4B encoder, loaded as Q8 (about 8 GB on
  the card). The Turbo card is the one to start with — 4 steps at CFG 1 on its
  published schedule, where the base runs 100 at CFG 3 (200 network passes a
  picture). The Turbo can't be told from the base by its contents, so the downloaded
  file brings its settings with it.
- **Layout boxes for MOSS-Image.** Draw boxes on the picture to say where things go
  and what they are (an object, a character, or text with its exact words); the Prompt
  describes the whole scene. A **Picture | Layout** switch above the picture brings the
  boxes back after a render. Every pass is told the boxes again at its own size, and
  they're saved with the work item and in the PNG.
- **Turbo for MOSS-Image.** The MOSS cards also fetch lodestones' 8-step DMD LoRA,
  and a **Turbo** switch in the Models panel turns it on with its 8 steps at CFG 1
  (on by default, remembered per model), several times faster than 50 steps at CFG 3.
  Off puts the model's own steps and CFG back. MOSS LoRAs are now recognised as MOSS
  ones, so they're no longer offered to other models.
- **Recommended models, for your GPU.** FLUX.3 Klein, MOSS-Image and Krea 2 are
  marked *Recommended* on their Get models cards and menu buttons and in the Image
  tab's model list — where they fit the GPU's memory, which yasdig reads on Linux. On a
  card under 12 GB, Iris-3B Turbo is the recommendation instead. A card that needs more than
  the GPU has says so.
- **Video tab (nightly — Settings → Nightly features; hidden otherwise)**:
  - **Video models in Get models**: Wan 2.2 TI2V-5B, the Wan 2.2 I2V-A14B pair, and
    MiniMax H3.
  - **MiniMax H3 runs**, with its own VAE (it was handed Wan's) and its sound. Its
    recipe is sd.cpp's (CFG 1), and it streams from the SSD because its 18 GB text
    encoder doesn't fit in System RAM's share. Check its licence before you use it.
  - **Pick a model's parts** (VAE, text encoder, H3's audio VAE) like on the Image
    tab. A reopened clip puts back the parts it was made with.
  - **Clips are saved as a video file** (`.avi`, with sound when the model makes it)
    in the output folder, beside the frames. *Settings → Save clips as* switches back
    to frames only. The player has a *Download* button and plays H3's sound, and
    *Enlarge* follows the same setting.
  - **An Info panel**, like the Image tab's: the clip's size, frames, seed (click
    to reuse it), how long it took, its settings, the files it ran with and where
    it was saved.
  - **VAE tiling is on by default**, since a clip is likelier to run out of memory in
    the VAE decode than anywhere else. Turn it off under Advanced for a faster decode
    when the card has room.

## 0.2.4 — 2026-10-18

### New

- **FLUX.3 Klein and FLUX.3 Klein Base.** Black Forest Labs' new models, recognised
  from the file like every other family: Klein draws in 16 steps at CFG 1, the base
  in 20 at CFG 3.5. Both take reference images and can **Edit**. They use the Flux.2
  VAE and Krea 2's Qwen3-VL-4B text encoder, so if you have either already, the Get
  models card only fetches the model (6.2 GB at Q8).
- **FLUX.3 LoRAs** are told apart from Flux.1 and Flux.2 ones, and fit both FLUX.3
  models.

### Changed

- **stable-diffusion.cpp updated** to `b13a482` (2026-10-18). It now picks flash
  attention and direct convolution for each part of the model by measuring them on
  your GPU. yasdig still pins the two it measured (flash attention in the diffusion
  model, direct convolution in the VAE) and leaves the rest to that test, using the
  new `--flash-attn`/`--conv-direct` flags instead of the deprecated ones.

## 0.2.3 — 2026-10-18

### New

- **A work item remembers its Refine & adjust edits.** Switch to another item and
  back, or restart, and its History, sliders, selection and brushes are as you left
  them: every step is saved in a folder beside the item, which moves with it when
  starred and goes when it is deleted.
- **Edit is its own panel** in Refine & adjust, between Refine and Hi-res, shown for
  models that take references (Flux.2 Klein).
- **References from Refine & adjust**: the Edit and Refine panels open the References
  dialog. Refine can now follow the picks too (tick *Use with Refine*), whole picture
  or a painted area — "the jacket from image 1".
- A *Support yasdig on Ko-fi* link in the app's footer, the README and yasdig.com.

### Fixed

- A pass that finished after you had switched to another work item replaced the
  picture on screen with its own; it now lands in its own item's History.

## 0.2.2 — 2026-10-17

### New

- **Text on the picture**: a Text panel in Refine & adjust, with the fonts this
  computer has, bold and italic, size, line spacing, alignment, colour, opacity, an
  outline and a shadow. Drag it into place; *Add text* makes it a History step, laid
  over the picture as it looks, so its colour is exactly the one picked.

### Changed

- **Refine & adjust has a panel per pass**: Refine (with Edit), Hi-res and Extend,
  each with its own *Prompt for this pass* last and its buttons at the foot. Refine
  and Hi-res show the Image tab's own settings for those passes — model, steps, CFG,
  strength — and changing them in either place changes both. Edit has its own
  instruction box.
- **Brushes show the result, not a red overlay**, and the brush is two rings: its
  size, and the full-strength core inside the softness. The Refine mask's brush shows
  the same pair: the stroke, and how far Edge softness fades out around it.
- **Boxes step aside while you adjust**: with the pointer on a panel, the selection
  box, crop box and mask fade, so a vignette's soft edge is what you see.
- **Output upscale starts at 1** on a new install: a first render comes out at the
  size it was drawn.
- **Per model** shows its empty boxes as `default: …`, so they no longer look
  disabled.

## 0.2.1 — 2026-10-15

### Changed

- **The top bar stays put** when a page scrolls, and nothing but a dialog covers it.
  The credits are a thin footer fixed to the window's bottom, and the Image, Video
  and Settings tabs never scroll.
- **Panels can be made taller or shorter** by their bottom-right corner, and remember
  it.
- **After each generation is split up**: *Run after each image* is at the top of the
  Hi-res pass and Refine pass panels, *Save Output* is in the rail above *Until
  stopped*, and Output upscale and Upscaler stay in Generation.
- **The rail shows the seed** the next Generate uses, in amber when it is pinned.
- **Settings is a workspace** like the Image tab: eight sections in the rail —
  Default prompt (with the prompt variables, in a panel that also widens), Generation,
  Image to image, Hi-res pass, Refine pass, Per model, General and Nightly — with Save
  at the rail's foot. A variable's words can be one phrase per line. Generation notes
  which defaults only reach SD 1.x, 2.x and SDXL, and Nightly warns that it is a work
  in progress.
- **Refine & adjust** says *Press Esc to close* at its foot.
- **Every release is checked in the open**: VirusTotal scans the archives and the
  program inside each, the release notes link the reports, and every release carries
  `SHA256SUMS` and a GitHub build attestation. On [yasdig.com](https://yasdig.com)
  both download buttons now open a dialog with the version, VirusTotal's result, the
  SHA-256 (with a copy button) and the attestation.

## 0.2.0 — 2026-10-14

### New

- **Scale** replaces Upscale in the editor: smaller (0.25×–0.75×, or an exact width)
  is instant, bigger is FSR or an upscaler model as before. When a pass runs out of
  memory, its box offers **Scale down to 0.75× and try again**.

### Changed

- **One dialog, Refine & adjust.** Post-processing and Refine are now one dialog with
  one History — and Compare now works on adjustments too. A narrow rail opens
  floating panels over the picture — Refine, Scale, Adjust, Brushes, Selection,
  History — that you can drag anywhere and that stay where you put them; a dot on a
  rail button shows its panel has something in effect, and a panel's actions stay
  at its foot, the main one in amber — *Apply adjustments* is History's, since it
  adds a step. Whichever of Refine, Crop, Selection or Brushes is open owns the
  pointer; with none open, a drag pans.
- **The Image and Video tabs are workspaces** like the editor: a rail, the picture
  filling the window, and floating panels for every section (Prompts, Models,
  Generation, …), each remembering where you left it. Work items are two panels,
  **Current** and **Favorites**; the picture's size, seed and timings are an **Info**
  panel; *After each generation* is part of the Generation panel, which starts with the
  seed. Generate, Stop and *Until stopped* (was "Keep going until stopped") are at the
  rail's foot. The action row is gone:
  **Hi-res** is in Refine & adjust's Refine panel (and works on Outputs too), and
  **Save to output** in its rail.
- **Outputs open in the same dialog**, and Refine, Hi-res, Edit, Extend and Scale work there:
  *Save changes* writes the result over the file. *Refine & extend…* is gone.

### Fixed

- The Refine dialog's *Cancel generation* button did nothing.

## 0.1.8 — 2026-10-14

### New

- **Download from the viewer.** A *Download* button saves the picture as you see it,
  full size and with every adjustment, to your browser's downloads — with its
  settings in the PNG, like *Save to output*.

### Changed

- **The viewer's buttons**: *Download* comes first, *Apply adjustments* is the amber
  button, and on the Outputs tab *Save changes* is neutral. Leaving an output with an
  edit that isn't saved — closing, ←/→ or *Refine & extend…* — now asks first.

## 0.1.7 — 2026-10-14

### New

- **Pick an area by colour.** A colour wheel over the picture selects hues, and two
  bars select lightness and saturation, each with a soft fade at its edges. The
  area's sliders then change only those colours — anywhere, or inside a rectangle or
  ellipse — and the brushes can be limited to them too. A grey preview shows what is
  selected while you drag. A **Colour feather** slider softens the selection's edges
  in the picture, so strong changes don't leave hard outlines.
- **Restore brush.** Paint an earlier History step back in: refine the whole picture,
  then take back the parts you liked better before. Your sliders apply to the
  combined picture, and *Apply adjustments* makes it a new step.

## 0.1.6 — 2026-10-14

### Changed

- **Releases are archives**: `yasdig-windows-x86_64.zip` and
  `yasdig-linux-x86_64.tar.gz`, each a `yasdig` folder holding the program and a short
  README. Edge warns far less about downloading a zip than a bare program, and on
  Linux there is no `chmod` step any more. Started from inside the zip without
  extracting, yasdig now stops and says so, instead of making its home in a folder
  Windows deletes.

### New

- **Brushes in the viewer**: Dodge, Burn, Saturate, Desaturate, Blur and Sharpen,
  painted where you want them with a soft or hard brush. Each tool's strength stays
  adjustable after you paint, until *Apply adjustments* makes the strokes part of
  the picture.

## 0.1.5 — 2026-10-13

### New

- **Vibrance** in the viewer's Colour sliders: saturation for the dull colours only,
  so muted colours gain the most and vivid ones barely move.
- **Crop** in the viewer. Drag a box, lock it to an aspect if you like, and apply. It
  is a step in the image's history, so it can be undone, and a Refine or Hi-res
  afterwards works on the cropped picture.
- **Area adjustments.** Give one part of the picture its own look: a rectangle or an
  ellipse with a soft edge (or everything outside it), with its own set of the
  viewer's sliders on top of the whole picture's.
- **Apply and History in the viewer.** *Apply adjustments* makes the current look
  part of the picture and starts the sliders from zero on it, as a step in a
  **History** you can jump back and forward through — the same list as the Refine
  dialog's. Crops are steps there too.
- **The viewer's panel is folds** — Tone, Colour, Detail, Crop, Area, History — each
  saying what is set inside it when folded.

### Changed

- **Keep going until stopped follows your edits.** Change the prompt, the model or any
  other setting while a loop runs, and the next image uses it; the image already
  drawing finishes as it started. There is one loop at a time: starting a loop while
  one runs updates it instead of queuing a second.

## 0.1.4 — 2026-10-13

### Changed

- **Favourite with one click.** Every thumbnail in Work items and Outputs has a star
  in its corner; click it to keep the image as a favourite, click it again to let it
  go. It replaces the *Click to favorite* mode.
- **Favourites stay in the grid.** A starred image is still shown under Current, but
  it lives with the favourites: *Delete all* neither counts nor deletes it, and
  un-starring moves it back among the rest. Favourites kept by an earlier version
  show once, starred.
- **Delete all is always shown** on Current, whichever mode the grid is in, and reads
  *Delete all N unstarred*, so it says what it will take. It still asks before deleting
  anything, and still never appears on Favorites.

## 0.1.3 — 2026-10-13

### Changed

- **LoRA strength is no longer limited to -2..2.** Any number goes; some LoRAs are
  made to be used at -13 or beyond.

### Fixed

- **Other websites can no longer reach the server.** A page open in another tab
  could send it requests, including *Close server* with its clear-on-close
  settings. Requests from anything but yasdig's own page are now refused, and
  *Close server* only deletes anything when the page explicitly asks it to.
- **A damaged or hostile model file no longer breaks the model list.** A truncated
  or malformed upscaler (`.pth`, `.safetensors`) or GGUF used to crash the request
  that read it, every time. It is now listed as unreadable.
- **Too-large uploads say so** instead of the connection dropping.
- **Dragging a grade slider during a Refine** no longer leaves the image unusable
  afterwards.
- **Stop and Cancel generation** can no longer kill the next job's render by
  arriving at the wrong moment.
- **Converting a checkpoint with a picked VAE** no longer writes a broken file.
- **A finished download or a Settings save** no longer resets the Generation boxes.
- **Loading settings from a PNG** made on another install now falls back, with a
  note, for a sampler, scheduler or upscaler this one doesn't have.
- Sizes, steps and the upscale factor are checked on every generation, not only
  when saved in Settings.
- Smaller fixes: two uploads in the same millisecond no longer overwrite each
  other, a download never replaces a file already at its destination, *Clear
  videos* no longer matches a folder you named like `holiday-x2`, and several
  lists on the page can no longer be drawn over by an older answer.

## 0.1.2 — 2026-10-13

### New

- **Settings inside saved PNGs.** Every image saved to output carries the settings
  that made it, in the format A1111, Forge and Civitai read: prompt, negative
  prompt, model, seed, steps, sampler, CFG, size and LoRAs. yasdig also writes its
  own record of the rest of the Image tab. No file paths are ever written, and
  Settings → *Saved images* turns it off.
- **Load settings from a PNG.** Drop a PNG on the prompt box, or use *Load settings
  from a PNG…*, to fill the controls from it. A yasdig image restores everything; an
  image from A1111, Forge or Civitai fills what it names. Anything you haven't
  installed is named instead of picked.

### Build

- The release build now pins its third-party GitHub Actions to exact commits,
  checks the Vulkan SDK downloads against their published checksums, and runs with
  a read-only token except for the step that attaches the executables.

## 0.1.1 — 2026-10-13

### New

- **Upscalers on the Get models tab.** A new *Upscalers* section downloads four
  upscaler models in one click each, into the upscaler folder:
  - **4x-UltraSharp** — crisp, detailed 4×, the common pick for generated images.
  - **4xNomosWebPhoto** — 4×, trained on real photos; for photographs and uploads.
  - **Real-ESRGAN general x4v3** — small and fast 4×.
  - **2xNomosUni SPAN** — a fast 2×, for when 4× is more than the picture needs.

  They show up under *Output upscale* and in the Refine dialog's *Upscale* as soon
  as they land. All four are ordinary model files run on Vulkan, so they work on any
  GPU yasdig runs on.
- **Save changes in the Outputs viewer.** Grading a saved picture no longer has to
  make a copy: *Save changes* writes the edit back over it, and over its favourite
  copy if it has one. The picture keeps its place in the grid. Saving twice doesn't
  grade on top of the first save, and *Reset* then *Save changes* puts the original
  back until you open another picture. *Save as new output* is still there for
  keeping both.
- **A default prompt that shows off prompt variables**: a fresh install starts from
  *a lovely {animal} with {color} hair, cinematic lighting, sharp, in focus*, with
  `animal` (cat, fox, bear) and `color` (red, blue, golden) in Settings, so a batch
  varies its subject from the first Generate.

### Fixed

- **The Hi-res button and Refine dialog's *Refine image* were unavailable on a fresh
  install**, even though the same passes ran fine as *After each generation*. They
  now follow the step counts in the Hi-res and Refine folds — what pressing them
  actually runs with — and grey out with an explanation only when that count is 0.
- **Refine and Hi-res now have step counts out of the box** (4 and 12, changeable in
  Settings). They were 0, which turned both passes off until set by hand. Both are
  minimums: a model with many steps runs more.

## 0.1.0 — 2026-10-13

The first public release: one executable for Linux and Windows, with
stable-diffusion.cpp built in.

# User guide

Every part of the app, tab by tab. The in-app **Help** tab covers the same ground more briefly.

## Settings

The **Settings** tab is `user/settings.toml` as a workspace like the Image tab's: a
rail of sections, each a panel you open, move and resize — the values every model
starts from, and what the prompt boxes contain when the page loads. In
*Generation*, Steps, CFG, sampler, scheduler and size carry a note that they only
reach SD 1.x, SD 2.x and SDXL — other families start from their own (see
[Model families](configuration.md#model-families)). **Save settings** is at the
rail's foot.
Press **Save settings** and it is written and takes effect immediately — the
model list and the Image tab's boxes refill themselves, with no restart and no
reload.

The sections, in the rail's order: **Default prompt** (the prompt boxes' starting
text, and *Prompt variables*), **Generation**, **Image to image**, **Hi-res pass**,
**Refine pass**, **Per model**, **General** (Models, Speed and limits, Saved images,
When the server is closed, Advanced) and **Video**. The Default prompt panel can be
made wider as well as taller, by its corner, since a variable's words can be whole
phrases — one per line or separated by commas.

*Prompt variables* is the one part that is not a set of defaults. It is the word lists behind
`{animal}` in a prompt, and [Prompt variables](#prompt-variables) below says what
they do. Everything else is the default for a control on one of the other tabs,
and carries that control's own label and its own **(i)**, so "Refine strength"
here is the same words and the same explanation as "Refine strength" there. The
sections are named after what they belong to, which is why *Steps* appears
twice — once for the Image tab and once under *Starting from an image*, where it
is a different pass. The three under **Advanced** are the ones with no control
anywhere else: flash attention, the weight type and extra sd-cli arguments.
**Video** holds what a finished clip leaves in the output folder.

Edits you haven't saved are marked on the Settings tab itself, so walking away
mid-change says so from wherever you walked to, and reloading the page asks
first.

`sharpness` and `clarity` are in the file but **not** in the form. They are only
where the viewer's sliders start, which is a live per-image control everywhere
else — and the Outputs tab starts them at zero whatever they say, because a
saved output already has its grade in the pixels. Edit them by hand if you want
a different starting point.

A bad value is rejected before anything is written, so the file is never left
worse than it was found; the reason appears under the Save button. If you break
the file by hand, the tab says what is wrong and fills the form with the
built-in defaults — saving it is the repair. Generation meanwhile falls back to
those same built-ins rather than refusing to run.

Nothing here is retroactive. An image already made keeps the settings it was
made with, which is what lets reopening a work item restore it faithfully.

### Per-model settings

A file can't say whether it is an SDXL or an SDXL-Turbo, or a Z-Image turbo or its
base model — same tensors, different training — so the difference is yours to say,
once per model:

- On the Image tab, set the boxes the way that model wants them and press
  **Save as defaults for this model**. It opens that way from then on, and is tagged
  *tuned* in the select.
- Or on the Settings tab, the **Per model** panel: pick a model, and each box shows
  its own setting — or is empty, with the value it will start at as the
  placeholder. Empty a box to drop that setting; **Clear all** drops them all.

Only what differs from where the model would start anyway is kept, in
`user/model-settings.toml`. So changing a global setting still reaches every model
that has no opinion of its own about it — the tuned turbo keeps its 6 steps, and
picks up your new refine strength. This is also the place for a model's own
**Extra sd-cli arguments**, such as `--offload-to-cpu` for a model that doesn't fit,
and for the files it runs with — a VAE picked in the **Models** panel is saved with the
rest, under a table of its own:

```toml
[model."juggernautXL"]
steps = 30

[parts."juggernautXL"]
vae = "vae/sdxl_vae.safetensors"   # relative to the models dir
```

A saved file that has since been deleted greys the model out naming it, rather than
running on something else. Picking the file the scan would have picked anyway saves
nothing.

A model is remembered by its name, which for a discovered one is its file name
without the extension. When a model is gone, the next start moves its settings to
`user/model-settings.removed.toml` and says so, and moves them back if the file returns
— so taking a model out for a while costs nothing. Renamed a file? Rename its entry in
`user/model-settings.toml` to match (before starting yasdig) and it keeps them.

## Prompt variables

A **variable** is a name and a list of words, defined under *Prompt variables* on
the Settings tab. Write it in braces anywhere in a prompt and each image draws
one of the words:

```
animal = crab, horse, dog, cat
color  = red, blue, yellow

"A lovely {animal} wearing a {color} hat"   →   "A lovely crab wearing a blue hat"
```

Which makes a batch run vary its subject rather than only its seed: **Generate
20** with `{animal}` in the box is twenty different pictures, not twenty seeds
of one. Write the same variable twice and it is drawn twice — `a {color} hat and
a {color} coat`.

Separate the words with commas. Spaces inside a word are fine (`glorious gopher,
pretty python`), and a variable is deleted by removing its row.

Five things are worth knowing:

* **Braces, not `[brackets]`.** `[cat]` already means something to the sampler —
  it de-emphasises the word by 1.1× — so `[animal]` could never be told apart
  from a typo. With braces a name nothing answers to is an error naming the
  variables you *do* have, instead of the word `{animl}` quietly appearing in
  the picture.
* **Case is ignored.** `{Animal}`, `{ANIMAL}` and `{animal}` all find `animal`.
* **The draw follows the seed.** The same seed and the same settings still give
  the same image, prompt included — so pinning a seed and pressing Generate
  twice gives the same words both times, and clicking a reported seed to
  reproduce a picture still works. A batch walks the seed, so it still varies.
* **The box keeps the braces.** What actually ran is recorded with the image —
  it is in the work item, on its thumbnail's tooltip, and on the line under the
  result — and a Refine or Hi-res of that image re-uses it rather than drawing a
  different animal. Only a new generation rolls again.
* **Reopening a work item puts the braces back.** Both sentences are kept, so
  clicking a thumbnail restores `a lovely {animal}` rather than the crab it
  drew — which is what makes a saved generation a workflow you can run again
  instead of one picture. Nothing is lost by it: the seed comes back at the same
  time and the roll follows the seed, so pressing **Generate** reproduces that
  exact image, and clearing the seed to `-1` draws a new animal. The sentence
  that actually ran stays on the line under the picture.

Anything that is not a well-formed name is left alone, so `{a nice day}` and a
stray `{` stay exactly as typed.

## Prompt weighting

Any prompt box takes the weighting syntax ComfyUI and Forge use, and will write it
for you. Put the caret in a word — or select a phrase with the mouse — and press
**Ctrl+↑** or **Ctrl+↓**, or hold Ctrl and roll the wheel:

```
a lovely fluffy crab           Ctrl+↑ on "crab"  →  a lovely fluffy (crab:1.1)
a lovely fluffy (crab:1.1)     Ctrl+↑            →  a lovely fluffy (crab:1.2)
a lovely fluffy (crab:1.1)     Ctrl+↓            →  a lovely fluffy crab
```

Each step is 0.1, and **1.0 removes the wrapper** rather than writing `(crab:1.0)`,
so the round trip always ends back at the words you typed. The number is unclamped —
0 and negatives are reachable, as in ComfyUI — and it is snapped to a tenth, so a
weight hand-typed as `1.25` lands on `1.4` the first time you nudge it.

It works on every prompt box, positive and negative. A weighted prompt is
stored verbatim with the image, so reopening a work item brings the weights back.

Three things worth knowing, all of them properties of sd.cpp's parser rather than of
this UI:

- **Nesting multiplies.** `(((house:1.3)))` conditions at 1.573. So pointing at one
  word of a weighted phrase nests deliberately — Ctrl+↑ on `crab` inside
  `(a red crab:1.2)` gives `(a red (crab:1.1):1.2)`, which is 1.32 on the crab and
  1.2 on the rest. Pointing at the whole phrase retunes the 1.2 instead.
- **`(word)` is ×1.1 and `[word]` is ×1/1.1**, the A1111 shorthands. Both are
  recognised, so a hand-typed `[word]` is retuned rather than wrapped; it reads as
  0.9, since 0.909 is not a number to show someone mid-drag.
- **`[from:to:when]` prompt scheduling is not supported by sd.cpp at all**, and fails
  quietly rather than loudly — the whole thing is conditioned as literal text at 0.909.
  Don't reach for it.

Ctrl+Z walks the edits back one nudge at a time; the shortcut writes through the
field's own undo stack rather than replacing its contents.

## Settings inside a PNG

Every image you save to output carries the settings that made it, written into the
PNG the way A1111 and Forge write theirs. Civitai, A1111's *PNG Info* and any other
tool that reads those files see the prompt, negative prompt, model, seed, steps,
sampler, CFG and size, with each LoRA as a `<lora:name:weight>` tag on the prompt.
yasdig also writes its own record beside it, holding the rest of the Image tab:
the refine and hi-res settings, the prompt as you typed it before its
`{variables}` rolled, and the LoRA picker. No file path is ever written.

**Settings from a PNG → Upload…** under the prompts, or dropping a PNG on the prompt box,
puts them back. A yasdig PNG restores everything, so Generate makes the same
picture again. A PNG from A1111, Forge or Civitai fills what it names and leaves
every other box alone. A seed from another program gives a close picture rather than
the same one. A model or LoRA you haven't installed is named in the line under the
button instead of being picked. A ComfyUI PNG holds a node graph rather than
settings, so it loads nothing and says so.

Settings → General → *Saved images* turns the writing off, if you share pictures and would
rather your prompts didn't travel with them.

## The Image tab

The Image tab is a workspace: a rail down the left, the latest picture filling the rest,
and **panels** that float over it. Each rail button opens one — **Prompts** (the seed at
its top, then the prompts, and **References** for a model that takes them), **Models**,
**Generation** (the output size and upscaler at its foot),
**Image to image**, **Hi-res pass**, **Refine pass**,
**Info** (the picture's size, seed, timings and the prompt as it was drawn), **Current**
and **Favorites** (the work items). Open as many as you like and drag each by its title
bar to where you want it; it stays there next time, and a double-click on the title bar
puts it back. Each panel's title bar says what is inside, in amber when it departs from
a plain generate (a batch, a source, a LoRA, an extra pass), and the rail button then
carries a dot so a closed panel still says so. A panel can be made taller or shorter
by its bottom-right corner, and remembers that too. The rail's foot shows the seed
the next Generate uses (in amber when it is pinned rather than -1), then **Save
Output** and **Until stopped**, Stop and **Generate**; progress, the live preview and any error appear in a card at the lower
left of the picture.

**Enhance**, under the prompt, has the agent's model (see *The agent*; it needs one
installed) write your words out in full for the model you picked: each subject's look,
the place, the light, the framing, the medium — in tags for SD 1.x, SD 2.x and SDXL,
in sentences for the rest. It keeps what you wrote, `{variables}` included, and adds
what you left open. Ctrl+Z in the box puts your words back. Press it again while it
works to stop it.

Click the picture to open **Refine & adjust** — Hi-res, Refine, Edit, Extend, Scale,
the sliders, and *Save to output* are all there (see *Refine*). The Video tab is laid
out the same way.

## Layout boxes (MOSS-Image)

MOSS-Image can be told **where things go**. With a MOSS-Image model picked, a
**Layout** button appears in the rail and a **Picture | Layout** switch above the
picture. Switch to *Layout* and the stage becomes a frame in the shape of the next
picture (the last one dimmed under it, when it has that shape); drag on it to draw a
box, drag a box to move it, pull a selected box's corners to resize it, Delete to
remove it. The Layout panel lists the boxes: each is an **Object**, a **Character** or
**Text**, with a caption saying what is in it — and for Text, the exact words to
letter there. The Prompt stays the description of the whole scene.

When the picture lands, the stage shows it again; the switch brings the boxes back
over it, to see where things landed and move them for the next one.

Behind it, MOSS-Image reads a JSON layout as its prompt — the model card's format, with
boxes in pixels from the centre of the canvas. yasdig keeps the boxes as shares of the
frame and writes that JSON for every pass at the size of that pass, so a box drawn for
a 1024² render still covers the same part of a 2048² Hi-res. A Refine or Extend over an
area works on a crop, where boxes mean nothing, so it gets the plain prompt.
`{variables}` roll inside the boxes too, off the same seed. The boxes are saved with
the work item and in the PNG, and come back when you reopen either.

The model card calls layout control experimental: it steers the composition, and
lettering lands best in a box roughly the shape of the words.

## Work items

Every image you generate is kept, in `work/workitems/`: the unsharpened
output-resolution PNG, a thumbnail, and a JSON sidecar with the settings that produced
it. They survive a restart, and they show up as thumbnails in the **Current** panel;
starred ones are also in **Favorites** (see below), each panel a rail button away.

Click one and it comes back **live** — the controls repopulate with that image's
settings, the picture goes back on screen, and Refine, Hi-res and the sliders work on
it again. Because the panel has been restored to what made the image, an escalation runs
with those settings unless you change them first, in which case it runs with what the
boxes say. That is the point: render a batch, pick the one worth the money, and escalate that
one. The server keeps the last 8 results warm in memory, but an image that has fallen
out of that window reopens from disk just the same.

Flip the toggle above the grid to **Click to delete** and a click *marks* a thumbnail
instead — red frame, red cast — and a `Delete N selected` button appears. Nothing is
removed until you press it, so culling twenty images from a batch is twenty clicks and
one confirmation rather than twenty confirmations. Switching back to **Click to open**
clears the marks.

**Delete all N unstarred** is always beside them, and is the one button on the grid that asks
first: marking is visible and reversible, and emptying the directory is neither. The
Outputs tab has the same controls, working the same way.

**Search, filter and sort.** The row above the grid narrows it as you type: every word
must appear in the prompt, the model's name or the seed. The selects beside it show
one model's pictures, or only what you or the Assistant made, and **Show all** clears
them (the search stays). The sort menu orders by date, model, size or shape. While
anything is narrowing the grid, the count says how many are shown and the delete button
reads **Delete N shown, unstarred**: it deletes only what you can see. Only the sort is
remembered; the search and the filters start empty each time the page loads. The
Outputs tab has the same row, with a filter for pictures, clips and sounds, and ← / →
in the viewer step through only what it shows.

### Favorites

Which is the problem: a grid of every image you have ever made is used by emptying
it, and that takes the good ones with the rest. So every thumbnail has a **star** in
its top-right corner (it shows when you hover; a filled one always shows). Click it
and that work item **moves** to `user/favorite/`; click it again and it moves back.
Clicking the star never opens the image. A starred item stays where it was in the
grid, but it is out of reach: `Delete all` doesn't count it or delete it, and *Click
to delete* can't mark it. So `Delete all` stays the blunt instrument it is, and what
survives it is what you starred.

`user/` rather than `work/` on purpose. `work/` is the directory this program
deletes from — it is cleared of scratch at startup and emptied on request — and
nothing that took a decision to create should live under a sweeper. The same reason
`settings.toml` is there.

**Current** shows everything, starred or not; **Favorites** shows only the starred
ones. A favourite opens exactly as a work item does: the
controls repopulate, the picture comes back, Refine and Hi-res and the sliders work
on it. With the prompt restored as you *typed* it — braces and all, see
[Prompt variables](#prompt-variables) — that is a saved workflow rather than a saved
picture.

On the favourites shelf every star is filled, and **Delete all** is gone, since
emptying that directory in one press is the exact thing it exists to be safe from.
Un-starring a tile moves it back among the ordinary work items. **Click to delete**
on this shelf deletes a favourite outright.

Refined and hi-res results are deliberately **not** archived: those are the expensive
rungs and most of them are experiments. **Save to output**, in Refine & adjust's rail, writes the
picture currently on screen — filters and all — to `work/output/`, with its own sidecar.
It is available for a plain generate too, and you can press it after each of several
refines to keep every step.

Everything else in `work/` is scratch and is still cleared at startup.

## References

With a model that takes reference images — Flux.2 Klein 4B and 9B, FLUX.3 Klein and its base,
MiniMax H3 Image — a
**References** button appears in the Generation section. It opens a small dialog with
four numbered slots (Choose, Upload, drag in or paste); the prompt names them by
number: *"the woman from image 1 wearing the jacket from image 2, in a market"*.
MiniMax H3 Image is shown them as `<Picture 1>`, `<Picture 2>`… in that order, so name them that way, as
sd.cpp's example does: *"the woman in <Picture 1> wearing the jacket from <Picture 2>"*. They
reach sd-cli as `-r`, on the generate only — Refine and Hi-res finish the picture, they
don't redraw it toward a reference. Large pictures are shrunk to the model's size
first, since each reference costs about as much as the image. Picks survive switching
to a model that doesn't use them, and a reopened work item puts its references back.

## Image to image

The Image tab can start from a picture instead of from noise. The **Image to image**
panel holds the slot: **Choose…** picks one of your outputs (everything in
`work/output/` — what you have saved, and what you have uploaded), **Upload…** takes
a file, and dropping or pasting an image onto the tab does the same. An upload lands
in `work/output/` beside your saves, so it is in the picker next time, in the Outputs
tab. **Clear** goes back to text to image.

Anything the browser can open works — JPEG, WebP, AVIF — because the page
re-encodes it to PNG in a canvas before uploading. Nothing in the binary decodes
anything but PNG, and that stays true.

With a picture picked, the panel opens and changes to match: base size and
Output upscale hide, because they describe a render from noise, and two boxes appear
under the picture. The pass runs the Generation panel's **Steps** and **CFG scale** —
all of the steps, with Strength deciding how far up the schedule they start — so a
model's own numbers apply with no second set to keep in step. The panel's header says
*from …* whenever a picture is picked, so a folded slot never quietly turns Generate
into a pass over a picture.

**Strength** is the knob that matters. It decides whether this is a retouch or a
re-render: 0.3 barely moves the picture, the default 0.55 keeps the composition,
the pose and the palette while redrawing the surface in the model's own idiom, and
0.7 and up treats your image as a rough sketch. **Working size** is a ceiling, not
a target — a source already smaller than it is left alone, and a bigger one is
scaled down first. It starts at the model's `hires_max_side` because that is the
same question already answered for this card: a 4000 px phone photo diffused at
full size is an out-of-memory, not a better picture.

Everything else is the Image tab as usual: the same prompt, model, LoRAs and
escalation settings, and the same run panel — *Generate 8* over one picture is eight
seeds of the same transform, a good way to pick the best of several. The result joins
the ordinary ladder (Hi-res, Refine & adjust, Save), and is archived as a work item
with its source, so reopening it puts the picture back in the slot. Reopening one
made from noise clears the slot.

## LoRAs

A LoRA is a small file that patches a checkpoint's weights: a style, a character, a
4-step distillation. Drop them in `models/loras/` — subfolders are fine and are
scanned, so `models/loras/sdxl/` and `models/loras/flux/` work — and they appear in
the **LoRAs** block under the model select on the Image tab. Press **+ Add LoRA**,
pick one, set a strength, add another if you want. `doctor` prints the folder it is
looking in and what it found there, which is the first thing to check if the list is
empty.

**Strength** is the multiplier. 1 is the weight the adapter was trained at, 0.5 is a
hint of it, and negative subtracts — a real technique. There is no limit either way:
slider LoRAs are often published for values like -13.

**A LoRA has to match the family of the model it patches**, and the picker enforces
it. An SDXL LoRA does nothing to a Z-Image, and stable-diffusion.cpp won't say so: it
renders, and the picture comes back as though you hadn't attached it. So each LoRA is
identified the way a checkpoint is — by the names of the weights inside it, never by
its filename or its metadata, which is often wrong (one popular SDXL LoRA calls itself
SD 1.5 in its own header) — and the list offers only the ones that fit. The rest are
hidden, counted in a last greyed line ("12 more not for this model") that points to
**Models › Installed**, where every LoRA is listed with what it is *for*. Switch the
model and the list follows; a LoRA already picked that no longer fits stays on its row
with a line saying why, and Generate refuses it rather
than running without it. A LoRA nothing could identify is offered for every model —
refusing a file that works would be worse. `doctor` prints each LoRA's family.

**Turbo.** Some models have a *speed LoRA*: the model distilled to a few steps. The
MOSS-Image cards on the Models tab fetch one (lodestones' 8-step DMD LoRA, into the LoRA
folder), and with it installed the Models panel shows a **Turbo** switch. On, it adds
that LoRA and sets Steps and CFG to what it was distilled for (8 steps at CFG 1,
against the model's own 50 at CFG 3); off, it removes it and puts the model's own
numbers back. It is on by default and remembered per model in your browser. Removing
the LoRA's row by hand unticks it, and *Save as defaults* never saves Turbo's steps and
CFG as the model's. A reopened image comes back with Turbo as it was made. The Video
tab has the same switch for MiniMax H3 (see *Video*).

The Flux LoRAs are the case where the names say least: Flux.1 and every Flux.2 share
`double_blocks`, so a Flux LoRA is placed by how wide the model it patches is (Klein 9B
and Flux.2 dev are wider) and, for the two the same width, by which blocks it touches —
Flux.1 has 19 double blocks, Klein 4B five. One that only touches blocks both have is
offered for both rather than guessed. A Flux.1 LoRA fits dev and schnell alike.
FLUX.3 has stacks of its own (`txt_mode_blocks`, `content_mode_blocks`), so its LoRAs
are told apart by name, and one fits Klein and Klein Base alike.

What you pick travels with the image. **Refine** and **Hi-res** run the same
adapters, because they are passes over that picture and one that dropped the LoRA
would redraw the surface in the base model's idiom and undo the look — so there is
one picker, not one per pass — unlike the checkpoint, which does get one each.
Naming a different model for a pass does clear them, which is also right: a LoRA
belongs to the base it was trained against.
Reopening a generation from the work-item grid puts its LoRAs back with the rest of
its settings, and they are in its sidecar, so what made an image stays readable.

A LoRA you name but that isn't on disk is an **error**, not a silent omission. That
is a deliberate difference from stable-diffusion.cpp, which warns on its own stdout
and renders happily without it — two minutes spent on a picture that isn't the one
you asked for, with nothing saying so.

You can also still type `<lora:name:0.8>` into the prompt box by hand; it resolves
against the same folder. That route keeps sd.cpp's silent-drop behaviour, since
nothing on this side is looking at it.

## Upscalers

Every render is enlarged on its way to the output size, and the **Upscaler** select
beside *Output upscale*, at the foot of the Generation panel, picks what does it. **FSR (EASU)** is the
default: milliseconds, no file, and it only redistributes the pixels the checkpoint
drew. A **model** draws new fine texture instead — hair, fabric, skin — at the cost of
seconds. **Models → Upscalers** downloads four that run here — 4x-UltraSharp and
4xNomosWebPhoto (ESRGAN), Real-ESRGAN general x4v3 (Compact, fast) and 2xNomosUni SPAN
(a fast 2×) — or drop one in `models/upscalers/` (subfolders work) and it appears in
the select with its architecture beside it; `doctor` prints the folder, what each file is, and
whether it can run.

`.pth`, `.pt` and `.safetensors` all load directly — no conversion and no Python. The
architecture is read from the file's tensor names, never from its filename, and decides
how it runs:

| architecture | runs on | examples | speed |
|---|---|---|---|
| **ESRGAN** (RRDBNet) | sd-cli (`-M upscale`) | `4x-UltraSharp`, `RealESRGAN_x4plus`, `x4plus_anime_6B`, `4x_NMKD-Siax_200k`, `4x_foolhardy_Remacri`, `4xNomos8kSC`, most `4x_*.pth` | seconds |
| **Compact** (SRVGG) | yasdig's own shaders | `realesr-general-x4v3`, `realesr-animevideov3`, most "compact" releases | fast |
| **SPAN** | yasdig's own shaders | `4xNomos8k_span_otf_*`, most `*_span*` files on OpenModelDB | fast |
| **SwinIR** | yasdig's own shaders | `003_realSR_BSRGAN_DFOWMFC_s64w8_SwinIR-L_x4_GAN`, the classical and lightweight releases | slowest — measure it |
| DAT, HAT, others | — | listed greyed out, *not supported* | |

**If you want the best result for the least fuss, pick an ESRGAN.** It is the most
widely trained family by far, and sd.cpp's kernels for it are mature. The other three
run on hand-written compute shaders on the same Vulkan device the post-process uses —
sd.cpp can't run them, and adding them there would mean a patched sd.cpp — and every
buffer they use is freed when the enlarge finishes, so the next diffusion pass has the
whole card. DAT and HAT are transformer upscalers too heavy to be worth it here: minutes
per image. A file that isn't supported is shown in the select but can't be picked, and
a generate that names one anyway is refused *before* it renders.

sd-cli on its own saves your image unenlarged and reports success when it can't build a
model; that is caught and is an **error**.

A model enlarges by the fixed scale it was trained at, 2× or 4×, and the output is
brought to exactly the size the *Output upscale* box asks for: a 4× model at 2× is run
at 4× and reduced with Lanczos (the usual way to use one, and supersampling in its own
right), and a 2× model at 3× is finished by EASU. So the size quoted under the box is
the size you get, whichever upscaler you pick. Set the box to 1 and nothing runs at all.

The choice is saved with the image, so reopening a work item restores it, and the
Settings tab has a default for it. It applies to the first enlarge only; the hi-res
pass and *Enlarge frames* still use EASU.

**Checking a new model file**: `yasdig upscale in.png out.png <file> 4`, at the
model's own scale. Besides the time, it prints a **consistency** figure — the result
shrunk back by 4 and compared with the input, in dB. An upscaler that works lands above
30 dB, because shrinking its output gives back what went in; one that is broken, or a
file that isn't what its tensor names claim, lands far below. `yasdig sr-selftest`
checks the shader operations themselves against reference implementations, and prints
how fast the GPU runs them.

## Outputs

The third tab is `work/output/` as a gallery: everything you have saved, and everything
you have dropped in, at whatever size it was saved at. It is the one tab with no
controls — click a thumbnail and the **Refine & adjust** dialog (see *Refine*) opens on
it full size, and **←** / **→** step to the previous and next image with the dialog
left up. A focused slider keeps its own arrow keys, so click the picture to hand them
back to the gallery.

**Save changes**, at the bottom of the panel, writes what is on screen back over the
picture — the sliders, a crop, a Refine or an Extend alike — and the tile stays where it
was in the grid. The viewer holds the picture as it was when you opened it and the sliders
work on that, so saving twice doesn't grade on top of the first save, and **Reset**
then **Save changes** puts the original back — until you open another picture.
**Save as new output**, above it, keeps the original and saves the edit as a new file
beside it. Closing the dialog or stepping with **←** / **→** with an edit that isn't
saved asks first, so an edit isn't lost by accident. While a pass runs on the picture,
**←** / **→** wait for it.

The same **Click to open / Click to delete** toggle and stars the work-item grid has
are on this one, and behave identically: a click marks, `Delete N
selected` removes the set, and **Delete all N unstarred** deletes everything that isn't
starred, behind a confirmation. Deleting the image the viewer is showing is safe — the server is holding
a copy of it in its scratch dir, so the sliders and Save keep working; it just has
nothing to go back to.

**Current** and **Favorites** flip the gallery, as they do for work items. The star
**moves** an image to `user/favorite_outputs/`, so `Delete all` and the clear-on-close
settings can't reach it, and it stays in Current's grid; un-starring moves it back.
On Favorites, *Delete all* is gone. A favourite opens in the same dialog,
and can be picked as an *Image to image* source — the picker
behind **Choose…** has the same Current / Favorites toggle. A new save never takes
the name of a favourite, so one name always means one picture.

A **sound** you uploaded for a video shot is a tile here too — a note and its length.
A click plays it (and a second stops it); it is deleted and starred like a picture.

Refine, Edit, Extend and Scale work here too, on the opened file: it already has its
grade and its sharpening in the pixels, so the sliders start at zero, and a pass over
it is a choice you make, like picking it as a source. **Refine with**, at the top of the
panel, is the model the passes run on, starting at the one that made the picture (or,
for an upload, the one picked on the Image tab). Hi-res stays on the Image tab; to
start a real pass from a saved picture at a strength you choose, pick it in the
**Image to image** panel.


## Cast

The **Cast** tab keeps someone or something under a name — a character, a place, a
prop — so a picture or a clip can have them again. Each entry is a name, a **look**
(how they look, in words), a picture, and for a character a turnaround sheet, a
voice recording and **How they speak** in words (*"a man of sixty, low and dry"*):
Enhance puts those words into every part the character talks in, so each part voices
them alike — on MiniMax H3 the recording is followed instead, when there is one. A film
the Assistant writes gives each character who talks the same words, in the Cast panel's
card. They live in `user/cast/`, one folder each, which nothing sweeps: *Close
server*'s clear never reaches them, so there is no Favorites shelf here. The tab lists
them by name; the search row under the kind buttons finds one by its name, look or how
they speak, and sorts by name, newest or oldest.

**New cast…** opens the cast editor. Give it a name and write the look starting with
that name — *"Elias is a weathered cowboy in his late 40s, with a lean but strong
build…"* — then **Draw**. On a model that follows reference pictures (the Kleins), a
character gets a **turnaround sheet** first — front, three-quarter, side and back — and
the picture is drawn from it, so the two are one person. **Draw again** adds another
try to the strip under the picture rather than replacing it; click a try to pick it.
**Save** keeps the picked one and drops the rest; **Discard** (or closing, which asks
first) drops them all. **Choose…** and **Upload…** use a picture of your own instead.
Save waits until there is a picture: an entry is always saved with one.

The picture is drawn from the look, framed for the kind: a character alone and whole
on a plain background, a place as a wide view with nobody in it, a prop on its own.

Two saved entries never share a name, since that is how they are found.

**In a picture**: the Image tab's Prompts panel has a **Cast** row under the prompts.
**Add cast…** picks someone (or makes them), and the prompt names them in plain words —
*"Elias lights a cigar while looking at Sally."* A name you write that is in your cast
but not picked is offered under the row, as an **Add Elias** button. Each chip has two
ticks:

- **Words** — their look goes before your prompt, a paragraph each, so the model is
  told who Elias is. The box keeps your short sentence; the work item's prompt is the
  whole text that ran.
- **Picture** — their picture is a reference the model follows (a character's
  turnaround sheet when it has one, which shows every side). Only on a model that takes
  references (the Kleins), only from noise, and it shares the four reference slots with
  the References dialog.

Reopening a picture puts the chips back beside the short prompt. If one of them has
been deleted from the cast since, the prompt that ran comes back instead, every look
written out, and no chips. A PNG carries the cast by name, and dropping it here finds
them in your cast by the same names.

**In a clip**: every **Choose…** that picks a picture or a sound from Outputs — a
shot's references and sounds, a first frame, the References dialog — has a **Cast**
source beside Current and Favorites. Picking an entry hands over its picture (or, for
sounds, its voice) as an output copy, made once and kept in Outputs. A character picked into a
shot's References brings their voice too: it is added to the shot's Sounds as their
voice, and their name goes in the picture's name and in *Who is in it*. A voice picked
in Sounds from the cast gets *Voice of* filled in the same way.

Without a film, the Video tab's **Cast** panel is the clip's cast: whoever the shots'
references name. Its **Add from cast…** puts a saved member on every shot that starts
fresh — shot 1 and each cut — as a reference, a voice and a name; **Remove** takes them
off every shot. That works on MiniMax H3, the model that follows references.

**In a film**: the Video tab's Cast panel has **Add from cast…**, which brings a saved
entry into the Assistant's film with its look, picture, turnaround and voice — the film
never draws them again. Each member has **Save to cast…**, which opens the cast editor
filled from them. And the Assistant knows your cast: a storyboard that has Elias in it
uses your Elias — the name as you saved it, the look word for word, and the pictures
and voice with them.

**Made by the Assistant**: ask it for one — *"make me a character: Elias, a weathered
cowboy"* — and it writes the name and look and draws a try. The cast editor opens on
it, so you can draw again, pick, edit the words or save. Ask for a change (*"make his
hat red"*) and it draws another try into the same entry; your own edits to the words in
the editor are what it changes. Naming someone already in your cast changes that
entry, still only when you press Save. The Assistant never saves. Settings → Agent →
*Make cast members* turns it off.

From any picture, **Save as cast…** in the Refine & adjust dialog's rail opens the
editor with that picture, as you see it, ready to be named.

The tab has the grids' **Click to open / Click to delete** toggle, and **All /
Characters / Places / Props** filter it. Each try is a generation like any other, so
it is also in the Image tab's Current grid.

## Refine

A click on the picture — or a picture opened on the Outputs tab — opens **Refine &
adjust**, the one place an image is finished: the picture, nearly full screen, with a
narrow **rail** down the left. Each rail button opens a floating panel over the
picture: **Refine** (and Edit), **Hi-res**, **Extend**, **Scale** (Scale and Crop), **Adjust** (Tone, Colour, Detail — see *Postprocessing*), **Brushes**,
**Selection** (the area and its colours), **Text** and **History**. A panel's buttons stay at
its foot however far you scroll it, the main one in amber. Open as many as you like;
drag one by its title bar to put it anywhere, and it stays there next time
(double-click the title bar to put it back). A dot on a rail button says its panel has
something in effect — a painted mask, a moved slider, brush strokes — even while it is
closed. The rail's foot has Fit / **1:1**, **Download** and, from the Image tab, **Save
to output**; **Apply adjustments** is History's main button. Progress, the live
preview, Stop and any error appear in a card at the lower left.

Each pass panel ends with its own **Prompt for this pass**, above its buttons. The
Refine and Hi-res panels show the same settings as the Image tab's Refine pass and
Hi-res pass panels — model, steps, CFG, strength, prompt — and they are the same
values: change one here and the Image tab says so too. Edit has its own instruction
box, and Extend its own prompt (blank continues the background).

**Hi-res** enlarges the picture and adds detail at the new size — do that first, since
it re-draws the whole picture lightly and would partly undo a refine made before it.

The picture under the pointer belongs to whichever of the Refine panel (its mask),
Crop, Selection or Brushes is open — opening one closes the others. With none open, a drag pans at
1:1; the middle button or Space+drag always pans.

What the Refine panel's button does depends on the mask:

- **Nothing painted — Refine image.** A light img2img pass over the whole picture, at
  the Refine pass's steps and strength: detail and texture rather than new content.
- **Something painted — Refine area.** Only the painted part is redrawn. It is cut
  out with a margin, enlarged to the model's own size, redrawn, shrunk back and blended
  in, so small things come back *sharper* and every pixel outside keeps its exact
  value. It works on every model, not just inpainting checkpoints. **Strength** for
  an area is its own (0.5 keeps the shape and fixes the detail, 0.8 replaces it, 0.95
  starts over), and **Edge softness** is how far past the paint the new pixels fade
  into the old.

- **Scale** makes it smaller or bigger with no diffusion. Smaller (0.25×–0.75×, or
  **Width…** for an exact width) is instant, rounded down to a multiple of 8 pixels.
  Bigger (1.5×–4×) is FSR or any runnable model from `models/upscalers/` (the same
  choice as *Output upscale*). It draws nothing new, so unlike Hi-res it can't undo a
  refine — make it the last step for a bigger file, or scale and then refine to add
  detail at the new size. A painted mask scales with the picture. When a pass runs
  out of memory, the box offers **Scale down to 0.75× and try again**.

Each pass can be given its own prompt ("sharper fabric texture", "an open hand").
Blank uses the Refine pass prompt from the panel on the left, then the image's own
(Hi-res uses the Hi-res pass panel's); the image keeps its prompt either way, and the History says what each
step was asked. Right-drag erases, and the mask only shows while the pointer is over
the picture.

**Compare** (or **C**) puts an earlier step on the left and the image now on the right,
split by a line you drag; *Compare with* picks the step. Both halves carry the same
grade and sharpening, and a smaller earlier step is stretched to the same box, so what
you see is what the pass changed.

**Edit** (Flux.2 and FLUX.3 Klein and MiniMax H3 Image images; its own panel, shown only for them) changes the whole
picture by instruction, with no painting: type what to change — "make it night", "remove the hat" — and press Edit.
The image goes to the model as reference 1 and any References picks follow it (the
panel's **References…** button opens the same dialog as the Generation panel's), so the
picture is kept and what you asked is changed. It runs at the image's shape at the model's
own size (1024 for Klein) and is scaled back up — an edit costs the render's tokens
plus the reference's, and at 2048 that ran Klein 9B out of memory — so a Refine image
afterwards brings a large image's detail back. A History step like the rest.

**References in Refine.** On a model that takes references, the Refine panel has a
**References…** button too, and **Use with Refine**: ticked, a Refine — the whole
picture or a painted area — follows the picks, so you can paint over a jacket and ask
for "the jacket from image 1". Unticked (the default), a Refine never sees them: a
finishing pass shouldn't drift toward the pictures the image was generated from.

**Rescale with Edit**, in the Edit panel, gives it a new shape: pick sides
(← ↑ ↓ →) and an amount and the button becomes **Edit and rescale**. The model redraws
the whole picture to fill the bigger frame — "the same room, wider". It is a
re-imagining, nothing pasted back, so faces and small detail can change; when the
picture must stay exactly as it is, Extend.

**Extend** grows the canvas on the sides you pick (128-512 px each) and draws what lies
beyond them, on any image — SDXL, Klein, an upload. It uses **FLUX.1 Fill**, a model
trained to continue a picture from a mask, and turns on by itself once one is installed
(Models → FLUX.1 Fill, about 12.7 GB at Q8 plus Flux.1's three shared parts);
without one the group is greyed out with a link to it. Each side is its own Fill pass
at the Fill model's full size — left and right first, then top and bottom across the
new width, which draws the corners — and only the strips are drawn: every pixel you had
keeps its exact value beyond the Edge softness blend. A blank prompt continues the
background; the image's own prompt names the subject and would draw it again in the
strip, so type one only to put something particular there. The image keeps its own
model for any Refine afterwards. FLUX.1 Fill dev is under the FLUX.1 [dev] non-commercial
licence; check the card's link.

Every pass — Refine, Refine area, Hi-res, Edit, Extend, Scale — is a step in the History, as are a crop and an Apply, with a thumbnail
each. Click one to go back (or Ctrl+Z / Ctrl+Shift+Z): fixed the fingers, ruined the
hat, step back to the fingers and try the hat again. A new pass from an earlier step
replaces the ones after it. An image keeps its last twelve steps and always its
original. **A work item remembers its edits**: switch to another and back, or close
the server and come back tomorrow, and its History, sliders, selection and brushes are
as you left it — every step is saved beside the item (`work/workitems/<id>.edits/`,
moved with it when starred, deleted with it). The painted Refine area and the Edit,
Extend and Text boxes are not kept. Compare shows an
earlier step of another shape (before an Extend) whole inside the frame.

If Yasdig can't read a work item's saved edits, it opens the original and shows
a warning. The old history stays untouched and automatic saving pauses for
that item. Use **Save to output** before leaving to keep a copy of any new work.

For a batch, *Run after each image* in the Hi-res pass and Refine pass panels runs them on every image
with the prompts from the Hi-res pass and Refine pass panels; a `{variable}` in them
rolls per image.

## Escalating with a different model

**Hi-res model** and **Refine model**, at the head of the Hi-res pass and Refine pass panels, run
that one pass on a checkpoint other than the one the image was made with. Leave
either on *same as generated* and that pass doesn't change. Picking one fills its
fold's steps, strength and CFG from that model's own settings, since the pass runs
on them; the boxes can then be changed as usual.

Two pickers rather than one because the two passes are not the same job: hi-res
is inventing detail at a size nothing has drawn yet, refine is tightening what is
already there. Draft fast on a Turbo checkpoint, enlarge on one that holds
structure, finish on one that draws surfaces well.

Naming a second checkpoint costs no memory. Every pass is a separate `sd-cli`
process that loads its weights and frees them when it exits — the pipeline
already reloads the *same* file once per rung — so the only cost of a second one
is re-reading it from disk when it has fallen out of the page cache.

They are there because a checkpoint is a setting of the pass *about to run*, not
of the one that already ran — which is the same test `steps` and `cfg_scale`
fail, and why those stay retained. The pair is stored with the generation too, so
reopening a work item brings back what you meant to finish it with along with
everything else.

The swap is **wholesale**: the chosen model brings its own refine and hi-res
steps, strengths, CFG, hi-res budget and slider starting points, and the
boxes in the panel are then applied on top — which is what you'd expect, since
picking a model for a pass refills that pass's boxes from it. The two
model choices themselves survive it, being no checkpoint's to state. It also
means the buttons re-derive from the new model: picking one with
`hires_steps = 0` puts 0 in the Hi-res steps box, which greys out the Hi-res
button, and one with a smaller `hires_max_side` may say the image is already
past its budget.

## Batch and loop

The Generation panel is about the *run* rather than the image. The Generate button is
in the bar pinned to the bottom of the window — with the seed, Cancel and Stop, the
progress line and the live preview above it — so it is in reach however far you have
scrolled the settings, and a job starting or finishing never moves the prompt you are
typing in. Set **Images** to a number and
the button says `Generate 4`; the images are produced one at a time and each
appears as it lands, so you can watch the batch fill the work items strip rather
than waiting for the lot. Tick **Until stopped** (at the rail's foot) and the button
becomes `Start loop generation`: it ignores the count and keeps going until you press
**Stop job**, which finishes the image in flight and then ends the run (it only shows
for more than one image). A loop **follows the panel**: change the prompt, the model or
any setting while it runs and the next image uses it ("Loop updated" under the
button); the image already drawing finishes as it started. There is one loop at a
time — starting a loop while one runs just hands it the panel at once. **Cancel generation**, beside it, throws the image in flight
away and moves on to the next one in the run — a single image simply ends; on a Refine
or Hi-res pass it cancels that pass and leaves the image as it was.

Generate **queues** the run on the server, and stays pressable: press it again — with
other settings, another model — and that run waits its turn behind this one. While
anything is queued, a green **Jobs (n)** button sits at the end of the tab row; it
opens a list of what is running and waiting, with a **Stop** or **Remove** on each (both
ask first). A red **!** on it means a loop is in there. A loop never hogs the queue:
after each of its images, anything queued behind it runs first. **Refine** and
**Hi-res** pressed during a batch run between two of its images rather than after the
whole batch. Conversions queue the same way.

Downloads from the **Models** tab have a button of their own beside it, **Downloads**,
with how far along they are and how much is left. Three files download at once. Its
list has a **Cancel** for each file (what it has fetched is kept, so Download on the
card picks up where it stopped), and a failed file's reason with **Retry** and
**Dismiss**.

The run belongs to the server, not the page: switch tabs, edit outputs in the viewer
(which never waits on the queue) or reload, and it carries on — the Image tab shows its
newest image when you come back.

While anything is rendering, the line in that bar counts the steps as sd-cli
reports them — `Image 2/4 · Step 7/20 · 1.23s/it`, or `Loading weights 18/50 ·
412.00MB/s` before the denoising starts. It is polled from `GET /jobs`, which is
answered off the job queue, so it keeps moving during a render rather than arriving
once the render is done.

Under it, a **live preview** shows the picture forming, updated every step — enough
to see a wrong composition, a wrong subject or a LoRA doing nothing a few steps in,
and press **Cancel generation** instead of waiting out the render. It is sd-cli's `--preview proj`:
a fixed projection of the latent to colour, so it costs no extra download and works
for every image family, but it is 1/8 of the render's size and shows composition and
colour rather than detail. Generate, *Image to image*, Refine and Hi-res all show one.

A pinned seed **advances by one per image**, so a batch of eight isn't eight copies of
the same picture; the first image is exactly the seed you pinned. `-1` keeps drawing a
fresh seed per image, as always.

Three optional steps run on each image as it lands, all off by default, in this
order:

- **Hi-res pass** — *Run after each image* at the top of the Hi-res pass panel, at
  that panel's **Hi-res scale** (1 to 4, so 2.5 is fine).
- **Refine** — the same box in the Refine pass panel; after the hi-res pass, for the
  reason the buttons are in that order.
- **Save Output** — in the rail, above *Until stopped*: writes the finished image to
  `work/output/`, so a run can fill a folder without a click per image.

They apply to a run of one just as much as to a batch, which is how you queue a single
generate-and-refine and walk away. Both passes read the same boxes the buttons
do, and a run takes them as they are **when you press Generate** — so you can queue a
run, change the boxes and queue a different one.

Any failure stops the run and reports it beside the controls — whatever killed image 3
would kill image 4 as well. Everything generated up to that point is still in the grid.

Two things worth knowing before leaving one unattended. **The queue lives in the
server's memory**: closing the tab doesn't stop it, but *Close server* (or quitting
yasdig) drops whatever is still queued. And every generation is archived, so an
overnight loop writes a few MB per image into `work/workitems/` — delete what you
don't want from the grid. Only the newest image per place it is shown is kept warm, in
`work/current/`, which is emptied on start and on *Close server*: a refined or hi-res
image you want to keep is one **Save to output** away (or tick **Save Output** in the rail).


## Video

The Video tab makes videos with Wan 2.2 (TI2V-5B, the I2V-A14B pair), Wan 2.1 VACE
and dense models, MiniMax H3 (with sound), and LTX-2.3 and LTX-2.5 (with sound). Get
models has cards for the first two, H3 and both LTX releases. Like the Image tab it is
a rail of panels over the picture: **Storyboard**, **Info**, **Current**,
**Favorites**, the **Assistant**, and **Cast** on a model that follows reference
pictures (H3) or while a film's chat is open. At the rail's foot are **New video**,
**Save** and **Generate video**. While a shot renders the status card loops a blurry
preview of it, and you can open other videos and set up the next one.

**Turbo (MiniMax H3).** The H3 card also fetches an 8-step DMD LoRA made for the
pruned H3 files, and with it installed the Generation panel shows the Image tab's
**Turbo** switch: 8 steps at CFG 1 instead of 20, with a little less detail. A LoRA
for H3 whose tensor names sd.cpp can't place (larryvrh's original turbo is one: it
would load and change nothing) is listed greyed out, with the reason.

**LTX-2.3 and LTX-2.5.** One 22B model that makes the picture and its soundtrack
together, at 24 fps; frame counts round to 8k+1 (33, 121, …) and sizes to multiples
of 32. The cards fetch the *distilled* checkpoints, which run 8 steps at CFG 1 on a
fixed schedule; set other steps and it runs the ordinary schedule instead. 2.3 uses
a Gemma 3 text encoder plus a separate text projection file; 2.5 uses Lightricks'
Gemma 4 with the projection inside (a stock Gemma 4 won't do, and is listed greyed
out). The 2.5 card fetches a Q4_K_M of that encoder; a bf16 copy can be converted to
q8_0 on **Models → Convert**, and either works. 2.5's default video VAE decodes by
diffusion, which sd.cpp doesn't run: use the `-conv` VAE the card fetches. LTX reads
at most 1024 tokens of prompt (a part's words with its scene's description); past that
it ignores the prompt and makes an unrelated clip, so on LTX each part's prompt shows a
count in its corner, out of 3200 characters, which turns red when over. **Hi-res ×2**
(Generation panel, LTX only) draws at the size you set, enlarges the latent with LTX's
latent upscaler and refines it at twice the size in the same run — far cheaper than
drawing big from the start. 640×352 with Hi-res comes out at 1280×704.

**When LTX-2.5 ignores the prompt.** On some pairs of seed and length, LTX-2.5
distilled draws something unrelated to the words — a man talking to camera, someone
chopping vegetables in a kitchen — while the same words at another seed or length come
out right. It is a known fault in stable-diffusion.cpp
([#2220](https://github.com/leejet/stable-diffusion.cpp/issues/2220)), not in your
prompt or the encoder file: give the shot a new seed, or change its length by one
step, and generate it again.

### The storyboard: Video › Scene › Shot › Part

A model of this size runs out of memory a few seconds in, so a video is built from
pieces, in the **Storyboard** panel:

- A **Video** has a **Title** and a **Generation** button under it: the model, its
  files, LoRAs, the size, frame rate, Hi-res, steps, CFG, sampler and the *Advanced*
  fold (flow shift, the high-noise expert's steps, memory). Every shot is made with
  these, so the shots join.
- A **scene** is one place and time. Click its name for the **Scene** panel: *What
  happens* (a short header), the **Scene description** — who and where, and the look:
  it is put in front of every part of the scene's shots, and its `{variables}` roll
  once for the scene, so a rolled character stays the same — and the **Negative
  prompt**. **+ Scene** adds one; ↑↓ move it; × deletes it.
- A **shot** is one camera run. Between two shots is a cut: the next starts fresh. **+
  Shot** under a scene adds one; ↑↓ move it, across scene edges too; × deletes it.
  Click a shot to put it on the stage and open the **Shot** panel. Each shot has a mark:
  ✓ generated, ↻ outdated (made before its scene or the video's settings changed), ✎
  changed since it was made, ○ not generated, … generating.
- A **part** is one run of the model inside a shot, side by side in the Shot panel:
  its own **Seed** (-1 picks one), **Frames** (rounded to what the model allows) and
  **Prompt**. Each part after the first goes on from the last frame of the one
  before. A part is conditioned on **its own words** after the scene description, so a
  line spoken in part 1 is spoken once — say only what happens in it. Part 1's **Start
  from image** (from your outputs, an upload, a drop or a paste) is the shot's first
  frame; without one the model runs as plain text-to-video. TI2V-5B, A14B, H3 and LTX
  go on from a last frame; the others make one part per shot.

Only one frame carries across a part's seam, so motion can change direction there, and
a face that leaves the picture and comes back is drawn anew: write parts that agree. A
cut is the place to change camera, place or who is in view.

### Generating

**Generate video** on the rail draws every shot that isn't done, in storyboard order,
one at a time. **Generate scene** under a scene does the same for that scene, and
**Generate shot** at the foot of the Shot panel for the shot on the stage. Stop on the
rail ends the run and every video job behind it; the shots already made stay.

**Cheap first, then good.** After a render every part shows the seed it was drawn with,
and the parts the shot already has are ticked green. Change one part's seed, length or
words and the Shot panel's button becomes **Redo from part k**: it keeps the parts
before it and draws that one and every one after it again, from the last kept frame,
with the shot's own model and settings. Add a part under a whole shot and it becomes
**Generate shot — N more parts**; the × on a shot's last part cuts it off and leaves its
text in place. So: draft at a few steps, fix each shot until it works, then raise the
steps and generate again — the same seeds, drawn properly. A shot drawn again keeps its
old frames until the new ones are done.

**The video's settings ask first.** Once a shot is generated, the model, size, frame
rate and Hi-res belong to the whole video, since shots made differently can't be joined.
Changing one asks first, saying that the shots already generated would need generating
again; say yes and they are marked outdated, and Generate video makes them again;
cancel and the value goes back. A generated scene's description and negative ask the
same way on the first keystroke. Steps, CFG, LoRAs and memory are free to change.

**Flow shift for this shot**, under its parts, overrides the video's flow shift (in
Generation › Advanced) for one shot. Changing it draws the shot again whole.

**Saving.** A new video is saved the first time you generate it, press **Save**, or add
a shot or a scene; from then on it saves itself as you change it, and edits you haven't
generated yet are kept with each shot, so a reload or another browser shows them. A
video saved without generating waits in Current marked **Not generated**. **New video**
starts an empty storyboard; the one open stays in Current. Clips made before the
storyboard are converted the first time this version starts: a clip becomes a video,
split into shots at its cut marks.

### First frames, references and sounds

**A shot from a picture.** Any shot's part 1 can **start from an image**: a keyframe you
drew on the Image tab, which is how a TI2V-5B or A14B video changes scene. With MiniMax
H3 a shot that starts fresh may instead follow up to four **reference pictures** (a
face, a costume, a place) from your outputs or an upload — say in its prompt who is
who, or name each in the References dialog. Not both on one shot: sd.cpp can't give H3
references and a starting frame at once, which is also why a later part takes none.
Other models have no references.

**Sounds.** Where an H3 shot may take references it may also take **sounds**, when the
model has its audio VAE: *Sounds…* picks up to three from your outputs or uploads one —
a voice to speak in, a sound to match — 15 seconds in all, each at least 2 (MiniMax's
limits). Name them in the prompt as `<Audio 1>`, `<Audio 2>`: "the woman speaks in the
voice of `<Audio 1>`". Any sound the browser can play uploads; it is kept as a 32 kHz
stereo WAV, cut to 15 seconds. A sound can be named as someone's **voice** in the
Sounds dialog, by the name its speaker has in *Spoken* (below). H3 comes as two files
with the same shape, so yasdig can't tell them apart: the Models tab has both, and the
**Ref2VA** one is the one MiniMax made for following references — pick it for shots
that do.

**What is said, heard and scored (MiniMax H3).** With its audio VAE, an H3 part also
has **Who is in it** (a chip per name: type one, or *Add cast…* — on a shot that starts
fresh that brings the member's picture as a reference and their voice as a sound; on
LTX and Wan the row is there too, names only, and Enhance writes in each saved member's
look and how they speak),
**Spoken** — one line each, `Mara: Who's there?`, with `(voiceover)` after the name for
a voice heard over the shot with closed lips, and a language other than English the
same way, `Leo (Danish): Hej.` — **Sound** (empty is silence) and **Music** (only the
audience hears it; empty is none). yasdig writes these into the prompt layout
MiniMax's own guide sets out, and says who stays silent, so H3 doesn't invent a
narrator, a score or a closing sentence. A part with none of them filled is sent as
typed.

### Enhance

**Enhance** under a part's prompt writes it out in full for the video's model, knowing
the scene description, the parts around it, its first frame (when the agent's model can
see), who is in it and their looks, and how long it runs. Video models fill whatever a
prompt leaves open, and LTX makes the sound from the same words — "a man sings opera"
can come back as a woman talking. So on LTX it writes one paragraph with the action, the
camera and every sound: who speaks, word for word and in what voice, singing, the
sounds of the place, music only when you asked. On Wan it writes picture and motion
only. On H3 it writes what is seen, keeps names as they are (they are matched to the
references), leaves Spoken, Sound and Music to their fields, and fills an empty Sound,
and an empty Spoken with the lines your words have someone say. It adds no one your
words don't put there: an empty street stays empty. Ctrl+Z puts your words back.

A part is written to belong to the same video. Enhance shows the agent the scene's
first part, the shot's first part and the part before — for a shot's part 1, the last
part of the shot before it — and asks it to keep the place, the light, the time of day
and how people look unless the part's own words change them. A shot's last part is
also shown how the scene's next shot begins, and leads into it: a shot you put first
sets up the place and weather the next one opens in, without borrowing its people. A
part that another follows ends with everyone in it in view: the next part knows only
that last frame, so a face turned away or framed out there would come back as someone
else's. **Enhance every part**, at the foot of the Shot panel, does a shot's parts in
order, each waiting for the one before. Stop ends it where it is: the parts done stay
written.

### From the Assistant

Ask the Video tab's Assistant for a short film and it writes it as a video of its own,
on the video's model. If that model can't make one (narrated stills, VACE), the chat
asks which installed model to use, one button each, with the one it recommends for your
story marked; nothing is written until you pick. It writes scenes, shots and their
parts into the storyboard, and the cast into the **Cast** panel: who each one is, how
they look, their picture and, on H3, their voice. To work on a video you made yourself,
open it and start a new chat beside it: the chat takes the open video as its film on
your first message ("change the man in shot 2 into an old woman").

The film's video is an ordinary one: edit it, reorder it, generate it as you would any
other. The agent sees the storyboard as you left it on every turn, and names shots the
way the storyboard numbers them ("Scene 2 · Shot 1"), so say "shot 2" as you see it.
When you ask for a change it rewrites only what it means to change:

- **Your words stay yours.** A part you wrote or changed is marked as yours. The agent
  can change it when you ask, but a shot of yours it leaves out of its answer is kept,
  and a part of yours that a rewritten shot drops is named in the chat.
- Only a shot the agent wrote, and you haven't touched or generated, is removed when it
  leaves it out, and the chat says which.
- A generated shot it rewrites keeps its frames and shows as changed until you generate
  it again. A shot drawn again keeps its first frame and picks.
- The settings are the video's own: what you set in Generation stays, whichever video
  is open when you send.

On H3, *Who is in it* on a shot's first part decides which of the cast's pictures and
voices that shot follows; on Wan and LTX the names the agent gave each shot are words
for Enhance and only pick the pictures its first frame is drawn from. The Cast panel's *Draw the cast*
and the Shot panel's *Draw the first frames* draw them (optional), and a shot's first
frame can be drawn again, removed or replaced with your own. Each new or changed part
is written out in full for the video model as soon as the storyboard is written
(*Enhance*, above), one at a time; the agent keeps its own short words for its next
rewrite, and the first frames are drawn from those. If enhancing fails, the parts stay
as the agent wrote them, with a note. While the agent works on the chat, its video's
storyboard and Shot panel wait for it.

### Playing, Current and Favorites

The stage plays the **whole video**: every generated shot in storyboard order, one
after another, each with its own sound. A strip under the scrubber shows the shots,
each as wide as it is long; click one to jump to it. Clicking a shot in the storyboard
puts the playhead at its start. Videos don't play by themselves: press Play.

Every video is kept in `work/videos/` and listed on the **Current** panel, the Image
tab's way: click once to open it, again to open the video dialog; *Click to delete*
marks videos for *Delete N selected*, and *Delete all unstarred* clears the shelf. The
**star** on a tile moves a video to `user/favorite_clips/`, where Delete all and Close
server's clear never reach it; it stays in Current and shows on **Favorites** too.
Nothing goes to Outputs on its own. Both panels have the work items' search row: by
title, a shot's words or the model, filtered by model or by whether anything is
generated yet, sorted newest, oldest or by title.

### The video dialog

Click the picture on the stage. *Enlarge* runs FSR over every frame of every shot into
a new version of the video (sharpness and clarity are fixed kernels, so they don't
flicker), or, with an LTX model and its latent upscaler installed, **LTX**: each shot
is redrawn at twice its size by LTX from its own words — any video, Wan's and H3's too.
It sees all of a shot's frames at once, so the new detail holds still instead of
flickering. *Strength* is how much it redraws (0.3–0.5 keeps the video, higher invents
more); the sound stays the video's. It is slow and heavy on memory: a long or large
shot may run out, and *Stream from SSD* on the LTX model is the first thing to try. A
version covers the shots it was made from; change a shot and that shot drops out of it,
and *Enlarge the N shots this version doesn't cover* finishes it.

*History* lists the original and each version — click to show one, *Compare* to split
the frame between it and the original — and *Save to output* writes the version on
screen, every shot joined, to the output folder, where it shows in Outputs with a play
mark and opens in the same dialog. Opening the dialog stops the stage's player.

**Download** (in the dialog's rail, for a saved video too) makes a file to share of the
version on screen, encoded by your browser, so it offers what the browser can make:
**MP4 (H.264)** plays everywhere, Discord and phones included; **WebM (VP9)** nearly
everywhere; **MP4 (AV1)** is smallest, for newer players; **GIF** loops on its own in a
chat, without sound, at most 480 px wide; and **AVI (original)** is the file yasdig
keeps. *Under 10 MB (Discord)* sizes the file for Discord without Nitro — a long video
then looks soft, and *Half size* helps. The sound goes in as Opus, which some Apple
players skip. Firefox on Linux may have no H.264 encoder; Chrome has.

### Narrated stills

A video made of pictures you already have, with a voice reading over them: picture 1
while the voice explains one thing, picture 2 while it goes on. Get **Models → Voice
models** (Chatterbox Turbo for English, Chatterbox Multilingual for 23 languages, or
Qwen3-TTS — run by llama.cpp beside the Assistant's models), then pick
**Narrated stills** in the Video tab's model list. A shot is one picture, and its parts are
read over it in turn — a new picture is a new shot on the storyboard. The Generation panel holds the size, the fps, the **Language** (on a model
that reads more than one) and the
**Default voice**: a 2–15 s recording of the voice to read in, a sound in Outputs or a
cast member's voice. *Save as defaults for this model* keeps it. Each part has:

- **Picture** — on part 1 only: an output, a cast member's picture or an upload, picked
  like a first frame. Every shot needs one. It is fitted inside the video's size on
  black, never cropped.
- **What the voice says** — read as written, in the panel's **Language**. Long text is
  fine: it is spoken a few sentences at a time and joined, and the picture stays up as
  long as the words take, plus half a second.
- **Voice…** — a voice for this part alone, instead of the default (*Add cast…* on the
  part takes only the member's voice). With no voice anywhere, Chatterbox reads in a
  voice of its own; Qwen3-TTS makes one up, a different one each part.

Generate reads every part in one run. Each part has its own seed, so *Redo* on a part
with a new seed is another reading of the same words. More parts, the ×, Download,
*Save to output* and Enlarge work as on any shot; Enlarge sharpens each picture once.

## Story

The **Story** tab turns a written story into a video: a voice reads it word for word, and
the picture changes with every paragraph, or every 3–4 seconds (**Pictures change**). It needs an image model, an
**agent model** (it finds the cast and describes the pictures) and a **voice model**, all
from the Models tab. An image model that takes references keeps faces most alike; the
list says which do. The Image tab isn't touched: pictures use the model's own saved
settings. **LoRAs** under the model draw every picture and every new cast member in one
look (a trigger word goes in the style); the model's Turbo LoRA is used beside them.

One amber button does the next step, and it stops twice for you:

1. **Find the cast.** Paste the story, say the style ("watercolour"), press the button.
   Anyone the story names who is already on your Cast tab is used as they are; the rest
   are described and drawn. **Check them here**: change a name or look, draw again, pick
   an earlier try, swap in or add someone. *Approve* saves the new ones to your Cast tab.
   *Draw again* works on a saved one too, in this story's style and LoRAs: its picture on
   the Cast tab changes only when you press *Use new picture*.
2. **Read the story.** The voice reads it, and it is cut at each paragraph (one of a word or two
   shares the next one's picture; split a long one with *More…*), or every 3–4 seconds
   where sentences and clauses end. Changing this later reads nothing again, and the
   pictures you had come back if you change it back.
   Each picture gets a description (how it is framed, what happens, the place around it
   and its light, and anything that no longer looks as the cast says), and three spread over the story are drawn to show the
   look. **Check them here**: every description can be edited, its cast ticked, two
   pictures joined or one split. The button says how many are left and about how long
   they take.
3. **Draw.** Small and quick, one after another; other jobs get their turn between them.
   *Stop* keeps every finished picture and the button goes on from there. The story can
   be played while it is being drawn.
4. **Escalate.** *Redraw* what you don't like, or all of them after changing the style or LoRAs (earlier versions stay behind the ‹ ›),
   **Mark** several to redraw them together or have their descriptions written again,
   and mark the ones worth more to run **Hi-res** (drawn again, larger) or
   **Enlarge** (sharpened up, seconds each) on the marked ones, or on all.
   Hi-res asks first: model, scale, strength, steps and CFG. A blank box is the model's
   own setting, and the story remembers what you used. Run it again with other settings
   as often as you like: it always starts from the draft.

You needn't wait for one picture before asking for the next. *Redraw*, *Hi-res* and the
cast's *Draw again* add to the list while others are drawn. The ones you pick go before
the rest of a long draw, and pressing the button again while it waits cancels it.

**Download** makes an MP4 or WebM in your browser at any stage. An undrawn picture shows
the one before it. Pictures fade into each other in 0.3 s unless *Fade between pictures* is
off.

The times inside a sentence are estimated from its letters, since the voice models don't
say when each word is spoken, so a picture can change slightly early or late. Editing the
story later reads only the changed sentences again and keeps the pictures whose words are
the same. A story takes up to 30,000 characters and ten cast members. Stories live in
`user/stories/`, and their pictures stay out of the Image tab's *Current*; *Save picture
to Outputs* copies one out.

## The agent

The **Assistant** panel (on the Image and Video tabs' rails) is a chat with a small
language model that runs on your own GPU, the way the image models do. It needs an agent
model (Models → *Agent models*; the 4B fits an 8 GB card). Each tab keeps its own
chats — pick one, or *New chat*, at the top of the panel, with ☆ to keep it in
Favorites and *Delete*. **Chats…** beside them opens every chat on that tab as a list, each with its newest picture:
the search row finds one by its title or anything said in it, and the work items'
*Click to delete*, star and **Delete all unstarred** (or **Delete N shown, unstarred**
under a search) prune them. Starred chats are out of reach of a delete there.
The Image tab's chats work on pictures (below); the Video tab's
write storyboards for films (*From the Assistant*, under Video). There is one *Send*:
say what you want, and the agent decides whether that is an answer, a picture, a
description, a session that improves or a comparison.

- **Talk about prompts.** Ask for a prompt, a rewrite, ideas. It can change the tab's
  settings as it answers — each change is a line with an **Undo**, which opens to the
  full values and its reason.
- **Draw.** "Draw a fox in a red hat", "three of those": it writes the prompt and draws
  as many as you said (one when you didn't). **Again**, under the newest round, draws
  the same number once more on new seeds without asking the agent anything.
- **Describe a picture.** Attach one (*Choose…* from Outputs or Favorites, *Upload…*, paste or drop it on the composer, or press
  *Ask* on any picture in the chat) and ask for it as a prompt. It writes one for the
  chat's image model in that model's style — tags for SD 1.x, SD 2.x and SDXL, sentences
  for the rest — with *Copy to the Image tab*. *Ask* attaches a picture for any question
  about it.
- **Improve.** Ask it to get something right ("keep trying until the hat is red"),
  improve the round on screen ("make these better" — it judges that round first and keeps
  its seeds), or match a picture: attach one and say "find the best prompt for this".
  The agent proposes a *session* — the goal and the prompt its first round would draw,
  as a card with **Start**, **Draw one** and **No thanks** — and nothing is drawn until
  you answer (a new message sets it aside). *Draw one* takes the prompt and draws it
  once, with no session. *Rounds* and *Pictures per round* on the card are yours to
  set; left on auto, the agent sizes it. On Start it writes yes/no checks, draws a round, answers every check
  for every picture, changes one or two settings and draws again — until a picture
  passes, it decides it can't do better, or the rounds run out. A picture attached to the
  message that starts it is the **picture to match**: the checks are written from it, and
  every round is judged beside it. **While it runs you can still type**: "the knight holds
  two shields" joins the session — the next turn makes a check of it (judged from the
  next round on) and changes the prompt for it. Words only; a comparison takes none, as
  its checks must be the same for every value.
- **Rework.** Ask for something wholesale — "reimagine it", "make it far more dramatic",
  "a completely different take". It doesn't draw yet: it answers with a few key ideas and
  a card with the prompt they make. **Just do it** draws that once (undoable like any
  change); or say what you'd change and it rethinks. A change to one thing ("make the
  light golden") is simply drawn, keeping the rest of your prompt.
- **Compare.** Ask it to find something out ("what's the best CFG for this?", "which
  model draws hands better?"). The agent picks the setting and the values to try (CFG,
  steps, the prompt, the negative prompt or the model, whichever it may change) and asks
  first, as a session does; on Start yasdig draws one round per value on the **same seeds**, so the value is the only
  difference, and the agent answers every check for every picture without changing
  anything. After the last round a note gives the counts — per value, how many pictures
  passed every check, and each check's tally — and the agent answers from them. The value
  it picks is set as a change you can **Undo**; with no answer the setting goes back to
  what it was. A value it may not use (an unticked setting, a locked CFG) is left out with a
  note, and a comparison needs two values. **Just show me** on the card skips the judging:
  one picture per value on the same seed, side by side in the chat, and the setting goes
  back after. A question a picture answers ("what does CFG do?") gets an answer and this
  card, so you can see it too.
- **Either way**, the pictures
  land on the stage and in Current like any generation. Each is marked with its answers
  (✓✗), the ones the agent kept, and — since a small model is a lenient judge of its
  own work — the ones every check said yes to. The *Session* panel (goal, what a comparison
  tries, the picture to match, checks, round) opens when one starts, or when you come back
  to a chat whose session is still going, and closes when you open another chat or a new one.
  A picture the agent drew says so in *Info*, with its round and the agent's reason; the
  chat's name there opens the chat.

**The agent works with the Image tab's settings.** What the boxes say when you write is
what it starts from; what it changes, you see change in the boxes; Undo puts them back.
Change a box while it works and it draws with yours from its next round. Coming back to
a chat sets the boxes to that chat's settings. The source picked in *Image to image* is
not the agent's: its pictures are drawn from noise.

**The agent knows your [prompt variables](#prompt-variables).** It is told their names
and a few of each one's words, keeps a `{name}` that is in the prompt when it rewrites
it, and may write one in. When it judges a round it is told which word each picture
rolled, so "the owl has no hat" is about the owl. A `{name}` it invents loses its
braces, with a note, rather than failing the round.

**Settings → Agent** says what the agent may do, in every chat: a tick per setting it
may change and per pass it may run on a keeper. It starts with the prompt, negative
prompt, CFG, size and model ticked, and steps and the passes not. With *Model* ticked it
may switch to any installed model, and uses the one you name ("draw it with Flux");
switching brings that model's own steps, CFG and size. Values stay inside yasdig's own
limits. A model distilled to run without CFG — Z-Image, Flux, the Klein models, Krea 2 —
locks CFG and the negative prompt, which would do nothing — on that model: with *Model* ticked the
agent can switch to one that takes CFG in the same breath ("compare CFG on SDXL"). A Turbo LoRA locks nothing: as
on the Image tab it sets steps and CFG, and the agent keeps them unless you ask. A pass it runs
(Hi-res, Refine, an Edit on a model that can) is a History step on that picture. The
agent a new chat talks to is set there too; the picker beside *Send* switches it for one
chat.

**Click a picture in the chat** to open it on the Image tab, with the settings that drew
it.

A round of one picture is drawn at the panel's width, up to 90% of the screen high; a
round of several is a row of small ones. *Large pictures*, under the chat, draws every
round large, one picture under the other (remembered per browser).

In plain chat the agent draws one picture, or as many as you ask for (up to 8); it keeps
the last round's seeds when you ask for a change to those pictures, and draws new ones
when you ask for more. A session started right after a round judges that round first
instead of drawing it again. A session runs as many rounds of as many pictures as you say
("two rounds of three"); when you don't say, three rounds of four (a comparison: one
round per value, two pictures each), and never more than
six rounds of eight. Between rounds it keeps the seeds unless it chooses new ones, so a
difference between rounds is the change.

A session is a run of steps on the job queue — a reply, a picture, a pass — so a Refine
you press on the Image tab runs between them, and **Stop** ends it straight away. The
agent's model loads for each reply and lets go of the GPU after, so it never shares the
card with the image model: a bigger agent costs load time, not render time. *Clear agent
chats* in Settings deletes the unstarred chats when the server closes.

**Skills** are the notes the agent is given with each reply: how yasdig works, and how
the chat's model wants its prompts written. Add your own as markdown files in
`user/skills/`:

```text
---
id: my-style
families: [sdxl]          # which models it is for; leave out for all
modes: [chat, critique]   # chat, plan, critique, describe, story, enhance; leave out for all
priority: 60              # higher is kept first when there are too many
---
Always add "film grain, 35mm" to photographic prompts.
```

A skill with a built-in one's `id` (`general`, `plan`, `critique`, `describe`, `tags`,
`sentences`, `qwen-image`, `moss`, `film`, `h3`, `cast`) replaces it. `doctor` says when one can't be read.

A skill with `modes: [enhance]` is an **Enhance** guide instead: given to Enhance
alone (never to a chat reply), with the model's own style skill (`tags`, `sentences`,
…) after it. The built-in ones are `enhance-image`, `enhance-wan`, `enhance-ltx` and
`enhance-h3`; a file of yours with one of those ids replaces it, so you can change how
long or how detailed the enhanced prompts are.

## Convert

**Models → Convert** (in the rail’s Tools section, under Installed) requantizes a model file you
already have, instead of downloading a different copy of it. Pick a file, pick a weight
type, press Convert; the result is written **beside the original** as a `.gguf`, so it
is discovered with no config edit and listed in Installed. Nothing is deleted. Hover
the file for what it is and the estimated size, the weight type for what it costs.

This exists because **a file's type on disk is not what it costs to run**. sd.cpp asks
the backend whether it can multiply the stored type and, when it can't, inserts a cast
into the compute graph for every linear layer in the model
(`src/model/common/ggml_block.hpp:211`). Every Vulkan device today reports no fp8 — so a
15 GB fp8 checkpoint executes as BF16 and behaves like a file twice its size. On a
24 GB card that is the difference between running and `ErrorDeviceLost`. Converting it
to `q4_K` is not a downgrade from fp8; it is the first entry in that list the backend
can actually multiply.

**ComfyUI INT8 files** (`int8_tensorwise`, usually with `convrot`, such as Comfy-Org's
`*_int8_convrot` releases) are something sd-cli's converter can't read, so yasdig
unpacks them itself first (`src/int8rot.rs`): each weight times its per-row scale, then
the rotation undone. That rotation is a fixed Hadamard transform, its own inverse
(sd.cpp's `docs/guides/int8_convrot.md`), so the weights come back exactly, up to the
INT8 rounding already in the file. The f16 copy is a stage in `work/merge/` (25.6 GB
for Krea 2) and sd-cli converts that. A q8_0 copy keeps what INT8 kept at about the
same size. Measured on a Krea 2 INT8 (13.1 GB): q8_0 in 2 min 27 s, matching an
independent numpy un-rotation to within q8_0's rounding. Packed 4-bit files
(`asym_w4a8_int8`, `convrot_w4a4`) are another layout and are refused.

The list of files comes from the same header scan that finds models, which matters for
more than convenience: `-M convert` takes **a separate flag per component** and prefixes
every tensor name according to which one you used — `--diffusion-model` prepends
`model.diffusion_model.`, `--vae` prepends `vae.`. Convert a VAE through the diffusion
slot and you get a perfectly valid file whose every tensor is misnamed, which fails
minutes into a later run rather than at conversion time. The page never picks that flag;
the server derives it from what the file turned out to be. Components with no `-M
convert` flag at all — a Qwen language model, a CLIP-Vision tower — are left off the list rather than
offered with a footnote, and LoRAs are excluded because quantizing a low-rank delta is
how you lose the effect you downloaded it for.

The size shown before you press the button is an estimate, computed by transcribing
sd.cpp's own rule for which tensors get quantized (`ModelLoader::tensor_should_be_converted`)
over the tensor index in the file's header. A surprising amount of a transformer is left
alone — every bias, every norm scale, every embedding — so an estimate that assumed
otherwise would under-predict by enough to matter. Measured against real conversions it
lands within 0.01%.

**A scaled-fp8 file has its scales folded in afterwards.** ComfyUI's "fp8_scaled"
checkpoints store each weight as raw fp8 numbers (up to ±448) next to one multiplier that
sd.cpp applies *after* the matrix multiply, and `-M convert` copies that layout across
unchanged. Each multiply then adds up values hundreds to thousands of times their real
size, which overflows on Vulkan and comes out as a mesh over the picture that gets worse
every step. So once sd-cli finishes, the converter rewrites the per-block multipliers in
place and sets each scale to 1 (`src/foldscale.rs`). The result says how many it folded.
A file converted before this existed is repaired with `yasdig fold-scales <file.gguf>`,
in seconds to minutes rather than another conversion; `doctor` names any file that needs it.

**It runs single-threaded on purpose.** sd.cpp's streaming converter starts one worker
per physical core and has them all call `ModelLoader::load_tensor` on a single shared
loader, which re-enters `load_tensors` → `process_model_files` and mutates that loader's
own state with no lock. At its default thread count it aborts inside glibc — `double
free or corruption (out)` — on roughly one run in three. A crash would be survivable, but
the corruption is in the loader's bookkeeping while other threads read through the
mappings it is remaking, so the same race can put wrong bytes in the output instead of
aborting, and a silently-wrong 8 GB model is the worst thing this could ship. The price
is measured: 254 MB of VAE takes 2.07 s serialized against 0.53 s at four threads.

## Merge

**Models → Merge** (Tools, under Convert) makes a new model out of two you have, the way
A1111 and Forge's *Checkpoint merger* does. Only models of **one family** merge (two
SDXL checkpoints, two Qwen-Image files); B and C list only A's family. The result is
written **beside model A** under the name you give, and shows up in Installed and the
Image tab's model list.

- **Weighted sum**: `A × (1 − α) + B × α`. The slider is how much of B you get: 0 keeps
  A, 1 is B. Swapping A and B is the same as moving the slider to `1 − α`; the one
  difference is that whatever only A has — a bundled checkpoint's VAE and text encoders,
  a tensor B lacks — comes from A unchanged.
- **Add difference**: `A + α × (B − C)`, where C is the model B was fine-tuned from.
  `B − C` is what the fine-tune learned (a style, a subject), and A gets α of it. Order
  matters here: A receives, B gives, C is taken away. A C that isn't really B's base
  makes the difference mostly noise.

**Quantized inputs are unpacked first.** The merge itself works on f32/f16/bf16. A
q8_0 or q4_K GGUF, or an fp8 file, is unpacked to f16 by sd-cli (`-M convert`, the
same dequantizing code that runs the file) into `work/merge/`, merged, and the staged
copy removed. That can't bring back what quantizing lost, and the panel says so — merge
from an f16/bf16 original when you have one. Saving the result as a q-type writes an
f16 stage and quantizes it the way Convert does: q8_0 is close to lossless, lower types
lose detail. A ComfyUI INT8 file is unpacked by yasdig itself, as Convert does it
(scaled, its rotation undone); packed 4-bit ones are refused. The panel lists a
refused file greyed out, with the reason.

**Disk, not RAM, is the cost.** The merge reads a tensor at a time, so memory stays
small even for a 20B model; but each unpacked input is full f16 (~41 GB for
Qwen-Image), and the request is refused up front when the disk can't hold the peak.
Measured on two SDXL checkpoints: 18.5 s for an f16 result (~400 MB/s); with one
q8_0 input and a q8_0 result, 84 s.

A merge that matches less than half of A's weights in B is refused rather than
written: that means two layouts of one family (diffusers against original), and the
"merge" would be A with a few pieces averaged. The result line says how much matched.

### Bake in LoRAs

The third method writes a copy of **one** model with LoRAs merged into its weights, at
the strengths you give, so it runs as a plain model: nothing to pick on the Image tab,
and no LoRA work when it loads or at each step. It suits a LoRA you always use: a house
style, a turbo LoRA. The picker is the Image tab's, kept to the model's family. Don't
pick the same LoRAs on the baked model again, or they count twice; and a baked turbo
LoRA still wants its steps and CFG, which you set in the model's per-model settings
(the panel names them).

sd-cli does it (`-M convert` with the `<lora:…>` tags), so the LoRA is matched to the
weights exactly as a render matches it, and sd.cpp's own "only some tensors applied"
or "skipped" counts come back on the result line.

**It reads the model a piece at a time**, as *Stream from SSD* does for a render:
about 2 GB of weights is read, has the LoRAs merged in and is written before the
next, so memory stays at a few GB whatever the model's size. An INT8 model is
unpacked first, as for Convert. The bake writes the model's own float type (bf16 stays
bf16), and a q-type result is quantized from that afterwards. If even that memory
isn't free, the request is refused up front with the numbers. Measured: SDXL (f16,
6.9 GB) with one LoRA in 15 s, peaking at 2.7 GB; Krea 2 q8_0 (24 GB at f16) in 52 s,
peaking at 5.9 GB.

## Postprocessing

Eleven sliders live in the **Adjust** panel of the **Refine & adjust** dialog — click
the picture.
They work like a photo editor rather than a generation setting: drag one and the image
re-filters under the cursor. There is no diffusion involved — the server re-runs the GPU
filters on the unfiltered image it already retained — so a re-tune costs milliseconds
against the minutes a regenerate would, and it stays lossless however many times you do
it.

| | |
|---|---|
| **Tone** | **Lightness** overall brightness, about ±1.5 stops. **Contrast** steepens or flattens the curve about mid-grey. **Highlights** and **Shadows** move one end of the range and leave the other alone — pull Highlights down to recover a blown sky, push Shadows up to open the dark half. |
| **Colour** | **Saturation** (-1 is exactly greyscale, +1 is double). **Vibrance** is saturation for the dull colours only: muted ones gain most, vivid ones barely move. **Temperature** blue↔yellow and **Tint** green↔magenta, scaled so black stays black. **Hue** rotates every colour, ±180°. |
| **Detail** | **Clarity** and **Sharpness**, described below. |

They are in the dialog because that is the only place you can see what they do. The two
detail filters work at or near the pixel level, and the result column shows a fitted
preview a few hundred pixels across; a sharpness setting chosen there is a guess. The
dialog opens with the whole frame fitted, which is the right view for a grade and for
clarity, and **1:1** switches to true pixels, which is the right view for sharpness —
drag the image to move around it. Only the **×** and Escape close it, so a stray click
while you are working can't dismiss the thing you are working on. **Reset** puts every
slider back to where this image started (and removes an area), and a double-click does
the same for one.

The **Adjust** panel holds folds: **Tone**, **Colour** and **Detail** hold the
sliders, then **Crop** and **Area**. Folded, each says what is set inside it.

The nine colour knobs are one GPU pass between the upscale and the detail filters, so
moving nine of them costs exactly what moving one does. They are all 0 by default and
0 is exactly off — the pass is skipped outright rather than run as an identity, so an
ungraded image is byte-for-byte what came out of the upscaler.

**Clarity** runs **-1 to 1**. Positive is a wide unsharp mask on brightness: it moves
the mid frequencies that read as contrast and depth, and leaves fine detail alone.
Reach for it when the image looks flat. Depth is the one thing refine *can't* give you
— a low-strength pass only ever touches fine texture, and raising strength to reach the
coarse structure re-composes the picture instead. Negative runs the same filter
backwards, subtracting that band instead of adding it, which flattens mid-scale
structure into something softer — the same move as negative Clarity in a photo editor,
and the right one when a render came out overcooked.

**Sharpness** is FSR's RCAS, working the fine band; its limiter rules out ringing, so
the top of the range is usable. If the image looks gritty, sharpness is amplifying it —
try more clarity and less sharpness. 1.0 is the reference filter at full strength and
there is nothing above it: FSR parameterizes sharpness as `exp2(-stops)`, and a lobe
bigger than the limiter permits doesn't sharpen harder, it inverts the filter.

Both filters size their working band from the **image**, not from the pixel grid, so a
setting means the same thing before and after a hi-res pass — clarity's radii are a
fixed fraction of the longest side, and RCAS samples its cross further out on a large
image (one pixel at 1536, two at 3072). Without that, a filter with a fixed footprint
quietly loses its grip as the picture grows: at 3072 a 3×3 kernel is grading a band
three times finer, relative to the subject, than the same kernel at 1024.

0.0 is off for both, and off is exact: neither filter touches a pixel at zero. Both
default to off, so the first image you see is what the model and the upscaler actually
produced — everything on top of it is a choice you made and can take back.

**The Outputs tab is the exception to all of this, and it is worth knowing which way.**
Everywhere else the sliders re-filter an unfiltered image the server kept, so they are
lossless however many times you drag them, and they start at the model's values. On the
Outputs tab the file *is* the filtered image — it is what you saved — so all ten start
at 0, which there means "as saved", and **Reset** goes back to the file on disk rather
than to a model's numbers. What you drag stacks on what was baked in. That is inherent
to editing a finished picture, and it is why that tab offers no re-render: a second
grade on top of a first is a look, while a diffusion over a sharpened image is a
mistake.

Clarity and Sharpness reset to the model's values on every new image, including after a
**Refine** or **Hi-res**. That is deliberate: an escalation replaces the pixels, so
whatever sharpening looked right a moment ago is stale by definition, and inheriting it
would hide what the pass actually did under a filter chosen for the previous image.
Dialling it back in costs a drag, not a render.

**The nine colour sliders survive Refine and Hi-res**, which is the other half of the
same argument: +0.2 saturation means the same thing at any size, so there is nothing
stale about it, and losing a grade every time you climb a rung would be a reason not to
climb it. It is re-applied to the new pixels rather than stacked on them — the escalation
diffuses the ungraded image, as everything here does. A fresh generate — from noise
or from a picture — or reopening a work item all start from neutral again.

A different config file can be passed as the first argument:
`cargo run --release -- /path/to/models.toml`.

### Area: pick by colour

An area can select by **colour** as well as by shape. **Whole** means no shape at
all — every pixel of the selected colours — while **Rectangle** and **Ellipse** limit
it to the shape too. **Colours…**, beside *Whole image* and *Area*, opens a wheel over
the picture (making a whole-picture area first if there is none):

- **The rim is every hue.** Click it to start a range there. The band inside it shows
  what is selected — white fully, black not at all — and the four dots set it: the
  two filled ones are where full selection starts and ends, the two hollow ones where
  the fade reaches nothing. A dot pushes the ones it runs into, and they spring back
  if you drag it away again before letting go. Drag the white part to move the whole range. A red range
  can run across the top, from magenta to orange.
- **Lightness and Saturation** are the two bars in the middle, with the same dots —
  "only the shadows", "only the strong colours".
- **Feather**, the track under the bars, is the Colour feather slider (below) — here
  too, so you can watch its grey preview while you drag it.
- **Double-click a dot** to go back to "any" for that channel (or 0 for Feather).
- **Drag the dark middle** to move the wheel anywhere on screen; it opens where you
  left it next time. Double-click the dark middle to put it back over the picture.

While you hold a dot, the picture turns into a grey map of what is selected. Move
back to the panel and the wheel gets out of the way: the area's sliders now change
only those colours — deepen just the blue of a sky, warm just the skin. **Invert**
selects everything else, and **Brushes only paint inside the selection** limits the
brushes the same way: dodge across the whole frame and only the selected colours
lighten. Greys never count as a hue, so a hue range doesn't pick them.

**Colour feather** softens the selection in the picture itself. The fade between the
dots softens it by colour, but where a sky meets a roof the colour changes in a pixel,
and an extreme change shows that pixel as a hard edge (or as speckle, where the colour
is noisy). Feather blurs the selection there, up to 2% of the picture's short side.
The shape's own soft edge is **Shape feather**.

### Crop

Open the **Crop** fold (in the Scale panel) and a box appears over the picture: drag its corners or edges,
drag inside it to move it, or drag anywhere else on the picture to draw a new one.
**Aspect** locks it to a shape (Original keeps the picture's own), and the
**⟲** button beside it turns that shape between landscape and portrait; the size under it
is what you will get, rounded down to a multiple of 8 pixels. **Apply crop** crops;
closing the fold or **Cancel** leaves the picture alone. At 1:1, pan with the middle
button or Space+drag while the box is up.

A crop is a step in the image's history, not a filter: it shows in **History**, which
steps back from it, and a Refine or Hi-res after it
works on the cropped picture — crop to the face, then Hi-res it. The sliders keep
their values. On the Outputs tab, **Save changes** writes the crop over the file.

### Area

**Area** gives one part of the picture a look of its own. In the **Selection** panel, press
**Area**: an ellipse appears, and the sliders now adjust only inside it — on top of the
whole picture's look, so 0 means "as the rest". **Whole image** points the sliders back.
Drag the shape like a crop box; choose **Rectangle** or **Ellipse**, set **Feather**
for how soft its edge is (the dashed lines show where the blend starts and ends), and
**Invert** to adjust everything *but* the shape — darkening the edges around a
subject, for instance. **Remove area** drops it.

The area follows the picture through a Refine or Hi-res, keeps its colour settings and
resets its detail ones, as the whole picture's do. A crop moves it with the picture.

### Brushes

The **Brushes** panel paints an effect exactly where you want it: **Dodge** lightens,
**Burn** darkens, **Saturate** and **Desaturate** add and take away colour, **Blur**
softens, **Sharpen** crisps edges. Pick a tool and paint on the picture; the effect
appears when you let go. **Amount** sets how strong the chosen tool is, and moving it
changes every stroke of that tool at once. **Size** and **Softness** shape the brush
(the ring shows it). Paint with the right button, or tick **Erase**, to take paint
back off; **Clear this tool** and **Clear all** start over. The painted mask shows in
red while the pointer is over the picture. At 1:1, pan with the middle button or
Space+drag.

Strokes stay live until you apply: a crop keeps them on the same pixels, a Hi-res
carries them to the bigger picture, and Reset clears them with the rest of the look.

**Restore** paints an earlier step back in — refine the whole picture, then take back
the parts you liked better before. Pick **Restore**, choose the step under **Restore
from** (the step before, unless you say otherwise), and paint: those pixels return
from that step, with the brush's soft edge, and **Amount** is how much. Your sliders
apply to the combined picture, so there is no seam in the grade. **Apply adjustments**
makes the combination a new step. Restore strokes belong to the history they were
painted against, so a new step (a refine, a crop, an Apply) drops them; jumping
through History keeps them. A step of another size — before a Hi-res — is scaled to
fit, so it comes back softer; it works best between refines. If you know *before*
refining which part should change, **Refine area** in the Refine panel redraws only
what you paint instead.

### Text

The **Text** panel puts words on the picture. Type them (a line per line), pick a font —
the list is the fonts this computer has, plus Sans-serif, Serif, Monospace and System —
then Bold, Italic, alignment, **Size**, **Line spacing**, **Colour**, **Opacity**, an
**Outline** and a **Shadow**; the last two keep text readable on a busy picture. It
shows over the picture as you go; drag it to where it belongs. **Add text** makes it
part of the picture as a History step: it is laid over the picture as it looks, so the
sliders are applied first (as *Apply adjustments* does) and the text keeps exactly the
colour you picked. Step back in History to take it off again.

### Download

**Download**, at the foot of the panel, saves the picture as you see it —
full size, every slider, area, brush and crop included — to your browser's downloads
folder, as `yasdig-….png`. Like *Save to output*, it carries the settings it was made
with when *Settings in the PNG* is on, so dropping it back on yasdig restores them.
Nothing is written to `work/output/`.

### Apply and History

The sliders, the area and a crop are all live until you decide otherwise.
**Apply adjustments**, at the foot of the History panel, makes the look part of the
picture: the picture doesn't change on screen, but every slider goes back to 0 and the
next change starts from the adjusted picture. Each Apply, like each crop, is a step in
**History**, labelled with what it changed — *Adjust: Lightness +0.30,
Vibrance +0.20*. Click any step to go back to it, or forward again; adjusting and
applying from an earlier step starts a new branch from there, as an undo does.

Until you apply, a Refine or Hi-res works on the picture as generated and your sliders
carry over to the result, as they always have. After you apply, they work on the
adjusted picture — that is the point of applying — and the step before the Apply in
History is the untouched one to go back to.

//! Per-request orchestration, with per-stage timing. Two lanes share it:
//! [`Engine`] runs on the diffusion worker, which takes its work from the job
//! queue (`crate::jobs`) one image at a time, and [`Display`] runs on the
//! display worker — open, adjust, save — so the viewer answers in the middle of
//! a render. They share one FSR device behind a mutex, which the diffusion lane
//! holds only for its own FSR passes and never while sd-cli runs.
//!
//! Generation is deliberately the cheap part — sd.cpp txt2img at base resolution
//! plus an FSR upscale — and quality is escalated afterwards, on demand. Every
//! rung reads the retained *unsharpened* output-resolution image, writes a new
//! one, and RCAS runs once on the way to the browser:
//!
//! ```text
//!   run()     txt2img (base) ─▶ EASU or ESRGAN upscale ────▶ raw ─▶ RCAS ─▶ PNG
//!   img2img() fit a source image ─▶ img2img ───────────────▶ raw ─▶ RCAS ─▶ PNG
//!   refine()  img2img @ current res, no rescale ──────────▶ raw ─▶ RCAS ─▶ PNG
//!   hires()   EASU enlarge ─▶ img2img ─▶ EASU (if over budget) ─▶ raw ─▶ RCAS ─▶ PNG
//!   adjust()  (no diffusion at all) ───────────────────────────▶ raw ─▶ RCAS ─▶ PNG
//! ```
//!
//! Three consequences worth stating, because all three used to be otherwise. The
//! ladder is free-form: `refine` runs on whatever is on screen, so it can follow
//! a hi-res pass and can repeat. Sharpening never compounds — no pass ever
//! diffuses over pixels another pass has already sharpened. And because `raw` is
//! still exactly what the last diffusion produced, the display filters can be
//! re-run on it for free: that is `adjust`, and it is why they are a slider
//! rather than a reason to regenerate.

use crate::area::Area;
use crate::brush::{self, Brushes, Stroke, Tool};
use crate::config::{Config, Filters, FiltersPatch, LoraRef, Profile, MAX_STRENGTH, MIN_STRENGTH, VideoModel};
use crate::edits;
use crate::redraw;
use crate::fsr::Fsr;
use crate::sd::{Monitor, SdRunner, VideoIo};
use crate::variables;
use crate::videos::{shot_prompt, Clip, Segment, VideoStore};
use crate::workitems::{self, Shelf, WorkItem};
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

static JOB_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The one FSR device, shared by both lanes. A mutex rather than a second
/// device: the diffusion lane holds it for its own FSR passes — milliseconds,
/// or seconds for an upscaler model — and never across an sd-cli run, so an
/// edit waits only for a pass it would have had to share the GPU with anyway,
/// and no second device's buffers sit in VRAM beside sd-cli's.
pub type SharedFsr = Arc<Mutex<Fsr>>;

/// Lock without letting one panicked pass poison every later one. The device
/// and its pipelines are still valid after a failed dispatch.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where on the page a retained image is shown. **One live image per slot** is
/// the whole eviction rule: storing into a slot lets go of what was there.
///
/// It replaced an eight-entry cache (`MAX_PENDING`) that existed before work
/// items were archived — an evicted image is reopenable from
/// `work/workitems/`, so there is no reason to keep more than what is on
/// screen. Two slots rather than one because both can be on screen in the
/// same minute: a batch image landing must not throw away the output being
/// edited in the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// The Image tab's result: a run's images, their escalations, a reopened
    /// work item.
    Image,
    /// The image the Outputs tab's viewer has open.
    Output,
    /// An agent chat's newest picture, and the keeper a pass of the agent's
    /// runs on. Its own slot, so an agent's round never takes the Image tab's
    /// picture off the screen — `diffuse` publishes only `Slot::Image` results
    /// as the latest.
    Agent,
}

struct Live {
    pending: Pending,
    /// `None` once something else took the slot while this was pinned.
    slot: Option<Slot>,
    /// Jobs that still need this image: the run whose hi-res and refine are
    /// still to come, or a Refine queued behind a batch. Evicting a pinned entry
    /// takes its slot and leaves its files until the last pin goes, because the
    /// job would otherwise fail on a file a reopened work item deleted.
    pins: u32,
}

/// Every retained image, shared by the two lanes. Keyed by `image_id`, which
/// an escalation keeps — a refine replaces the entry under the same id.
#[derive(Default)]
pub struct Retained {
    live: BTreeMap<u64, Live>,
    /// Where an edited work item's edits are kept (`crate::edits`), saved on
    /// every write-back below. `None` in tests that aren't about it.
    items: Option<workitems::Store>,
}

impl Retained {
    pub fn with_store(items: workitems::Store) -> Retained {
        Retained { live: BTreeMap::new(), items: Some(items) }
    }

    /// Save an edited work item's state to its `.edits/` folder: the one
    /// place a write-back becomes durable, so every History step, slider and
    /// stroke is a save. Not an Outputs entry (that has *Save changes*), not
    /// an image nothing has changed — unless it was saved before, so undoing
    /// back to the start is kept too. A failure is logged, never the
    /// operation's: the picture on screen is still right.
    fn persist(&self, p: &Pending) {
        let (Some(items), Some(work)) = (&self.items, &p.work_id) else {
            return;
        };
        if p.opened_from.is_some() || p.edits_protected {
            return;
        }
        let _guard = lock(&workitems::SHELVES);
        let Some(dir) = items.edits_home(work) else {
            return;
        };
        if !p.edited() && !dir.exists() {
            return;
        }
        let (record, files) = p.record();
        if let Err(e) = edits::save(&dir, &record, &files) {
            eprintln!("[yasdig] keeping the edits of {work}: {e:#}");
        }
    }

    /// The live entry for work item `work` outside Outputs, if any: on
    /// screen, or held by a pass still running on it.
    fn live_work_item(&self, work: &str) -> Option<(u64, Pending)> {
        self.live
            .iter()
            .find(|(_, l)| l.pending.work_id.as_deref() == Some(work) && l.pending.opened_from.is_none())
            .map(|(k, l)| (*k, l.pending.clone()))
    }

    /// A pass's result, back where its image is. An image another took the
    /// slot from while the pass ran stays out of it — it is updated in place
    /// and saved, and goes when its pin does. Taking `Slot::Image` back would
    /// throw away the picture now on screen.
    fn put_back(&mut self, id: u64, entry: Pending) {
        match self.live.get(&id).map(|l| l.slot) {
            Some(None) => {
                self.persist(&entry);
                if let Some(l) = self.live.get_mut(&id) {
                    l.pending = entry;
                }
            }
            Some(Some(slot)) => self.store(id, slot, entry, false),
            None => self.store(id, Slot::Image, entry, false),
        }
    }

    fn get(&self, id: u64, action: &str) -> Result<Pending> {
        match self.live.get(&id) {
            Some(l) => Ok(l.pending.clone()),
            None => bail!(
                "that image is no longer available to {action} — a newer one has \
                 replaced it, or the server restarted. Click it in the work items \
                 below to reopen it, settings and all."
            ),
        }
    }

    fn for_save(&self, id: u64, expected: Option<&str>) -> Result<Pending> {
        let p = self.get(id, "save")?;
        if expected.is_some_and(|key| key != p.edit_key()) {
            return Err(Superseded.into());
        }
        Ok(p)
    }

    /// The slot an entry is in, so an escalation lands back where it was.
    /// The unfiltered file of a live image, to copy out before its slot moves on.
    pub fn raw_path(&self, id: u64) -> Option<PathBuf> {
        self.live.get(&id).map(|l| l.pending.raw.clone())
    }

    pub fn slot_of(&self, id: u64) -> Slot {
        self.live.get(&id).and_then(|l| l.slot).unwrap_or(Slot::Image)
    }

    /// Record `entry` as the current state of `id` in `slot`, letting go of
    /// whatever else was there. `pin` adds a hold for the caller — see
    /// [`Live::pins`]; an existing entry's pins carry over.
    fn store(&mut self, id: u64, slot: Slot, entry: Pending, pin: bool) {
        let others: Vec<u64> = self
            .live
            .iter()
            .filter(|(k, l)| **k != id && l.slot == Some(slot))
            .map(|(k, _)| *k)
            .collect();
        for k in others {
            if let Some(l) = self.live.get_mut(&k) {
                l.slot = None;
            }
            self.drop_if_free(k);
        }
        let pins = self.live.get(&id).map_or(0, |l| l.pins) + u32::from(pin);
        // A plain open is not an edit. A Reset still persists through update.
        if entry.edited() {
            self.persist(&entry);
        }
        self.live.insert(
            id,
            Live {
                pending: entry,
                slot: Some(slot),
                pins,
            },
        );
    }

    /// Write back an adjusted entry — only if it is still the one that was
    /// read. A refine can finish while a slider drag is in flight on the other
    /// lane, and writing the drag back would put the pre-refine image's paths
    /// over the new one's.
    fn update(&mut self, id: u64, entry: Pending) -> bool {
        match self.live.get_mut(&id) {
            Some(l) if l.pending.raw == entry.raw => {
                l.pending = entry;
                let p = l.pending.clone();
                self.persist(&p);
                true
            }
            _ => false,
        }
    }

    /// Write back a stepped-to entry (`Display::goto`), only if the image is
    /// still the one that was read — `was` is its `raw` then. `update` can't
    /// serve: it matches on the entry's own `raw`, and a step changes exactly
    /// that.
    fn replace(&mut self, id: u64, was: &Path, entry: Pending) -> bool {
        match self.live.get_mut(&id) {
            Some(l) if l.pending.raw == was => {
                l.pending = entry;
                let p = l.pending.clone();
                self.persist(&p);
                true
            }
            _ => false,
        }
    }

    /// One brush tool's mask, as the page painted it: for resuming after a
    /// crop, a pass or a reopened viewer, when the page's own canvas is gone
    /// or the wrong size. Connection thread; a file read.
    pub fn brush_mask(this: &Mutex<Retained>, id: u64, tool: Tool) -> Option<Vec<u8>> {
        let path = lock(this).live.get(&id)?.pending.brushes.get(&tool)?.mask.clone();
        std::fs::read(path).ok()
    }

    /// A history step's thumbnail: its PNG bytes, made on first request and
    /// kept beside the step's raw. `None` when there is no such image or step.
    /// Called on a connection thread — a decode and a resize, no GPU.
    pub fn history_thumb(this: &Mutex<Retained>, id: u64, index: usize) -> Option<Vec<u8>> {
        let raw = {
            let r = lock(this);
            r.live.get(&id)?.pending.steps().get(index)?.raw.clone()
        };
        let thumb = thumb_path(&raw);
        if !thumb.exists() {
            let img = image::open(&raw).ok()?;
            // Through a temp name and a rename: two requests for one tile are
            // two threads of this process, and a reader must never see half.
            static N: AtomicU64 = AtomicU64::new(0);
            let tmp = raw.with_extension(format!("thumb{}.part", N.fetch_add(1, Ordering::Relaxed)));
            let written = img
                .thumbnail(256, 256)
                .save_with_format(&tmp, image::ImageFormat::Png)
                .is_ok()
                && std::fs::rename(&tmp, &thumb).is_ok();
            if !written {
                // `.part`, so nothing else would ever sweep it.
                let _ = std::fs::remove_file(&tmp);
                return None;
            }
        }
        std::fs::read(thumb).ok()
    }

    /// Hold `id` for a job. Returns the model that made it — the label the
    /// Jobs dialog shows — or `None` when the image is already gone.
    pub fn pin(&mut self, id: u64) -> Option<String> {
        let l = self.live.get_mut(&id)?;
        l.pins += 1;
        Some(l.pending.profile.name.clone())
    }

    pub fn unpin(&mut self, id: u64) {
        if let Some(l) = self.live.get_mut(&id) {
            l.pins = l.pins.saturating_sub(1);
        }
        self.drop_if_free(id);
    }

    fn drop_if_free(&mut self, id: u64) {
        let free = self
            .live
            .get(&id)
            .is_some_and(|l| l.slot.is_none() && l.pins == 0);
        if free {
            if let Some(l) = self.live.remove(&id) {
                l.pending.remove_files();
            }
        }
    }
}

/// Hard limit on the hi-res upscale factor a request may ask for.
pub const MAX_UPSCALE: f32 = 4.0;

/// A slider re-filter that lost to a pass finishing on the other lane: the
/// image it was adjusting has been replaced by a newer one under the same id.
/// Typed so the route answers 409 and the page can tell it from "that image is
/// gone" — the image is very much still there, it is just newer.
#[derive(Debug)]
pub struct Superseded;

impl std::fmt::Display for Superseded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("that image was replaced while it was being adjusted")
    }
}

impl std::error::Error for Superseded {}

/// Above this longest side an img2img pass gets `--vae-tiling` (and flash
/// attention), which is what keeps a large pass inside VRAM. Below it the
/// tiling is pure cost — it has its own faint seam artifacts to pay for.
const BIG_IMAGE_SIDE: u32 = 1024;

#[derive(Debug, Clone)]
pub struct GenRequest {
    pub prompt: String,
    /// Name of a registry entry (template or discovered model).
    pub template: String,
    pub negative: Option<String>,
    /// Negative = pick one; otherwise use as-is.
    pub seed: i64,
    /// Optional per-request overrides (so one discovered model works for both
    /// Turbo and standard checkpoints without editing config).
    pub steps: Option<u32>,
    pub cfg_scale: Option<f32>,
    pub sampler: Option<String>,
    pub scheduler: Option<String>,
    /// Step caching for this pass; `None` keeps the profile's.
    pub cache_mode: Option<String>,
    /// Where the weights live ([`crate::config::MEMORY_MODES`]); `None` keeps
    /// the profile's.
    pub memory: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The FSR (EASU) enlarge every base render goes through on its way to the
    /// output size. `None` keeps the profile's. It is a per-request knob because
    /// it is the one setting that decides what "the image" even is — and because
    /// **1.0 is off**: `Fsr::process` skips EASU entirely there, which is how you
    /// see what the checkpoint actually drew.
    pub upscale_factor: Option<f32>,
    /// What performs that enlarge. `None` keeps the profile's; `Some("")` is FSR,
    /// explicitly — the empty option of a select, which has to be able to say
    /// "not a model" over a default that names one. See [`Profile::upscaler`].
    pub upscaler: Option<String>,
    /// Where the escalation passes start. Applied to the profile before it's
    /// retained, so a later `refine`/`hires` uses what was set at generate time
    /// unless that pass is handed its own overrides — see [`EscalateRequest`].
    pub refine_steps: Option<u32>,
    pub refine_strength: Option<f32>,
    pub refine_cfg_scale: Option<f32>,
    pub hires_steps: Option<u32>,
    pub hires_strength: Option<f32>,
    pub hires_cfg_scale: Option<f32>,
    /// The checkpoints the Refine and Hi-res buttons will run, chosen before the
    /// picture exists. Applied onto the profile and therefore **archived with the
    /// work item**, which is the whole reason they travel with a generate: the
    /// two escalation routes take their own, so the pass itself needs nothing
    /// from here. Reopening an item is what would otherwise lose them.
    pub refine_model: Option<String>,
    pub hires_model: Option<String>,
    /// Display-time post-process, applied once to the finished image.
    /// Cheap enough to tune freely.
    pub sharpness: Option<f32>,
    pub clarity: Option<f32>,
    /// LoRAs for this generation. `None` is "the field wasn't sent", which keeps
    /// whatever the profile has; `Some(vec![])` is "none, explicitly". No
    /// `double_option` needed here, unlike `refine_cfg_scale` on an escalation — an empty list
    /// is spellable, so the two states don't collide the way absent and `null`
    /// do for a number.
    ///
    /// Retained on the profile, so a later refine or hi-res runs with the same
    /// adapters. See [`Profile::loras`].
    pub loras: Option<Vec<LoraRef>>,
    /// Reference images, as output stems, for a family that takes them. The
    /// same whole-list rule as `loras`: `Some([])` is "none", `None` keeps the
    /// profile's. See [`Profile::references`].
    pub references: Option<Vec<String>>,
    /// Cast entries: their looks lead the prompt, their pictures are
    /// references. The whole-list rule `references` has. See [`Profile::cast`].
    pub cast: Option<Vec<crate::config::CastPick>>,
    /// The separate files picked in the *Models* fold, slot key to a name
    /// relative to the models dir. An absent slot keeps the model's; `null`
    /// empties it, which is only allowed on a bundled checkpoint (its own copy
    /// is then used). Resolved by [`Config::apply_parts`] and retained on the
    /// profile like `loras`, so refine and hi-res decode with the same VAE.
    pub parts: Option<BTreeMap<String, Option<String>>>,
    /// Layout boxes, for a family that reads them. Replaces the profile's
    /// (which a model never has); empty is none. See [`Profile::layout`].
    pub layout: Option<crate::layout::Layout>,
    /// A named sigma schedule (`config::SIGMA_PRESETS`), sent with a turbo
    /// LoRA; empty or absent is sd.cpp's own. See [`Profile::sigmas`].
    pub sigmas: Option<String>,
    /// Reference pictures by path, staged ahead of `references`: files that
    /// aren't outputs, such as a cast entry's turnaround sheet (`crate::cast`).
    /// Never on the wire and never retained — `references` is what a sidecar
    /// records — so only server-side callers set it.
    pub ref_paths: Vec<PathBuf>,
}

/// One image-to-image generation: a source image the user supplied instead of a
/// txt2img, put through one diffusion pass.
///
/// The same shape as [`GenRequest`] minus the two things a txt2img owns and this
/// doesn't. There is no `width`/`height`, because `SdRunner::img2img` sends no
/// `-W`/`-H` at all — sd.cpp takes the size from the init image, so the size of
/// this pass is decided by `max_side` below and by nothing else. The pass runs the
/// base `steps` at the base `cfg_scale`, exactly as a txt2img would; its one knob
/// of its own is `source_strength`, which decides how far up the schedule those
/// steps start.
#[derive(Debug, Clone)]
pub struct Img2ImgRequest {
    pub prompt: String,
    /// Name of a registry entry (template or discovered model).
    pub template: String,
    /// A `work/output/` stem — a saved image or an upload. Required: this pass
    /// has nothing to diffuse without one.
    pub source: String,
    pub negative: Option<String>,
    /// Negative = pick one; otherwise use as-is.
    pub seed: i64,
    /// Longest side the pass may run at. `None` uses the profile's
    /// `hires_max_side`, which is the same budget question asked of the same
    /// hardware — see [`fit_to`] for what it does to a source bigger than that.
    pub max_side: Option<u32>,
    pub source_strength: Option<f32>,
    pub steps: Option<u32>,
    pub cfg_scale: Option<f32>,
    pub sampler: Option<String>,
    pub scheduler: Option<String>,
    /// Step caching for this pass; `None` keeps the profile's.
    pub cache_mode: Option<String>,
    /// Where the weights live ([`crate::config::MEMORY_MODES`]); `None` keeps
    /// the profile's.
    pub memory: Option<String>,
    pub refine_steps: Option<u32>,
    pub refine_strength: Option<f32>,
    pub refine_cfg_scale: Option<f32>,
    pub hires_steps: Option<u32>,
    pub hires_strength: Option<f32>,
    pub hires_cfg_scale: Option<f32>,
    /// See [`GenRequest::refine_model`]. No `upscale_factor` beside them, unlike
    /// that request: this pass has no EASU stage to scale — the pixels already
    /// exist at whatever size they exist at.
    pub refine_model: Option<String>,
    pub hires_model: Option<String>,
    pub sharpness: Option<f32>,
    pub clarity: Option<f32>,
    /// See [`GenRequest::loras`].
    pub loras: Option<Vec<LoraRef>>,
    /// See [`GenRequest::parts`].
    pub parts: Option<BTreeMap<String, Option<String>>>,
    /// See [`GenRequest::layout`].
    pub layout: Option<crate::layout::Layout>,
    /// Words only: a pass over a source takes no references. See
    /// [`GenRequest::cast`].
    pub cast: Option<Vec<crate::config::CastPick>>,
}

/// One clip to generate.
///
/// Flat `Option`s over the `[[video]]` entry, the same shape as [`GenRequest`]
/// over a `Profile` and for the same reason: the config entry is where the
/// settings *start*, and the panel is allowed to move them for one run without
/// editing `models.toml`.
///
/// There is no escalation request to go with it. The two things that improve a
/// clip both read its frame sequence, so they act on a finished clip rather than
/// on a live one — see [`Engine::video`].
#[derive(Debug, Clone, Default)]
pub struct VideoRequest {
    /// Name of a `[[video]]` entry.
    pub model: String,
    /// `None` inherits the model's negative prompt, which for Wan is its own
    /// published one. `Some("")` deliberately means *no* negative.
    pub negative: Option<String>,
    /// A `work/output/` stem to use as the first frame. `None` is text-to-video.
    pub source: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    pub steps: Option<u32>,
    pub cfg_scale: Option<f32>,
    pub high_noise_steps: Option<u32>,
    pub high_noise_cfg_scale: Option<f32>,
    pub flow_shift: Option<f32>,
    /// The shot's own flow shift when the Shot panel set one (`flow_shift`
    /// is then the same value): kept on the record, never read for the run.
    pub flow_shift_own: Option<f32>,
    pub sampler: Option<String>,
    pub vae_tiling: Option<bool>,
    /// Where the weights live; `None` keeps the model's.
    pub memory: Option<String>,
    /// LTX's *Hi-res ×2* ([`VideoModel::hires`]); `None` keeps the model's.
    pub hires: Option<bool>,
    /// A narrated clip's language ([`VideoModel::language`]); `None` keeps
    /// the model's.
    pub language: Option<String>,
    /// A narrated clip's default voice ([`VideoModel::narrator`]): `None`
    /// keeps the model's, an empty stem clears it.
    pub narrator: Option<String>,
    /// The Video tab's *Models* rows: slot key to a file under the models dir,
    /// or `null` to leave an optional part out. Absent keys keep the model's.
    /// See [`Config::apply_video_parts`].
    pub parts: Option<std::collections::BTreeMap<String, Option<String>>>,
    /// The Video tab's LoRA picks; `None` keeps none, `Some([])` is none.
    pub loras: Option<Vec<crate::config::VideoLora>>,
    /// The clip's shots, first to last — at least one. Each after the first
    /// goes on from the last one's final frame, or is a cut, and is
    /// conditioned on its own text.
    pub shots: Vec<ShotSpec>,
    /// The Shots panel's *Every shot*: what goes in front of every shot's
    /// text ([`crate::videos::shot_prompt`]).
    pub every: Option<String>,
    /// What `every`'s variables roll off: the scene's seed, so each of a
    /// scene's shots rolls the same words. `None` rolls off shot 1's.
    pub every_seed: Option<i64>,
    /// A clip saved and not generated yet ([`plan_clip`]): render into it,
    /// keeping its id and place in the grid, rather than make a new one.
    pub into: Option<String>,
}

/// The model a clip request runs on: the `[[video]]` entry with the request's
/// knobs, parts and LoRAs on a clone — which is then the clip's record.
/// Whether its files are all there is the caller's question: a plan may name
/// one not downloaded yet.
pub fn resolve_video(cfg: &Config, req: &VideoRequest) -> Result<VideoModel> {
    let mut m = cfg.video_model(&req.model)?;
    if let Some(v) = req.width {
        m.width = v;
    }
    if let Some(v) = req.height {
        m.height = v;
    }
    if let Some(v) = req.fps {
        m.fps = v;
    }
    if let Some(v) = req.steps {
        m.steps = v;
    }
    if let Some(v) = req.cfg_scale {
        m.cfg_scale = v;
    }
    // Stays an `Option`, like `refine_cfg_scale`: unset means the expert
    // follows `cfg_scale`, and pinning it here would sever that.
    if let Some(v) = req.high_noise_cfg_scale {
        m.high_noise_cfg_scale = Some(v);
    }
    if let Some(v) = req.high_noise_steps {
        m.high_noise_steps = Some(v);
    }
    if let Some(v) = req.flow_shift {
        m.flow_shift = Some(v);
    }
    if let Some(v) = &req.sampler {
        if !v.is_empty() {
            m.sampler = v.clone();
        }
    }
    if let Some(v) = req.vae_tiling {
        m.vae_tiling = v;
    }
    if let Some(v) = &req.language {
        m.language = Some(v.clone()).filter(|l| !l.is_empty());
    }
    if let Some(v) = &req.narrator {
        m.narrator = Some(v.trim().to_string()).filter(|s| !s.is_empty());
    }
    if let Some(v) = req.memory.as_deref().filter(|v| !v.is_empty()) {
        m.memory = Some(v.to_string());
    }
    if let Some(v) = req.hires {
        m.hires = v;
    }
    if let Some(parts) = &req.parts {
        cfg.apply_video_parts(&mut m, parts)?;
        // `exists` was the model's own files; a pick replaces some.
        m.exists = m.missing().is_empty();
    }
    // Whole-list, as on the image side: `[]` is none.
    if let Some(v) = &req.loras {
        m.picked_loras = v.clone();
    }
    m.validate()?;
    Ok(m)
}

/// *Save* on the Video tab: the clip as the Shots panel and the settings
/// have it, recorded with no frames (`rendered: false`) so it can be opened,
/// changed and generated later. Nothing is rolled or drawn: the rows are kept
/// as typed, `{variables}` and random seeds and all, and every check that
/// needs the files waits for Generate. On the connection thread — it only
/// writes a record.
pub fn plan_clip(cfg: &Config, items: &workitems::Store, videos: &VideoStore, req: &VideoRequest) -> Result<Clip> {
    let m = resolve_video(cfg, req)?;
    let first = req.shots.first().context("say what happens: the clip has no shots")?;
    for stem in req.source.iter().chain(req.shots.iter().flat_map(|s| s.keyframe.iter().chain(&s.references).chain(&s.audio))) {
        if !workitems::valid_id(stem) {
            bail!("'{stem}' is not an output name");
        }
    }
    let segments: Vec<Segment> = req
        .shots
        .iter()
        .map(|s| Segment {
            text: s.text.clone(),
            conditioned: String::new(),
            seed: s.seed,
            start: 0,
            frames: m.family.align_frames(s.frames.unwrap_or(m.frames)),
            cut: s.cut,
            references: s.references.clone(),
            keyframe: s.keyframe.clone(),
            audio: s.audio.clone(),
            words: s.words.clone(),
        })
        .collect();
    let id = match &req.into {
        Some(id) => id.clone(),
        None => workitems::new_id(first.seed.max(0)),
    };
    // The tile: shot 1's picture, else the first keyframe. A stem that is gone
    // is no tile, not a refused save.
    let picture = req
        .source
        .iter()
        .chain(req.shots.iter().filter_map(|s| s.keyframe.as_ref()))
        .find_map(|stem| items.find_output(stem));
    let (mut width, mut height, _) = m.aligned();
    // LTX's hi-res comes out at twice the first pass's size.
    if m.hires && m.family.is_ltx() && m.latent_upscaler.is_some() {
        (width, height) = (width * 2, height * 2);
    }
    let mut clip = Clip {
        id,
        created_ms: now_ms(),
        prompt: first.text.trim().to_string(),
        negative: req.negative.clone().unwrap_or_else(|| m.negative_prompt.clone()),
        typed_prompt: None,
        typed_negative: None,
        seed: first.seed,
        model: req.model.clone(),
        width,
        height,
        frames: segments.iter().map(|s| s.frames).sum(),
        fps: m.effective_fps(),
        thumb_width: 0,
        thumb_height: 0,
        source: req.source.clone(),
        audio: false,
        video: m,
        versions: Vec::new(),
        every: req.every.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        segments,
        favorite: false,
        shots: Vec::new(),
        shot_starts: Vec::new(),
        rendered: false,
        flow_shift_own: req.flow_shift_own,
        replaces: Vec::new(),
        draft: None,
    };
    videos.save_plan(&mut clip, picture.as_deref())?;
    // Read back, so `favorite` says where it is.
    videos.load(&clip.id)
}

/// One row of the Shots panel: its words, seed and length, and whether it
/// is a cut with references. What [`Segment`] records once it is drawn.
#[derive(Debug, Clone, Default)]
pub struct ShotSpec {
    pub text: String,
    /// Negative = pick one.
    pub seed: i64,
    /// `None` is the model's; aligned to the family's grid either way.
    pub frames: Option<u32>,
    pub cut: bool,
    /// `work/output/` stems. Only on a cut, or on shot 1 with no first frame.
    pub references: Vec<String>,
    /// A `work/output/` stem the cut starts from. Only on a cut after shot 1
    /// (shot 1's is the clip's `source`), never beside references.
    pub keyframe: Option<String>,
    /// `work/output/` sound stems (`.wav`), one `--ref-audio` each: H3's
    /// Ref2VA, so only where `references` may be.
    pub audio: Vec<String>,
    /// What is said, heard and scored, who is in it, who the references and
    /// sounds are: H3's prompt layout, when any is filled.
    pub words: crate::videos::ShotWords,
}

/// H3's rule for its reference sounds, from MiniMax's model card: at most
/// three, each 2–15 s and 15 s in all. sd.cpp checks none of it.
pub const MAX_REF_AUDIO: usize = 3;
pub const REF_AUDIO_SECONDS: (f32, f32) = (2.0, 15.0);

/// *Extend clip*, *Redo from shot k* and the × on the last shot, as one
/// request: keep clip `id`'s first `keep` shots, then draw `shots` after
/// them. See [`Engine::extend_clip`].
#[derive(Debug, Clone, Default)]
pub struct ExtendClipRequest {
    pub id: String,
    pub keep: usize,
    pub shots: Vec<ShotSpec>,
    pub every: Option<String>,
    /// `None` keeps the clip's own.
    pub negative: Option<String>,
    /// Narrated stills: the panel's default voice and language as they are
    /// now (`None` keeps the clip's), so a Redo reads in the voice shown.
    pub narrator: Option<String>,
    pub language: Option<String>,
    /// The scene's seed, as `VideoRequest::every_seed`: the parts added roll
    /// the scene's words as its other shots did.
    pub every_seed: Option<i64>,
}

/// Two notes as one, either or both absent.
fn also(note: Option<String>, more: Option<String>) -> Option<String> {
    match (note, more) {
        (Some(n), Some(m)) => Some(format!("{n} {m}")),
        (n, m) => n.or(m),
    }
}

/// The note a long clip cut short carries: a Stop, or a failed shot, after
/// `k` of `n` were done — which are kept.
fn cut_short(e: &anyhow::Error, k: usize, n: usize) -> String {
    let stopped = format!("{e:#}").contains(crate::sd::CANCELLED);
    if k == 0 {
        // Only an in-place change gets here with nothing done: the parts it
        // replaced are gone, and so is the one that should have followed.
        return if stopped {
            format!("Stopped during the first of {n} new part(s); the shot ends where the change began.")
        } else {
            format!("The first of {n} new part(s) failed ({e:#}); the shot ends where the change began.")
        };
    }
    if stopped {
        format!("Stopped during part {} of {n}; the {k} before it are kept.", k + 1)
    } else {
        format!("Part {} of {n} failed ({e:#}); the {k} before it are kept.", k + 1)
    }
}

/// More shots than this is past what one queued job should be: about a
/// minute at three seconds a shot.
pub const MAX_SHOTS: usize = 20;

/// A finished clip, plus how long it took. The timing is the point on this
/// hardware — it's what tells you whether the next clip is worth starting.
#[derive(Debug, Clone, serde::Serialize)]
pub struct VideoResult {
    pub clip: Clip,
    pub gen_ms: u128,
    /// Why a long clip has fewer shots than were asked for: a Stop, or a
    /// shot that failed after others were done.
    pub note: Option<String>,
}

/// What [`Engine::convert`] produced, and how well the estimate held.
///
/// `estimated_bytes` is carried through from the plan so the page can show the
/// prediction next to the outcome. It is the only feedback the estimate ever
/// gets, and it is the reason the number is reported rather than just used.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ConvertResult {
    pub out: PathBuf,
    pub source_bytes: u64,
    pub estimated_bytes: u64,
    pub bytes: u64,
    pub ty: String,
    pub ms: u128,
    /// fp8 scales folded into their weights after sd-cli wrote the file.
    pub folded: usize,
}

/// What [`Engine::merge`] made.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MergeResult {
    pub out: PathBuf,
    pub bytes: u64,
    pub ty: String,
    pub ms: u128,
    /// Tensors combined, and tensors written as A had them.
    pub merged: usize,
    pub copied: usize,
    /// Share of A's float weights that were merged.
    pub coverage: f64,
    /// The inputs sd-cli unpacked to f16 first.
    pub unpacked: Vec<String>,
}

/// What [`Engine::bake`] made.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BakeResult {
    pub out: PathBuf,
    pub bytes: u64,
    pub ty: String,
    pub ms: u128,
    /// sd.cpp's own word when a LoRA didn't fully apply, as on a render.
    pub lora_note: Option<String>,
}

/// What [`Engine::enlarge_clip`] made: a new version of the clip, and the clip
/// as it now stands (its `versions` listing the new one).
#[derive(Debug, Clone, serde::Serialize)]
pub struct EnlargeResult {
    pub clip: Clip,
    pub version: u32,
    pub ms: u128,
}

/// The clip dialog's Enlarge with *LTX* picked: which installed LTX model,
/// how much of the schedule its refine redraws, and (for a dev model) in
/// how many steps. A distilled model refines on its own grid instead.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct LtxEnlargeRequest {
    pub model: String,
    pub strength: f32,
    #[serde(default = "ltx_enlarge_steps")]
    pub steps: u32,
}

fn ltx_enlarge_steps() -> u32 {
    8
}

/// The version an enlarge writes: the one asked for (a Video's shared `n`),
/// never over one the clip has; else the clip's next.
fn version_number(clip: &Clip, want: Option<u32>) -> Result<u32> {
    match want {
        Some(0) => bail!("version 0 is the original; an enlarge writes 1 or later"),
        Some(n) if clip.versions.iter().any(|v| v.n == n) => {
            bail!("this shot already has version {n}")
        }
        Some(n) => Ok(n),
        None => Ok(clip.versions.iter().map(|v| v.n).max().unwrap_or(0) + 1),
    }
}

/// A side for LTX's first pass: the nearest multiple of 32, as sd.cpp would
/// otherwise round it up and warn (`align_image_size`).
pub fn ltx_side(v: u32) -> u32 {
    ((v + 16) / 32).max(1) * 32
}

/// A shot's frame count padded **up** to LTX's 8k+1, since sd.cpp rounds a
/// count down and would drop the shot's last frames. The patch holds the
/// last frame over the padding, which is cut off after.
pub fn ltx_frames(n: u32) -> u32 {
    (n.max(1) - 1).div_ceil(8) * 8 + 1
}

/// The refine's `--hires-sigmas` for a model with a fixed refine schedule
/// (the distilled ones, [`crate::config::VideoModel::hires_sigmas`]): start
/// at `strength`, then that schedule's own values below it. `None` without
/// one, when sd.cpp trims its scheduler's schedule by the strength instead.
pub fn ltx_refine_sigmas(schedule: Option<&str>, strength: f32) -> Option<String> {
    let below: Vec<f32> = schedule?
        .split(',')
        .filter_map(|v| v.trim().parse::<f32>().ok())
        .filter(|v| *v < strength - 1e-4)
        .collect();
    let mut out = vec![format!("{strength}")];
    out.extend(below.iter().map(|v| format!("{v}")));
    if below.last() != Some(&0.0) {
        out.push("0.0".into());
    }
    Some(out.join(","))
}

/// The frames each shot holds on disk, in order: from its `start` to the
/// next one's (or the end). A continue's seam frame is already gone, so the
/// ranges tile the clip.
pub fn shot_ranges(segments: &[Segment], total: usize) -> Vec<std::ops::Range<usize>> {
    let starts: Vec<usize> = segments.iter().map(|s| (s.start as usize).min(total)).collect();
    starts
        .iter()
        .enumerate()
        .map(|(k, &a)| a..starts.get(k + 1).copied().unwrap_or(total).max(a))
        .filter(|r| !r.is_empty())
        .collect()
}

/// Per-pass overrides for `refine` / `hires`, read from the Advanced panel at
/// the moment the button is pressed.
///
/// The retained profile is where an escalation *starts*, not where it is pinned:
/// changing "Refine strength" and pressing Refine has to run at the new
/// strength, or the panel is lying about what the button does. `None` keeps the
/// retained value, so a client that sends none of this behaves exactly as before.
///
/// Only the escalation knobs are here. `steps`, `cfg_scale`, the sampler and the
/// base size describe a diffusion that has already run — there is no way to
/// retroactively apply them to the image in hand, so a stale-looking box is
/// honest for those and a lie for these.
///
/// `template` passes that test too, which is less obvious than it looks: a
/// checkpoint is not a setting of the render that produced the image, it is a
/// setting of the render about to happen. Draft on a Turbo checkpoint, finish on
/// a detailed one.
#[derive(Debug, Clone, Default)]
pub struct EscalateRequest {
    /// A registry entry to run *this pass* with, instead of the one the image
    /// was made with. `None` — and an empty string, which is what an unchosen
    /// select sends — keeps it. Applied by [`Engine::swap_model`] rather than by
    /// `apply` below, because resolving a name needs the registry.
    pub template: Option<String>,
    pub refine_steps: Option<u32>,
    pub refine_strength: Option<f32>,
    pub hires_steps: Option<u32>,
    pub hires_strength: Option<f32>,
    /// The pass's own CFG. Two levels deep on purpose. The outer `None` means
    /// the field wasn't sent; `Some(None)` means it was sent empty, which
    /// *unsets* it so the pass follows `cfg_scale` again. Collapsing the two
    /// would make the box one-way — once a number had been typed there,
    /// clearing it could never restore the link the whole `Option` on `Profile`
    /// exists to preserve. Only one of
    /// these two is ever meaningful per route — `/refine` ignores the hi-res one
    /// and vice versa — but they ride in one struct because the page sends one
    /// panel and the boundary is the route, not the body.
    pub refine_cfg_scale: Option<Option<f32>>,
    pub hires_cfg_scale: Option<Option<f32>>,
    /// What this pass is asked for. `None` or blank is the image's own prompt.
    /// Not on `Profile` and not applied by `apply`: it belongs to the pass,
    /// never to the image — `Pending.prompt` keeps describing the picture, and
    /// the step's history label says what the pass was asked (`pass_prompt`).
    pub refine_prompt: Option<String>,
    pub hires_prompt: Option<String>,
    /// Where the weights live for this pass. On an escalation because it
    /// describes how the pass about to run fits, not the image in hand: the
    /// retry after an out-of-memory is exactly this field changing. Applied
    /// after [`Engine::swap_model`], so it survives a swap to another model.
    pub memory: Option<String>,
    /// Reference images (output stems) for a Refine to follow, on a model that
    /// takes them. Request-only and empty unless the page's *Use with Refine*
    /// is ticked: the generation's own references never reach a pass
    /// (`sd::push_refs`). `/hires` ignores it.
    pub references: Vec<String>,
}

/// What an Edit asks for: an instruction, and any further reference images.
#[derive(Debug, Clone, Default)]
pub struct EditRequest {
    /// What to change — "make it night", "remove the hat". Required: an edit
    /// with no instruction is a re-roll of the same picture.
    pub prompt: Option<String>,
    /// Further references (output stems) after the image itself, which is
    /// always reference 1 — so the prompt names these "image 2" onwards.
    pub references: Vec<String>,
    /// Where the weights live for this pass; `None` keeps the image's.
    pub memory: Option<String>,
    /// Grow the canvas too — "Edit and rescale". The model redraws the whole
    /// picture in the new shape; nothing of the original is pasted back.
    pub expand: Expand,
}

/// What a Redraw asks for: which pixels, and optionally what to put there.
#[derive(Debug, Clone)]
pub struct RedrawRequest {
    /// A PNG at the image's own size; white is "redraw this".
    pub mask_png: Vec<u8>,
    /// What should be there. `None` or blank uses the image's own prompt, which
    /// is the right default for "fix the hand".
    pub prompt: Option<String>,
    /// `None` is [`REDRAW_STRENGTH`].
    pub strength: Option<f32>,
    /// Where the weights live for this pass; `None` keeps the image's.
    pub memory: Option<String>,
    /// Edge softness in image pixels (`redraw::feather`); `None` is
    /// [`REDRAW_SOFTNESS`].
    pub feather: Option<u32>,
    /// Reference images to follow, as on [`EscalateRequest::references`].
    pub references: Vec<String>,
}

/// Fixes what was under the mask while keeping its shape and colours — the
/// common case, a hand or a face that is nearly right. 0.8 replaces it, 0.95
/// starts over; those are a choice, not a default.
pub const REDRAW_STRENGTH: f32 = 0.5;

/// Edge softness when a request names none: enough that a strong redraw
/// doesn't leave a seam at 1024², little enough to stay where it was painted.
pub const REDRAW_SOFTNESS: u32 = 16;

/// How far to grow each side of a canvas, in pixels — Extend's, and Edit's
/// when it rescales. One type, so the two can't disagree about what a side or
/// its limit is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct Expand {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Expand {
    pub fn amount(&self, side: redraw::Side) -> u32 {
        match side {
            redraw::Side::Left => self.left,
            redraw::Side::Top => self.top,
            redraw::Side::Right => self.right,
            redraw::Side::Bottom => self.bottom,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.left + self.top + self.right + self.bottom == 0
    }

    /// The canvas size after growing a `w`×`h` one.
    pub fn grown(&self, w: u32, h: u32) -> (u32, u32) {
        (w + self.left + self.right, h + self.top + self.bottom)
    }

    /// The sides that grow, in the order they are drawn, each at most
    /// [`redraw::MAX_EXTEND`].
    pub fn sides(&self) -> Result<Vec<(redraw::Side, u32)>> {
        let sides: Vec<_> =
            redraw::Side::ORDER.iter().map(|&s| (s, self.amount(s))).filter(|&(_, px)| px > 0).collect();
        if let Some(&(s, px)) = sides.iter().find(|&&(_, px)| px > redraw::MAX_EXTEND) {
            bail!("{} {px} px is more than the {} px a side may grow by", s.arrow(), redraw::MAX_EXTEND);
        }
        Ok(sides)
    }

    /// "← → 256 px" when the sides grow alike, else "←128 →256".
    pub fn describe(&self) -> String {
        let sides: Vec<_> =
            redraw::Side::ORDER.iter().map(|&s| (s, self.amount(s))).filter(|&(_, px)| px > 0).collect();
        let Some(&(_, first)) = sides.first() else { return String::new() };
        if sides.iter().all(|&(_, px)| px == first) {
            let arrows: Vec<&str> = sides.iter().map(|&(s, _)| s.arrow()).collect();
            format!("{} {first} px", arrows.join(" "))
        } else {
            let each: Vec<String> = sides.iter().map(|&(s, px)| format!("{}{px}", s.arrow())).collect();
            each.join(" ")
        }
    }
}

/// What an Extend asks for: how far to grow each side, and what to draw there.
#[derive(Debug, Clone, Default)]
pub struct ExtendRequest {
    pub expand: Expand,
    /// `None` or blank is [`EXTEND_BACKGROUND_PROMPT`], never the image's own.
    pub prompt: Option<String>,
    /// Edge softness where a strip meets the original; `None` is
    /// [`REDRAW_SOFTNESS`], floored at [`EXTEND_MIN_SOFTNESS`].
    pub feather: Option<u32>,
    /// Where the Fill model's weights live for these passes; `None` keeps its own.
    pub memory: Option<String>,
}

/// What an Extend draws when its prompt box is blank: more of the scene around
/// the picture, in its manner, with no subject named. The image's own prompt
/// names one, and `outpaintingV1` found an ordinary model would draw it again in
/// the strip; FLUX.1 Fill is far less prone to that, but a prompt that asks for
/// no subject can't ask for a second one. A typed prompt is the user's.
pub const EXTEND_BACKGROUND_PROMPT: &str =
    "background scenery continuing the surrounding scene, same art style, same lighting and colours";

/// The least edge softness an Extend's join gets, whatever the slider says.
/// Small on purpose: the model redraws `3·soft + 8` px of the *original* past
/// the strip (`redraw::diffusion_mask`), and a share of a wide strip redrew
/// hundreds of pixels of picture in v1 — a ghost of the subject at the join.
pub const EXTEND_MIN_SOFTNESS: u32 = 24;

/// A pass's memory choice onto the profile it runs with, checked. Blank keeps it.
fn set_memory(profile: &mut Profile, memory: Option<&str>) -> Result<()> {
    if let Some(v) = memory.filter(|v| !v.is_empty()) {
        if !crate::config::MEMORY_MODES.contains(&v) {
            bail!("memory '{v}' is not one of {}", crate::config::MEMORY_MODES.join(", "));
        }
        profile.memory = v.to_string();
    }
    Ok(())
}

impl EscalateRequest {
    /// Fold onto the retained profile, then re-check it: the panel can put a
    /// strength or a step count out of range just as `/generate` can.
    fn apply(&self, profile: &mut Profile) -> Result<()> {
        if let Some(v) = self.refine_steps {
            profile.refine_steps = v;
        }
        if let Some(v) = self.refine_strength {
            profile.refine_strength = v;
        }
        if let Some(v) = self.hires_steps {
            profile.hires_steps = v;
        }
        if let Some(v) = self.hires_strength {
            profile.hires_strength = v;
        }
        if let Some(v) = self.refine_cfg_scale {
            profile.refine_cfg_scale = v;
        }
        if let Some(v) = self.hires_cfg_scale {
            profile.hires_cfg_scale = v;
        }
        if let Some(v) = self.memory.as_deref().filter(|v| !v.is_empty()) {
            profile.memory = v.to_string();
        }
        profile.validate()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Timings {
    pub gen_ms: u128,
    /// An ESRGAN model's share of the initial enlarge, reduce included. 0 when
    /// EASU did it, which is also what keeps the stage off the readout.
    pub upscale_ms: u128,
    pub fsr_ms: u128,
    pub refine_ms: u128,
    pub hires_ms: u128,
    pub redraw_ms: u128,
    /// Steps the generate pass's step cache skipped, of `cache_steps`. Both 0
    /// when it skipped none, which is also what an escalation reports — those
    /// run uncached ([`Profile::uncached`]).
    pub cache_skipped: u32,
    pub cache_steps: u32,
    /// Where the pass's weights were when any were off the card ("text
    /// encoder in system RAM"), read straight after its sd-cli run like the
    /// cache numbers. It explains a slow pass before it becomes a failed one.
    pub weights: Option<String>,
    /// Of the pass's time, how much went to loading weights (sd.cpp's own
    /// "loading tensors completed" lines, summed) — the share a model kept
    /// loaded between runs would save.
    pub load_ms: u64,
    /// Where the pass's time went, stage by stage (`sd::Stages`).
    pub stages: crate::sd::Stages,
    /// A LoRA sd.cpp warned it didn't (all) apply, in words
    /// (`Monitor::lora_note`): it renders anyway and says so only in its log.
    pub lora_note: Option<String>,
}

pub struct GenResult {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub seed: i64,
    pub timings: Timings,
    pub refine_passes: u32,
    pub hires_passes: u32,
    /// How many passes this image is past its generate — every escalation,
    /// a redraw included. The page's "already on screen" test needs it: a
    /// redraw changes no pass count and no size, so without it a redrawn
    /// image would compare equal to the one it replaced and never be drawn.
    pub step: u32,
    /// What each step of this image's history was ("Generated", "Refine", …),
    /// oldest first, and which one is on screen. See `Display::goto`.
    pub history: Vec<String>,
    pub at: usize,
    /// Handle for [`Engine::refine`] / [`Engine::hires`] / [`Display::adjust`].
    pub image_id: u64,
    /// Opaque identity of this displayed step, masks and look within a run.
    pub edit_key: String,
    /// Opening fell back to the original. Its old edits must stay untouched.
    pub edits_protected: bool,
    /// The archived generation this descends from, so the UI can mark which
    /// thumbnail is on screen. Unrelated to `image_id`: that one addresses the
    /// in-memory cache and restarts at 0, this one outlives the process.
    pub work_id: Option<String>,
    /// Whether this image is still inside the hi-res budget — the size half of
    /// [`Pending::can_hires`] only. Neither pass's step count is in here: a
    /// press sends the fold's boxes, which override the retained profile before
    /// the server checks, so only the page knows whether the press will have
    /// steps. A fresh install's profile says 0 for both, and gating the buttons
    /// on that hid passes the fold was set to run.
    pub can_hires: bool,
    /// The model this step's passes run on — the registry name. The Refine
    /// dialog's model picker shows it for a picture opened from Outputs.
    pub model: String,
    /// Whether the Refine dialog's Edit applies: the model that made this step
    /// takes reference images, so the image itself can be one.
    pub can_edit: bool,
    /// The display filters currently applied, so the UI reflects what the image
    /// actually has rather than what its controls last said.
    pub filters: Filters,
    /// Where those filters *would* start on a new image from the profile this
    /// one was made with: the model's sharpness and clarity, and no grade.
    ///
    /// Reported separately because after an escalation `filters` is not it —
    /// `Filters::restart` carries the grade across, so a viewer that took the
    /// applied values as its reset target would make the last edit the new
    /// neutral and leave no way back. It comes off the retained profile, so it
    /// still describes the model that actually ran even when the escalation
    /// named a different checkpoint.
    pub start: Filters,
    /// The area with a look of its own, if the image has one, so a reopened
    /// viewer shows it again.
    pub area: Option<Area>,
    /// Which brush tools hold strokes, and at what amount.
    pub brushes: BTreeMap<Tool, f32>,
    /// The step the Restore brush paints back in, when it holds strokes.
    pub restore_from: Option<usize>,
    /// The prompt as it was actually conditioned — with every `{variable}`
    /// already drawn. It is the retained one, so a refine or a hi-res reports
    /// the sentence that made the image rather than whatever is in the box now,
    /// and the page can show the roll without hovering the work-item grid.
    pub prompt: String,
}

/// The intermediates of one result, kept on disk so quality can be escalated
/// without redoing the cheaper stages. Also holds everything the img2img passes
/// need — notably the profile with the per-request overrides already applied, so
/// a later pass matches the settings the image was generated with rather than
/// whatever the UI happens to show now. The escalation knobs are the deliberate
/// exception: those describe a pass that hasn't run yet, so `refine`/`hires`
/// take them from the request when it carries them (see [`EscalateRequest`]).
#[derive(Clone)]
struct Pending {
    /// Output-resolution image with **no RCAS applied**. This is what every
    /// escalation reads: sharpening is a display filter, so no pass ever
    /// diffuses over pixels an earlier pass already sharpened.
    raw: PathBuf,
    raw_w: u32,
    raw_h: u32,
    /// The sharpened PNG that went to the browser — `raw` put through RCAS.
    /// Retained so re-sharpening at a new setting needn't redo the diffusion.
    display: PathBuf,
    profile: Profile,
    /// The display filters as they stand on *this* image. Deliberately not on
    /// `profile`: the profile's two values are where the sliders start, and a
    /// fresh generate, an img2img or a reopen starts there again. `adjust` moves
    /// these and touches nothing else.
    ///
    /// An escalation is the one case that isn't all-or-nothing, and
    /// [`Filters::restart`] holds the rule: **detail resets, colour carries.**
    /// Carrying sharpness and clarity forward was the obvious thing and the
    /// wrong one — a new pass replaces the pixels, so the amount of sharpening
    /// that looked right is stale by definition, and inheriting it hides what
    /// the pass did underneath a filter chosen for the previous image. The nine
    /// grading knobs have no such tie to the pixels, and re-dialling a look on
    /// every rung of the ladder is a reason not to climb it.
    filters: Filters,
    /// An area with a look of its own, over `filters` (`crate::area`). The
    /// look, like `filters`: carried across a pass with its detail reset
    /// (`Area::restart`), mapped by a crop, never in a `Snapshot`.
    area: Option<Area>,
    /// The brushes' strokes: a mask file and an amount per tool
    /// (`crate::brush`). The look again — carried across a pass (resized when
    /// read), cropped by a crop, baked and cleared by Apply, never in a
    /// `Snapshot` — and scratch-owned, so `remove_files` deletes the masks.
    brushes: Brushes,
    prompt: String,
    negative: Option<String>,
    /// The prompt and negative as they were typed, before `variables::expand`
    /// rolled them. `None` when there was nothing to roll.
    ///
    /// Carried through every escalation so that `save_output` — which builds
    /// its sidecar out of this struct, not out of the request — can record what
    /// a refined and enlarged image was asked for as well as what it was
    /// conditioned with. `prompt` above stays the resolved sentence, because
    /// that is what every pass re-conditions.
    typed_prompt: Option<String>,
    typed_negative: Option<String>,
    seed: i64,
    /// The archived generation this result descends from, if it has one — set by
    /// `run` and by `open`, and carried through every escalation. Only used for
    /// naming: it groups everything saved out of one generation, and lets the UI
    /// highlight which thumbnail is on screen. `None` if the archive write
    /// failed, which is not a reason to fail the image.
    ///
    /// It is an id, never a path. Nothing in `work/workitems/` is ever opened
    /// through a `Pending` — see [`crate::workitems`].
    work_id: Option<String>,
    /// The `work/output/` stem this image was diffused from, if it came in
    /// through [`Engine::img2img`]. Carried through every escalation so the
    /// record of where an image started survives the ladder, and so a reopened
    /// work item can put the source thumbnail back.
    ///
    /// A stem, never a path — for the same reason `work_id` is an id. The file
    /// it names belongs to the user, and `remove_files` would delete it.
    source: Option<String>,
    /// The saved image the Outputs viewer opened this from, so *Save changes*
    /// can write back over exactly that file (`Display::overwrite_output`).
    /// Set only by `open_output` into `Slot::Output`, and **kept by every step
    /// after it** — a crop, a scale, a Refine: *Save changes* writes what is
    /// on screen, whatever made it, and History is there to step back.
    /// A stem, never a path, for `source`'s reason.
    opened_from: Option<String>,
    /// Survives every pass on a recovery open, including a return to the
    /// same live entry. Save to output still works on the scratch copy.
    edits_protected: bool,
    refine_passes: u32,
    hires_passes: u32,
    /// How many escalations this result has been through. Only used to keep
    /// each step's filenames distinct from the ones it supersedes — otherwise a
    /// pass would read and write the same path.
    step: u32,
    /// Every state this image has been in, oldest first, so a bad pass can be
    /// stepped back from (`Display::goto`). Empty means "just the current
    /// state", which is what every fresh `Pending` starts as. Scratch, like
    /// everything a `Pending` owns: never in a sidecar.
    history: Vec<Snapshot>,
    /// Which of `history` the live fields are.
    at: usize,
}

/// One state in a [`Pending`]'s history: enough to make it the live image
/// again. Not the filters — those are the user's look and stay where they are
/// when stepping (invariant 1's carry, the same as `Filters::restart`'s).
#[derive(Debug, Clone)]
struct Snapshot {
    raw: PathBuf,
    /// A Hi-res on another checkpoint swaps the profile, and stepping back
    /// past it has to swap it back: `can_refine`, `can_hires` and where the
    /// sliders reset all describe the model that made *this* state.
    profile: Profile,
    refine_passes: u32,
    hires_passes: u32,
    step: u32,
    /// What made it: "Generated", "Refine", "Hi-res 2×", "Redraw: a red scarf".
    label: String,
}

/// How many states an image keeps. Each is one full-size PNG in scratch, so
/// it is a disk cap rather than a memory one; past it the oldest *after the
/// original* goes, since the original is the one people go back to.
const MAX_HISTORY: usize = 12;

impl Snapshot {
    fn of(p: &Pending, label: String) -> Snapshot {
        Snapshot {
            raw: p.raw.clone(),
            profile: p.profile.clone(),
            refine_passes: p.refine_passes,
            hires_passes: p.hires_passes,
            step: p.step,
            label,
        }
    }

    fn remove_files(&self) {
        let _ = std::fs::remove_file(&self.raw);
        let _ = std::fs::remove_file(thumb_path(&self.raw));
    }
}

/// Where a history step's thumbnail lives: beside its raw, so whatever deletes
/// the one deletes the other. Made on first request (`history_thumb`).
fn thumb_path(raw: &Path) -> PathBuf {
    raw.with_extension("thumb.png")
}

/// The prompt a finishing pass runs with: its own, when one was typed, with
/// any `{variable}` rolled off the image's seed — or the image's own prompt,
/// already rolled when it was generated. Never written back: the image keeps
/// describing itself, and only the step's label says what this pass was asked.
fn pass_prompt(own: Option<&str>, image: &str, vars: &variables::Variables, seed: i64) -> Result<String> {
    match own.map(str::trim) {
        Some(text) if !text.is_empty() => variables::expand(text, vars, seed),
        _ => Ok(image.to_string()),
    }
}

/// A history step's label: what made it, and what it was asked for when that
/// differs from the image's own prompt — cut short, since it is a list row.
fn step_label(what: &str, own: Option<&str>) -> String {
    match own.map(str::trim) {
        Some(text) if !text.is_empty() => {
            let short: String = text.chars().take(40).collect();
            let more = if text.chars().count() > 40 { "…" } else { "" };
            format!("{what}: {short}{more}")
        }
        _ => what.to_string(),
    }
}

/// `next` with the history `prev` leaves it: every step after the one `prev`
/// was on is deleted — a new pass from an earlier step is a new branch, as in
/// any undo stack — and `next` goes on top. The image `prev` showed stays, as
/// a step; only its `display`, which `publish` can make again, is deleted.
fn advance(prev: &Pending, mut next: Pending, label: String) -> Pending {
    // Restore strokes name a step of the history they were painted against;
    // a new step is a new picture to paint on. (Apply baked them first.) The
    // mask file goes with scratch, which is safer than deleting it here, ahead
    // of a write-back that may yet be refused.
    next.brushes.remove(&Tool::Restore);
    let mut h = prev.steps();
    let at = prev.at.min(h.len() - 1);
    for s in h.drain(at + 1..) {
        s.remove_files();
    }
    if prev.display != next.display {
        let _ = std::fs::remove_file(&prev.display);
    }
    h.push(Snapshot::of(&next, label));
    while h.len() > MAX_HISTORY {
        h.remove(1).remove_files();
    }
    next.at = h.len() - 1;
    next.history = h;
    next
}

impl Pending {
    /// Refine is deliberately *not* under `hires_max_side`. That ceiling exists
    /// because the hi-res pass has somewhere to fall back to — it can diffuse
    /// smaller and let FSR cover the rest. Refine has no such fallback: it runs
    /// at the size the image already is, or not at all. Gating it on the budget
    /// removed the button in exactly the state where it helps most, which is an
    /// image FSR has stretched past its last diffusion.
    ///
    /// The cost of that is real — a pass at 3072² is not cheap, and on a tight
    /// card it can run out of VRAM — but it's one click, the size is on screen
    /// above the button, and a failed pass leaves the image intact to retry.
    fn can_refine(&self) -> bool {
        self.profile.refine_steps > 0
    }

    /// A hi-res pass needs room to diffuse: once the image is past the budget
    /// there's no affordable pass left to run on it.
    fn can_hires(&self) -> bool {
        self.profile.hires_steps > 0 && self.hires_fits()
    }

    /// The size half of [`Pending::can_hires`], which is all the page is told:
    /// it reads the steps off its own boxes (see [`GenResult::can_hires`]).
    fn hires_fits(&self) -> bool {
        self.raw_w.max(self.raw_h) <= self.profile.hires_max_side
    }

    /// Whether an img2img pass at this size needs the large-image memory flags.
    fn big_image(&self) -> bool {
        self.raw_w.max(self.raw_h) > BIG_IMAGE_SIDE
    }

    /// The history, with the current state in it — which a fresh `Pending`'s
    /// empty one leaves implicit.
    fn steps(&self) -> Vec<Snapshot> {
        if self.history.is_empty() {
            vec![Snapshot::of(self, "Generated".into())]
        } else {
            self.history.clone()
        }
    }

    /// Step `index` of the history, or `None` past its end. The one place
    /// `goto` and `view_step` read a step from, so the two can't disagree
    /// about what index 2 is.
    fn step(&self, index: usize) -> Option<Snapshot> {
        self.steps().into_iter().nth(index)
    }

    /// What the Restore brush paints back, for the picture standing at step
    /// `at`: that stroke's step's raw, its mask and amount — or `None` with no
    /// stroke, when it would restore the step it is on, or when the step has
    /// gone (`MAX_HISTORY` dropped it).
    fn restore_source(&self, at: usize) -> Option<(PathBuf, PathBuf, f32)> {
        let b = self.brushes.get(&Tool::Restore)?;
        let from = b.from.filter(|&f| f != at)?;
        Some((self.step(from)?.raw, b.mask.clone(), b.amount))
    }

    /// Whether anything was done to it in Refine & adjust: a step, a look
    /// away from where the sliders start, an area or a brush.
    fn edited(&self) -> bool {
        !self.history.is_empty()
            || self.filters != Filters::starting_at(self.profile.sharpness, self.profile.clarity)
            || self.area.is_some()
            || !self.brushes.is_empty()
    }

    /// Its state as `crate::edits` keeps it, with the scratch file behind
    /// each name.
    fn record(&self) -> (edits::Record, Vec<(String, PathBuf)>) {
        let mut files = Vec::new();
        let mut name = |p: &Path| {
            let n = edits::name_for(p);
            files.push((n.clone(), p.to_path_buf()));
            n
        };
        let steps = self
            .steps()
            .iter()
            .map(|s| edits::Step {
                file: name(&s.raw),
                profile: s.profile.clone(),
                refine_passes: s.refine_passes,
                hires_passes: s.hires_passes,
                step: s.step,
                label: s.label.clone(),
            })
            .collect();
        let brushes = self
            .brushes
            .iter()
            .map(|(tool, b)| edits::BrushRec { tool: *tool, file: name(&b.mask), amount: b.amount, from: b.from })
            .collect();
        let record = edits::Record {
            version: edits::VERSION,
            at: if self.history.is_empty() { 0 } else { self.at },
            steps,
            filters: self.filters,
            area: self.area,
            brushes,
        };
        (record, files)
    }

    /// Everything this image owns: the display, and every step's raw and
    /// thumbnail — the current one among them.
    fn remove_files(&self) {
        let _ = std::fs::remove_file(&self.display);
        for b in self.brushes.values() {
            let _ = std::fs::remove_file(&b.mask);
        }
        for s in self.steps() {
            s.remove_files();
        }
        let _ = std::fs::remove_file(&self.raw);
        let _ = std::fs::remove_file(thumb_path(&self.raw));
    }
}

pub struct Engine {
    cfg: Config,
    fsr: SharedFsr,
    /// `work/current/`: every file a live result or a pass in flight owns.
    /// Its own folder so `work/`'s root holds only the archives, and so
    /// emptying it — on start and on *Close server* — is one sweep that cannot
    /// reach anything durable.
    scratch: PathBuf,
    /// The durable half of `work/`, plus the favourites shelf under `user/`.
    /// Written on a generate, read on an open; which shelf an open reads is a
    /// [`workitems::Shelf`] the request carries.
    items: workitems::Store,
    /// The clip archive. Unlike `items` this is written *through* rather than
    /// copied into — a clip has no scratch stage; see [`crate::videos`].
    videos: VideoStore,
    /// Shared with the connection threads: progress out, cancel in.
    monitor: Monitor,
    /// Escalatable results, shared with the display lane.
    retained: Arc<Mutex<Retained>>,
}

/// The scratch folder under `work/`. See [`Engine::scratch`].
pub fn scratch_dir(work_dir: &Path) -> PathBuf {
    work_dir.join("current")
}

/// Empty the scratch folder. Run on start — job ids restart at 0, so a
/// leftover would collide with a new job's file — and by *Close server*,
/// which needs no setting for it: nothing in here is anything but scratch.
pub fn clear_scratch(work_dir: &Path) {
    purge_pngs(&scratch_dir(work_dir));
    purge_pngs(&preview_dir(work_dir));
}

/// Where sd-cli writes the live preview of the run in flight (`sd::Monitor`).
/// Inside scratch, and emptied by the runner before every run as well.
pub fn preview_dir(work_dir: &Path) -> PathBuf {
    scratch_dir(work_dir).join("preview")
}

impl Engine {
    pub fn new(cfg: Config, monitor: Monitor) -> Result<Engine> {
        let work_dir = cfg.base_dir.join("work");
        let scratch = scratch_dir(&work_dir);
        std::fs::create_dir_all(&scratch).ok();
        clear_scratch(&work_dir);
        // Scratch used to live in `work/` itself. Swept once more here so an
        // install from before `work/current/` doesn't keep its last eight
        // results' PNGs in the root for ever. Non-recursive and `.png` only,
        // so the archives under `work/` are out of its reach.
        purge_pngs(&work_dir);
        let items = workitems::Store::new(&work_dir, &cfg.user_dir());
        let videos = VideoStore::new(&work_dir, &cfg.user_dir());
        let fsr = Arc::new(Mutex::new(Fsr::new()?));
        let retained = Arc::new(Mutex::new(Retained::with_store(workitems::Store::new(&work_dir, &cfg.user_dir()))));
        // Fail fast with a friendly message if the sd binary is missing.
        SdRunner::new(&cfg).preflight()?;
        Ok(Engine {
            cfg,
            fsr,
            scratch,
            items,
            videos,
            monitor,
            retained,
        })
    }

    /// The display lane, sharing this engine's FSR device and retained images.
    pub fn display(&self) -> Display {
        Display {
            cfg: self.cfg.clone(),
            fsr: self.fsr.clone(),
            scratch: self.scratch.clone(),
            items: workitems::Store::new(&self.cfg.base_dir.join("work"), &self.cfg.user_dir()),
            retained: self.retained.clone(),
        }
    }

    pub fn cfg(&self) -> &Config {
        &self.cfg
    }

    pub fn monitor(&self) -> &Monitor {
        &self.monitor
    }

    /// For the HTTP side: pinning an image a queued Refine will need.
    pub fn retained(&self) -> Arc<Mutex<Retained>> {
        self.retained.clone()
    }

    fn fsr(&self) -> MutexGuard<'_, Fsr> {
        lock(&self.fsr)
    }

    /// A runner wired to this engine's monitor. Every pass goes through here, so
    /// there is one place that decides a render is observable and cancellable
    /// rather than three that have to remember to be.
    /// Requantize a model file. No GPU, no `Pending`, no scratch — see
    /// [`crate::sd::SdRunner::convert`] for why it holds the worker anyway.
    ///
    /// The output is checked for size afterwards rather than trusted: a
    /// conversion that ran out of disk halfway leaves a short file and exits
    /// non-zero, but a *cancelled* one leaves a short file and is reported as a
    /// stop, and either way what is on disk now is a partial model that
    /// discovery would happily list. So a failure removes it.
    pub fn convert(&mut self, plan: &crate::convert::Plan) -> Result<ConvertResult> {
        let t = Instant::now();
        if plan.native {
            // A VAE to f16, which sd.cpp's converter can't do (see `half`). No
            // scales to fold: nothing in it is fp8.
            let r = crate::half::safetensors_to_f16(&plan.source, &plan.out)?;
            eprintln!(
                "[yasdig] convert: {} of {} tensors to f16, the rest copied as they were",
                r.halved, r.tensors
            );
            return Ok(ConvertResult {
                out: plan.out.clone(),
                source_bytes: plan.source_bytes,
                estimated_bytes: plan.estimated_bytes,
                bytes: std::fs::metadata(&plan.out)?.len(),
                ty: plan.ty.clone(),
                ms: t.elapsed().as_millis(),
                folded: 0,
            });
        }
        let step = if plan.int8 {
            // Native for the unpack, so a Stop then lands; ended on every exit.
            self.monitor.begin_native("convert");
            let r = self.convert_step(plan);
            self.monitor.end_native();
            r
        } else {
            self.sd().convert(plan)
        };
        if let Err(e) = step {
            let _ = std::fs::remove_file(&plan.out);
            return Err(e);
        }
        // sd.cpp copies a scaled-fp8 file's per-tensor scales across unfolded,
        // and the raw-magnitude matmul overflows Vulkan's fp16 accumulators
        // (`foldscale`). A file nothing was scaled in is untouched.
        let fold = match crate::foldscale::fold(&plan.out) {
            Ok(r) => r,
            Err(e) => {
                let _ = std::fs::remove_file(&plan.out);
                return Err(e.context("folding the fp8 scales into the converted file"));
            }
        };
        let bytes = std::fs::metadata(&plan.out)
            .with_context(|| {
                format!(
                    "sd-cli reported success but wrote nothing to {}",
                    plan.out.display()
                )
            })?
            .len();
        Ok(ConvertResult {
            out: plan.out.clone(),
            source_bytes: plan.source_bytes,
            estimated_bytes: plan.estimated_bytes,
            bytes,
            ty: plan.ty.clone(),
            ms: t.elapsed().as_millis(),
            folded: fold.folded,
        })
    }

    /// Merge two (three) image models — see [`crate::merge`].
    ///
    /// Up to three steps, each stoppable: sd-cli unpacks any quantized input
    /// to an f16 GGUF under `work/merge/` (scales folded, as Convert does);
    /// the merge runs here, a tensor at a time; and a quantized result is made
    /// from the merged f16 by sd-cli through A's slot. Every staged file is
    /// removed on the way out, whatever happened, and a failed or stopped run
    /// leaves no result.
    pub fn merge(&mut self, plan: &crate::merge::Plan) -> Result<MergeResult> {
        let t = Instant::now();
        let monitor = self.monitor.clone();
        // Native for the whole job, so a Stop that lands between two steps
        // still marks it rather than answering "can't be stopped".
        monitor.begin_native("merge");
        struct Cleanup<'a>(Vec<PathBuf>, &'a crate::sd::Monitor);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                for p in &self.0 {
                    let _ = std::fs::remove_file(p);
                }
                self.1.end_native();
            }
        }
        let mut staged = Cleanup(Vec::new(), &monitor);
        let check = |m: &crate::sd::Monitor| -> Result<()> {
            if m.was_cancelled() {
                bail!("merge {}", crate::sd::CANCELLED);
            }
            Ok(())
        };

        let mut unpacked = Vec::new();
        let mut path_of = |input: &crate::merge::Input, staged: &mut Cleanup| -> Result<PathBuf> {
            let Some(u) = &input.unpack else {
                return Ok(input.path.clone());
            };
            check(&monitor)?;
            staged.0.push(u.out.clone());
            self.convert_step(u).with_context(|| format!("unpacking {} to f16", input.file))?;
            if !u.int8 {
                crate::foldscale::fold(&u.out).context("folding the fp8 scales into the unpacked copy")?;
            }
            unpacked.push(input.file.clone());
            Ok(u.out.clone())
        };
        let a = path_of(&plan.a, &mut staged)?;
        let b = path_of(&plan.b, &mut staged)?;
        let c = plan.c.as_ref().map(|c| path_of(c, &mut staged)).transpose()?;
        check(&monitor)?;
        // `begin` inside each unpack cleared the progress line; put ours back.
        monitor.begin_native("merge");

        struct Watch<'a>(&'a crate::sd::Monitor);
        impl crate::merge::Watch for Watch<'_> {
            fn progress(&self, done: u64, total: u64, rate: f64) {
                let step = |b: u64| (b / 100_000_000) as u32;
                self.0.advance_native("merge", step(done), step(total).max(1), &format!("{:.0} MB/s", rate / 1e6));
            }
            fn stopped(&self) -> bool {
                self.0.was_cancelled()
            }
        }
        let stage = plan.quantize.as_ref().map(|q| q.source.clone());
        let merged_to = stage.clone().unwrap_or_else(|| plan.out.clone());
        if let Some(s) = &stage {
            staged.0.push(s.clone());
        }
        let report = crate::merge::merge_files(
            &a,
            &b,
            c.as_deref(),
            plan.mode,
            plan.alpha,
            crate::merge::stage_type(plan),
            &merged_to,
            &plan.note,
            &Watch(&monitor),
        )?;
        // The unpacked inputs aren't needed any more; free the disk before a
        // quantize writes the result beside them.
        for p in staged.0.iter().filter(|p| Some(*p) != stage.as_ref()) {
            let _ = std::fs::remove_file(p);
        }
        if let Some(q) = &plan.quantize {
            check(&monitor)?;
            if let Err(e) = SdRunner::watched(&self.cfg, &monitor).convert(q) {
                let _ = std::fs::remove_file(&plan.out);
                return Err(e.context(format!("quantizing the merged model to {}", plan.ty)));
            }
        }
        let bytes = std::fs::metadata(&plan.out)
            .with_context(|| format!("the merge reported success but wrote nothing to {}", plan.out.display()))?
            .len();
        Ok(MergeResult {
            out: plan.out.clone(),
            bytes,
            ty: plan.ty.clone(),
            ms: t.elapsed().as_millis(),
            merged: report.merged,
            copied: report.copied,
            coverage: report.coverage,
            unpacked,
        })
    }

    /// Bake LoRAs into a copy of a model ([`crate::merge::BakePlan`]): unpack
    /// a scaled-fp8 source, bake, then quantize when a q-type was asked for.
    /// Every stage, and a half-written result, is removed on every exit.
    pub fn bake(&mut self, plan: &crate::merge::BakePlan) -> Result<BakeResult> {
        let t = Instant::now();
        let monitor = self.monitor.clone();
        monitor.begin_native("bake");
        struct Cleanup<'a>(Vec<PathBuf>, &'a crate::sd::Monitor);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                for p in &self.0 {
                    let _ = std::fs::remove_file(p);
                }
                self.1.end_native();
            }
        }
        // The result is in the list until it's whole; `keep` takes it out.
        let mut staged = Cleanup(vec![plan.out.clone()], &monitor);
        let check = |m: &crate::sd::Monitor| -> Result<()> {
            if m.was_cancelled() {
                bail!("bake {}", crate::sd::CANCELLED);
            }
            Ok(())
        };
        let source = match &plan.model.unpack {
            Some(u) => {
                staged.0.push(u.out.clone());
                self.convert_step(u).with_context(|| format!("unpacking {} to f16", plan.model.file))?;
                if !u.int8 {
                    crate::foldscale::fold(&u.out).context("folding the fp8 scales into the unpacked copy")?;
                }
                check(&monitor)?;
                u.out.clone()
            }
            None => plan.model.path.clone(),
        };
        staged.0.push(plan.baked.clone());
        SdRunner::watched(&self.cfg, &monitor).bake(plan, &source).map_err(|e| {
            e.context(format!(
                "baking the LoRAs into {} (estimated to peak at {:.1} GB of memory)",
                plan.model.file,
                plan.ram as f64 / 1e9
            ))
        })?;
        let lora_note = monitor.lora_note();
        if let Some(u) = &plan.model.unpack {
            let _ = std::fs::remove_file(&u.out);
        }
        if let Some(q) = &plan.quantize {
            check(&monitor)?;
            SdRunner::watched(&self.cfg, &monitor)
                .convert(q)
                .with_context(|| format!("quantizing the baked model to {}", plan.ty))?;
        }
        let bytes = std::fs::metadata(&plan.out)
            .with_context(|| format!("sd-cli reported success but wrote nothing to {}", plan.out.display()))?
            .len();
        staged.0.retain(|p| *p != plan.out);
        Ok(BakeResult { out: plan.out.clone(), bytes, ty: plan.ty.clone(), ms: t.elapsed().as_millis(), lora_note })
    }

    fn sd(&self) -> SdRunner<'_> {
        SdRunner::watched(&self.cfg, &self.monitor)
    }

    /// Run a [`crate::convert::Plan`]: sd-cli's convert, or for a ComfyUI INT8
    /// source ([`crate::int8rot`]) the native unpack first — straight into
    /// `out` when that is a `.safetensors` (Merge and Bake's f16 copy), else
    /// into a stage in `work/merge/` that sd-cli then converts and that is
    /// removed either way. The caller holds the monitor native
    /// (`begin_native`), which is what lets a Stop reach the unpack.
    fn convert_step(&self, plan: &crate::convert::Plan) -> Result<()> {
        if !plan.int8 {
            return self.sd().convert(plan);
        }
        struct Watch<'a>(&'a crate::sd::Monitor);
        impl crate::merge::Watch for Watch<'_> {
            fn progress(&self, done: u64, total: u64, rate: f64) {
                let step = |b: u64| (b / 100_000_000) as u32;
                self.0.advance_native("unpack", step(done), step(total).max(1), &format!("{:.0} MB/s", rate / 1e6));
            }
            fn stopped(&self) -> bool {
                self.0.was_cancelled()
            }
        }
        let direct = plan.out.extension().is_some_and(|e| e == "safetensors");
        let stage = if direct {
            plan.out.clone()
        } else {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            crate::merge::work_dir(&self.cfg).join(format!("{stamp}-int8-f16.safetensors"))
        };
        let r = crate::int8rot::unpack(&plan.source, &stage, &Watch(&self.monitor));
        let r = match r {
            Ok(u) => {
                eprintln!(
                    "[yasdig] unpacked {} INT8 weights ({} rotated) of {} tensors",
                    u.unpacked, u.unrotated, u.tensors
                );
                if direct {
                    return Ok(());
                }
                if self.monitor.was_cancelled() {
                    Err(anyhow::anyhow!("convert {}", crate::sd::CANCELLED))
                } else {
                    let from_stage = crate::convert::Plan { source: stage.clone(), int8: false, ..plan.clone() };
                    self.sd().convert(&from_stage)
                }
            }
            Err(e) => Err(e),
        };
        if !direct {
            let _ = std::fs::remove_file(&stage);
        }
        r
    }

    /// Resolve a `work/output/` stem to the file it names.
    ///
    /// The client never sends a path — it picks a stem the server published
    /// through `GET /outputs`, and `valid_id` is the whitelist that makes that
    /// safe (digits, letters and `-`, so `.` and `/` aren't in the alphabet).
    /// Shared by [`Engine::video`], [`Engine::img2img`] and
    /// [`Display::open_output`]: all three start from a finished image, and a
    /// second copy of this check is a second place for it to be gotten wrong.
    fn output_source(&self, stem: &str) -> Result<PathBuf> {
        output_source(&self.items, stem)
    }

    /// A part deleted since this picture was made or reopened is the model's
    /// pick now ([`Config::refit_parts`]), before a pass runs on it.
    fn refit(&self, p: &mut Pending) {
        for note in self.cfg.refit_parts(&mut p.profile) {
            eprintln!("[yasdig] {note}");
        }
    }

    /// Point a pending result at a different checkpoint before an escalation
    /// runs on it.
    ///
    /// The swap is **wholesale**: the named entry's profile replaces the
    /// retained one entirely, bringing its own `refine_*`, `hires_*`,
    /// `hires_max_side`, `weight_type`, `extra_args` and
    /// slider starting points with it. `EscalateRequest::apply` then folds the
    /// panel's explicit boxes on top, which is the right order — the page
    /// refills those boxes from the selected model, so what it sends is already
    /// that model's numbers unless the user typed over them.
    ///
    /// A field-wise merge was the other option and is the trap from the top of
    /// CLAUDE.md wearing a different hat: every knob would have to become an
    /// `Option` so "unset" could be told from "set to the default", and half of
    /// them would silently keep the old model's value.
    ///
    /// The replaced profile is what gets retained in the new `Pending`, so
    /// `can_refine`, `can_hires` and where the sliders reset all describe the
    /// model that actually ran. That is the honest answer and it is what keeps a
    /// saved sidecar true.
    fn swap_model(&self, p: &mut Pending, over: &EscalateRequest) -> Result<()> {
        // An empty string is what an unchosen `<select>` sends, and it means the
        // same as not sending the field at all.
        let Some(name) = over.template.as_deref().filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        if name == p.profile.name {
            return Ok(());
        }
        let next = self.model(name)?;
        next.require_files()?;
        eprintln!(
            "[yasdig] escalating with '{}' instead of '{}'",
            next.name, p.profile.name
        );
        // The two escalation checkpoints survive the replace, and that is not the
        // field-wise merge this doc comment just argued against: they are
        // request-only, so `next` always has them `None` and there is nothing of
        // the incoming checkpoint's to merge with. They say what the user means
        // to finish with, which no checkpoint has an opinion about — and a saved
        // output's sidecar has to keep saying it after the swap that used them.
        let (refine_model, hires_model) =
            (p.profile.refine_model.clone(), p.profile.hires_model.clone());
        // The layout is the picture's, not the checkpoint's, so it survives a
        // swap to another model that reads one — and is dropped on one that
        // doesn't, where `validate` would refuse it.
        let layout = p.profile.layout.take().filter(|_| next.family.takes_layout());
        p.profile = next.clone();
        p.profile.refine_model = refine_model;
        p.profile.hires_model = hires_model;
        p.profile.layout = layout;
        Ok(())
    }

    /// One model, resolved **now**.
    ///
    /// This used to read a registry built once in [`Engine::new`], which quietly
    /// broke the promise the rest of the program makes about it: `/models` is
    /// served live, so a checkpoint dropped in while the server ran appeared in
    /// the select and then failed here as an unknown model, and a model's saved
    /// defaults never reached a run. Resolving per job is a few header reads
    /// that `discover`'s memo answers from memory, against a multi-second
    /// diffusion — the same trade `Config::registry` documents.
    fn model(&self, name: &str) -> Result<Profile> {
        let mut reg = self.cfg.registry();
        match reg.remove(name) {
            // The one door generate, Hi-res and Refine resolve a model through,
            // so a fill-only model is refused here once: from noise, or over a
            // whole picture, it has nothing to fill. Extend finds it itself
            // (`Config::fill_model`).
            Some(p) if p.family.fill_only() => bail!(
                "'{name}' is a {} model — it extends pictures (Refine… → Extend) rather than \
                 generating them",
                p.family.label()
            ),
            Some(p) => Ok(p),
            None => bail!(
                "unknown model '{name}' — available: {}",
                reg.keys().cloned().collect::<Vec<_>>().join(", ")
            ),
        }
    }

    pub fn adapter_name(&self) -> String {
        self.fsr().adapter_name().to_string()
    }

    pub fn run(&mut self, req: &GenRequest, pin: bool) -> Result<GenResult> {
        self.run_in(req, pin, Slot::Image)
    }

    /// [`Engine::run`], retained in `slot` — an agent's round is `Slot::Agent`.
    pub fn run_in(&mut self, req: &GenRequest, pin: bool, slot: Slot) -> Result<GenResult> {
        let mut profile = self.model(&req.template)?;
        // Apply per-request overrides onto the profile.
        if let Some(v) = req.steps {
            profile.steps = v;
        }
        if let Some(v) = req.cfg_scale {
            profile.cfg_scale = v;
        }
        if let Some(v) = &req.sampler {
            if !v.is_empty() {
                profile.sampler = v.clone();
            }
        }
        if let Some(v) = &req.scheduler {
            if !v.is_empty() {
                profile.scheduler = v.clone();
            }
        }
        if let Some(v) = &req.cache_mode {
            if !v.is_empty() {
                profile.cache_mode = v.clone();
            }
        }
        if let Some(v) = &req.memory {
            if !v.is_empty() {
                profile.memory = v.clone();
            }
        }
        if let Some(v) = req.width {
            profile.width = v;
        }
        if let Some(v) = req.height {
            profile.height = v;
        }
        // Bounded by `validate()` below, which already holds it to
        // `1.0..=MAX_UPSCALE` — 1.0 being the legal bottom rather than a special
        // case, because that is FSR skipped.
        if let Some(v) = req.upscale_factor {
            profile.upscale_factor = v;
        }
        // Absent keeps the default; present-and-empty is FSR. `named` is what
        // turns the second into `None`, the same rule the checkpoint pickers use.
        if req.upscaler.is_some() {
            profile.upscaler = named(&req.upscaler);
        }
        if let Some(v) = req.refine_steps {
            profile.refine_steps = v;
        }
        if let Some(v) = req.refine_strength {
            profile.refine_strength = v;
        }
        if let Some(v) = req.refine_cfg_scale {
            profile.refine_cfg_scale = Some(v);
        }
        if let Some(v) = req.hires_steps {
            profile.hires_steps = v;
        }
        if let Some(v) = req.hires_strength {
            profile.hires_strength = v;
        }
        if let Some(v) = req.hires_cfg_scale {
            profile.hires_cfg_scale = Some(v);
        }
        // Retained rather than acted on: this generate runs neither pass. It is
        // here so the archived work item names the checkpoints that were chosen
        // to finish it, and reopening the item can put them back in the pickers.
        // An empty string is what an unchosen select sends and means the same as
        // not sending the field, the same rule `swap_model` applies.
        profile.refine_model = named(&req.refine_model);
        profile.hires_model = named(&req.hires_model);
        if let Some(v) = req.sharpness {
            profile.sharpness = v;
        }
        if let Some(v) = req.clarity {
            profile.clarity = v;
        }
        // Whole-list replacement rather than a merge: the picker on the page is
        // the complete answer to "what is attached", so an empty list has to be
        // able to mean none. See [`GenRequest::loras`].
        if let Some(v) = &req.loras {
            profile.loras = v.clone();
        }
        if let Some(v) = &req.references {
            profile.references = v.clone();
        }
        if let Some(v) = &req.cast {
            profile.cast = v.clone();
        }
        profile.layout = req.layout.clone().filter(|l| !l.items.is_empty());
        // Absent keeps the model's own (a distilled file's schedule); the page
        // sends one only with a turbo LoRA.
        if let Some(s) = &req.sigmas {
            profile.sigmas = s.clone();
        }
        if let Some(parts) = &req.parts {
            self.cfg.apply_parts(&mut profile, parts)?;
        }
        // The overrides can push the denoise strengths out of range even though
        // the profile was fine at load, and this profile is what the later
        // refine/hi-res passes run with.
        profile.validate()?;
        // Before anything expensive: sd.cpp would warn and carry on without a
        // LoRA it can't find, which is two minutes spent on the wrong picture.
        self.cfg.check_loras(&profile.loras, profile.family)?;
        // Resolved here for the same reason: a deleted model file would
        // otherwise fail only after the render it was going to enlarge.
        let upscaler = self.cfg.check_upscaler(&profile.upscaler)?;
        // The cast picked, looked up now (a deleted entry fails before the
        // render) and named on the profile for the record.
        let (cast_words, cast_pictures) = crate::cast::resolve(&crate::cast::CastStore::of(&self.cfg), &mut profile.cast)?;
        let tpl = &profile;

        profile.require_files()?;
        if req.prompt.trim().is_empty() {
            bail!("prompt is empty");
        }

        let seed = if req.seed < 0 { random_seed() } else { req.seed };
        // Variables are drawn here rather than in the page: the prompt box has to
        // keep `{animal}` for the next image of a run, so what ran and what was
        // typed are different strings — and this is the side that records what
        // ran, into the work item and into the `Pending` every escalation reads.
        // The roll follows `seed`, so the promise the seed box makes still holds.
        // See [`crate::variables`].
        let vars = self.cfg.settings().variables;
        // The cast's looks lead what was typed, and become part of what ran:
        // the work item, every pass on the image and its sidecar read the
        // composed prompt, while the typed one (below) puts the short
        // sentence back in the box on a reopen, beside its chips.
        let prompt = crate::cast::compose(&cast_words, &variables::expand(&req.prompt, &vars, seed)?);
        let negative = req
            .negative
            .as_deref()
            .map(|n| variables::expand(n, &vars, seed))
            .transpose()?;
        // The other half of what this image is: the sentence as typed, kept
        // only where the roll changed it. Reopening the work item puts this one
        // back in the box rather than the animal it drew, and the seed beside it
        // makes that lossless — see [`crate::variables::typed`].
        let typed_prompt = variables::typed(&req.prompt, &prompt);
        let typed_negative = req
            .negative
            .as_deref()
            .zip(negative.as_deref())
            .and_then(|(src, out)| variables::typed(src, out));
        let id = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut scratch = Scratch::default();
        let lowres = scratch.path(self.scratch.join(format!("{id}-0-base.png")));
        let raw = scratch.path(self.scratch.join(format!("{id}-0-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-0-full.png")));

        let sd = self.sd();
        let neg = negative.as_deref();

        // Before the render rather than at the enlarge: a 4096 base at 4× is
        // past any limit, and two minutes of txt2img shouldn't find that out.
        let (ow, oh) = crate::fsr::out_size((tpl.width, tpl.height), tpl.upscale_factor);
        self.check_side(ow, oh)?;

        // The references, copied into scratch — never adopted, invariant 8 —
        // and shrunk to the model's own size when bigger: each costs attention
        // tokens like the image does, so a phone photo would be several images'
        // worth of memory and time. Resolved before the render, so a deleted
        // output fails now rather than after it.
        // The cast's pictures first, then the files a caller staged, then the
        // person's own references — the order the prompt's "image 1" counts.
        if !req.ref_paths.is_empty() && !tpl.family.takes_references() {
            bail!("'{}' can't follow a reference picture", tpl.name);
        }
        if cast_pictures.len() + req.ref_paths.len() + tpl.references.len() > crate::config::MAX_REFERENCES {
            bail!("at most {} reference images, cast pictures included", crate::config::MAX_REFERENCES);
        }
        let mut sources = cast_pictures;
        sources.extend(req.ref_paths.iter().cloned());
        for stem in &tpl.references {
            sources.push(self.output_source(stem)?);
        }
        let mut refs = Vec::new();
        for (i, src) in sources.iter().enumerate() {
            let dst = scratch.path(self.scratch.join(format!("{id}-0-ref{}.png", i + 1)));
            stage_reference(src, &dst, tpl.width.max(tpl.height))?;
            refs.push(dst);
        }

        // 1) Distilled generation at base resolution.
        let t = Instant::now();
        let ref_side = Some(self.cfg.settings().reference_size);
        let cond = crate::layout::conditioned(tpl, &prompt, (tpl.width, tpl.height), &vars, seed, &self.cast_looks(tpl))?;
        sd.txt2img(tpl, &cond, neg, seed, &lowres, &refs, ref_side)?;
        let gen_ms = t.elapsed().as_millis();
        // Read now: an ESRGAN enlarge below is another sd-cli run, which resets it.
        let (cache_skipped, cache_steps) = self.monitor.cache_skip().unwrap_or_default();
        let load_ms = self.monitor.load_ms();
        let stages = self.monitor.stages();
        let lora_note = self.monitor.lora_note();

        // 2) Upscale, unsharpened — EASU by default, which is cheap and enough
        //    on its own for a draft, or an ESRGAN model. Quality is escalated
        //    afterwards via `refine` and `hires`, both of which read this image
        //    rather than the sharpened one.
        let t = Instant::now();
        let upscale_ms = self.enlarge(
            &lowres,
            &raw,
            tpl.upscale_factor,
            upscaler.as_deref(),
        )?;
        // Nothing reads the base render once it has been upscaled — every
        // escalation works at output resolution now — so it stays in `scratch`
        // and goes when this returns, whichever way it returns.

        // 3) Sharpen for display.
        let filters = Filters::starting_at(tpl.sharpness, tpl.clarity);
        let (png, w, h) = publish(&self.fsr, &raw, &display, &filters, None, &NO_BRUSHES, None)?;
        let fsr_ms = t.elapsed().as_millis() - upscale_ms;

        // Past every `?`: these two are the result, and the `Pending` below owns
        // them. Anything the guard still holds is an intermediate.
        scratch.keep(&raw);
        scratch.keep(&display);

        // Archive the generation. A *copy* of `raw`, deliberately: the `Pending`
        // below still owns the original, and the first refine will delete it.
        // The unsharpened image is what gets stored, for the same reason every
        // escalation reads it — it's what the diffusion actually produced, and
        // the display filters are re-applied on the way out.
        //
        // Failing here does not fail the generation. The image on screen is worth
        // more than its archive entry, and the alternative is throwing away a
        // render that already cost minutes because a disk was full.
        let mut item = WorkItem {
            id: workitems::new_id(seed),
            created_ms: now_ms(),
            prompt: prompt.clone(),
            negative: negative.clone(),
            typed_prompt: typed_prompt.clone(),
            typed_negative: typed_negative.clone(),
            seed,
            template: req.template.clone(),
            width: w,
            height: h,
            thumb_width: 0,
            thumb_height: 0,
            refine_passes: 0,
            hires_passes: 0,
            step: 0,
            sharpness: profile.sharpness,
            clarity: profile.clarity,
            // A txt2img has no source image by definition.
            source: None,
            profile: profile.clone(),
            agent: None,
        };
        let work_id = match self.items.save(&raw, &mut item) {
            Ok(()) => Some(item.id),
            Err(e) => {
                eprintln!("[yasdig] could not archive work item: {e:#}");
                None
            }
        };

        // Retain the intermediates so the next step up the ladder doesn't have
        // to re-run this one.
        let entry = Pending {
            history: Vec::new(),
            at: 0,
            raw,
            raw_w: w,
            raw_h: h,
            display,
            filters,
            area: None,
            brushes: Brushes::new(),
            profile: profile.clone(),
            prompt: prompt.clone(),
            negative: negative.clone(),
            typed_prompt,
            typed_negative,
            seed,
            work_id,
            source: None,
            opened_from: None,
            edits_protected: false,
            refine_passes: 0,
            hires_passes: 0,
            step: 0,
        };
        let result = entry.result(id, png, Timings {
            gen_ms,
            upscale_ms,
            fsr_ms,
            cache_skipped,
            cache_steps,
            weights: self.monitor.placement(),
            load_ms,
            stages,
            lora_note,
            ..Default::default()
        });
        // `pin` is a run holding this image for the hi-res and refine still to
        // come — see [`Live::pins`].
        lock(&self.retained).store(id, slot, entry, pin);
        Ok(result)
    }

    /// One img2img pass over an image the user supplied, producing a result that
    /// joins the ordinary ladder: refine, hi-res, the sliders and Save all work
    /// on it afterwards exactly as they do on a generation.
    ///
    /// Structurally this is `run` with the txt2img swapped for a source image,
    /// and `open`'s copy-in rule bolted to the front. Both halves matter:
    ///
    /// * The source lives in `work/output/` and belongs to the user. It is
    ///   **copied** into scratch, never adopted — a `Pending` pointing at it
    ///   would have `remove_files` delete the user's own image on the first
    ///   refine, which is invariant 8's failure in a new place.
    /// * There is no EASU stage. `run` generates small and upscales because that
    ///   is cheap; here the pixels already exist at whatever size they exist at,
    ///   and the only sizing question is whether that size is affordable — see
    ///   [`fit_to`].
    pub fn img2img(&mut self, req: &Img2ImgRequest, pin: bool) -> Result<GenResult> {
        let mut profile = self.model(&req.template)?;
        // The same fold as `run`, minus width/height: this pass sends no -W/-H,
        // so a base size would be a box that does nothing.
        if let Some(v) = req.steps {
            profile.steps = v;
        }
        if let Some(v) = req.cfg_scale {
            profile.cfg_scale = v;
        }
        if let Some(v) = &req.sampler {
            if !v.is_empty() {
                profile.sampler = v.clone();
            }
        }
        if let Some(v) = &req.scheduler {
            if !v.is_empty() {
                profile.scheduler = v.clone();
            }
        }
        if let Some(v) = &req.cache_mode {
            if !v.is_empty() {
                profile.cache_mode = v.clone();
            }
        }
        if let Some(v) = &req.memory {
            if !v.is_empty() {
                profile.memory = v.clone();
            }
        }
        if let Some(v) = req.source_strength {
            profile.source_strength = v;
        }
        if let Some(v) = req.refine_steps {
            profile.refine_steps = v;
        }
        if let Some(v) = req.refine_strength {
            profile.refine_strength = v;
        }
        if let Some(v) = req.refine_cfg_scale {
            profile.refine_cfg_scale = Some(v);
        }
        if let Some(v) = req.hires_steps {
            profile.hires_steps = v;
        }
        if let Some(v) = req.hires_strength {
            profile.hires_strength = v;
        }
        if let Some(v) = req.hires_cfg_scale {
            profile.hires_cfg_scale = Some(v);
        }
        // See `run`: retained, not acted on.
        profile.refine_model = named(&req.refine_model);
        profile.hires_model = named(&req.hires_model);
        if let Some(v) = req.sharpness {
            profile.sharpness = v;
        }
        if let Some(v) = req.clarity {
            profile.clarity = v;
        }
        if let Some(v) = &req.loras {
            profile.loras = v.clone();
        }
        // Words only: a pass over a source takes no references (its start
        // image is the picture it works from), so a picture tick is dropped
        // rather than refused, as the page never sends one here.
        if let Some(v) = &req.cast {
            profile.cast = v.iter().map(|c| crate::config::CastPick { picture: false, ..c.clone() }).collect();
        }
        profile.layout = req.layout.clone().filter(|l| !l.items.is_empty());
        if let Some(parts) = &req.parts {
            self.cfg.apply_parts(&mut profile, parts)?;
        }
        profile.validate()?;
        self.cfg.check_loras(&profile.loras, profile.family)?;

        profile.require_files()?;
        if req.prompt.trim().is_empty() {
            bail!("prompt is empty");
        }

        let stored = self.output_source(&req.source)?;
        let seed = if req.seed < 0 { random_seed() } else { req.seed };
        // The same roll as a txt2img's, and the same cast looks before it, for
        // the same reasons — see `run`.
        let vars = self.cfg.settings().variables;
        let (cast_words, _) = crate::cast::resolve(&crate::cast::CastStore::of(&self.cfg), &mut profile.cast)?;
        let prompt = crate::cast::compose(&cast_words, &variables::expand(&req.prompt, &vars, seed)?);
        let negative = req
            .negative
            .as_deref()
            .map(|n| variables::expand(n, &vars, seed))
            .transpose()?;
        // The typed pair, exactly as in `run` — and it matters here too, because
        // an img2img generation is reopened through the same grid.
        let typed_prompt = variables::typed(&req.prompt, &prompt);
        let typed_negative = req
            .negative
            .as_deref()
            .zip(negative.as_deref())
            .and_then(|(src, out)| variables::typed(src, out));
        let id = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut scratch = Scratch::default();
        let src = scratch.path(self.scratch.join(format!("{id}-0-src.png")));
        let raw = scratch.path(self.scratch.join(format!("{id}-0-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-0-full.png")));

        // 1) Bring the source in at a size this card can diffuse at. A phone
        //    photo is 4032x3024 and a pass at that size is an out-of-memory on a
        //    24 GB card, so this is not optional politeness — a tab with no
        //    ceiling here is unusable on its most obvious input.
        let t = Instant::now();
        let budget = req.max_side.unwrap_or(profile.hires_max_side);
        let (sw, sh) = image::image_dimensions(&stored)
            .with_context(|| format!("reading {}", stored.display()))?;
        let (fw, fh) = fit_to((sw, sh), budget);
        if (fw, fh) == (sw, sh) {
            // Byte-for-byte, and no re-encode: whatever is fed to a diffusion
            // pass should not already be a generation of loss.
            std::fs::copy(&stored, &src)
                .with_context(|| format!("copying {}", stored.display()))?;
        } else if fw < sw {
            // Minification. Deliberately not EASU: it is a magnifier, and run
            // backwards it aliases. Lanczos3 is the standard answer and this
            // runs once per generation, against a diffusion measured in seconds.
            let img = image::open(&stored)
                .with_context(|| format!("loading {}", stored.display()))?;
            image::imageops::resize(&img, fw, fh, image::imageops::FilterType::Lanczos3)
                .save(&src)
                .with_context(|| format!("writing {}", src.display()))?;
        } else {
            // Magnification, which is EASU's whole job — and unsharpened, like
            // everything that feeds a diffusion pass.
            self.fsr()
                .process(&stored, &src, fw as f32 / sw as f32, &Filters::NONE)?;
        }
        let fsr_ms_in = t.elapsed().as_millis();

        // 2) The pass itself. `big_image` is asked of the size it will actually
        //    run at, which after step 1 is the source's size and not the
        //    original's.
        let t = Instant::now();
        let cond = crate::layout::conditioned(&profile, &prompt, (fw, fh), &vars, seed, &self.cast_looks(&profile))?;
        self.sd().img2img(
            &profile,
            &cond,
            negative.as_deref(),
            seed,
            &src,
            &raw,
            profile.source_strength,
            profile.steps,
            profile.cfg_scale,
            fw.max(fh) > BIG_IMAGE_SIDE,
            "img2img source",
            &[],
            None,
        )?;
        let gen_ms = t.elapsed().as_millis();
        let (cache_skipped, cache_steps) = self.monitor.cache_skip().unwrap_or_default();
        let load_ms = self.monitor.load_ms();
        let stages = self.monitor.stages();
        let lora_note = self.monitor.lora_note();

        // 3) Sharpen for display. Dimensions come from here, not from `fit_to`:
        //    sd.cpp rounds an init image to the latent grid and only warns.
        let t = Instant::now();
        let filters = Filters::starting_at(profile.sharpness, profile.clarity);
        let (png, w, h) = publish(&self.fsr, &raw, &display, &filters, None, &NO_BRUSHES, None)?;
        let fsr_ms = fsr_ms_in + t.elapsed().as_millis();

        scratch.keep(&raw);
        scratch.keep(&display);
        // `src` is not kept: nothing reads it again, and the image it was copied
        // from is still sitting in `work/output/` where the user put it.

        let mut item = WorkItem {
            id: workitems::new_id(seed),
            created_ms: now_ms(),
            prompt: prompt.clone(),
            negative: negative.clone(),
            typed_prompt: typed_prompt.clone(),
            typed_negative: typed_negative.clone(),
            seed,
            template: req.template.clone(),
            width: w,
            height: h,
            thumb_width: 0,
            thumb_height: 0,
            refine_passes: 0,
            hires_passes: 0,
            step: 0,
            sharpness: profile.sharpness,
            clarity: profile.clarity,
            source: Some(req.source.clone()),
            profile: profile.clone(),
            agent: None,
        };
        let work_id = match self.items.save(&raw, &mut item) {
            Ok(()) => Some(item.id),
            Err(e) => {
                eprintln!("[yasdig] could not archive work item: {e:#}");
                None
            }
        };

        let entry = Pending {
            history: Vec::new(),
            at: 0,
            raw,
            raw_w: w,
            raw_h: h,
            display,
            filters,
            area: None,
            brushes: Brushes::new(),
            profile,
            prompt: prompt.clone(),
            negative: negative.clone(),
            typed_prompt,
            typed_negative,
            seed,
            work_id,
            source: Some(req.source.clone()),
            opened_from: None,
            edits_protected: false,
            refine_passes: 0,
            hires_passes: 0,
            step: 0,
        };
        let result = entry.result(id, png, Timings {
            gen_ms,
            fsr_ms,
            cache_skipped,
            cache_steps,
            weights: self.monitor.placement(),
            load_ms,
            stages,
            lora_note,
            ..Default::default()
        });
        lock(&self.retained).store(id, Slot::Image, entry, pin);
        Ok(result)
    }

    /// Generate a clip.
    ///
    /// Deliberately not an escalation ladder. A still is cheap to make and
    /// expensive to perfect, so the image side generates small and climbs; a
    /// clip is expensive to make at all, and the two things that would improve
    /// one — FSR over the frames, a VACE pass over the frames — both read the
    /// frame sequence this writes, so they are separate actions on a finished
    /// clip rather than rungs held in memory. That is why there is no
    /// `VideoPending` and no eviction: the archive *is* the state.
    ///
    /// `req.source` names an image in `work/output/`, which becomes the first
    /// frame. Leaving it out runs the same checkpoint as plain text-to-video.
    pub fn video(&mut self, req: &VideoRequest) -> Result<VideoResult> {
        // Per-request overrides onto a *clone*, which is then stored in the
        // clip's sidecar — the same property `Engine::run` gives a still, and
        // the reason a clip can be reproduced from its own record.
        let mut m = resolve_video(&self.cfg, req)?;
        // Before minutes of render: a missing or wrong-family LoRA is a silent
        // drop in sd.cpp.
        self.cfg.check_video_loras(&m.picked_loras, m.family)?;

        if !m.exists {
            let missing: Vec<String> =
                m.missing().iter().map(|p| p.display().to_string()).collect();
            bail!(
                "video model '{}' is missing {} of its files:\n  {}",
                m.name,
                missing.len(),
                missing.join("\n  ")
            );
        }
        // The first frame, if there is one. Taken from `work/output/` rather
        // than the work item archive because that is the finished work — the
        // images that were worth keeping are the ones worth animating.
        let init = match &req.source {
            Some(stem) => Some(self.output_source(stem)?),
            None => None,
        };
        // An explicit negative wins, including an explicitly empty one; absent
        // inherits the model's, which for Wan is its own published prompt.
        let negative = req
            .negative
            .clone()
            .unwrap_or_else(|| m.negative_prompt.clone());

        let first = req.shots.first().context("say what happens: the clip has no shots")?;
        let seed = if first.seed < 0 { random_seed() } else { first.seed };
        // The same roll as a still's, over both prompts — see `run`. The
        // negative has already picked up the model's published one by here, and
        // that is plain text with no braces in it.
        let vars = self.cfg.settings().variables;
        let typed = first.text.trim().to_string();
        let prompt = variables::expand(&typed, &vars, seed)?;
        let rolled = variables::expand(&negative, &vars, seed)?;
        // Both typed halves are taken before the shadowing below, which is the
        // whole reason the rolled negative gets a name of its own here.
        let typed_prompt = variables::typed(&typed, &prompt);
        let typed_negative = variables::typed(&negative, &rolled);
        let negative = rolled;
        // *Every shot* rolls once, off shot 1's seed, so a rolled character is
        // the same one in every shot; a shot rolls off its own.
        let every_typed = req.every.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let every = match &every_typed {
            Some(e) => variables::expand(e, &vars, req.every_seed.filter(|s| *s >= 0).unwrap_or(seed))?,
            None => String::new(),
        };
        let mut shots = req.shots.clone();
        shots[0].seed = seed;
        let mut segments = plan_shots(&vars, &m, &shots, &every, &[], init.is_some())?;
        self.check_sounds(&segments)?;
        let n = segments.len();

        // A shot of a Video joins its other shots only at their model, size
        // and fps: refused before minutes of render, not after.
        if let Some(id) = &req.into {
            let want = crate::story::VideoLock {
                model: req.model.clone(),
                width: m.width,
                height: m.height,
                fps: m.effective_fps(),
                hires: m.hires,
            };
            self.videos.check_lock(id, &want)?;
        }

        // A soundtrack only survives in a container — see `videos::CONTAINER`.
        let sound = m.audio_vae.is_some();
        // Into a saved plan, keeping its id (and so its URLs and star), or a
        // clip of its own. A Video's shot drawn again renders under a new id
        // and takes the old one's place only once it is done, so a Stop or a
        // failure leaves the shot that was there.
        let mut replacing = None;
        let (id, created_ms, (pattern, mut dir)) = match &req.into {
            Some(id) => {
                let plan = self.videos.load(id)?;
                match crate::story::shot_of(id) {
                    Some((vid, _)) if plan.rendered => {
                        let fresh = self.videos.new_shot_id(&self.videos.load_video(vid)?);
                        replacing = Some(id.clone());
                        let prep = self.videos.prepare(&fresh, sound)?;
                        (fresh, plan.created_ms, prep)
                    }
                    _ => (id.clone(), plan.created_ms, self.videos.prepare_plan(id, sound)?),
                }
            }
            None => {
                let id = workitems::new_id(seed);
                let prep = self.videos.prepare(&id, sound)?;
                (id, now_ms(), prep)
            }
        };

        let t = Instant::now();
        let mut done = 0;
        let mut note = None;
        // Every shot carries the same LoRAs, so the first word on them holds.
        let mut lora = None;
        if m.family == crate::config::VideoFamily::Narrated {
            // No sd-cli: one speak run for every shot, then the stills. All
            // or nothing — a failure leaves no clip (the guard sweeps it).
            self.narrate(&id, &m, &[], &mut segments, init.as_deref())?;
            done = n;
        }
        for k in (0..n).filter(|_| m.family != crate::config::VideoFamily::Narrated) {
            // The first shot renders into the clip itself, from the picked
            // first frame; every other one into a folder of its own, from the
            // clip's last frame so far (or from nothing, a cut), and is then
            // joined.
            let ran = if k == 0 {
                self.render_first(&id, &m, &segments[0], &negative, init.as_deref(), &pattern, n)
            } else {
                self.render_shot(&id, &m, &segments[k], &negative, k, n).map(|start| {
                    segments[k].start = start;
                })
            };
            if let Err(e) = ran {
                // Shots already done are minutes of work: a Stop or a failure
                // past the first keeps them as the clip, and says so.
                if k == 0 {
                    return Err(e);
                }
                note = Some(cut_short(&e, k, n));
                break;
            }
            lora = lora.or_else(|| self.monitor.lora_note());
            if k == 0 && sound {
                self.videos.unpack(&id)?;
            }
            done = k + 1;
        }
        let note = also(note, lora);
        segments.truncate(done);
        if n > 1 {
            self.videos.drop_container(&id);
        }
        let gen_ms = t.elapsed().as_millis();

        // The record keeps shot 1's length as the model's, which is what an
        // old record's shots all ran at (`Clip::normalize`).
        m.frames = segments[0].frames;
        let mut clip = Clip {
            id,
            created_ms,
            prompt,
            negative,
            typed_prompt,
            typed_negative,
            seed,
            model: req.model.clone(),
            // Placeholders: `finish` replaces all three from the frames on disk,
            // because sd.cpp aligns a size up and a frame count down and only
            // warns about it.
            width: 0,
            height: 0,
            frames: 0,
            fps: m.effective_fps(),
            thumb_width: 0,
            thumb_height: 0,
            source: req.source.clone(),
            audio: false,
            video: m,
            versions: Vec::new(),
            every: every_typed,
            segments,
            favorite: false,
            shots: Vec::new(),
            shot_starts: Vec::new(),
            rendered: true,
            flow_shift_own: req.flow_shift_own,
            replaces: Vec::new(),
            draft: None,
        };
        self.videos.finish(&mut clip)?;
        // Past every `?`, so the guard stops being a sweeper. Everything before
        // this point leaves no half-written clip behind — which is the ordinary
        // path, not the rare one, because that is what Stop does. Nothing goes
        // to `work/output/`: a clip is a work item until *Save to output*.
        dir.keep();
        if let Some(old) = &replacing {
            self.videos.replace_shot(old, &clip.id)?;
            // As `replace_shot` recorded it, so the answer says the same.
            clip.replaces = self.videos.load(&clip.id).map(|c| c.replaces).unwrap_or_default();
        }
        self.videos.take_lock(&clip.id, crate::story::VideoLock::of(&clip))?;
        Ok(VideoResult { clip, gen_ms, note })
    }

    /// Narrated stills ([`crate::narration`]): `segs` (planned, appended after
    /// `before`) spoken by the voice model in one driver run, laid end to end,
    /// and each shot's picture fitted to the clip's size and held for as long
    /// as its speech. `init` is shot 1's picture when shot 1 is among `segs`.
    ///
    /// A shot with no voice of its own reads in the last one before it — one
    /// recording on shot 1 carries a whole narration. The frames after a
    /// shot's first are hard links to it, so a minute at 12 fps is one PNG per
    /// shot on disk; everything downstream (export, Save to output, Enlarge)
    /// still reads a frame per frame.
    fn narrate(
        &mut self,
        id: &str,
        m: &VideoModel,
        before: &[Segment],
        segs: &mut [Segment],
        init: Option<&Path>,
    ) -> Result<()> {
        let mmproj = m.mmproj.clone().context("this narrated model has no voice projector: Models → Voices")?;
        let voices_dir = self.cfg.voice_dir();
        let voice = crate::voices::scan(&voices_dir).models.into_iter().find(|v| v.lm == m.diffusion_model);
        // A language the model can't read is refused before anything runs:
        // Qwen3-TTS fails on it, Chatterbox Turbo would read it as English.
        if let (Some(v), Some(l)) = (&voice, &m.language) {
            if !v.languages.contains(l) {
                let names = |codes: &[String]| {
                    crate::narration::offered(codes).into_iter().map(|(_, n)| n).collect::<Vec<_>>().join(", ")
                };
                bail!("{} doesn't read {}; it reads {}", v.label, names(std::slice::from_ref(l)), names(&v.languages));
            }
        }
        let fps = m.effective_fps();
        let (width, height, _) = m.aligned();
        std::fs::create_dir_all(&self.scratch)?;
        let staged = |name: String| self.scratch.join(format!("narrate-{id}-{name}"));

        // Every picture found before a word is spoken: the shot's first frame, which is `init` on a
        // fresh run and frame 0 of the kept parts on an extend. Copied out,
        // since an extend writes frames after it and the copy outlives none.
        let mut scratch = Scratch::default();
        let held = scratch.path(staged("shot.png".into()));
        let shot_picture = || -> Result<PathBuf> {
            if let Some(p) = init {
                return Ok(p.to_path_buf());
            }
            let first = self.videos.frame_path(id, 0);
            if before.is_empty() || !first.is_file() {
                bail!("part 1 has no picture: pick the shot's first frame");
            }
            std::fs::copy(&first, &held).context("holding the shot's picture")?;
            Ok(held.clone())
        };
        let mut stills = Vec::with_capacity(segs.len());
        let mut shot_pic: Option<PathBuf> = None;
        for k in 0..segs.len() {
            stills.push(if k == 0 && before.is_empty() {
                init.map(Path::to_path_buf).context("part 1 has no picture: pick the shot's first frame")?
            } else {
                match &shot_pic {
                    Some(p) => p.clone(),
                    None => shot_pic.insert(shot_picture()?).clone(),
                }
            });
        }

        // The default voice, held to the shot sounds' lengths, when a shot
        // will read in it.
        if let Some(stem) = m.narrator.as_ref().filter(|_| segs.iter().any(|s| s.audio.is_empty())) {
            let path = self.items.find_audio_output(stem)
                .with_context(|| format!("the default voice '{stem}' is not in Outputs any more: pick another"))?;
            let secs = crate::avi::read_wav(&path)?.seconds();
            let (lo, hi) = REF_AUDIO_SECONDS;
            if !(lo - 0.05..=hi + 0.05).contains(&secs) {
                bail!("the default voice '{stem}' is {secs:.1} s; a voice must be {lo:.0}–{hi:.0} s long");
            }
        }

        // Every voice copied into scratch once (invariant 8, and the only
        // place the Windows container may read besides the models). A shot's
        // own voice is for that shot; the rest read in the default voice.
        let mut speakers: Vec<(String, PathBuf)> = Vec::new();
        let mut voice_of = Vec::with_capacity(segs.len());
        for seg in segs.iter() {
            let pick = seg.audio.first().or(m.narrator.as_ref());
            let path = match pick {
                Some(stem) => match speakers.iter().find(|(s, _)| s == stem) {
                    Some((_, p)) => Some(p.clone()),
                    None => {
                        let src = self.items.find_audio_output(stem).with_context(|| format!("no saved sound '{stem}'"))?;
                        let dst = staged(format!("voice{}.wav", speakers.len()));
                        std::fs::copy(&src, &dst).with_context(|| format!("staging the voice '{stem}'"))?;
                        speakers.push((stem.clone(), dst.clone()));
                        Some(dst)
                    }
                },
                None => None,
            };
            voice_of.push(path);
        }

        let mut pieces = Vec::new();
        let mut shot_pieces = Vec::with_capacity(segs.len());
        for (k, seg) in segs.iter().enumerate() {
            let texts = crate::narration::pieces(&seg.conditioned);
            if texts.is_empty() {
                bail!("part {}: there is nothing to say", before.len() + k + 1);
            }
            let mut outs = Vec::new();
            for (i, text) in texts.into_iter().enumerate() {
                let out = staged(format!("{k}-{i}.wav"));
                pieces.push(crate::llm::Piece {
                    text: crate::narration::speakable(&text),
                    speaker: voice_of[k].clone(),
                    seed: (seg.seed as u32).wrapping_add(i as u32),
                    n_predict: crate::narration::MAX_PIECE_FRAMES,
                    out: out.clone(),
                });
                outs.push(out);
            }
            shot_pieces.push(outs);
        }
        let sampling = crate::llm::Sampling {
            temp: voice.as_ref().and_then(|v| v.temp).unwrap_or(0.9),
            top_p: voice.as_ref().and_then(|v| v.top_p).unwrap_or(1.0),
            top_k: voice.as_ref().and_then(|v| v.top_k).unwrap_or(50),
            min_p: 0.0,
            seed: 0,
        };
        let req = crate::llm::SpeakRequest {
            v: crate::llm::PROTOCOL,
            task: "speak",
            model: m.diffusion_model.clone(),
            mmproj,
            lang: m.language.clone().unwrap_or_default(),
            sampling,
            pieces,
        };
        let label = format!("narration, {} part(s)", segs.len());
        let spoken = crate::llm::LlmRunner::watched(&self.cfg, &self.monitor).speak(&req, &label);
        let cleanup = || {
            for p in req.pieces.iter().map(|p| &p.out).chain(speakers.iter().map(|(_, p)| p)) {
                let _ = std::fs::remove_file(p);
            }
        };
        let laid = spoken.and_then(|_| {
            let audio: Vec<Vec<crate::avi::Audio>> = shot_pieces
                .iter()
                .map(|outs| outs.iter().map(|p| crate::avi::read_wav(p)).collect::<Result<Vec<_>>>())
                .collect::<Result<_>>()?;
            let start = self.videos.frames(id).len() as u32;
            Ok((crate::narration::lay(&audio, fps, start)?, start))
        });
        cleanup();
        let ((audio, frames), start) = laid?;

        // The soundtrack: this run's after what the clip has.
        let wav = self.videos.dir(id).join(crate::videos::AUDIO);
        let joined = match self.videos.audio_path(id) {
            Some(p) if start > 0 => {
                let mut had = crate::avi::read_wav(&p)?;
                if (had.sample_rate, had.channels) != (audio.sample_rate, audio.channels) {
                    bail!("the clip's sound is {} Hz and this voice model's {} Hz: generate the clip again", had.sample_rate, audio.sample_rate);
                }
                had.pcm.extend_from_slice(&audio.pcm);
                had
            }
            _ => audio,
        };

        // The stills, each held for its shot's frames.
        let mut at = start;
        for (k, seg) in segs.iter_mut().enumerate() {
            let first = self.videos.frame_path(id, at);
            fit_still(&stills[k], width, height, &first)?;
            for n in 1..frames[k] {
                hold_frame(&first, &self.videos.frame_path(id, at + n))?;
            }
            seg.start = at;
            seg.frames = frames[k];
            at += frames[k];
        }
        crate::avi::write_wav(&wav, &joined)?;
        Ok(())
    }

    /// Each shot's sounds are there and within H3's length: `plan_shots`'
    /// rules over what only the files know, before anything is drawn.
    fn check_sounds(&self, segs: &[Segment]) -> Result<()> {
        let (lo, hi) = REF_AUDIO_SECONDS;
        for (k, seg) in segs.iter().enumerate().filter(|(_, s)| !s.audio.is_empty()) {
            let mut total = 0.0;
            for stem in &seg.audio {
                let path = self.items.find_audio_output(stem).with_context(|| format!("no saved sound '{stem}'"))?;
                let secs = crate::avi::read_wav(&path)?.seconds();
                if secs < lo - 0.05 {
                    bail!("the sound '{stem}' is {secs:.1} s; a shot's sound must be at least {lo:.0} s long");
                }
                total += secs;
            }
            if total > hi + 0.05 {
                bail!("a shot's sounds are {total:.1} s in all; at most {hi:.0} s are followed (shot {})", k + 1);
            }
        }
        Ok(())
    }

    /// A shot's sounds, copied into scratch for its `--ref-audio`
    /// (invariant 8).
    fn stage_shot_audio(&self, id: &str, k: usize, seg: &Segment) -> Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for (i, stem) in seg.audio.iter().enumerate() {
            let src = self.items.find_audio_output(stem).with_context(|| format!("no saved sound '{stem}'"))?;
            let dst = self.scratch.join(format!("{id}-shot{k}-audio{}.wav", i + 1));
            std::fs::copy(&src, &dst).with_context(|| format!("copying {}", src.display()))?;
            out.push(dst);
        }
        Ok(out)
    }

    /// A shot's references, copied into scratch for its `-r` (invariant 8),
    /// no bigger than the clip's frame — sd.cpp fits them to it anyway.
    fn stage_shot_refs(&self, id: &str, k: usize, m: &VideoModel, seg: &Segment) -> Result<Vec<PathBuf>> {
        let side = m.width.max(m.height);
        let mut refs = Vec::new();
        for (i, stem) in seg.references.iter().enumerate() {
            let dst = self.scratch.join(format!("{id}-shot{k}-ref{}.png", i + 1));
            stage_reference(&self.output_source(stem)?, &dst, side)?;
            refs.push(dst);
        }
        Ok(refs)
    }

    /// Shot 1, into the clip's own folder: from the picked first frame, or
    /// from its references, or from words alone.
    #[allow(clippy::too_many_arguments)]
    fn render_first(
        &mut self,
        id: &str,
        m: &VideoModel,
        seg: &Segment,
        negative: &str,
        init: Option<&Path>,
        out: &Path,
        n: usize,
    ) -> Result<()> {
        let mut ms = m.clone();
        ms.frames = seg.frames;
        let refs = self.stage_shot_refs(id, 0, m, seg)?;
        let audio = self.stage_shot_audio(id, 0, seg)?;
        let ran = self.sd().video(
            &ms,
            &seg.conditioned,
            negative,
            seg.seed,
            &VideoIo { init, control: None, out, refs: &refs, audio: &audio },
            (n > 1).then_some((1, n)),
        );
        for r in refs.iter().chain(&audio) {
            let _ = std::fs::remove_file(r);
        }
        ran.map(|_| ())
    }

    /// Shot `k` of `n` of clip `id`, into `seg{k}/` and then joined onto the
    /// clip ([`VideoStore::append_segment`]): from the clip's last frame so
    /// far, or — a cut — from nothing but its words and references. Answers
    /// the frame it begins at.
    fn render_shot(&mut self, id: &str, m: &VideoModel, seg: &Segment, negative: &str, k: usize, n: usize) -> Result<u32> {
        let last = self.videos.frames(id).pop().context("the clip has no frames")?;
        let out = self.videos.prepare_segment(id, k, m.audio_vae.is_some())?;
        let mut ms = m.clone();
        ms.frames = seg.frames;
        let refs = self.stage_shot_refs(id, k, m, seg)?;
        let audio = self.stage_shot_audio(id, k, seg)?;
        // A cut from a picture starts there, as shot 1 does from the clip's
        // first frame; any other cut from nothing.
        let key = match &seg.keyframe {
            Some(stem) if seg.cut => Some(self.output_source(stem)?),
            _ => None,
        };
        let init = if seg.cut { key.as_deref() } else { Some(last.as_path()) };
        let ran = self.sd().video(
            &ms,
            &seg.conditioned,
            negative,
            seg.seed,
            &VideoIo { init, control: None, out: &out, refs: &refs, audio: &audio },
            Some((k + 1, n)),
        );
        for r in refs.iter().chain(&audio) {
            let _ = std::fs::remove_file(r);
        }
        if let Err(e) = ran {
            let _ = std::fs::remove_dir_all(self.videos.dir(id).join(format!("seg{k}")));
            return Err(e);
        }
        self.videos.append_segment(id, k, m.effective_fps(), !seg.cut)
    }

    /// Change clip `id` in place from the Shots panel: keep its first `keep`
    /// shots, then draw `shots` after them, each joined as a long clip's are.
    /// One path for three buttons — *Extend clip* keeps every shot, *Redo
    /// from shot k* keeps the k-1 before it, and the × on the last shot keeps
    /// all but it and draws nothing. Shot 1 is never dropped: changing it is
    /// a new clip, *Generate*. The clip's enlarged versions no longer cover
    /// it and go.
    ///
    /// Runs on the model as the clip recorded it, so the new shots match the
    /// old ones: size, steps, LoRAs, parts. What it takes from the panel is
    /// the rows — words, seed, length, cut and references — *Every shot* and
    /// the negative.
    pub fn extend_clip(&mut self, req: &ExtendClipRequest) -> Result<VideoResult> {
        let id = req.id.as_str();
        let mut clip = self.videos.load(id)?;
        if !clip.rendered {
            bail!("that clip isn't generated yet: press Generate clip");
        }
        if clip.video.family == crate::config::VideoFamily::Narrated {
            if let Some(v) = &req.narrator {
                clip.video.narrator = Some(v.trim().to_string()).filter(|s| !s.is_empty());
            }
            if let Some(l) = &req.language {
                clip.video.language = Some(l.clone()).filter(|l| !l.is_empty());
            }
            clip.video.validate()?;
        }
        let m = clip.video.clone();
        if req.keep == 0 {
            bail!("part 1 starts the shot: to change it, press Generate shot again");
        }
        if req.keep > clip.segments.len() {
            bail!("the shot has {} part(s), not {}: open it again", clip.segments.len(), req.keep);
        }
        if req.keep == clip.segments.len() && req.shots.is_empty() {
            bail!("say what happens next: add a shot below the ones already drawn");
        }
        let fps = clip.fps.max(1);
        let vars = self.cfg.settings().variables;
        // *Every shot* rolls off the clip's own seed, shot 1's, as it did for
        // the shots already drawn, so a rolled character stays the same one.
        let every_typed = req.every.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let every = match &every_typed {
            Some(e) => variables::expand(e, &vars, req.every_seed.filter(|s| *s >= 0).unwrap_or(clip.seed))?,
            None => String::new(),
        };
        // Everything checked before a frame is cut: a refused row must not
        // cost the shots it would have replaced.
        let planned = plan_shots(&vars, &m, &req.shots, &every, &clip.segments[..req.keep.min(clip.segments.len())], clip.source.is_some())?;
        self.check_sounds(&planned)?;
        if !planned.is_empty() {
            let missing = m.missing();
            if !missing.is_empty() {
                bail!("the model this clip was made with is missing files: {}", missing.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
            }
            self.cfg.check_video_loras(&m.picked_loras, m.family)?;
        }
        let negative = match &req.negative {
            Some(n) => variables::expand(n, &vars, clip.seed)?,
            None => clip.negative.clone(),
        };

        let t = Instant::now();
        let mut note = None;
        let cutting = req.keep < clip.segments.len();
        if cutting {
            let from = clip.segments[req.keep].start;
            clip.segments.truncate(req.keep);
            self.videos.truncate(id, from, fps)?;
        }
        let total = planned.len();
        let n = clip.segments.len() + total;
        let mut lora = None;
        let mut planned = planned;
        if m.family == crate::config::VideoFamily::Narrated && !planned.is_empty() {
            // Every new shot in one speak run, appended after the kept ones.
            match self.narrate(id, &m, &clip.segments, &mut planned, None) {
                Ok(()) => {
                    clip.segments.append(&mut planned);
                    clip.every = every_typed.clone();
                }
                Err(e) if !cutting => return Err(e),
                Err(e) => note = Some(cut_short(&e, 0, total)),
            }
            planned.clear();
        }
        for (j, mut seg) in planned.into_iter().enumerate() {
            let k = clip.segments.len();
            match self.render_shot(id, &m, &seg, &negative, k, n) {
                Ok(start) => {
                    seg.start = start;
                    lora = lora.or_else(|| self.monitor.lora_note());
                }
                // Nothing changed yet: the clip is as it was, so this is a
                // plain failure. After a cut, the clip on disk is shorter
                // than the one on the stage, so it answers with the clip.
                Err(e) if j == 0 && !cutting => return Err(e),
                Err(e) => {
                    note = Some(cut_short(&e, j, total));
                    break;
                }
            }
            clip.segments.push(seg);
            // The words the clip goes on with now.
            clip.every = every_typed.clone();
        }
        let dropped = self.videos.invalidate(&mut clip);
        if dropped > 0 {
            note = also(note, Some(format!("Its {dropped} enlarged version(s) no longer covered it and were removed.")));
        }
        let note = also(note, lora);
        self.videos.finish(&mut clip)?;
        Ok(VideoResult { clip, gen_ms: t.elapsed().as_millis(), note })
    }

    /// FSR every frame of clip `id` into a new version of it (`v{n}/` inside
    /// the clip's folder), listed in its record — the clip dialog's History.
    /// Invariant 9: the frames are filtered, never re-diffused. Always from the
    /// original's frames, so a 2× of a 2× isn't a second resample.
    ///
    /// `version` is the number to write it as: a Video is enlarged a shot at
    /// a time, every shot into one `n` so its History lists one version.
    /// `None` takes the shot's next.
    pub fn enlarge_clip(
        &mut self,
        id: &str,
        factor: f32,
        filters: &Filters,
        ltx: Option<&LtxEnlargeRequest>,
        version: Option<u32>,
    ) -> Result<EnlargeResult> {
        let mut clip = self.videos.load(id)?;
        if !clip.rendered {
            bail!("that clip isn't generated yet, so there is nothing to enlarge");
        }
        if let Some(req) = ltx {
            return self.enlarge_clip_ltx(clip, filters, req, version);
        }
        if !(1.0..=MAX_UPSCALE).contains(&factor) {
            bail!("upscale factor must be between 1.0 and {MAX_UPSCALE}");
        }
        filters.validate(&clip.id)?;
        let frames = self.videos.frames(id);
        if frames.is_empty() {
            bail!("clip '{id}' has no frames on disk");
        }
        let n = version_number(&clip, version)?;
        let out_dir = self.videos.version_root(id, n);
        // Not in the record, so a leftover of a run that died: never mixed in.
        let _ = std::fs::remove_dir_all(&out_dir);
        // A half-written version is swept by its guard, as a clip's is.
        let mut guard = crate::videos::ClipDir::at(out_dir.clone());
        std::fs::create_dir_all(&out_dir)
            .with_context(|| format!("creating {}", out_dir.display()))?;

        let t = Instant::now();
        let mut size = (0, 0);
        // Narrated stills: a shot is one picture held, so it is enlarged once
        // and held again — a minute at 12 fps is a few FSR passes, not 720.
        let still = clip.video.family == crate::config::VideoFamily::Narrated;
        let starts: std::collections::BTreeSet<u32> = clip.segments.iter().map(|s| s.start).collect();
        let mut held: Option<PathBuf> = None;
        for (i, frame) in frames.iter().enumerate() {
            let to = self.videos.version_frame(id, n, i as u32);
            match &held {
                Some(from) if still && !starts.contains(&(i as u32)) => hold_frame(from, &to)?,
                _ => {
                    size = self.fsr().process(frame, &to, factor, filters)?;
                    held = Some(to);
                }
            }
        }
        clip.versions.push(crate::videos::ClipVersion {
            n,
            factor,
            sharpness: filters.sharpness,
            clarity: filters.clarity,
            width: size.0,
            height: size.1,
            ltx: None,
        });
        // A Video's shared n can be below a version this shot already has.
        clip.versions.sort_by_key(|v| v.n);
        self.videos.save(&clip)?;
        guard.keep();
        Ok(EnlargeResult { clip, version: n, ms: t.elapsed().as_millis() })
    }

    /// Enlarge ×2 with LTX: each shot's frames are the first pass of an LTX
    /// run whose latent upscaler and refine draw it again at twice the size
    /// (sd.cpp patched, `patches/stable-diffusion.cpp/0001-…`). Any clip, any
    /// family — the frames are only pixels to it.
    ///
    /// Invariant 9's exception, and why it holds: the refine is one diffusion
    /// over a whole shot at once, every frame seen together, so it can't boil
    /// the way a per-frame refine does. A shot at a time, each on its own
    /// words, since the refine follows the prompt; the shot's sound is the
    /// clip's, untouched (LTX's own soundtrack from the run is dropped).
    fn enlarge_clip_ltx(
        &mut self,
        mut clip: Clip,
        filters: &Filters,
        req: &LtxEnlargeRequest,
        version: Option<u32>,
    ) -> Result<EnlargeResult> {
        let id = clip.id.clone();
        let mut m = self.cfg.video_model(&req.model)?;
        if !m.family.is_ltx() {
            bail!("'{}' isn't an LTX model: only LTX can enlarge a clip this way", req.model);
        }
        if m.latent_upscaler.is_none() {
            bail!("'{}' has no latent upscaler — Models → {} has it", req.model, m.family.label());
        }
        if !m.exists {
            bail!("'{}' is missing files: {}", req.model, m.missing().iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
        }
        if !(0.05..=1.0).contains(&req.strength) {
            bail!("strength must be between 0.05 and 1");
        }
        filters.validate(&id)?;
        let frames = self.videos.frames(&id);
        let first = frames.first().with_context(|| format!("clip '{id}' has no frames on disk"))?;
        let (w, h) = image::image_dimensions(first).with_context(|| format!("reading {}", first.display()))?;
        let out = (w * 2, h * 2);
        self.check_side(out.0, out.1)?;
        let (pw, ph) = (ltx_side(w), ltx_side(h));
        m.width = pw;
        m.height = ph;
        m.fps = clip.fps.max(1);
        m.hires = true;
        let steps = match ltx_refine_sigmas(m.hires_sigmas.as_deref(), req.strength) {
            // A distilled model refines on its own grid, from the strength down.
            Some(sig) => {
                let n = crate::config::sigma_steps(&sig);
                m.hires_sigmas = Some(sig);
                n
            }
            None => {
                m.hires_sigmas = None;
                m.extra_args.extend(["--hires-denoising-strength".to_string(), format!("{}", req.strength)]);
                req.steps.clamp(1, 50)
            }
        };
        m.hires_steps = Some(steps);
        // Its LoRAs are the clip's model's, not this one's.
        m.picked_loras.clear();

        let n = version_number(&clip, version)?;
        let out_dir = self.videos.version_root(&id, n);
        // Not in the record, so a leftover of a run that died: never mixed in.
        let _ = std::fs::remove_dir_all(&out_dir);
        let mut guard = crate::videos::ClipDir::at(out_dir.clone());
        std::fs::create_dir_all(&out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
        let t = Instant::now();
        let ranges = shot_ranges(&clip.segments, frames.len());
        let total = ranges.len();
        for (k, (range, seg)) in ranges.into_iter().zip(&clip.segments).enumerate() {
            let stage = self.scratch.join(format!("{id}-ltx{n}-{k}"));
            let _ = std::fs::remove_dir_all(&stage);
            let (input, drawn) = (stage.join("in"), stage.join("out"));
            std::fs::create_dir_all(&input)?;
            std::fs::create_dir_all(&drawn)?;
            let ran = (|| -> Result<()> {
                // Copied in (invariant 8), and fitted to LTX's grid of 32.
                for (i, f) in frames[range.clone()].iter().enumerate() {
                    let dst = input.join(format!("frame_{i:03}.png"));
                    if (w, h) == (pw, ph) {
                        std::fs::copy(f, &dst).with_context(|| format!("copying {}", f.display()))?;
                    } else {
                        let img = image::open(f).with_context(|| format!("reading {}", f.display()))?.to_rgb8();
                        image::imageops::resize(&img, pw, ph, image::imageops::FilterType::Lanczos3).save(&dst)?;
                    }
                }
                let count = range.len() as u32;
                let mut ms = m.clone();
                ms.frames = ltx_frames(count);
                let prompt = if seg.conditioned.trim().is_empty() { &seg.text } else { &seg.conditioned };
                self.sd().video(
                    &ms,
                    prompt,
                    &m.negative_prompt,
                    seg.seed.max(0),
                    &VideoIo { init: None, control: Some(&input), out: &drawn.join("frame_%03d.png"), refs: &[], audio: &[] },
                    Some((k + 1, total)),
                )?;
                // The padding off, back to the clip's own shape at twice its
                // size, then the detail filters (FSR at 1×, per frame:
                // deterministic, so no flicker).
                let got = crate::videos::frames_in(&drawn);
                if got.len() < count as usize {
                    bail!("LTX drew {} frames of shot {}, not {count}", got.len(), k + 1);
                }
                for (i, f) in got.iter().take(count as usize).enumerate() {
                    let dst = self.videos.version_frame(&id, n, (range.start + i) as u32);
                    let img = image::open(f).with_context(|| format!("reading {}", f.display()))?.to_rgb8();
                    let img = if img.dimensions() == out {
                        img
                    } else {
                        image::imageops::resize(&img, out.0, out.1, image::imageops::FilterType::Lanczos3)
                    };
                    if filters.sharpness != 0.0 || filters.clarity != 0.0 {
                        let tmp = stage.join("filter.png");
                        img.save(&tmp)?;
                        self.fsr().process(&tmp, &dst, 1.0, filters)?;
                    } else {
                        img.save(&dst).with_context(|| format!("writing {}", dst.display()))?;
                    }
                }
                Ok(())
            })();
            let _ = std::fs::remove_dir_all(&stage);
            ran?;
        }
        clip.versions.push(crate::videos::ClipVersion {
            n,
            factor: 2.0,
            sharpness: filters.sharpness,
            clarity: filters.clarity,
            width: out.0,
            height: out.1,
            ltx: Some(crate::videos::LtxEnlarge { model: req.model.clone(), strength: req.strength, steps }),
        });
        // A Video's shared n can be below a version this shot already has.
        clip.versions.sort_by_key(|v| v.n);
        self.videos.save(&clip)?;
        guard.keep();
        Ok(EnlargeResult { clip, version: n, ms: t.elapsed().as_millis() })
    }

    /// Low-denoise img2img on the current image, at its current resolution and
    /// with no rescale of any kind. That makes it the finishing rung: it can
    /// follow a hi-res pass, it can repeat, and unlike the hi-res pass it has no
    /// size ceiling (see [`Pending::can_refine`]).
    ///
    /// It used to run on the retained base render and re-upscale afterwards,
    /// which is why it read as soft. Every img2img round-trips through the VAE,
    /// which costs fine detail no matter how low the strength; doing that at
    /// base resolution and then stretching the result 2× means the loss lands on
    /// detail while only the structural gain survives the upscale. At output
    /// resolution there is nothing downstream to smear what the pass adds.
    pub fn refine(&mut self, id: u64, over: &EscalateRequest) -> Result<GenResult> {
        let mut p = lock(&self.retained).get(id, "refine")?;
        self.refit(&mut p);
        // Model first, then the boxes on top of it: a swap replaces the whole
        // profile, so applying the overrides the other way round would throw
        // them away. Both before `can_refine`, so the check reads the settings
        // this pass will actually run with rather than the ones it inherited.
        self.swap_model(&mut p, over)?;
        over.apply(&mut p.profile)?;
        // What this pass is about to run, written back so a `save-output` sidecar
        // records it. Only when the request names one: an unchosen select sends
        // an empty string and changes nothing, which is the same rule
        // `swap_model` applies to the swap itself.
        if let Some(name) = named(&over.template) {
            p.profile.refine_model = Some(name);
        }
        // The generate checked these, but that was possibly hours ago on a
        // `Pending` that has been sitting in the cache since. A file deleted in
        // between is the same silent drop arriving late. Note a model swap has
        // already emptied the list by this point, since it replaces the whole
        // profile — correct, because a LoRA is trained against one base.
        self.cfg.check_loras(&p.profile.loras, p.profile.family)?;
        if !p.can_refine() {
            bail!("'{}' has no refine pass configured (refine_steps = 0)", p.profile.name);
        }

        let step = p.step + 1;
        // Unique per pass, not just per step: after stepping back to step 1,
        // the next pass is step 2 again, and `{id}-{step}` would overwrite the
        // old step 2's file and then delete it as a discarded branch.
        let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut scratch = Scratch::default();
        let raw = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-full.png")));
        let base = p.profile.width.max(p.profile.height);
        let refs = self.pass_refs(&over.references, &p.profile, &mut scratch, &format!("{id}-{step}-{n}"), base)?;
        let ref_side = Some(self.cfg.settings().reference_size);
        let sd = self.sd();

        let vars = self.cfg.settings().variables;
        let prompt = pass_prompt(over.refine_prompt.as_deref(), &p.prompt, &vars, p.seed)?;
        // The boxes around whichever caption this pass runs, at the picture's
        // own size (`crate::layout`).
        let prompt = crate::layout::conditioned(&p.profile, &prompt, (p.raw_w, p.raw_h), &vars, p.seed, &self.cast_looks(&p.profile))?;

        // Uncached: a finishing pass is the quality rung (`Profile::uncached`).
        let t = Instant::now();
        sd.img2img(
            &p.profile.uncached(),
            &prompt,
            p.negative.as_deref(),
            p.seed,
            &p.raw,
            &raw,
            p.profile.refine_strength,
            p.profile.refine_steps,
            p.profile.refine_cfg(),
            p.big_image(),
            "img2img refine",
            &refs,
            ref_side,
        )?;
        let refine_ms = t.elapsed().as_millis();

        let t = Instant::now();
        // Dimensions come back from here rather than carrying over: sd.cpp
        // rounds an init image to what the latent grid allows, so the pass can
        // return a slightly different size than it was given.
        let filters = p.filters.restart(p.profile.sharpness, p.profile.clarity);
        let area = p.area.as_ref().map(Area::restart);
        let (png, w, h) = publish(&self.fsr, &raw, &display, &filters, area.as_ref(), &p.brushes, None)?;
        let fsr_ms = t.elapsed().as_millis();

        scratch.keep(&raw);
        scratch.keep(&display);
        // Only now that it succeeded — a failure above leaves the entry intact
        // so the user can retry, and takes this pass's half-written files with
        // it rather than stranding them beside the ones still in use.
        let prev = p.clone();
        let entry = Pending {
            raw,
            raw_w: w,
            raw_h: h,
            display,
            // Detail back to the model's starting point, the grade kept — see
            // `Filters::restart`.
            filters,
            area,
            refine_passes: p.refine_passes + 1,
            step,
            ..p
        };
        let entry = advance(&prev, entry, step_label("Refine", over.refine_prompt.as_deref()));
        let result = entry.result(id, png, Timings { fsr_ms, refine_ms, weights: self.monitor.placement(), load_ms: self.monitor.load_ms(), stages: self.monitor.stages(), lora_note: self.monitor.lora_note(), ..Default::default() });
        self.keep(id, entry);
        Ok(result)
    }

    /// Redraw only the painted part of the current image — see
    /// [`crate::redraw`] for why it is a crop, enlarged, diffused, shrunk and
    /// composited rather than a masked pass over the whole frame.
    ///
    /// An escalation like `refine`: it reads `raw`, never `display`
    /// (invariant 1), runs uncached, and its result becomes the image, so
    /// Refine, Hi-res, Save and another Redraw follow it with no special case.
    /// The prompt is the pass's own and is not written back: `Pending.prompt`
    /// keeps describing the picture.
    pub fn redraw(&mut self, id: u64, req: &RedrawRequest) -> Result<GenResult> {
        let mut p = lock(&self.retained).get(id, "redraw")?;
        self.refit(&mut p);
        set_memory(&mut p.profile, req.memory.as_deref())?;
        self.cfg.check_loras(&p.profile.loras, p.profile.family)?;
        let strength = req.strength.unwrap_or(REDRAW_STRENGTH);
        if !(MIN_STRENGTH..=MAX_STRENGTH).contains(&strength) {
            bail!("redraw strength must be between {MIN_STRENGTH} and {MAX_STRENGTH}");
        }

        let mut base = image::open(&p.raw)
            .with_context(|| format!("reading {}", p.raw.display()))?
            .to_rgb8();
        let mask = image::load_from_memory(&req.mask_png)
            .context("the mask is not a PNG")?
            .to_luma8();
        // Refused rather than resized: a mismatch means the page painted on a
        // different image than the one this id now names.
        if mask.dimensions() != base.dimensions() {
            bail!(
                "the mask is {}×{} but the image is {}×{} — reopen the image and paint again",
                mask.width(),
                mask.height(),
                base.width(),
                base.height()
            );
        }
        let painted = redraw::mask_bbox(&mask).context("paint the area to redraw first")?;
        let soft = req.feather.unwrap_or(REDRAW_SOFTNESS);
        if soft > redraw::MAX_SOFTNESS {
            bail!("edge softness must be at most {} pixels", redraw::MAX_SOFTNESS);
        }
        let crop = redraw::context_rect(painted, base.width(), base.height(), soft);
        let target = p.profile.width.max(p.profile.height);
        let (ww, wh) = redraw::work_size(crop.w, crop.h, target);

        let step = p.step + 1;
        // Unique per pass, not just per step: after stepping back to step 1,
        // the next pass is step 2 again, and `{id}-{step}` would overwrite the
        // old step 2's file and then delete it as a discarded branch.
        let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut scratch = Scratch::default();
        // Three working files, never kept: `Scratch` sweeps them on success
        // and on failure alike.
        let init = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-rp-init.png")));
        let sd_mask = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-rp-mask.png")));
        let out = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-rp-out.png")));
        let raw = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-full.png")));
        let refs = self.pass_refs(&req.references, &p.profile, &mut scratch, &format!("{id}-{step}-{n}"), target)?;
        let ref_side = Some(self.cfg.settings().reference_size);

        use image::imageops::{crop_imm, resize, FilterType};
        let crop_mask = crop_imm(&mask, crop.x, crop.y, crop.w, crop.h).to_image();
        resize(&crop_imm(&base, crop.x, crop.y, crop.w, crop.h).to_image(), ww, wh, FilterType::Lanczos3)
            .save(&init)
            .with_context(|| format!("writing {}", init.display()))?;
        // Grown past the whole fade at the crop's own scale, then taken to the
        // work size: the blend below must only ever mix in pixels the model
        // really drew (`redraw::diffusion_mask`). Hard-edged, since sd.cpp
        // binarizes it anyway and the soft edge is the composite's job.
        let grown = redraw::diffusion_mask(&crop_mask, soft);
        redraw::binarize(&resize(&grown, ww, wh, FilterType::Triangle))
            .save(&sd_mask)
            .with_context(|| format!("writing {}", sd_mask.display()))?;

        // A step's worth further along the seed, so pressing Redraw again on
        // the same mask draws a new variant rather than the same one. The roll
        // of any `{variable}` follows it, as everywhere else.
        let seed = p.seed.wrapping_add(step as i64);
        let vars = self.cfg.settings().variables;
        let prompt = pass_prompt(req.prompt.as_deref(), &p.prompt, &vars, seed)?;

        let t = Instant::now();
        self.sd().redraw(
            &p.profile.uncached(),
            &prompt,
            p.negative.as_deref(),
            seed,
            &init,
            &out,
            strength,
            p.profile.steps,
            p.profile.cfg_scale,
            ww.max(wh) > BIG_IMAGE_SIDE,
            "img2img redraw",
            &sd_mask,
            &refs,
            ref_side,
        )?;
        let redraw_ms = t.elapsed().as_millis();

        let t = Instant::now();
        let patch = image::open(&out)
            .with_context(|| format!("reading {}", out.display()))?
            .to_rgb8();
        let patch = resize(&patch, crop.w, crop.h, FilterType::Lanczos3);
        let alpha = redraw::feather(&crop_mask, soft);
        redraw::composite(&mut base, &patch, &alpha, (crop.x, crop.y));
        base.save(&raw).with_context(|| format!("writing {}", raw.display()))?;
        let filters = p.filters.restart(p.profile.sharpness, p.profile.clarity);
        let area = p.area.as_ref().map(Area::restart);
        let (png, w, h) = publish(&self.fsr, &raw, &display, &filters, area.as_ref(), &p.brushes, None)?;
        let fsr_ms = t.elapsed().as_millis();

        scratch.keep(&raw);
        scratch.keep(&display);
        let prev = p.clone();
        let entry = Pending {
            raw,
            raw_w: w,
            raw_h: h,
            display,
            filters,
            area,
            step,
            ..p
        };
        // "Area" is what the page calls a redraw: the dialog's Refine with
        // something painted.
        let entry = advance(&prev, entry, step_label("Area", req.prompt.as_deref()));
        let result = entry.result(id, png, Timings { fsr_ms, redraw_ms, weights: self.monitor.placement(), load_ms: self.monitor.load_ms(), stages: self.monitor.stages(), lora_note: self.monitor.lora_note(), ..Default::default() });
        self.keep(id, entry);
        Ok(result)
    }

    /// Change the whole picture by instruction ("make it night", "remove the
    /// hat"), with no painting: a txt2img on the image's own model with **the
    /// image itself as reference 1**, any further references after it, and the
    /// instruction as the prompt. A model that takes references reads that as
    /// "this picture, changed so" — which is what an edit checkpoint is, and
    /// what Flux.2 Klein does natively.
    ///
    /// Run at the image's own shape, its long side capped at `hires_max_side`
    /// (the size a pass may diffuse at), both axes snapped to the latent grid
    /// and the result resized back to the image's exact size. The whole
    /// picture is the result — nothing is composited — so it is a history step
    /// like any pass, and Compare shows what changed.
    /// Grow the canvas on the asked-for sides and draw beyond them with FLUX.1
    /// Fill (`Config::fill_model`) — on any image, whatever model made it, since
    /// Fill only needs the picture and a mask. One side at a time (left and
    /// right, then top and bottom, `redraw::Side::ORDER`): a later strip spans
    /// the earlier ones' new edges, which is what draws the corners, and each
    /// strip gets the model's full size. Every original pixel the fade never
    /// reaches stays the original's bytes (`redraw::composite`), and the image
    /// keeps its own profile, so a Refine afterwards runs on the model that made
    /// it. A history step like every pass.
    pub fn extend(&mut self, id: u64, req: &ExtendRequest) -> Result<GenResult> {
        let mut fill = self.cfg.fill_model().context(
            "Extend needs a FLUX.1 Fill model — download one on the Models tab",
        )?;
        set_memory(&mut fill, req.memory.as_deref())?;
        fill.validate()?;
        let p = lock(&self.retained).get(id, "extend")?;
        let soft = req.feather.unwrap_or(REDRAW_SOFTNESS);
        if soft > redraw::MAX_SOFTNESS {
            bail!("edge softness must be at most {} pixels", redraw::MAX_SOFTNESS);
        }
        let sides = req.expand.sides()?;
        if sides.is_empty() {
            bail!("pick at least one side to extend");
        }
        let (grown_w, grown_h) = req.expand.grown(p.raw_w, p.raw_h);
        self.check_side(grown_w, grown_h)?;

        let mut base = image::open(&p.raw)
            .with_context(|| format!("reading {}", p.raw.display()))?
            .to_rgb8();
        let step = p.step + 1;
        let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let seed = p.seed.wrapping_add(step as i64);
        let vars = self.cfg.settings().variables;
        let prompt = pass_prompt(req.prompt.as_deref(), EXTEND_BACKGROUND_PROMPT, &vars, seed)?;
        let soft = soft.max(EXTEND_MIN_SOFTNESS);
        // The Fill model's own size — what it was trained at, and what each
        // strip's crop is taken to.
        let target = fill.width.max(fill.height);

        use image::imageops::{crop_imm, resize, FilterType};
        let mut scratch = Scratch::default();
        let t = Instant::now();
        for (k, &(side, px)) in sides.iter().enumerate() {
            let (grown, mask) = redraw::grow(&base, side, px);
            base = grown;
            let crop = redraw::extend_crop(base.dimensions(), side, px, target);
            let (ww, wh) = redraw::work_size(crop.w, crop.h, target);
            let init = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-{k}-ext-init.png")));
            let sd_mask = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-{k}-ext-mask.png")));
            let out = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-{k}-ext-out.png")));
            let crop_mask = crop_imm(&mask, crop.x, crop.y, crop.w, crop.h).to_image();
            resize(&crop_imm(&base, crop.x, crop.y, crop.w, crop.h).to_image(), ww, wh, FilterType::Lanczos3)
                .save(&init)
                .with_context(|| format!("writing {}", init.display()))?;
            // Past the whole fade, as the area pass does, so the blend only ever
            // mixes the original with pixels the model really drew.
            let grown_mask = redraw::diffusion_mask(&crop_mask, soft);
            redraw::binarize(&resize(&grown_mask, ww, wh, FilterType::Triangle))
                .save(&sd_mask)
                .with_context(|| format!("writing {}", sd_mask.display()))?;
            // Each strip its own noise, still reproducible from the step. No
            // negative: Fill runs at CFG 1, where sd.cpp never evaluates one.
            self.sd().fill(&fill, &prompt, None, seed.wrapping_add(k as i64), &init, &sd_mask, &out)?;
            let patch = image::open(&out)
                .with_context(|| format!("reading {}", out.display()))?
                .to_rgb8();
            let patch = resize(&patch, crop.w, crop.h, FilterType::Lanczos3);
            let alpha = redraw::feather(&crop_mask, soft);
            redraw::composite(&mut base, &patch, &alpha, (crop.x, crop.y));
        }
        let redraw_ms = t.elapsed().as_millis();

        let t = Instant::now();
        let raw = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-full.png")));
        base.save(&raw).with_context(|| format!("writing {}", raw.display()))?;
        // A new size, so the detail filters restart for it; the grade carries.
        let filters = p.filters.restart(p.profile.sharpness, p.profile.clarity);
        let area = p.area.as_ref().map(Area::restart);
        let (png, w, h) = publish(&self.fsr, &raw, &display, &filters, area.as_ref(), &p.brushes, None)?;
        let fsr_ms = t.elapsed().as_millis();
        scratch.keep(&raw);
        scratch.keep(&display);

        let what = format!("Extend {}", req.expand.describe());
        let prev = p.clone();
        let entry = Pending { raw, raw_w: w, raw_h: h, display, filters, area, step, ..p };
        let entry = advance(&prev, entry, step_label(&what, req.prompt.as_deref()));
        let result = entry.result(id, png, Timings {
            fsr_ms,
            redraw_ms,
            weights: self.monitor.placement(),
            load_ms: self.monitor.load_ms(),
            stages: self.monitor.stages(),
            lora_note: self.monitor.lora_note(),
            ..Default::default()
        });
        self.keep(id, entry);
        Ok(result)
    }

    /// The cast looks `profile`'s picks put before its prompt, by name, for
    /// the layout writers to move into the boxes that hold those characters
    /// (`layout::Look`). Best effort: a gone entry is skipped here, as the
    /// pass's prompt already holds whatever words it had.
    fn cast_looks(&self, profile: &Profile) -> Vec<crate::layout::Look> {
        if profile.layout.as_ref().is_none_or(|l| l.items.is_empty()) {
            return Vec::new();
        }
        let store = crate::cast::CastStore::of(&self.cfg);
        profile
            .cast
            .iter()
            .filter(|p| p.words)
            .filter_map(|p| store.load(&p.id).ok())
            .filter_map(|e| Some(crate::layout::Look { paragraph: crate::cast::look_paragraph(&e.name, &e.look)?, name: e.name }))
            .collect()
    }

    /// A Refine's references, checked and copied into scratch as
    /// `{stem}-ref1.png` onward — never adopted, invariant 8 — and shrunk to
    /// the model's size like a generation's. Refused on a model that can't
    /// take them, which on a pass means the model it runs on after a swap.
    fn pass_refs(
        &self,
        stems: &[String],
        profile: &Profile,
        scratch: &mut Scratch,
        stem: &str,
        side: u32,
    ) -> Result<Vec<PathBuf>> {
        if stems.is_empty() {
            return Ok(Vec::new());
        }
        if !profile.family.takes_references() {
            bail!(
                "references need a model that takes them (Flux.2 Klein); this pass runs on a {} model",
                profile.family.label()
            );
        }
        if stems.len() > crate::config::MAX_REFERENCES {
            bail!("at most {} reference images", crate::config::MAX_REFERENCES);
        }
        if let Some(bad) = stems.iter().find(|r| !workitems::valid_id(r)) {
            bail!("'{bad}' is not an output image");
        }
        let mut refs = Vec::new();
        for (i, s) in stems.iter().enumerate() {
            let src = self.output_source(s)?;
            let dst = scratch.path(self.scratch.join(format!("{stem}-ref{}.png", i + 1)));
            stage_reference(&src, &dst, side)?;
            refs.push(dst);
        }
        Ok(refs)
    }

    pub fn edit(&mut self, id: u64, req: &EditRequest) -> Result<GenResult> {
        let mut p = lock(&self.retained).get(id, "edit")?;
        self.refit(&mut p);
        set_memory(&mut p.profile, req.memory.as_deref())?;
        if !p.profile.family.takes_references() {
            bail!(
                "Edit needs a model that takes reference images (Flux.2 Klein, FLUX.3 Klein, H3 Image, Ideogram 4.6); this \
                 image was made with a {} model",
                p.profile.family.label()
            );
        }
        let instruction = req
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .context("type what to change — \"make it night\", \"remove the hat\"")?;
        if req.references.len() + 1 > crate::config::MAX_REFERENCES {
            bail!(
                "an edit takes at most {} more references — the image itself is the first",
                crate::config::MAX_REFERENCES - 1
            );
        }
        if let Some(bad) = req.references.iter().find(|r| !workitems::valid_id(r)) {
            bail!("'{bad}' is not an output image");
        }
        self.cfg.check_loras(&p.profile.loras, p.profile.family)?;
        req.expand.sides()?;
        // The shape the result comes back at: the image's own, or grown.
        let (tw, th) = req.expand.grown(p.raw_w, p.raw_h);
        self.check_side(tw, th)?;

        let step = p.step + 1;
        let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let seed = p.seed.wrapping_add(step as i64);
        let vars = self.cfg.settings().variables;
        let prompt = variables::expand(instruction, &vars, seed)?;

        let mut scratch = Scratch::default();
        let base = p.profile.width.max(p.profile.height);
        let mut refs = Vec::new();
        let first = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-ref1.png")));
        stage_reference(&p.raw, &first, base)?;
        refs.push(first);
        for (i, stem) in req.references.iter().enumerate() {
            let src = self.output_source(stem)?;
            let dst = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-ref{}.png", i + 2)));
            stage_reference(&src, &dst, base)?;
            refs.push(dst);
        }

        // The image's own shape at the model's own size — never bigger. An
        // edit is a txt2img with the image as a reference, so its cost is the
        // render's tokens *plus* the reference's: at the 2048 a generate's 2×
        // Output upscale makes, Klein 9B needed ~20k tokens a step and ran out
        // of memory on a 24 GB card one segment short, at 19 s/it. At the model's
        // size it is a quarter of that and what the model was trained at; the
        // result is scaled back to the image's size, and a Refine afterwards
        // brings a large image's detail back. Rescaling only changes the shape
        // drawn at: the reference is still the image as it is, and the model
        // re-imagines it to fill the new frame.
        let (ew, eh) = edit_size(tw, th, base);
        let profile = Profile { width: ew, height: eh, ..p.profile.uncached() };
        let out = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-edit.png")));
        let t = Instant::now();
        // No reference cap: reference 1 is the image being changed, and drawing
        // it smaller would blur exactly what the edit has to keep.
        self.sd().txt2img(&profile, &prompt, p.negative.as_deref(), seed, &out, &refs, None)?;
        let gen_ms = t.elapsed().as_millis();

        let t = Instant::now();
        let img = image::open(&out).with_context(|| format!("reading {}", out.display()))?;
        let img = if (img.width(), img.height()) == (tw, th) {
            img
        } else {
            img.resize_exact(tw, th, image::imageops::FilterType::Lanczos3)
        };
        let raw = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-full.png")));
        img.to_rgb8().save(&raw).with_context(|| format!("writing {}", raw.display()))?;
        let filters = p.filters.restart(p.profile.sharpness, p.profile.clarity);
        let area = p.area.as_ref().map(Area::restart);
        let (png, w, h) = publish(&self.fsr, &raw, &display, &filters, area.as_ref(), &p.brushes, None)?;
        let fsr_ms = t.elapsed().as_millis();

        scratch.keep(&raw);
        scratch.keep(&display);
        let prev = p.clone();
        let entry = Pending {
            raw,
            raw_w: w,
            raw_h: h,
            display,
            filters,
            area,
            step,
            ..p
        };
        let what = if req.expand.is_empty() {
            "Edit".to_string()
        } else {
            format!("Edit and rescale {}", req.expand.describe())
        };
        let entry = advance(&prev, entry, step_label(&what, Some(instruction)));
        let result = entry.result(id, png, Timings { gen_ms, fsr_ms, weights: self.monitor.placement(), load_ms: self.monitor.load_ms(), stages: self.monitor.stages(), lora_note: self.monitor.lora_note(), ..Default::default() });
        self.keep(id, entry);
        Ok(result)
    }

    /// Enlarge the image with no diffusion at all: FSR's EASU, or an upscaler
    /// model (`upscaler` names one under `Config::upscaler_dir`, `None` is
    /// EASU) — the same `enlarge` a generate's first stage uses, pointed at the
    /// image in hand. A step in its history like any pass.
    ///
    /// Unlike Hi-res it re-draws nothing, so it can't undo a refine: it can be
    /// the last step (a bigger file) or come before a refine (detail added at
    /// the new size). Reads `raw` and publishes through `publish`, so the
    /// display filters still run once, over the enlarged pixels (invariant 1),
    /// with the detail pair restarted for the new size (invariant 6).
    pub fn upscale(&mut self, id: u64, factor: f32, upscaler: Option<String>) -> Result<GenResult> {
        if !(factor > 1.0 && factor <= MAX_UPSCALE) {
            bail!("upscale must be more than 1× and at most {MAX_UPSCALE}×");
        }
        let p = lock(&self.retained).get(id, "upscale")?;
        let model = self.cfg.check_upscaler(&upscaler)?;
        // Before the work, not after: a model pass can run for minutes and only
        // then meet the post-process's limit. Upscaling an upscale doubles fast.
        let (w, h) = crate::fsr::out_size((p.raw_w, p.raw_h), factor);
        self.check_side(w, h)?;
        let step = p.step + 1;
        let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut scratch = Scratch::default();
        let raw = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-full.png")));

        let t = Instant::now();
        self.enlarge(&p.raw, &raw, factor, model.as_deref())?;
        let upscale_ms = t.elapsed().as_millis();

        let t = Instant::now();
        let filters = p.filters.restart(p.profile.sharpness, p.profile.clarity);
        let area = p.area.as_ref().map(Area::restart);
        let (png, w, h) = publish(&self.fsr, &raw, &display, &filters, area.as_ref(), &p.brushes, None)?;
        let fsr_ms = t.elapsed().as_millis();

        scratch.keep(&raw);
        scratch.keep(&display);
        let prev = p.clone();
        let entry = Pending {
            raw,
            raw_w: w,
            raw_h: h,
            display,
            filters,
            area,
            step,
            ..p
        };
        // "Upscale 2× · FSR", "Upscale 4× · 4x-UltraSharp": which one ran is
        // what tells two upscale steps apart in the list.
        let by = upscaler
            .as_deref()
            .map(|n| Path::new(n).file_stem().map_or(n.to_string(), |s| s.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "FSR".into());
        let entry = advance(&prev, entry, format!("Upscale {factor}× · {by}"));
        let result = entry.result(id, png, Timings { fsr_ms, upscale_ms, ..Default::default() });
        self.keep(id, entry);
        Ok(result)
    }

    /// The hi-res pass: diffuse at the output resolution to add detail the FSR
    /// upscale can't invent, optionally enlarging on the way.
    ///
    /// Diffusion cost climbs quadratically with pixel count and SDXL's quality
    /// falls off past `hires_max_side`, while FSR is nearly free at any size —
    /// so an upscale beyond the budget diffuses as large as it can afford, then
    /// covers the remaining distance with a plain FSR pass.
    pub fn hires(&mut self, id: u64, upscale: f32, over: &EscalateRequest) -> Result<GenResult> {
        if !(1.0..=MAX_UPSCALE).contains(&upscale) {
            bail!("upscale must be between 1 and {MAX_UPSCALE}");
        }
        let mut p = lock(&self.retained).get(id, "run a hi-res pass on")?;
        self.refit(&mut p);
        // See `refine`: the swap replaces the profile, so it has to come first.
        // Note this can also move `hires_max_side`, and therefore whether the
        // pass is affordable at all — `can_hires` below is asked of the model
        // that will run it.
        self.swap_model(&mut p, over)?;
        over.apply(&mut p.profile)?;
        // See `refine`.
        if let Some(name) = named(&over.template) {
            p.profile.hires_model = Some(name);
        }
        self.cfg.check_loras(&p.profile.loras, p.profile.family)?;
        if p.profile.hires_steps == 0 {
            bail!("'{}' has no hi-res pass configured (hires_steps = 0)", p.profile.name);
        }
        if !p.can_hires() {
            bail!(
                "{}×{} is already past the hi-res budget of {} px — there's no \
                 affordable enlarge left to run on it. Refine still works at this \
                 size.",
                p.raw_w,
                p.raw_h,
                p.profile.hires_max_side
            );
        }

        let target_w = ((p.raw_w as f32) * upscale).round() as u32;
        let target_h = ((p.raw_h as f32) * upscale).round() as u32;
        self.check_side(target_w, target_h)?;
        // Largest size the diffusion pass may run at, snapped to a multiple of
        // 64 so the latent dimensions stay clean. Only the width is snapped:
        // FSR scales both axes by one factor, so the height follows from it.
        let budget = p.profile.hires_max_side.min(target_w.max(target_h));
        let diff_scale = budget as f32 / p.raw_w.max(p.raw_h) as f32;
        let diff_w = snap64(((p.raw_w as f32) * diff_scale).round() as u32);

        let step = p.step + 1;
        // Unique per pass, not just per step: after stepping back to step 1,
        // the next pass is step 2 again, and `{id}-{step}` would overwrite the
        // old step 2's file and then delete it as a discarded branch.
        let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut scratch = Scratch::default();
        let upscaled = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-up.png")));
        let hires = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-hires.png")));
        let raw = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-full.png")));
        let sd = self.sd();
        let mut fsr_ms = 0u128;

        // 1) Enlarge to the diffusion size, if that's bigger than what we have.
        //    Unsharpened, like everything that feeds a diffusion pass.
        let init = if diff_w > p.raw_w {
            let t = Instant::now();
            self.fsr().process(
                &p.raw,
                &upscaled,
                diff_w as f32 / p.raw_w as f32,
                &Filters::NONE,
            )?;
            fsr_ms += t.elapsed().as_millis();
            upscaled.clone()
        } else {
            p.raw.clone()
        };

        // 2) The detail pass itself, with its own prompt when one was typed.
        //    Uncached, as refine is: see `Profile::uncached`.
        let vars = self.cfg.settings().variables;
        let prompt = pass_prompt(over.hires_prompt.as_deref(), &p.prompt, &vars, p.seed)?;
        // At the size the diffusion runs at, which is the init's, not the
        // picture's: a box is pixels of the canvas being drawn.
        let size = image::image_dimensions(&init).with_context(|| format!("reading {}", init.display()))?;
        let prompt = crate::layout::conditioned(&p.profile, &prompt, size, &vars, p.seed, &self.cast_looks(&p.profile))?;
        let t = Instant::now();
        sd.img2img(
            &p.profile.uncached(),
            &prompt,
            p.negative.as_deref(),
            p.seed,
            &init,
            &hires,
            p.profile.hires_strength,
            p.profile.hires_steps,
            p.profile.hires_cfg(),
            // `budget` is the longest side the diffusion actually runs at, which
            // is what decides whether it needs the large-image flags — not the
            // size we started from.
            budget > BIG_IMAGE_SIDE,
            "img2img hi-res",
            &[],
            None,
        )?;
        let hires_ms = t.elapsed().as_millis();

        // 3) Cover any distance the budget wouldn't stretch to, still
        //    unsharpened — this is the new retained image, and a later pass may
        //    diffuse over it.
        let t = Instant::now();
        let scale = if target_w > diff_w {
            target_w as f32 / diff_w as f32
        } else {
            1.0
        };
        self.fsr().process(&hires, &raw, scale, &Filters::NONE)?;
        // `hires` and `upscaled` have both been consumed; the guard drops them
        // on the way out, and would have dropped them just the same had the
        // pass died between here and the top of the function.

        // 4) Sharpen for display.
        let filters = p.filters.restart(p.profile.sharpness, p.profile.clarity);
        let area = p.area.as_ref().map(Area::restart);
        let (png, w, h) = publish(&self.fsr, &raw, &display, &filters, area.as_ref(), &p.brushes, None)?;
        fsr_ms += t.elapsed().as_millis();

        scratch.keep(&raw);
        scratch.keep(&display);
        let prev = p.clone();
        let entry = Pending {
            raw,
            raw_w: w,
            raw_h: h,
            display,
            // Detail back to the model's starting point, the grade kept — see
            // `Filters::restart`.
            filters,
            area,
            hires_passes: p.hires_passes + 1,
            step,
            ..p
        };
        let entry = advance(&prev, entry, step_label(&format!("Hi-res {upscale}×"), over.hires_prompt.as_deref()));
        let result = entry.result(id, png, Timings { fsr_ms, hires_ms, weights: self.monitor.placement(), load_ms: self.monitor.load_ms(), stages: self.monitor.stages(), lora_note: self.monitor.lora_note(), ..Default::default() });
        self.keep(id, entry);
        Ok(result)
    }

    /// Refuse a size past the largest image allowed, *before* any work: the
    /// chosen limit (`Settings::max_image_side`, read per job like every
    /// setting) under the GPU's own (`Fsr::max_side`). The message names the
    /// setting, so the way to go bigger is in the error, and says when the GPU
    /// is the one in the way, since no setting gets past that.
    fn check_side(&self, w: u32, h: u32) -> Result<()> {
        let gpu = lock(&self.fsr).max_side();
        let chosen = self.cfg.settings().max_image_side;
        if w.max(h) <= chosen.min(gpu) {
            return Ok(());
        }
        if w.max(h) <= gpu {
            bail!(
                "{w}×{h} is past the largest image size, {chosen} px on a side. Raise \
                 \"Largest image side\" in Settings → Image (this GPU allows up to {gpu}), \
                 or make it smaller. Very large images can be slow to show in the page."
            );
        }
        bail!(
            "{w}×{h} is past this GPU's limit of {gpu} px on a side, which no setting can \
             raise — make it smaller, or start from a smaller step in the history."
        )
    }

    /// See [`enlarge`], which this is wired to the engine's own FSR device and
    /// monitored runner — so a model pass shows on the progress bar and Stop
    /// can kill it, like every other sd-cli run.
    fn enlarge(&self, src: &Path, dst: &Path, factor: f32, model: Option<&Path>) -> Result<u128> {
        enlarge(&self.fsr, &self.sd(), src, dst, factor, model)
    }

    /// Put an escalation's result back where its image was shown.
    fn keep(&self, id: u64, entry: Pending) {
        lock(&self.retained).put_back(id, entry);
    }
}

/// The display lane: everything that only re-filters, reopens or copies an
/// image, on a thread of its own so none of it waits behind a render. It
/// shares the engine's FSR device and its [`Retained`] — the sliders work on
/// the image a run just produced — and owns no sd-cli at all, which is what
/// makes it safe to run beside one.
pub struct Display {
    cfg: Config,
    fsr: SharedFsr,
    scratch: PathBuf,
    items: workitems::Store,
    retained: Arc<Mutex<Retained>>,
}

impl Display {
    /// Re-run the display filters on an existing result. No diffusion: this is
    /// [`publish`] again on the retained `raw`, which is what makes it a
    /// millisecond operation and therefore something a slider can drive.
    ///
    /// The escalations are the expensive rungs of the ladder; this is the free
    /// one. It is only possible because no pass ever diffuses over sharpened
    /// pixels — `raw` is still exactly what the last diffusion produced, so
    /// re-filtering it is lossless no matter how many times it is done.
    ///
    /// A [`FiltersPatch`], so an absent knob keeps its current value — matching
    /// how overrides work everywhere else here, and keeping a one-filter request
    /// a one-field body. The change applies to this image only, and only until
    /// the next pass — see [`Pending::filters`].
    ///
    /// `area` is the area's whole new state: `None` keeps it, `Some(None)`
    /// removes it.
    pub fn adjust(&mut self, id: u64, patch: &FiltersPatch, area: Option<Option<Area>>) -> Result<GenResult> {
        let mut p = lock(&self.retained).get(id, "adjust")?;
        patch.apply(&mut p.filters);
        // Same bounds the config goes through, from the same place.
        p.filters.validate(&p.profile.name)?;
        if let Some(area) = area {
            if let Some(a) = &area {
                a.validate()?;
            }
            p.area = area;
        }

        let t = Instant::now();
        // Straight back over the same `display` path, and `step` doesn't move:
        // `display` is only ever an output — no pass reads it — so there is no
        // new file to make, and a drag can't churn the work dir or push older
        // results out of the cache.
        //
        // Deliberately no `Scratch` here, unlike the three passes above. This
        // writes over a file the retained `Pending` already owns, so putting it
        // under the guard would mean a failed drag deleting a live image.
        let (png, w, h) = publish(&self.fsr, &p.raw, &p.display, &p.filters, p.area.as_ref(), &p.brushes, p.restore_source(p.at))?;
        let fsr_ms = t.elapsed().as_millis();

        let entry = Pending {
            raw_w: w,
            raw_h: h,
            ..p
        };
        let result = entry.result(id, png, Timings { fsr_ms, ..Default::default() });
        // Only over the entry it read. A pass on the other lane may have
        // replaced it meanwhile, and the drag belongs to the image it replaced.
        if !lock(&self.retained).update(id, entry) {
            return Err(Superseded.into());
        }
        Ok(result)
    }

    /// Make step `index` of an image's history the live image again: the way
    /// back from a pass that went wrong. No diffusion — `publish` over that
    /// step's raw with the filters as they are now — so it is the display lane's
    /// and answers mid-render, like the sliders. Nothing is deleted: stepping
    /// forward again works until a new pass starts a new branch (`advance`).
    pub fn goto(&mut self, id: u64, index: usize) -> Result<GenResult> {
        let p = lock(&self.retained).get(id, "step through")?;
        let history = p.steps();
        let s = p.step(index).with_context(|| format!("this image has no step {index}"))?;
        let t = Instant::now();
        let (png, w, h) = publish(&self.fsr, &s.raw, &p.display, &p.filters, p.area.as_ref(), &p.brushes, p.restore_source(index))?;
        let fsr_ms = t.elapsed().as_millis();
        let was = p.raw.clone();
        let entry = Pending {
            raw: s.raw,
            raw_w: w,
            raw_h: h,
            profile: s.profile,
            refine_passes: s.refine_passes,
            hires_passes: s.hires_passes,
            step: s.step,
            history,
            at: index,
            ..p
        };
        let result = entry.result(id, png, Timings { fsr_ms, ..Default::default() });
        if !lock(&self.retained).replace(id, &was, entry) {
            bail!("that image changed while stepping through its history — try again");
        }
        Ok(result)
    }

    /// Crop the image to `rect` — `(x, y, width, height)` in its own pixels —
    /// as a history step, so the Refine dialog's History and the viewer's
    /// *Undo crop* step back from it. On `raw`, not a display filter: every
    /// pass reads `raw` (invariant 1), so a crop that lived only in the display
    /// would be undone by the next Refine, and "crop to the face, then Hi-res"
    /// is the point. No diffusion, so the display lane's, like `goto`.
    ///
    /// The filters stay as they are — it is the same picture, smaller — and
    /// the area is mapped into the new frame (`Area::crop`). `opened_from` is
    /// kept, unlike after a pass, so the Outputs viewer's *Save changes*
    /// writes the crop back over the file it opened.
    pub fn crop(&mut self, id: u64, rect: (u32, u32, u32, u32)) -> Result<GenResult> {
        let p = lock(&self.retained).get(id, "crop")?;
        let (x, y, w, h) = crop_rect(rect, p.raw_w, p.raw_h)?;
        let step = p.step + 1;
        let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut scratch = Scratch::default();
        let raw = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-full.png")));
        let img = image::open(&p.raw).with_context(|| format!("loading {}", p.raw.display()))?;
        img.crop_imm(x, y, w, h)
            .save(&raw)
            .with_context(|| format!("writing {}", raw.display()))?;
        let area = p.area.and_then(|a| a.crop((x, y, w, h), p.raw_w, p.raw_h));
        // Strokes are in pixels, so they are cut as the picture is. One that
        // can't be read is dropped rather than failing the crop.
        let mut brushes = Brushes::new();
        for (tool, b) in &p.brushes {
            let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
            let mask = scratch.path(self.scratch.join(format!("{id}-brush-{}-{n}.png", tool.as_str())));
            match brush::crop_mask(&b.mask, &mask, (x, y, w, h), p.raw_w, p.raw_h) {
                Ok(()) => {
                    brushes.insert(*tool, Stroke { mask, amount: b.amount, from: b.from });
                }
                Err(e) => eprintln!("[yasdig] dropping the {} strokes in the crop: {e:#}", tool.as_str()),
            }
        }

        let t = Instant::now();
        let (png, out_w, out_h) = publish(&self.fsr, &raw, &display, &p.filters, area.as_ref(), &brushes, None)?;
        let fsr_ms = t.elapsed().as_millis();

        let was = p.raw.clone();
        let prev = p.clone();
        let entry = Pending {
            raw: raw.clone(),
            raw_w: out_w,
            raw_h: out_h,
            display: display.clone(),
            area,
            brushes: brushes.clone(),
            step,
            ..p
        };
        let entry = advance(&prev, entry, format!("Crop {w}×{h}"));
        let result = entry.result(id, png, Timings { fsr_ms, ..Default::default() });
        // Only over the image it read, as `goto`: a pass that landed meanwhile
        // owns the image now, and the crop was of the one it replaced. The new
        // files stay under `scratch` until then, so a refusal removes them.
        if !lock(&self.retained).replace(id, &was, entry) {
            return Err(Superseded.into());
        }
        scratch.keep(&raw);
        scratch.keep(&display);
        for b in brushes.values() {
            scratch.keep(&b.mask);
        }
        // The uncropped masks belong to nothing now: no step keeps a stroke.
        for b in prev.brushes.values() {
            let _ = std::fs::remove_file(&b.mask);
        }
        Ok(result)
    }

    /// Scale the image down by `factor` (0..1) as a history step: Scale's
    /// "down" half — "up" is [`Engine::upscale`], which may run a model and so
    /// is the diffusion lane's. Lanczos on the CPU, on `raw` like a crop (every
    /// pass reads `raw`, and "scale down, then Refine" is what an out-of-memory
    /// pass needs); the display lane's, like `crop`, which it follows step for
    /// step.
    ///
    /// The detail filters restart as after an Upscale (they are sized from the
    /// image, invariant 6); the area is in fractions and needs nothing but
    /// `restart`; brush masks resize when read (`brush::weights`).
    pub fn resize(&mut self, id: u64, factor: f32) -> Result<GenResult> {
        let p = lock(&self.retained).get(id, "scale")?;
        let (w, h) = resize_size(p.raw_w, p.raw_h, factor)?;
        let step = p.step + 1;
        let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut scratch = Scratch::default();
        let raw = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-full.png")));
        reduce(&p.raw, &raw, w, h)?;

        let t = Instant::now();
        let filters = p.filters.restart(p.profile.sharpness, p.profile.clarity);
        let area = p.area.as_ref().map(Area::restart);
        let (png, out_w, out_h) = publish(&self.fsr, &raw, &display, &filters, area.as_ref(), &p.brushes, None)?;
        let fsr_ms = t.elapsed().as_millis();

        let was = p.raw.clone();
        let prev = p.clone();
        let entry = Pending {
            raw: raw.clone(),
            raw_w: out_w,
            raw_h: out_h,
            display: display.clone(),
            filters,
            area,
            step,
            ..p
        };
        let entry = advance(&prev, entry, format!("Scale {factor}× · {w}×{h}"));
        let result = entry.result(id, png, Timings { fsr_ms, ..Default::default() });
        if !lock(&self.retained).replace(id, &was, entry) {
            return Err(Superseded.into());
        }
        scratch.keep(&raw);
        scratch.keep(&display);
        Ok(result)
    }

    /// Paint with one brush tool, or change how strong it is (`crate::brush`).
    /// `mask`: absent keeps the strokes and sets only the amount, `None`
    /// clears the tool, PNG bytes replace its strokes — the whole mask, as the
    /// page's canvas holds it, at the picture's size. Display lane, written
    /// back only over the image it read, like `adjust`.
    ///
    /// `from` is Restore's: the History step it paints back in. It defaults to
    /// the step before (the one after, on the first), must be a step other
    /// than the one on screen, and may re-point strokes already painted.
    pub fn brush(
        &mut self,
        id: u64,
        tool: Tool,
        amount: Option<f32>,
        mask: Option<Option<Vec<u8>>>,
        from: Option<usize>,
    ) -> Result<GenResult> {
        let mut p = lock(&self.retained).get(id, "paint on")?;
        let old = p.brushes.get(&tool).cloned();
        let fallback = if tool == Tool::Restore { 1.0 } else { 0.5 };
        let amount = amount.or(old.as_ref().map(|b| b.amount)).unwrap_or(fallback);
        brush::validate_amount(amount)?;
        let from = if tool == Tool::Restore {
            let steps = p.steps().len();
            if steps < 2 {
                bail!("nothing to restore from yet — this picture has no other step");
            }
            let default = if p.at > 0 { p.at - 1 } else { 1 };
            let f = from.or(old.as_ref().and_then(|b| b.from)).unwrap_or(default);
            if f >= steps || f == p.at {
                bail!("step {} isn't one to restore from", f + 1);
            }
            Some(f)
        } else {
            None
        };
        let mut fresh = None;
        match &mask {
            None => match p.brushes.get_mut(&tool) {
                Some(b) => {
                    b.amount = amount;
                    b.from = from;
                }
                None => bail!("there are no {} strokes to change", tool.as_str()),
            },
            Some(None) => {
                p.brushes.remove(&tool);
            }
            Some(Some(png)) => {
                let w = image::load_from_memory(png).context("the strokes are not a PNG")?;
                let (w, h) = (w.width(), w.height());
                if (w, h) != (p.raw_w, p.raw_h) {
                    bail!("the strokes are {w}×{h} but the picture is {}×{} — paint again", p.raw_w, p.raw_h);
                }
                let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = self.scratch.join(format!("{id}-brush-{}-{n}.png", tool.as_str()));
                std::fs::write(&path, png).with_context(|| format!("writing {}", path.display()))?;
                fresh = Some(path.clone());
                p.brushes.insert(tool, Stroke { mask: path, amount, from });
            }
        }
        let forget = |f: &Option<PathBuf>| {
            if let Some(f) = f {
                let _ = std::fs::remove_file(f);
            }
        };

        let t = Instant::now();
        // Over the display the image owns, as `adjust` does: a drag of the
        // amount is the same kind of re-filter as a slider's.
        let published = publish(&self.fsr, &p.raw, &p.display, &p.filters, p.area.as_ref(), &p.brushes, p.restore_source(p.at));
        let (png, w, h) = match published {
            Ok(v) => v,
            Err(e) => {
                forget(&fresh);
                return Err(e);
            }
        };
        let fsr_ms = t.elapsed().as_millis();
        let entry = Pending { raw_w: w, raw_h: h, ..p };
        let result = entry.result(id, png, Timings { fsr_ms, ..Default::default() });
        if !lock(&self.retained).update(id, entry) {
            forget(&fresh);
            return Err(Superseded.into());
        }
        // The strokes it replaced or cleared belong to nothing now.
        if mask.is_some() {
            forget(&old.map(|b| b.mask));
        }
        Ok(result)
    }

    /// *Apply adjustments*: make the image as it is shown — grade, detail and
    /// area all in it — the image itself, as a history step, and start the
    /// look over from nothing on it. The filters go to `NONE`, the area to
    /// `None`, and the profile's slider start points to 0, as `open_output`
    /// does for a picture whose look is already in its pixels.
    ///
    /// **The one place a look reaches `raw`**, and only because it was asked
    /// for: a Refine or Hi-res after it works on the adjusted picture, as
    /// *Refine & extend* on a saved output does. Without it invariant 1 holds;
    /// with it, the step before is the untouched picture to go back to.
    pub fn apply_look(&mut self, id: u64) -> Result<GenResult> {
        let p = lock(&self.retained).get(id, "apply adjustments to")?;
        let acting_area = p.area.filter(Area::acts);
        let stroked = p.brushes.values().any(|b| b.amount > 0.0);
        if p.filters == Filters::NONE && acting_area.is_none() && !stroked {
            bail!("nothing to apply — every slider is at 0 and nothing is painted");
        }
        let label = adjust_label(&p.filters, acting_area.as_ref(), stroked);
        self.bake(id, p, None, label)
    }

    /// Text on the picture (the dialog's Text panel): `png` is a transparent
    /// layer the page drew at the picture's size, laid over the picture *as
    /// it looks* — Apply's step with the layer on top, so the text keeps
    /// exactly the colour it was given, and no slider tints or sharpens it
    /// later. `label` is the text's first words, for History.
    pub fn text(&mut self, id: u64, png: &[u8], label: &str) -> Result<GenResult> {
        let p = lock(&self.retained).get(id, "add text to")?;
        let layer = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .context("the text layer is not a PNG")?
            .to_rgba8();
        if layer.pixels().all(|px| px.0[3] == 0) {
            bail!("there is no text to add");
        }
        self.bake(id, p, Some(layer), text_label(label))
    }

    /// Apply's step, shared with Text: `display` (the look baked in), with
    /// `overlay` laid over it if there is one, becomes a new `raw`, and the
    /// look starts again from nothing.
    fn bake(&mut self, id: u64, p: Pending, overlay: Option<image::RgbaImage>, label: String) -> Result<GenResult> {
        let step = p.step + 1;
        let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut scratch = Scratch::default();
        let raw = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-{step}-{n}-full.png")));
        match overlay {
            None => {
                std::fs::copy(&p.display, &raw).with_context(|| format!("copying {}", p.display.display()))?;
            }
            Some(layer) => {
                let mut base = image::open(&p.display)
                    .with_context(|| format!("loading {}", p.display.display()))?
                    .to_rgba8();
                let (w, h) = base.dimensions();
                // Drawn for the size the page last saw; a pass may have
                // landed since.
                let layer = if layer.dimensions() == (w, h) {
                    layer
                } else {
                    image::imageops::resize(&layer, w, h, image::imageops::FilterType::Lanczos3)
                };
                overlay_onto(&mut base, &layer);
                base.save(&raw).with_context(|| format!("writing {}", raw.display()))?;
            }
        }

        let t = Instant::now();
        // Neutral, so the published picture is the applied one to the byte.
        let (png, w, h) = publish(&self.fsr, &raw, &display, &Filters::NONE, None, &NO_BRUSHES, None)?;
        let fsr_ms = t.elapsed().as_millis();

        let was = p.raw.clone();
        let prev = p.clone();
        let mut profile = p.profile.clone();
        profile.sharpness = 0.0;
        profile.clarity = 0.0;
        let entry = Pending {
            raw: raw.clone(),
            raw_w: w,
            raw_h: h,
            display: display.clone(),
            filters: Filters::NONE,
            area: None,
            brushes: Brushes::new(),
            profile,
            step,
            ..p
        };
        let entry = advance(&prev, entry, label);
        let result = entry.result(id, png, Timings { fsr_ms, ..Default::default() });
        if !lock(&self.retained).replace(id, &was, entry) {
            return Err(Superseded.into());
        }
        scratch.keep(&raw);
        scratch.keep(&display);
        // Baked in: the strokes are part of the picture now.
        for b in prev.brushes.values() {
            let _ = std::fs::remove_file(&b.mask);
        }
        Ok(result)
    }

    /// Make `name` the model the image's passes run on — the Refine dialog's
    /// picker for a picture opened from Outputs, whose maker is unknown (an
    /// upload) or only a guess. Replaces the profile wholesale, as
    /// `Engine::swap_model` does, so Refine, Refine area, Hi-res and Edit all
    /// follow it with nothing of their own; a fill-only model is refused here
    /// as `Engine::model` refuses it. The slider start points are kept: for an
    /// output they are zero, its look already being in the pixels, and a new
    /// model's house sharpness must not turn that into a sharpen. No pixels
    /// change, so the published file is answered as it is.
    pub fn set_model(&mut self, id: u64, name: &str) -> Result<GenResult> {
        let p = lock(&self.retained).get(id, "change the model of")?;
        let mut reg = self.cfg.registry();
        let mut next = match reg.remove(name) {
            Some(m) if m.family.fill_only() => {
                bail!("'{name}' is a {} model — it extends pictures rather than refining them", m.family.label())
            }
            Some(m) => m,
            None => bail!("unknown model '{name}'"),
        };
        next.require_files()?;
        next.sharpness = p.profile.sharpness;
        next.clarity = p.profile.clarity;
        next.refine_model = p.profile.refine_model.clone();
        next.hires_model = p.profile.hires_model.clone();
        let png = std::fs::read(&p.display).with_context(|| format!("reading {}", p.display.display()))?;
        let entry = Pending { profile: next, ..p };
        let result = entry.result(id, png, Timings::default());
        if !lock(&self.retained).update(id, entry) {
            bail!("that image changed while picking its model — try again");
        }
        Ok(result)
    }

    /// Step `index` as the page would show it, for the Refine dialog's
    /// before/after compare — and nothing else: no write to `Retained`, no
    /// history move, the live image untouched. Through `publish` with the
    /// filters on screen *now*, never the raw file: a before shown unsharpened
    /// beside a sharpened now would rig every comparison. Display lane, so it
    /// answers mid-render like the sliders.
    pub fn view_step(&mut self, id: u64, index: usize) -> Result<(Vec<u8>, u32, u32)> {
        let p = lock(&self.retained).get(id, "compare")?;
        let s = p.step(index).with_context(|| format!("this image has no step {index}"))?;
        static N: AtomicU64 = AtomicU64::new(0);
        let tmp = self
            .scratch
            .join(format!("{id}-view-{}.png", N.fetch_add(1, Ordering::Relaxed)));
        let shown = publish(&self.fsr, &s.raw, &tmp, &p.filters, p.area.as_ref(), &p.brushes, None);
        let _ = std::fs::remove_file(&tmp);
        shown
    }

    /// Bring an archived generation back as a live result: a fresh `image_id`
    /// with its own `Pending`, so refine, hi-res and the sliders all work on it
    /// immediately. No diffusion runs — this is a file copy and a `publish`.
    ///
    /// The stored image is **copied** into the scratch dir rather than adopted in
    /// place. A `Pending` pointing at `work/workitems/` would have its archive
    /// entry deleted by `remove_files` the first time it was refined, which is
    /// the one way this feature can quietly destroy the thing it exists to keep.
    ///
    /// The profile comes back verbatim from the sidecar, so the passes run with
    /// the settings that made the image rather than whatever the UI shows now —
    /// the same property a live `Pending` has, extended across a restart.
    ///
    /// An item edited before comes back as it was left (`crate::edits`): still
    /// live — on screen, or under a pass still running — it is that entry,
    /// under its own id, so the pass lands on what is shown; otherwise its
    /// `.edits/` folder is copied in. A folder that can't be read opens the
    /// original, said in the log: it must never cost the picture.
    ///
    /// Into `slot`: `Slot::Image` from the Image tab, and `Slot::Agent` where
    /// the agent opens its keeper to run a pass on it.
    pub fn open_in(&mut self, work_id: &str, shelf: Shelf, slot: Slot) -> Result<GenResult> {
        let mut item = self.items.load(shelf, work_id)?;
        item.id = work_id.to_string();
        for note in self.cfg.refit_parts(&mut item.profile) {
            eprintln!("[yasdig] reopening {work_id}: {note}");
        }
        // The validated id, never the sidecar's own `id` field: a copied-in
        // sidecar whose field disagrees with its file name would open another
        // item's picture.
        let stored = self.items.image_path(shelf, work_id);

        let live = lock(&self.retained).live_work_item(work_id);
        if let Some((id, p)) = live {
            let t = Instant::now();
            let (png, _, _) =
                publish(&self.fsr, &p.raw, &p.display, &p.filters, p.area.as_ref(), &p.brushes, p.restore_source(p.at))?;
            let result = p.result(id, png, Timings { fsr_ms: t.elapsed().as_millis(), ..Default::default() });
            let mut retained = lock(&self.retained);
            // The agent works on a live entry where it is: taking it into
            // `Slot::Agent` would take the person's picture off the Image tab.
            if slot != Slot::Agent {
                retained.store(id, slot, p, false);
            }
            drop(retained);
            return Ok(result);
        }

        let id = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut edits_protected = false;
        {
            // Locate and read the record on one shelf. A move during the
            // later copy can fail safely, but mustn't look like no history.
            let guard = lock(&workitems::SHELVES);
            let dir = self.items.edits_home(work_id).context("work item is no longer available")?;
            let record = edits::load(&dir);
            drop(guard);
            let kept = record.and_then(|r| r.map(|r| self.reopen_edits(id, &dir, r, &item)).transpose());
            match kept {
                Ok(Some((entry, png, fsr_ms))) => {
                    let result = entry.result(id, png, Timings { fsr_ms, ..Default::default() });
                    lock(&self.retained).store(id, slot, entry, false);
                    return Ok(result);
                }
                Ok(None) => {}
                Err(e) => {
                    edits_protected = true;
                    eprintln!("[yasdig] {work_id}'s edits can't be read, opening the original: {e:#}");
                }
            }
        }

        self.open_fresh(id, &stored, item, slot, Some(work_id.to_string()), edits_protected)
    }

    /// A picture kept outside the archive (a story's, `crate::tale`), live in
    /// `Slot::Agent` so passes can run on it: `raw` its unfiltered file, copied
    /// in (invariant 8), `item` the record it was made with. No work item, so
    /// nothing done to it is written to one.
    pub fn open_file(&mut self, raw: &Path, mut item: WorkItem) -> Result<GenResult> {
        for note in self.cfg.refit_parts(&mut item.profile) {
            eprintln!("[yasdig] reopening {}: {note}", raw.display());
        }
        item.profile.exists = item.profile.missing().is_empty();
        let id = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        self.open_fresh(id, raw, item, Slot::Agent, None, false)
    }

    /// `stored` as a live entry with nothing done to it yet.
    fn open_fresh(
        &mut self,
        id: u64,
        stored: &Path,
        item: WorkItem,
        slot: Slot,
        work_id: Option<String>,
        edits_protected: bool,
    ) -> Result<GenResult> {
        let mut scratch = Scratch::default();
        let raw = scratch.path(self.scratch.join(format!("{id}-0-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-0-full.png")));

        let t = Instant::now();
        std::fs::copy(stored, &raw)
            .with_context(|| format!("reopening {}", stored.display()))?;
        // Filters start where the model says again, exactly as a fresh generate
        // does — the archived image is unsharpened, so there is nothing to undo.
        let filters = Filters::starting_at(item.profile.sharpness, item.profile.clarity);
        let (png, w, h) = publish(&self.fsr, &raw, &display, &filters, None, &NO_BRUSHES, None)?;
        let fsr_ms = t.elapsed().as_millis();

        scratch.keep(&raw);
        scratch.keep(&display);

        let entry = Pending {
            history: Vec::new(),
            at: 0,
            raw,
            raw_w: w,
            raw_h: h,
            display,
            filters,
            area: None,
            brushes: Brushes::new(),
            profile: item.profile,
            prompt: item.prompt,
            negative: item.negative,
            typed_prompt: item.typed_prompt,
            typed_negative: item.typed_negative,
            seed: item.seed,
            work_id,
            // Restored from the sidecar, so reopening an image-to-image
            // generation puts its source back rather than quietly forgetting
            // where the picture came from.
            source: item.source,
            opened_from: None,
            edits_protected,
            refine_passes: item.refine_passes,
            hires_passes: item.hires_passes,
            step: 0,
        };
        let result = entry.result(id, png, Timings { fsr_ms, ..Default::default() });
        lock(&self.retained).store(id, slot, entry, false);
        Ok(result)
    }

    /// A work item's kept edits as a live entry: every step and brush mask
    /// copied into scratch under `id`'s names (invariant 8), the step it was
    /// on published with its look. The picture's own fields come from the
    /// sidecar, as on a plain open.
    fn reopen_edits(&self, id: u64, dir: &Path, rec: edits::Record, item: &WorkItem) -> Result<(Pending, Vec<u8>, u128)> {
        let t = Instant::now();
        let mut scratch = Scratch::default();
        let mut copy_in = |file: &str, name: String| -> Result<PathBuf> {
            let dst = scratch.path(self.scratch.join(name));
            std::fs::copy(dir.join(file), &dst).with_context(|| format!("reopening {}", dir.join(file).display()))?;
            Ok(dst)
        };
        let mut history = Vec::new();
        for s in rec.steps {
            let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
            let raw = copy_in(&s.file, format!("{id}-{}-{n}-raw.png", s.step))?;
            let mut profile = s.profile;
            // As `open_in` does for the picture: a part gone since is the
            // model's pick now (which also says whether it can run).
            self.cfg.refit_parts(&mut profile);
            profile.exists = profile.missing().is_empty();
            history.push(Snapshot {
                raw,
                profile,
                refine_passes: s.refine_passes,
                hires_passes: s.hires_passes,
                step: s.step,
                label: s.label,
            });
        }
        let mut brushes = Brushes::new();
        for b in rec.brushes {
            let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
            let mask = copy_in(&b.file, format!("{id}-brush-{}-{n}.png", b.tool.as_str()))?;
            brushes.insert(b.tool, Stroke { mask, amount: b.amount, from: b.from });
        }
        let cur = history[rec.at].clone();
        let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let display = scratch.path(self.scratch.join(format!("{id}-{}-{n}-full.png", cur.step)));
        let mut p = Pending {
            raw: cur.raw,
            raw_w: 0,
            raw_h: 0,
            display,
            profile: cur.profile,
            filters: rec.filters,
            area: rec.area,
            brushes,
            prompt: item.prompt.clone(),
            negative: item.negative.clone(),
            typed_prompt: item.typed_prompt.clone(),
            typed_negative: item.typed_negative.clone(),
            seed: item.seed,
            work_id: Some(item.id.clone()),
            source: item.source.clone(),
            opened_from: None,
            edits_protected: false,
            refine_passes: cur.refine_passes,
            hires_passes: cur.hires_passes,
            step: cur.step,
            history,
            at: rec.at,
        };
        let (png, w, h) =
            publish(&self.fsr, &p.raw, &p.display, &p.filters, p.area.as_ref(), &p.brushes, p.restore_source(p.at))?;
        (p.raw_w, p.raw_h) = (w, h);
        for s in &p.history {
            scratch.keep(&s.raw);
        }
        for b in p.brushes.values() {
            scratch.keep(&b.mask);
        }
        scratch.keep(&p.display);
        Ok((p, png, t.elapsed().as_millis()))
    }

    /// Bring a finished image in `work/output/` back as a live result, so the
    /// viewer's sliders can work on it. The Outputs tab's one route.
    ///
    /// A near-twin of [`Display::open_in`] — copy in, `publish`, mint a `Pending` —
    /// and it is copied into scratch for exactly the same reason: that file
    /// belongs to the user, and a `Pending` pointing at it would have
    /// `remove_files` delete it. Invariant 8, in the third place it applies.
    ///
    /// Three things differ from reopening a work item, and all three come from
    /// the same fact: **`work/output/` holds `display`, not `raw`.** A saved
    /// image already has its grade and its RCAS baked in.
    ///
    /// 1. The filters start at [`Filters::NONE`], not at the model's values.
    ///    The picture already carries whatever was applied when it was saved, so
    ///    0 means "as saved" — starting at `profile.sharpness` would sharpen an
    ///    already sharpened image the moment it appeared.
    /// 2. The retained profile's `sharpness`/`clarity` are zeroed for the same
    ///    reason, because [`Engine::result`] derives `start` — where **Reset**
    ///    goes — from them. They look like values worth keeping and are the one
    ///    pair that must not be.
    /// 3. This is therefore *not* the lossless re-filter the sliders are
    ///    elsewhere (invariant 1): `raw` here is a filtered image, so a drag
    ///    stacks on what is already there. That is inherent to editing a
    ///    finished file. A Refine over it is likewise a diffusion over
    ///    finished pixels — chosen, as picking it as *Image to image*'s
    ///    source is — and the filters starting at none means nothing already
    ///    in it is applied twice.
    ///
    /// A missing sidecar is not an error: `list_outputs` lists a PNG dropped in
    /// by hand, so this has to be able to open one. It gets `Profile::default()`
    /// and no prompt, which is all the sliders need.
    ///
    /// Opened into `Slot::Output`, the Outputs tab's own, so it never touches
    /// the Image tab's picture — and its passes don't either (`diffuse`
    /// publishes only `Slot::Image` results as the latest). A pass needs a
    /// model it can run, which an upload's default doesn't name and a
    /// sidecar's may no longer; `fallback` (the Image tab's selected model)
    /// stands in then. With none, it still opens: it is there to be looked at
    /// first, and *Refine with* can pick one.
    pub fn open_output(&mut self, stem: &str, fallback: Option<&str>) -> Result<GenResult> {
        let stored = output_source(&self.items, stem)?;
        let item = self.items.load_output(stem);

        let id = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut scratch = Scratch::default();
        let raw = scratch.path(self.scratch.join(format!("{id}-0-raw.png")));
        let display = scratch.path(self.scratch.join(format!("{id}-0-full.png")));

        let t = Instant::now();
        std::fs::copy(&stored, &raw)
            .with_context(|| format!("opening {}", stored.display()))?;
        let filters = Filters::NONE;
        let (png, w, h) = publish(&self.fsr, &raw, &display, &filters, None, &NO_BRUSHES, None)?;
        let fsr_ms = t.elapsed().as_millis();

        scratch.keep(&raw);
        scratch.keep(&display);

        let mut profile = item.as_ref().map(|i| i.profile.clone()).unwrap_or_default();
        let mut reg = self.cfg.registry();
        if !reg.contains_key(&profile.name) {
            let fallback = fallback.filter(|n| !n.is_empty()).and_then(|name| reg.remove(name));
            if let Some(p) = fallback.filter(|p| !p.family.fill_only()) {
                profile = p;
            }
        }
        // See (2) above: these two are where the sliders start, and for this one
        // image "where they start" is off.
        profile.sharpness = 0.0;
        profile.clarity = 0.0;

        let mut entry = Pending {
            history: Vec::new(),
            at: 0,
            raw,
            raw_w: w,
            raw_h: h,
            display,
            filters,
            area: None,
            brushes: Brushes::new(),
            profile,
            prompt: item.as_ref().map(|i| i.prompt.clone()).unwrap_or_default(),
            negative: item.as_ref().and_then(|i| i.negative.clone()),
            typed_prompt: item.as_ref().and_then(|i| i.typed_prompt.clone()),
            typed_negative: item.as_ref().and_then(|i| i.typed_negative.clone()),
            seed: item.as_ref().map(|i| i.seed).unwrap_or(-1),
            // Kept so a save out of this tab lands as `{id}-s{step}-2.png`,
            // grouped with the generation it came from — which is what
            // `save_output` means by naming a file after its origin. `free_stem`
            // is what stops it overwriting the image being edited.
            work_id: item.as_ref().map(|i| i.id.clone()),
            source: item.as_ref().and_then(|i| i.source.clone()),
            opened_from: Some(stem.to_string()),
            edits_protected: false,
            refine_passes: item.as_ref().map(|i| i.refine_passes).unwrap_or(0),
            hires_passes: item.as_ref().map(|i| i.hires_passes).unwrap_or(0),
            step: item.as_ref().map(|i| i.step).unwrap_or(0),
        };
        // Its first step is the saved picture, not a generation: the implicit
        // label would say "Generated" in the viewer's History.
        entry.history = vec![Snapshot::of(&entry, "Opened".into())];
        let result = entry.result(id, png, Timings { fsr_ms, ..Default::default() });
        lock(&self.retained).store(id, Slot::Output, entry, false);
        Ok(result)
    }

    /// Save the image on screen back over the output it was opened from — the
    /// Outputs viewer's *Save changes*. Only an image `open_output` put in
    /// `Slot::Output` knows that file (`Pending::opened_from`); anything else is
    /// refused rather than guessed at. Why it is safe to do: see
    /// [`workitems::Store::overwrite_output`].
    pub fn overwrite_output(&self, id: u64, expected: Option<&str>) -> Result<PathBuf> {
        let p = lock(&self.retained).for_save(id, expected)?;
        let stem = p
            .opened_from
            .as_deref()
            .context("this image wasn't opened from Outputs, so there is no file to save over")?;
        self.items.overwrite_output(stem, &p.display, self.cfg.settings().embed_png_settings)
    }

    /// Copy the image currently on screen into `work/output/`, and return where
    /// it landed so the UI can say so.
    ///
    /// `display`, not `raw`: this is the keep-this-one button, and what the user
    /// means by *this one* includes wherever the two sliders were left. The
    /// unsharpened version is already archived for every generation, so nothing
    /// is lost by saving the filtered one here.
    pub fn save_output(&self, id: u64, expected: Option<&str>) -> Result<PathBuf> {
        let p = lock(&self.retained).for_save(id, expected)?;
        let item = Self::item(id, &p);
        self.items.save_output(&p.display, &item, self.cfg.settings().embed_png_settings)
    }

    /// The picture on screen as a file to hand the browser: the bytes
    /// [`Display::save_output`] would write — `display`, with the settings in
    /// it when Settings says so — and a name for it, nothing written here.
    /// A picture opened from Outputs keeps its file's name.
    pub fn download(&self, id: u64) -> Result<(Vec<u8>, String)> {
        let p = lock(&self.retained).get(id, "download")?;
        let item = Self::item(id, &p);
        let embed = self.cfg.settings().embed_png_settings;
        let bytes = crate::workitems::output_bytes(&p.display, embed.then_some(&item))?;
        let stem = p.opened_from.clone().unwrap_or_else(|| format!("{}-s{}", item.id, item.step));
        Ok((bytes, format!("yasdig-{stem}.png")))
    }

    /// What a saved or downloaded picture records about how it was made.
    fn item(id: u64, p: &Pending) -> WorkItem {
        WorkItem {
            // Named by origin, so every save out of one generation groups
            // together; the job id only stands in when the archive write failed.
            id: p.work_id.clone().unwrap_or_else(|| id.to_string()),
            created_ms: now_ms(),
            prompt: p.prompt.clone(),
            negative: p.negative.clone(),
            typed_prompt: p.typed_prompt.clone(),
            typed_negative: p.typed_negative.clone(),
            seed: p.seed,
            template: p.profile.name.clone(),
            width: p.raw_w,
            height: p.raw_h,
            thumb_width: 0,
            thumb_height: 0,
            refine_passes: p.refine_passes,
            hires_passes: p.hires_passes,
            step: p.step,
            sharpness: p.filters.sharpness,
            clarity: p.filters.clarity,
            source: p.source.clone(),
            profile: p.profile.clone(),
            agent: None,
        }
    }
}

/// See [`Engine::output_source`]; a free function so the display lane's
/// [`Display::open_output`] runs the same check.
fn output_source(items: &workitems::Store, stem: &str) -> Result<PathBuf> {
    if !workitems::valid_id(stem) {
        bail!("'{stem}' is not an output name");
    }
    // Either gallery: a favourite is a source like any other, and a stem
    // names one picture wherever it lives (`workitems::Gallery`).
    items
        .find_output(stem)
        .with_context(|| format!("no saved image '{stem}' in work/output/ or your favourites"))
}

/// The one place the display filters are applied. Puts the retained raw
/// image through the grade, clarity and RCAS passes into `display` and
/// returns the PNG bytes for the response.
///
/// Scale 1.0, so [`Fsr::process`] skips EASU, and each of the other three is
/// skipped when its knobs are neutral — microseconds against the diffusion
/// it follows. At [`Filters::NONE`] it is a byte-exact copy.
///
/// It also reports the true dimensions, which is how each pass learns what
/// sd.cpp actually produced rather than what it was asked for.
fn publish(
    fsr: &Mutex<Fsr>,
    raw: &Path,
    display: &Path,
    filters: &Filters,
    area: Option<&Area>,
    brushes: &Brushes,
    restore: Option<(PathBuf, PathBuf, f32)>,
) -> Result<(Vec<u8>, u32, u32)> {
    let area = area.filter(|a| a.acts());
    let stroked = brushes.iter().any(|(t, b)| *t != Tool::Restore && b.amount > 0.0);
    let (w, h) = if area.is_none() && !stroked && restore.is_none() {
        lock(fsr).process(raw, display, 1.0, filters)?
    } else {
        // The whole picture's look, then the area's on top of it mixed by the
        // area's weight (`area::composite`), then each brush's by its mask
        // (`brush::apply`). In memory, so no look round-trips through a PNG;
        // only the result is written.
        let mut img = image::open(raw)
            .with_context(|| format!("loading {}", raw.display()))?
            .to_rgba8();
        // The Restore brush first, unadjusted into unadjusted, so the look
        // below runs over the combined picture with no seam in the grade. A
        // step or mask that can't be read is skipped, as a brush's is.
        if let Some((from, mask, amount)) = &restore {
            match (image::open(from), image::open(mask)) {
                (Ok(f), Ok(m)) => brush::restore(&mut img, &f.to_rgba8(), &m.to_rgba8(), *amount),
                _ => eprintln!("[yasdig] skipping the restore strokes: their step or mask is gone"),
            }
        }
        let fsr = lock(fsr);
        let mut base = fsr.filter(&img, filters)?;
        // The area's selection, read once off the picture as the whole-image
        // look left it: its own look goes in by it, and with `brushes` set
        // the brushes are limited by it too.
        let mut limit = None;
        if let Some(a) = area {
            let k = a.weights(&base);
            if a.filters != Filters::NONE {
                let local = fsr.filter(&base, &a.filters)?;
                crate::area::composite_by(&mut base, &local, &k);
            }
            if a.brushes {
                limit = Some(k);
            }
        }
        brush::apply(&mut base, brushes, limit.as_deref(), |i, f| fsr.filter(i, f))?;
        drop(fsr);
        base.save(display)
            .with_context(|| format!("saving {}", display.display()))?;
        base.dimensions()
    };
    let png = std::fs::read(display)?;
    Ok((png, w, h))
}

impl Pending {
    /// A step number is reused after branching. Scratch filenames, on the
    /// other hand, are unique for every new raw and every repainted mask.
    /// Keep paths off the wire and avoid retaining another full PNG in JS.
    fn edit_key(&self) -> String {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut key = DefaultHasher::new();
        self.raw.hash(&mut key);
        serde_json::to_vec(&(self.filters, self.area)).expect("serializable look").hash(&mut key);
        for (tool, stroke) in &self.brushes {
            tool.as_str().hash(&mut key);
            stroke.mask.hash(&mut key);
            stroke.amount.to_bits().hash(&mut key);
            stroke.from.hash(&mut key);
        }
        format!("{:016x}", key.finish())
    }

    fn result(&self, id: u64, png: Vec<u8>, timings: Timings) -> GenResult {
        let steps = self.steps();
        GenResult {
            step: self.step,
            history: steps.into_iter().map(|s| s.label).collect(),
            at: self.at,
            png,
            width: self.raw_w,
            height: self.raw_h,
            seed: self.seed,
            timings,
            refine_passes: self.refine_passes,
            hires_passes: self.hires_passes,
            image_id: id,
            edit_key: self.edit_key(),
            edits_protected: self.edits_protected,
            work_id: self.work_id.clone(),
            can_hires: self.hires_fits(),
            model: self.profile.name.clone(),
            can_edit: self.profile.family.takes_references(),
            filters: self.filters,
            start: Filters::starting_at(self.profile.sharpness, self.profile.clarity),
            area: self.area,
            brushes: self.brushes.iter().map(|(t, b)| (*t, b.amount)).collect(),
            restore_from: self.brushes.get(&Tool::Restore).and_then(|b| b.from),
            prompt: self.prompt.clone(),
        }
    }
}

/// No strokes, for every publish of a picture that has none yet.
static NO_BRUSHES: Brushes = Brushes::new();

/// An applied look's history label: the knobs it moved, by name, or a count
/// past three, and whether an area or brush strokes went in with it.
fn adjust_label(filters: &Filters, area: Option<&Area>, stroked: bool) -> String {
    let moved = filters.changed();
    let mut text = if moved.len() > 3 {
        format!("{} changes", moved.len())
    } else {
        moved
            .iter()
            .map(|(name, v)| {
                let mut c = name.chars();
                let first = c.next().map(|f| f.to_uppercase().collect::<String>()).unwrap_or_default();
                format!("{first}{} {v:+.2}", c.as_str())
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    for (on, what) in [(area.is_some(), "area"), (stroked, "brushes")] {
        if on {
            text = if text.is_empty() { what.into() } else { format!("{text} + {what}") };
        }
    }
    format!("Adjust: {text}")
}

/// The smallest crop: below a model's smallest working size a Refine or
/// Hi-res of it would be enlarging a thumbnail.
const MIN_CROP: u32 = 64;

/// A crop request as it will run: width and height snapped *down* to a
/// multiple of 8, so a later Refine or Hi-res latent covers the picture
/// exactly, then checked to lie inside the picture and to change something.
/// Lay `layer` over `base`, by the layer's alpha: an opaque pixel replaces,
/// a transparent one leaves the base's bytes exactly, between blends.
/// `base` keeps its own alpha.
fn overlay_onto(base: &mut image::RgbaImage, layer: &image::RgbaImage) {
    for (b, l) in base.pixels_mut().zip(layer.pixels()) {
        let a = l.0[3] as u32;
        if a == 0 {
            continue;
        }
        for c in 0..3 {
            b.0[c] = ((l.0[c] as u32 * a + b.0[c] as u32 * (255 - a) + 127) / 255) as u8;
        }
    }
}

/// History's name for a text step: `Text: "first words"`, one line, no
/// control characters, at most 40 characters of the text.
fn text_label(text: &str) -> String {
    let line: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let short: String = line.chars().take(40).collect();
    let more = if line.chars().count() > 40 { "…" } else { "" };
    if short.is_empty() { "Text".into() } else { format!("Text: \"{short}{more}\"") }
}

/// The size [`Display::resize`] scales a `w × h` picture to: each side times
/// `factor`, snapped down to 8 like a crop (sd.cpp's sizes), no side under
/// [`MIN_CROP`]. Down only: up is Upscale's.
fn resize_size(w: u32, h: u32, factor: f32) -> Result<(u32, u32)> {
    if !(factor > 0.0 && factor < 1.0) {
        bail!("scaling down takes a factor between 0 and 1 — larger is Upscale");
    }
    let side = |v: u32| ((v as f32 * factor).round() as u32) / 8 * 8;
    let (nw, nh) = (side(w), side(h));
    if nw < MIN_CROP || nh < MIN_CROP {
        bail!("that would make the picture smaller than {MIN_CROP}×{MIN_CROP}");
    }
    if (nw, nh) == (w, h) {
        bail!("the picture is already that size");
    }
    Ok((nw, nh))
}

fn crop_rect((x, y, w, h): (u32, u32, u32, u32), full_w: u32, full_h: u32) -> Result<(u32, u32, u32, u32)> {
    let (w, h) = (w / 8 * 8, h / 8 * 8);
    if w < MIN_CROP || h < MIN_CROP {
        bail!("a crop must be at least {MIN_CROP}×{MIN_CROP} pixels");
    }
    if x.checked_add(w).is_none_or(|r| r > full_w) || y.checked_add(h).is_none_or(|b| b > full_h) {
        bail!("the crop must lie inside the picture ({full_w}×{full_h})");
    }
    if (w, h) == (full_w, full_h) {
        bail!("that crop is the whole picture");
    }
    Ok((x, y, w, h))
}

/// Files a pass created that shouldn't outlive it. Anything still listed when
/// this drops is deleted, so an early `?` cleans up after itself.
///
/// Every pass writes under fresh names and adopts them only once the whole
/// thing has succeeded — until then nothing else references them. So an
/// `sd-cli` that died partway (VRAM, most often) used to leave a half-written
/// PNG behind that no `Pending` pointed at and only `purge_pngs` cleared, at
/// the next restart.
///
/// The genuine intermediates go in here too, not just the failure cases.
/// `lowres`, `upscaled` and `hires` are transient on the success path as well,
/// so letting the guard remove them covers both paths with one rule instead of
/// one `remove_file` for success and nothing at all for failure.
#[derive(Default)]
struct Scratch(Vec<PathBuf>);

impl Scratch {
    /// Register a path the pass is about to write, and hand it straight back.
    fn path(&mut self, p: PathBuf) -> PathBuf {
        self.0.push(p.clone());
        p
    }

    /// Promote a file out of the set — a `Pending` owns it from here on.
    fn keep(&mut self, p: &Path) {
        self.0.retain(|q| q != p);
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// The size an img2img pass should run a source image at, given the longest side
/// it can afford.
///
/// Only ever *shrinks*, and only when the source is over budget. A source
/// already inside it comes back untouched, which is what lets the caller skip
/// the resize entirely and copy the bytes — a re-encode of an image that needed
/// no resizing is a generation of loss for nothing.
///
/// **Only the width is snapped to 64**, and the height follows from it — the
/// same asymmetry `hires` has, where one scale factor drives both axes. Snapping
/// both was the obvious thing and is wrong: 5000×2000 into a 1536 budget snaps
/// to 1536×576 instead of 1536×614, a 6.7% change of aspect that reads as a
/// subtly squashed picture and that nothing downstream would report. The height
/// is left to sd.cpp, which aligns an init image to the latent grid regardless
/// and only warns — which is why `publish` is where the true size comes from
/// (invariant 5).
///
/// Enlarging is deliberately not done here even when the source is small — a
/// budget is a ceiling, not a target, and stretching a 512² thumbnail to 2048²
/// before diffusing it is a decision for the caller to ask for, not one to
/// inherit from a limit.
fn fit_to(src: (u32, u32), max_side: u32) -> (u32, u32) {
    let (w, h) = src;
    let long = w.max(h);
    if long == 0 || max_side == 0 || long <= max_side {
        return (w, h);
    }
    let scale = max_side as f32 / long as f32;
    let fw = snap64(((w as f32) * scale).round() as u32);
    // From the *snapped* width, not from the scale, so the two axes can't
    // disagree about which rounding they followed.
    let fh = ((h as f32) * (fw as f32 / w.max(1) as f32)).round() as u32;
    (fw, fh.max(1))
}

/// Enlarge `src` into `dst` by `factor`, unsharpened, with EASU or with an
/// upscaler model. Returns the milliseconds the model's share took — 0 when
/// EASU did it all.
///
/// A model runs by one of two routes, decided by what the file *is*
/// ([`crate::sr::identify`]): an ESRGAN through sd-cli, which has its own
/// loader and kernels for exactly that network, and anything else through
/// [`crate::sr`] on the FSR device. Everything after the model is the same
/// for both.
///
/// The one place an enlarge is chosen, so it is the helper for every pass
/// that makes pixels bigger. A free function rather than only a method so the
/// `upscale` subcommand can run it without an `Engine`, whose constructor
/// sweeps `work/`. Only `Engine::run` calls it today; hi-res's two EASU
/// steps and `enlarge_clip` are the obvious next callers, and every model
/// here is a deterministic function of the pixels, so a clip may use one
/// (invariant 9).
///
/// **The output is `fsr::out_size(src, factor)` whichever upscaler ran.** An
/// upscaler model enlarges by the fixed scale it was trained at, and the
/// difference is covered afterwards (see [`after_model`]): a model that
/// overshot is reduced with Lanczos, one that fell short is finished by
/// EASU. So the size the page quoted before the click stays true.
///
/// `model` is ignored at a factor of 1: that is "no upscale", and a
/// 4× pass reduced back to 1× is minutes spent on a resample.
pub fn enlarge(
    fsr: &Mutex<Fsr>,
    sd: &SdRunner,
    src: &Path,
    dst: &Path,
    factor: f32,
    model: Option<&Path>,
) -> Result<u128> {
    // The lock is taken per GPU step, never around the whole call: an ESRGAN
    // runs in sd-cli, and holding the device across that would stall every
    // slider on the display lane for the length of it.
    let Some(model) = model.filter(|_| factor > 1.0) else {
        lock(fsr).process(src, dst, factor, &Filters::NONE)?;
        return Ok(0);
    };
    let t = Instant::now();
    let input = image::image_dimensions(src)
        .with_context(|| format!("reading the size of {}", src.display()))?;
    // Beside `dst` so it shares its job id and its folder; a `.png` extension
    // so `purge_pngs` reaches it after a crash. Its own guard, since it never
    // outlives this. Process id and a counter in the name: from the `upscale`
    // subcommand `dst` is the user's own path, and `out.model.png` beside it
    // could be a file of theirs that the guard would then delete.
    let mut scratch = Scratch::default();
    let n = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
    let big = scratch.path(dst.with_extension(format!("{}-{n}.model.png", std::process::id())));
    if crate::sr::is_esrgan(model)? {
        sd.upscale(model, src, &big)?;
    } else {
        let r = {
            let fsr = lock(fsr);
            crate::sr::upscale(fsr.device(), fsr.queue(), model, src, &big)?
        };
        // One line per run: the tile is chosen from the device's buffer limit,
        // so it is worth being able to see what it came out as.
        eprintln!(
            "[yasdig] {} {}× in {} tile(s) of {} px, {} ms",
            r.arch, r.scale, r.tiles, r.tile, r.ms
        );
    }
    let got = image::image_dimensions(&big).with_context(|| {
        format!("the upscaler reported success but wrote no image to {}", big.display())
    })?;
    match after_model(input, got, factor)
        .with_context(|| format!("upscaling with {}", model.display()))?
    {
        AfterModel::Keep => {
            std::fs::rename(&big, dst)
                .with_context(|| format!("moving the upscale to {}", dst.display()))?;
        }
        AfterModel::Reduce(w, h) => reduce(&big, dst, w, h)?,
        AfterModel::Easu(rest) => {
            let ms = t.elapsed().as_millis();
            lock(fsr).process(&big, dst, rest, &Filters::NONE)?;
            return Ok(ms);
        }
    }
    Ok(t.elapsed().as_millis())
}

/// What a model's result still needs to reach `fsr::out_size(input, factor)`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum AfterModel {
    /// The model's scale was the factor asked for.
    Keep,
    /// It overshot — the common case, a 4× model asked for 2× — so resample
    /// down to exactly this size.
    Reduce(u32, u32),
    /// It fell short, a 2× model asked for 3×; EASU covers the rest at this
    /// factor, the same move hi-res makes past its budget.
    Easu(f32),
}

/// Decide [`AfterModel`] from what the model actually returned, never from a
/// scale read off a filename.
///
/// **An image that didn't get bigger is an error**, not a `Keep`. That is what
/// sd-cli hands back when it could not build an ESRGAN at all — it logs, saves
/// the input unchanged and exits 0 — and it is also what a 1× restoration
/// model does by design. Neither is an upscale, and passing either through
/// would be a picture that silently skipped the step it was asked for.
fn after_model(input: (u32, u32), got: (u32, u32), factor: f32) -> Result<AfterModel> {
    if got.0 <= input.0 || got.1 <= input.1 {
        bail!(
            "the model returned {}×{} for a {}×{} image — it enlarged nothing. \
             A 1× restoration model is not an upscaler, and neither is a file sd-cli \
             could not build as an ESRGAN",
            got.0,
            got.1,
            input.0,
            input.1
        );
    }
    let target = crate::fsr::out_size(input, factor);
    Ok(if got == target {
        AfterModel::Keep
    } else if got.0 >= target.0 && got.1 >= target.1 {
        AfterModel::Reduce(target.0, target.1)
    } else {
        // `factor / scale` rather than `target / got`: the latter would size the
        // height off the width's rounding. This keeps EASU computing the same
        // `round(side × factor)` per axis it would have computed from `input`.
        AfterModel::Easu(factor / (got.0 as f32 / input.0 as f32))
    })
}

/// Lanczos3 `src` down to exactly `w`×`h`, on the CPU.
///
/// Not EASU, which is an upsampler — handed a factor below 1 it point-samples
/// and aliases. Lanczos from 4× is supersampling in its own right: the model's
/// own grid noise averages out on the way down. CPU because it runs once per
/// generate, on an image the model took seconds to make; the `image` crate's
/// resize is in its core, so this needs no new feature. Not yet timed at
/// 4096² → 2048².
fn reduce(src: &Path, dst: &Path, w: u32, h: u32) -> Result<()> {
    let img = image::open(src).with_context(|| format!("loading {}", src.display()))?;
    img.resize_exact(w, h, image::imageops::FilterType::Lanczos3)
        .save_with_format(dst, image::ImageFormat::Png)
        .with_context(|| format!("writing {}", dst.display()))
}

/// The size an edit draws a `w`×`h` result at: that shape with its long side
/// at most the model's `base`, each axis snapped to 64. Never bigger — see
/// `Engine::edit`.
fn edit_size(w: u32, h: u32, base: u32) -> (u32, u32) {
    let long = w.max(h);
    let k = long.min(base) as f32 / long as f32;
    (snap64(((w as f32) * k).round() as u32), snap64(((h as f32) * k).round() as u32))
}

/// The Shots panel's rows after the clip's shots `before`, checked and rolled into
/// what is recorded once drawn — before minutes of render, so a row that
/// can't run is refused while nothing has. `has_init`: shot 1 has a
/// first frame, which references can't sit beside.
/// Frame `to` is `from` again: a hard link where the filesystem has them
/// (a held still costs no disk), else a copy.
fn hold_frame(from: &Path, to: &Path) -> Result<()> {
    if std::fs::hard_link(from, to).is_err() {
        std::fs::copy(from, to).with_context(|| format!("writing {}", to.display()))?;
    }
    Ok(())
}

/// A narrated shot's picture, fitted inside `width`×`height` without cropping
/// (Lanczos), centred on black, written as an RGB PNG at `dst` — always
/// re-encoded, never copied: an upload the page redrew is RGBA, and every
/// frame of a clip is RGB like sd-cli's.
fn fit_still(src: &Path, width: u32, height: u32, dst: &Path) -> Result<()> {
    let img = image::open(src).with_context(|| format!("reading {}", src.display()))?;
    let (w, h) = still_size((img.width(), img.height()), (width, height));
    if (img.width(), img.height()) == (width, height) {
        return img.to_rgb8().save(dst).with_context(|| format!("writing {}", dst.display()));
    }
    let fitted = img.resize_exact(w, h, image::imageops::FilterType::Lanczos3).to_rgb8();
    let mut canvas = image::RgbImage::new(width, height);
    image::imageops::overlay(&mut canvas, &fitted, i64::from((width - w) / 2), i64::from((height - h) / 2));
    canvas.save(dst).with_context(|| format!("writing {}", dst.display()))
}

/// The largest size of `src`'s shape that fits inside `frame`.
fn still_size(src: (u32, u32), frame: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (src.0.max(1) as u64, src.1.max(1) as u64);
    let (fw, fh) = (frame.0 as u64, frame.1 as u64);
    if sw * fh >= sh * fw {
        (fw as u32, ((sh * fw + sw / 2) / sw).clamp(1, fh) as u32)
    } else {
        (((sw * fh + sh / 2) / sh).clamp(1, fw) as u32, fh as u32)
    }
}

/// [`plan_shots`] for narrated stills: a shot is one picture, its first
/// frame, and its parts are read over it in turn — each part's words what the
/// voice reads, at most one sound (the voice) and no references. Its length
/// is its speech's, known only once spoken, so `frames` is 0 here. Another
/// picture is another shot on the storyboard.
fn plan_narrated(
    vars: &variables::Variables,
    shots: &[ShotSpec],
    before: &[Segment],
    has_init: bool,
) -> Result<Vec<Segment>> {
    let first = before.len();
    let mut out = Vec::new();
    for (j, shot) in shots.iter().enumerate() {
        let k = first + j;
        let text = shot.text.trim().to_string();
        if text.is_empty() {
            bail!("part {} is empty: write what the voice says, or remove it", k + 1);
        }
        let keyframe = shot.keyframe.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if k == 0 {
            if keyframe.is_some() {
                bail!("part 1's picture is the shot's first frame: pick it as the first frame instead");
            }
            if !has_init {
                bail!("part 1 has no picture: pick the shot's first frame");
            }
        } else if keyframe.is_some() {
            bail!("part {}: a narrated shot is one picture, part 1's — add a shot on the storyboard for another", k + 1);
        }
        if !shot.references.is_empty() {
            bail!("part {}: narrated stills follow no references — pick the shot's picture instead", k + 1);
        }
        if shot.audio.len() > 1 {
            bail!("part {}: one voice reads a part", k + 1);
        }
        if let Some(bad) = shot.audio.iter().find(|r| !workitems::valid_id(r)) {
            bail!("'{bad}' is not an output sound");
        }
        let seed = if shot.seed < 0 { random_seed().wrapping_add(k as i64) } else { shot.seed };
        let conditioned = variables::expand(&text, vars, seed)?;
        out.push(Segment {
            conditioned,
            text,
            seed,
            start: 0,
            frames: 0,
            cut: false,
            references: Vec::new(),
            keyframe: None,
            audio: shot.audio.clone(),
            words: Default::default(),
        });
    }
    Ok(out)
}

fn plan_shots(
    vars: &variables::Variables,
    m: &VideoModel,
    shots: &[ShotSpec],
    every: &str,
    before: &[Segment],
    has_init: bool,
) -> Result<Vec<Segment>> {
    let first = before.len();
    if first + shots.len() > MAX_SHOTS {
        bail!("a shot has at most {MAX_SHOTS} parts; this one has {}", first + shots.len());
    }
    if m.family == crate::config::VideoFamily::Narrated {
        return plan_narrated(vars, shots, before, has_init);
    }
    let mut out = Vec::new();
    for (j, shot) in shots.iter().enumerate() {
        let k = first + j;
        let text = shot.text.trim().to_string();
        if text.is_empty() {
            bail!("part {} is empty: say what happens in it, or remove it", k + 1);
        }
        // Shot 1 starts fresh whatever its row says.
        let cut = k > 0 && shot.cut;
        let keyframe = shot.keyframe.as_deref().map(str::trim).filter(|s| !s.is_empty());
        // A cut included: past shot 1 such a model has no shot to draw at all.
        if k > 0 && !m.family.chains() {
            bail!(
                "a {} model can't go on from a clip's last frame (its -i is not a first frame), so it \
                 makes one clip at a time — remove the shots, or pick a TI2V-5B, A14B or H3 model",
                m.family.label()
            );
        }
        if let Some(stem) = keyframe {
            if k == 0 {
                bail!("part 1 starts from the shot's first frame: pick it as the first frame instead");
            }
            if !cut {
                bail!("part {}: a shot that starts from a picture is a cut — set it to Cut", k + 1);
            }
            if !shot.references.is_empty() {
                bail!(
                    "part {}: a cut starts from a picture or follows references, not both — sd.cpp can't give \
                     MiniMax H3 references and a starting frame at once",
                    k + 1
                );
            }
            if !workitems::valid_id(stem) {
                bail!("'{stem}' is not an output image");
            }
        }
        if !shot.references.is_empty() && !m.family.takes_references() {
            bail!(
                "part {}: references need MiniMax H3; a {} model follows a picture only as a cut's start",
                k + 1,
                m.family.label()
            );
        }
        // A cut with neither a picture nor references starts fresh from its
        // words, as shot 1 does with no first frame.
        if !shot.references.is_empty() && k > 0 && !cut {
            bail!("part {}: references need a cut — H3 can't follow them and go on from the last frame", k + 1);
        }
        if !shot.references.is_empty() && k == 0 && has_init {
            bail!("part 1: references can't sit beside a first frame on H3 — clear the first frame, or the references");
        }
        if shot.references.len() > crate::config::MAX_REFERENCES {
            bail!("part {}: at most {} reference images", k + 1, crate::config::MAX_REFERENCES);
        }
        if let Some(bad) = shot.references.iter().find(|r| !workitems::valid_id(r)) {
            bail!("'{bad}' is not an output image");
        }
        // Sounds go where references go: Ref2VA, never beside a first frame.
        if !shot.audio.is_empty() {
            if !m.family.takes_references() {
                bail!("part {}: sounds need MiniMax H3; a {} model takes none", k + 1, m.family.label());
            }
            if m.audio_vae.is_none() {
                bail!("part {}: H3 hears a sound through its audio VAE — pick one in the model's parts", k + 1);
            }
            if keyframe.is_some() {
                bail!("part {}: a cut starts from a picture or follows sounds, not both — sd.cpp can't give H3 both", k + 1);
            }
            if k > 0 && !cut {
                bail!("part {}: sounds need a cut — H3 can't follow them and go on from the last frame", k + 1);
            }
            if k == 0 && has_init {
                bail!("part 1: sounds can't sit beside a first frame on H3 — clear the first frame, or the sounds");
            }
            if shot.audio.len() > MAX_REF_AUDIO {
                bail!("part {}: H3 follows at most {MAX_REF_AUDIO} sounds", k + 1);
            }
            if let Some(bad) = shot.audio.iter().find(|r| !workitems::valid_id(r)) {
                bail!("'{bad}' is not an output sound");
            }
        }
        if shot.words.lines.iter().any(|l| l.who.trim().is_empty() && !l.words.trim().is_empty()) {
            bail!("part {}: say who speaks each line — \"Mara: Hello\", or \"narrator: …\" for a voice nobody on screen has", k + 1);
        }
        if shot.words.subjects.len() > shot.references.len() || shot.words.voices.len() > shot.audio.len() {
            bail!("part {}: a name for a reference or a sound that isn't there", k + 1);
        }
        let seed = if shot.seed < 0 { random_seed().wrapping_add(k as i64) } else { shot.seed };
        let rolled = variables::expand(&text, vars, seed)?;
        // H3's prompt layout, from the shot's fields: its speakers' IDs by
        // first line across the clip, so a voice keeps its `(S1)` on an
        // Extend. `every` goes inside it.
        let conditioned = if m.family == crate::config::VideoFamily::MinimaxH3 && shot.words.any() {
            let ids = crate::h3prompt::speakers(
                before.iter().map(|s| &s.words.lines).chain(shots.iter().map(|s| &s.words.lines)).flatten(),
            );
            let w = &shot.words;
            let view = crate::h3prompt::Shot { text: &rolled, cast: &w.cast, lines: &w.lines, sound: &w.sound, music: &w.music };
            let from_frame = if k == 0 { has_init } else { !cut || keyframe.is_some() };
            // Sent with the references and sounds they name, in order.
            let mut subjects = w.subjects.clone();
            subjects.resize(shot.references.len(), Default::default());
            let mut voices = w.voices.clone();
            voices.resize(shot.audio.len(), String::new());
            crate::h3prompt::compose(every, &view, &ids, &subjects, &voices, from_frame)
        } else if m.family.adds_looks() && !shot.words.looks.is_empty() {
            let looks: Vec<String> =
                shot.words.looks.iter().filter_map(|c| crate::cast::look_paragraph(&c.name, &c.look)).collect();
            crate::cast::compose(&looks, &shot_prompt(every, &rolled))
        } else {
            shot_prompt(every, &rolled)
        };
        out.push(Segment {
            conditioned,
            text,
            seed,
            start: 0,
            frames: m.family.align_frames(shot.frames.unwrap_or(m.frames)),
            cut,
            references: shot.references.clone(),
            keyframe: keyframe.map(str::to_string),
            audio: shot.audio.clone(),
            words: shot.words.clone(),
        });
    }
    Ok(out)
}

/// A reference image, copied into scratch for sd-cli's `-r` — never handed
/// over in place (invariant 8) — and shrunk to `max_side` when bigger. Each
/// reference costs attention tokens like the image itself, so an unshrunk
/// phone photo would be several images' worth of memory and time; one already
/// small enough is copied byte for byte.
fn stage_reference(src: &Path, dst: &Path, max_side: u32) -> Result<()> {
    let img = image::open(src).with_context(|| format!("reading {}", src.display()))?;
    let (fw, fh) = fit_to((img.width(), img.height()), max_side);
    if (fw, fh) == (img.width(), img.height()) {
        std::fs::copy(src, dst).with_context(|| format!("copying {}", src.display()))?;
    } else {
        img.resize_exact(fw, fh, image::imageops::FilterType::Lanczos3)
            .save(dst)
            .with_context(|| format!("writing {}", dst.display()))?;
    }
    Ok(())
}

/// Round down to a multiple of 64 (never below 64) — SDXL wants clean latent
/// dimensions, and FSR's float scaling would otherwise hand it odd sizes.
fn snap64(v: u32) -> u32 {
    (v / 64).max(1) * 64
}

/// A model name a request actually gave, or `None`.
///
/// An unchosen `<select>` posts the empty string, which means the same thing as
/// leaving the field out — so the two collapse here, once, rather than at each of
/// the four places that read one. Keeping them apart would give "" a meaning of
/// its own that nothing on the page can express.
fn named(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Best-effort removal of every PNG in `dir` (leftovers from a previous run).
fn purge_pngs(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
        let is_png = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("png"))
            .unwrap_or(false);
        if is_png {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Wall-clock milliseconds, for work item ids and their `created_ms`. Only ever
/// compared against other values from here, so a clock that steps backwards
/// misorders the grid and nothing worse.
pub(crate) fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub(crate) fn random_seed() -> i64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let ctr = JOB_COUNTER.load(Ordering::Relaxed);
    ((nanos ^ (ctr.wrapping_mul(2654435761))) & 0x7fff_ffff) as i64
}

#[cfg(test)]
mod tests {
    use super::{
        adjust_label, crop_rect, overlay_onto, resize_size, text_label,
        advance, after_model, edit_size, fit_to, pass_prompt, step_label, AfterModel, Expand, Pending, Retained,
        edits, workitems, Shelf,
        Slot, MAX_HISTORY, plan_shots, ShotSpec,
    };
    use crate::brush::Brushes;
    use crate::config::{Filters, Profile};
    use crate::fsr::out_size;
    use std::path::Path;

    fn video(family: &str) -> crate::config::VideoModel {
        let src = format!(
            "[sd]\nbinary = \"sd-cli\"\n\n[[video]]\nname = \"m\"\nfamily = \"{family}\"\n\
             diffusion_model = \"d.safetensors\"\nvae = \"v.safetensors\"\nt5xxl = \"t.gguf\"\nframes = 33\n"
        );
        let cfg: crate::config::Config = toml::from_str(&src).unwrap();
        cfg.video.into_iter().next().unwrap()
    }

    fn shot(text: &str, seed: i64, frames: Option<u32>) -> ShotSpec {
        ShotSpec { text: text.into(), seed, frames, ..Default::default() }
    }

    /// *Save*: the rows as typed, on the family's grid, with no frames and
    /// nothing rolled; saved again by its id, it stays one clip.
    /// LTX's enlarge: sides to the nearest 32, a shot padded up to 8k+1 (sd.cpp
    /// would round down and drop frames), a distilled refine starting at the
    /// strength on its own grid, and the shots tiling the clip.
    #[test]
    fn an_ltx_enlarge_fits_each_shot_to_ltx() {
        assert_eq!((super::ltx_side(832), super::ltx_side(480), super::ltx_side(720)), (832, 480, 736));
        assert_eq!((super::ltx_frames(33), super::ltx_frames(34), super::ltx_frames(81), super::ltx_frames(1)), (33, 41, 81, 1));
        let tail = "0.909375,0.725,0.421875,0.0";
        assert_eq!(super::ltx_refine_sigmas(Some(tail), 0.5).as_deref(), Some("0.5,0.421875,0"));
        assert_eq!(super::ltx_refine_sigmas(Some(tail), 0.3).as_deref(), Some("0.3,0"));
        assert_eq!(super::ltx_refine_sigmas(None, 0.5), None);
        let seg = |start| crate::videos::Segment { start, ..crate::videos::Segment::default() };
        assert_eq!(super::shot_ranges(&[seg(0), seg(33), seg(64)], 96), vec![0..33, 33..64, 64..96]);
        // An old version, before LTX, reads as FSR's.
        let v: crate::videos::ClipVersion =
            serde_json::from_str(r#"{"n":1,"factor":2,"sharpness":0,"clarity":0,"width":2,"height":2}"#).unwrap();
        assert!(v.ltx.is_none());
    }

    #[test]
    fn a_saved_plan_keeps_the_rows_as_typed_and_its_id() {
        let dir = std::env::temp_dir().join(format!("yasdig-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = "[sd]\nbinary = \"sd-cli\"\n\n[[video]]\nname = \"m\"\nfamily = \"wan22_ti2v_5b\"\n\
                   diffusion_model = \"d.safetensors\"\nvae = \"v.safetensors\"\nt5xxl = \"t.gguf\"\nframes = 33\n";
        let mut cfg: crate::config::Config = toml::from_str(src).unwrap();
        cfg.base_dir = dir.clone();
        let items = workitems::Store::new(&dir.join("work"), &dir.join("user"));
        let videos = super::VideoStore::new(&dir.join("work"), &dir.join("user"));
        let mut req = super::VideoRequest {
            model: "m".into(),
            negative: None,
            source: None,
            width: None,
            height: None,
            fps: None,
            steps: Some(4),
            cfg_scale: None,
            high_noise_steps: None,
            high_noise_cfg_scale: None,
            flow_shift: None,
            flow_shift_own: None,
            sampler: None,
            vae_tiling: None,
            memory: None,
            hires: None,
            language: None,
            narrator: None,
            parts: None,
            loras: None,
            shots: vec![shot("a {animal} walks", -1, Some(30)), shot("it swims", 9, None)],
            every: Some("  ".into()),
            every_seed: None,
            into: None,
        };
        let c = super::plan_clip(&cfg, &items, &videos, &req).unwrap();
        assert!(!c.rendered);
        assert_eq!(c.segments[0].text, "a {animal} walks", "kept as typed, not rolled");
        assert_eq!(c.segments[0].seed, -1, "a random seed stays random until Generate");
        assert_eq!((c.segments[0].frames, c.segments[1].frames), (29, 33), "on Wan's 4k+1 grid");
        assert_eq!(c.video.steps, 4);
        assert_eq!(c.every, None);
        req.into = Some(c.id.clone());
        req.shots.truncate(1);
        let again = super::plan_clip(&cfg, &items, &videos, &req).unwrap();
        assert_eq!(again.id, c.id);
        assert_eq!(videos.list(Shelf::Work).len(), 1);
        assert_eq!(videos.load(&c.id).unwrap().segments.len(), 1);
        req.source = Some("../x".into());
        assert!(super::plan_clip(&cfg, &items, &videos, &req).is_err(), "stems are whitelisted");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// LTX 2.5 leads a part's prompt with the looks it carries, a paragraph
    /// each and the scene's words after; elsewhere, or with none, the prompt
    /// is as it was.
    #[test]
    fn ltx_25_leads_a_part_with_its_cast_looks() {
        let vars = Default::default();
        let with_looks = |mut s: ShotSpec| {
            s.words.looks = vec![
                crate::videos::Subject { name: "Mara".into(), look: "Mara is a woman in a red coat.".into() },
                crate::videos::Subject { name: "Leo".into(), look: "A broad man.".into() },
            ];
            s
        };
        let segs = plan_shots(&vars, &video("ltx_2_5"), &[with_looks(shot("Mara hands Leo an umbrella.", 1, None))], "rain at night", &[], false)
            .unwrap();
        assert_eq!(
            segs[0].conditioned,
            "Mara is a woman in a red coat.\n\nLeo: A broad man.\n\nrain at night. Mara hands Leo an umbrella."
        );
        assert_eq!(segs[0].words.looks.len(), 2, "recorded, so a Redo adds them again");
        for family in ["ltx_2_3", "wan22_ti2v_5b"] {
            let segs = plan_shots(&vars, &video(family), &[with_looks(shot("Mara waits.", 1, None))], "", &[], false).unwrap();
            assert_eq!(segs[0].conditioned, "Mara waits.", "{family} adds no look");
        }
        let segs = plan_shots(&vars, &video("ltx_2_5"), &[shot("Mara waits.", 1, None)], "", &[], false).unwrap();
        assert_eq!(segs[0].conditioned, "Mara waits.", "a part that didn't opt in");
    }

    /// Narrated stills: a shot is one picture, its first frame, and its parts
    /// are read over it in turn — as typed (no scene description), one voice
    /// at most, each as long as its speech.
    #[test]
    fn a_narrated_shot_is_a_picture_and_the_words_read_over_it() {
        let vars = Default::default();
        let m = video("narrated");
        let pic = |text: &str, key: Option<&str>, audio: &[&str]| ShotSpec {
            keyframe: key.map(str::to_string),
            audio: audio.iter().map(|s| s.to_string()).collect(),
            ..shot(text, 3, Some(99))
        };
        let segs = plan_shots(&vars, &m, &[pic("Once.", None, &["v"]), pic("Then.", None, &[])], "ignored", &[], true)
            .unwrap();
        assert_eq!(segs[0].conditioned, "Once.");
        assert_eq!((segs[0].cut, segs[1].cut), (false, false), "part 2 is read over the shot's picture");
        assert_eq!(segs[1].keyframe, None);
        assert_eq!((segs[0].frames, segs[1].frames), (0, 0));
        assert_eq!(segs[1].audio, Vec::<String>::new(), "kept as the row had it; the voice carries over at render");

        let err = |shots: &[ShotSpec], init: bool| plan_shots(&vars, &m, shots, "", &[], init).unwrap_err().to_string();
        assert!(err(&[pic("x", None, &[])], false).contains("part 1 has no picture"));
        assert!(err(&[pic("x", None, &[]), pic("y", Some("b"), &[])], true).contains("one picture"));
        assert!(err(&[pic("x", None, &["a", "b"])], true).contains("one voice"));
        assert!(err(&[pic("x", Some("k"), &[])], true).contains("first frame"));
        assert!(err(&[ShotSpec { references: vec!["r".into()], ..pic("x", None, &[]) }], true).contains("references"));
    }

    /// A still is fitted inside the frame, never cropped, and centred.
    #[test]
    fn a_still_fits_inside_the_frame() {
        assert_eq!(super::still_size((1024, 1024), (1280, 720)), (720, 720));
        assert_eq!(super::still_size((1920, 1080), (1280, 720)), (1280, 720));
        assert_eq!(super::still_size((832, 1216), (1280, 720)), (493, 720));
        assert_eq!(super::still_size((3000, 1000), (1280, 720)), (1280, 427));
    }

    /// Each shot keeps its own seed and length — on the family's grid — and
    /// is conditioned on its own words with *Every shot* in front.
    #[test]
    fn a_shot_renders_its_own_frames_and_seed() {
        let vars = Default::default();
        let m = video("wan22_ti2v_5b");
        let shots = [shot("a crab walks", 7, None), shot("it lifts a claw", 40, Some(50))];
        let segs = plan_shots(&vars, &m, &shots, "a beach", &[], false).unwrap();
        assert_eq!(segs.iter().map(|s| (s.seed, s.frames)).collect::<Vec<_>>(), [(7, 33), (40, 49)]);
        assert_eq!(segs[1].conditioned, "a beach. it lifts a claw");
        assert!(segs.iter().all(|s| !s.cut));
        // A random seed is rolled, and recorded as the number it was.
        let segs = plan_shots(&vars, &m, &[shot("x", -1, None)], "", &[], false).unwrap();
        assert!(segs[0].seed >= 0);
        // An empty row is refused by number, not skipped (the rows would shift).
        let e = plan_shots(&vars, &m, &[shot("x", 1, None), shot(" ", 1, None)], "", &[], false).unwrap_err();
        assert!(e.to_string().contains("part 2 is empty"), "{e}");
    }

    /// A cut with references is H3's alone, never beside a first frame, and
    /// shot 1 is fresh whatever its row says.
    #[test]
    fn a_cut_off_h3_starts_from_a_picture_or_its_words() {
        let vars = Default::default();
        let refs = |mut s: ShotSpec| {
            s.references = vec!["100-7-s0".into()];
            s
        };
        let cut = |mut s: ShotSpec| {
            s.cut = true;
            s
        };
        let wan = video("wan22_ti2v_5b");
        let segs = plan_shots(&vars, &wan, &[cut(shot("x", 1, None))], "", &[crate::videos::Segment::default()], false).unwrap();
        assert!(segs[0].cut && segs[0].keyframe.is_none(), "a cut from its words, as shot 1 without a first frame");
        let e = plan_shots(&vars, &wan, &[refs(cut(shot("x", 1, None)))], "", &[crate::videos::Segment::default()], false).unwrap_err();
        assert!(e.to_string().contains("need MiniMax H3"), "{e}");

        let h3 = video("minimax_h3");
        let segs = plan_shots(&vars, &h3, &[refs(cut(shot("the dwarf returns", 1, None)))], "", &[crate::videos::Segment::default()], false).unwrap();
        assert!(segs[0].cut && segs[0].references.len() == 1);
        assert_eq!(segs[0].frames, 39, "H3 rounds up to 17k+5");
        let e = plan_shots(&vars, &h3, &[refs(shot("x", 1, None))], "", &[crate::videos::Segment::default()], false).unwrap_err();
        assert!(e.to_string().contains("need a cut"), "{e}");
        let e = plan_shots(&vars, &h3, &[refs(shot("x", 1, None))], "", &[], true).unwrap_err();
        assert!(e.to_string().contains("first frame"), "{e}");
        let first = plan_shots(&vars, &h3, &[cut(shot("x", 1, None))], "", &[], false).unwrap();
        assert!(!first[0].cut);
    }

    /// An H3 shot with what is said or heard filled is sent in its guide's
    /// layout, with *Every shot* inside and a speaker's ID kept across an
    /// Extend; one typed as prose, and any Wan shot, as typed.
    #[test]
    fn an_h3_shot_with_its_fields_is_sent_in_the_guides_layout() {
        use crate::videos::{Line, Segment, ShotWords, Subject};
        let vars = Default::default();
        let h3 = video("minimax_h3");
        let line = |who: &str, words: &str| Line { who: who.into(), words: words.into(), ..Default::default() };
        let mut a = shot("Mara opens the door.", 1, None);
        a.words = ShotWords { lines: vec![line("Mara", "Hello")], cast: vec!["Mara".into(), "Leo".into()], ..Default::default() };
        let mut b = shot("Leo answers.", 2, None);
        b.words = ShotWords { lines: vec![line("Leo", "Hi"), line("Mara", "Come in")], ..Default::default() };
        let segs = plan_shots(&vars, &h3, &[a.clone(), b], "rain light", &[], false).unwrap();
        assert_eq!(
            segs[0].conditioned,
            "integrated_multimodal_description: [Shot 1] rain light. Mara opens the door. Mara (S1) says: <d>[English] Hello.</d> \
             Then Mara closes their lips. Leo stays silent throughout, lips closed. Nothing more is said for the rest of the shot.\n\n\
             overall_soundscape: N/A\n\nnon_diegetic_music: N/A"
        );
        assert!(segs[1].conditioned.starts_with("For the target video, at 0.00 seconds"), "a continue starts from a frame");
        assert!(segs[1].conditioned.contains("Leo (S2) says: <d>[English] Hi.</d> Mara (S1) says"), "{}", segs[1].conditioned);
        assert_eq!(segs[0].words, a.words, "recorded, for the row's done mark");
        // An Extend: Leo spoke first in the clip, so he stays S1.
        let before = [Segment { words: ShotWords { lines: vec![line("Leo", "Who?")], ..Default::default() }, ..Default::default() }];
        let mut c = shot("Mara waves.", 3, None);
        c.words.lines = vec![line("Mara", "Bye")];
        let segs = plan_shots(&vars, &h3, &[c], "", &before, false).unwrap();
        assert!(segs[0].conditioned.contains("Mara (S2) says"), "{}", segs[0].conditioned);
        // A cut following a named picture defines its subject.
        let mut d = shot("Leo reads.", 4, None);
        d.cut = true;
        d.references = vec!["100-0-leo".into()];
        d.words.subjects = vec![Subject { name: "Leo".into(), look: String::new() }];
        let segs = plan_shots(&vars, &h3, &[d.clone()], "", &before, false).unwrap();
        assert!(segs[0].conditioned.starts_with("subject_definitions:\n<Subject 1> is Leo in <Picture 1>.\n"), "{}", segs[0].conditioned);
        d.words.subjects.push(Subject::default());
        assert!(plan_shots(&vars, &h3, &[d], "", &before, false).is_err(), "a name for a picture that isn't there");
        let mut e = shot("x", 5, None);
        e.words.lines = vec![line("", "Who said that?")];
        assert!(plan_shots(&vars, &h3, &[e], "", &[], false).unwrap_err().to_string().contains("who speaks"));
        // Prose, and Wan: as typed.
        let segs = plan_shots(&vars, &h3, &[shot("a crab walks", 1, None)], "a beach", &[], false).unwrap();
        assert_eq!(segs[0].conditioned, "a beach. a crab walks");
        let segs = plan_shots(&vars, &video("wan22_ti2v_5b"), &[a], "a beach", &[], false).unwrap();
        assert_eq!(segs[0].conditioned, "a beach. Mara opens the door.");
    }

    /// Sounds go where references go — H3 with its audio VAE, a cut or shot
    /// 1 with no first frame, never beside a picture — and three at most.
    #[test]
    fn a_shot_takes_sounds_where_it_could_take_references() {
        let vars = Default::default();
        let sound = |mut s: ShotSpec, n: usize| {
            s.audio = (0..n).map(|i| format!("100-{i}-sound")).collect();
            s.cut = true;
            s
        };
        let e = plan_shots(&vars, &video("wan22_ti2v_5b"), &[sound(shot("x", 1, None), 1)], "", &[crate::videos::Segment::default()], false).unwrap_err();
        assert!(e.to_string().contains("need MiniMax H3"), "{e}");
        let mut h3 = video("minimax_h3");
        let e = plan_shots(&vars, &h3, &[sound(shot("x", 1, None), 1)], "", &[crate::videos::Segment::default()], false).unwrap_err();
        assert!(e.to_string().contains("audio VAE"), "{e}");
        h3.audio_vae = Some("a.safetensors".into());
        let segs = plan_shots(&vars, &h3, &[sound(shot("x", 1, None), 3)], "", &[crate::videos::Segment::default()], false).unwrap();
        assert_eq!(segs[0].audio.len(), 3);
        let e = plan_shots(&vars, &h3, &[sound(shot("x", 1, None), 4)], "", &[crate::videos::Segment::default()], false).unwrap_err();
        assert!(e.to_string().contains("at most 3"), "{e}");
        let mut on = sound(shot("x", 1, None), 1);
        on.cut = false;
        assert!(plan_shots(&vars, &h3, &[on], "", &[crate::videos::Segment::default()], false).unwrap_err().to_string().contains("need a cut"));
        let mut keyed = sound(shot("x", 1, None), 1);
        keyed.keyframe = Some("100-7-s0".into());
        assert!(plan_shots(&vars, &h3, &[keyed], "", &[crate::videos::Segment::default()], false).unwrap_err().to_string().contains("not both"));
        let e = plan_shots(&vars, &h3, &[sound(shot("x", 1, None), 1)], "", &[], true).unwrap_err();
        assert!(e.to_string().contains("first frame"), "{e}");
    }

    /// A cut may start from a picture on any family that takes a first
    /// frame — how a Wan clip changes scene — but never beside references,
    /// never on shot 1 (that is the clip's first frame) and never on a
    /// continue.
    #[test]
    fn a_cut_can_start_from_a_picture() {
        let vars = Default::default();
        let key = |mut s: ShotSpec, cut: bool| {
            s.keyframe = Some("100-7-s0".into());
            s.cut = cut;
            s
        };
        let wan = video("wan22_ti2v_5b");
        let segs = plan_shots(&vars, &wan, &[key(shot("the hall at night", 1, None), true)], "", &[crate::videos::Segment::default()], false).unwrap();
        assert!(segs[0].cut);
        assert_eq!(segs[0].keyframe.as_deref(), Some("100-7-s0"));
        let e = plan_shots(&vars, &wan, &[key(shot("x", 1, None), false)], "", &[crate::videos::Segment::default()], false).unwrap_err();
        assert!(e.to_string().contains("is a cut"), "{e}");
        let e = plan_shots(&vars, &wan, &[key(shot("x", 1, None), true)], "", &[], false).unwrap_err();
        assert!(e.to_string().contains("part 1"), "{e}");

        let h3 = video("minimax_h3");
        assert!(plan_shots(&vars, &h3, &[key(shot("x", 1, None), true)], "", &[crate::videos::Segment::default()], false).is_ok());
        let mut both = key(shot("x", 1, None), true);
        both.references = vec!["100-8-s0".into()];
        let e = plan_shots(&vars, &h3, &[both], "", &[crate::videos::Segment::default()], false).unwrap_err();
        assert!(e.to_string().contains("not both"), "{e}");

        let mut bad = key(shot("x", 1, None), true);
        bad.keyframe = Some("../x".into());
        assert!(plan_shots(&vars, &wan, &[bad], "", &[crate::videos::Segment::default()], false).is_err());
    }

    /// The sides are drawn left and right first, so a later strip spans their
    /// new edges and draws the corners; past the limit is refused, and the
    /// step's name says what grew.
    #[test]
    fn an_expansion_grows_in_side_order_and_names_itself() {
        use crate::redraw::{Side, MAX_EXTEND};
        let e = Expand { left: 256, top: 0, right: 256, bottom: 128 };
        assert_eq!(e.grown(1024, 1024), (1536, 1152));
        let order: Vec<Side> = e.sides().unwrap().iter().map(|&(s, _)| s).collect();
        assert_eq!(order, [Side::Left, Side::Right, Side::Bottom]);
        assert_eq!(e.describe(), "←256 →256 ↓128");
        assert_eq!(Expand { left: 256, right: 256, ..Default::default() }.describe(), "← → 256 px");
        assert!(Expand::default().is_empty() && Expand::default().sides().unwrap().is_empty());
        assert!(Expand { top: MAX_EXTEND + 1, ..Default::default() }.sides().is_err());
    }

    /// An edit draws the target's shape at the model's size, never bigger —
    /// rescaling changes the shape, not the cost.
    #[test]
    fn an_edit_draws_its_target_shape_at_the_models_size() {
        assert_eq!(edit_size(1024, 1024, 1024), (1024, 1024));
        // 1024² grown 256 each side: 1536×1024 drawn at 1024 long.
        assert_eq!(edit_size(1536, 1024, 1024), (1024, 640));
        // A small image is drawn at its own size, snapped.
        assert_eq!(edit_size(800, 600, 1024), (768, 576));
        // A 2× upscale of 1024² is drawn at 1024², as before rescaling existed.
        assert_eq!(edit_size(2048, 2048, 1024), (1024, 1024));
    }

    /// A retained image whose two files exist, so eviction has something to
    /// delete and the tests something to look for.
    #[test]
    fn an_applied_look_is_labelled_by_what_it_moved() {
        let f = Filters { lightness: 0.2, vibrance: 0.3, ..Filters::NONE };
        assert_eq!(adjust_label(&f, None, false), "Adjust: Lightness +0.20, Vibrance +0.30");
        let many = Filters { lightness: 0.1, contrast: 0.1, shadows: -0.1, hue: 0.1, ..Filters::NONE };
        assert_eq!(adjust_label(&many, None, false), "Adjust: 4 changes");
        let a = crate::area::Area {
            shape: crate::area::Shape::Rect,
            x0: 0.1,
            y0: 0.1,
            x1: 0.5,
            y1: 0.5,
            feather: 0.0,
            invert: false,
            filters: Filters { tint: 0.2, ..Filters::NONE },
            colors: None,
            brushes: false,
        };
        assert_eq!(adjust_label(&Filters::NONE, Some(&a), false), "Adjust: area");
        assert_eq!(adjust_label(&f, Some(&a), false), "Adjust: Lightness +0.20, Vibrance +0.30 + area");
        assert_eq!(adjust_label(&Filters::NONE, None, true), "Adjust: brushes");
        assert_eq!(adjust_label(&f, Some(&a), true), "Adjust: Lightness +0.20, Vibrance +0.30 + area + brushes");
    }

    #[test]
    fn a_crop_snaps_to_eight_and_stays_inside_the_picture() {
        assert_eq!(crop_rect((10, 20, 515, 300), 1024, 1024).unwrap(), (10, 20, 512, 296));
        assert!(crop_rect((0, 0, 70, 63), 1024, 1024).is_err(), "too small once snapped");
        assert!(crop_rect((600, 0, 512, 512), 1024, 1024).is_err(), "past the right edge");
        assert!(crop_rect((u32::MAX, 0, 512, 512), 1024, 1024).is_err(), "no overflow");
        assert!(crop_rect((0, 0, 1024, 1024), 1024, 1024).is_err(), "the whole picture");
        // A side that isn't a multiple of 8 can still be kept whole on the other axis.
        assert_eq!(crop_rect((0, 0, 1000, 700), 1000, 768).unwrap(), (0, 0, 1000, 696));
    }

    #[test]
    fn text_lies_over_the_picture_by_its_alpha() {
        let mut base = image::RgbaImage::from_pixel(3, 1, image::Rgba([10, 20, 30, 255]));
        let mut layer = image::RgbaImage::new(3, 1);
        layer.put_pixel(0, 0, image::Rgba([255, 255, 255, 255]));
        layer.put_pixel(1, 0, image::Rgba([255, 255, 255, 0]));
        layer.put_pixel(2, 0, image::Rgba([210, 220, 230, 128]));
        overlay_onto(&mut base, &layer);
        assert_eq!(base.get_pixel(0, 0).0, [255, 255, 255, 255], "opaque replaces");
        assert_eq!(base.get_pixel(1, 0).0, [10, 20, 30, 255], "transparent keeps the bytes");
        assert_eq!(base.get_pixel(2, 0).0, [110, 120, 130, 255], "half blends");
    }

    #[test]
    fn a_text_step_is_named_by_its_first_words() {
        assert_eq!(text_label("Hello\nworld"), "Text: \"Hello world\"");
        assert_eq!(text_label("   "), "Text");
        let long = text_label(&"a".repeat(60));
        assert!(long.ends_with("…\"") && long.chars().count() == "Text: \"".len() + 40 + 2);
    }

    #[test]
    fn scaling_down_keeps_the_aspect_and_snaps_to_eight() {
        assert_eq!(resize_size(1024, 768, 0.5).unwrap(), (512, 384));
        // 1216 × 0.75 = 912, 832 × 0.75 = 624: both already on the grid.
        assert_eq!(resize_size(1216, 832, 0.75).unwrap(), (912, 624));
        // 1000 × 0.3 = 300 → 296; 700 × 0.3 = 210 → 208.
        assert_eq!(resize_size(1000, 700, 0.3).unwrap(), (296, 208));
        assert!(resize_size(1024, 1024, 1.0).is_err(), "not a scale down");
        assert!(resize_size(1024, 1024, 2.0).is_err(), "up is Upscale's");
        assert!(resize_size(1024, 1024, f32::NAN).is_err());
        assert!(resize_size(256, 256, 0.2).is_err(), "under the smallest picture");
        assert!(resize_size(1000, 1000, 0.9996).is_err(), "rounds back to the same size");
    }

    fn live(dir: &Path, name: &str) -> Pending {
        let raw = dir.join(format!("{name}-raw.png"));
        let display = dir.join(format!("{name}-full.png"));
        std::fs::write(&raw, b"r").unwrap();
        std::fs::write(&display, b"d").unwrap();
        Pending {
            raw,
            raw_w: 1,
            raw_h: 1,
            display,
            profile: Profile::default(),
            filters: Filters::NONE,
            area: None,
            brushes: Brushes::new(),
            prompt: String::new(),
            negative: None,
            typed_prompt: None,
            typed_negative: None,
            seed: 0,
            work_id: None,
            source: None,
            opened_from: None,
            edits_protected: false,
            refine_passes: 0,
            hires_passes: 0,
            step: 0,
            history: Vec::new(),
            at: 0,
        }
    }

    /// `prev` after a pass that wrote `name`: what `refine` does, minus sd-cli.
    fn pass(dir: &Path, prev: &Pending, name: &str) -> Pending {
        let next = Pending { step: prev.step + 1, ..live(dir, name) };
        advance(prev, next, name.into())
    }

    /// Restore strokes name a step of the history they were painted against,
    /// so a new step leaves them behind; the other brushes carry on.
    #[test]
    fn a_new_step_drops_the_restore_strokes_and_keeps_the_rest() {
        use crate::brush::{Stroke, Tool};
        let dir = scratch("restore");
        let mut first = live(&dir, "a");
        for (tool, from) in [(Tool::Restore, Some(0)), (Tool::Dodge, None)] {
            first.brushes.insert(tool, Stroke { mask: dir.join(format!("{}.png", tool.as_str())), amount: 1.0, from });
        }
        let next = Pending { step: first.step + 1, brushes: first.brushes.clone(), ..live(&dir, "b") };
        let next = advance(&first, next, "Refine".into());
        assert!(!next.brushes.contains_key(&Tool::Restore));
        assert!(next.brushes.contains_key(&Tool::Dodge));
        // Standing on the step it would restore from, it restores nothing.
        assert!(first.restore_source(0).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("yasdig-slot-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// One live image per slot: the next one in lets the last one go, files
    /// and all — and only in its own slot, so a batch image landing leaves the
    /// output open in the viewer alone.
    #[test]
    fn storing_into_a_slot_lets_go_of_what_was_there() {
        let dir = scratch("evict");
        let mut r = Retained::default();
        let a = live(&dir, "a");
        let out = live(&dir, "out");
        r.store(1, Slot::Image, a.clone(), false);
        r.store(2, Slot::Output, out.clone(), false);
        r.store(3, Slot::Image, live(&dir, "b"), false);
        assert!(r.get(1, "t").is_err());
        assert!(!a.raw.exists() && !a.display.exists());
        assert!(r.get(2, "t").is_ok() && out.raw.exists());
        assert!(r.get(3, "t").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Store over `dir` holding work item `w1`'s picture, and a live entry
    /// of it with two steps, a look and a brush: an edited work item.
    fn edited_item(dir: &Path) -> (workitems::Store, Pending) {
        use crate::brush::{Stroke, Tool};
        let items = workitems::Store::new(&dir.join("work"), &dir.join("user"));
        std::fs::write(items.image_path(Shelf::Work, "w1"), b"png").unwrap();
        let first = Pending { work_id: Some("w1".into()), ..live(dir, "a") };
        // A pass carries the work item on (`..p` in every escalation).
        let mut p = Pending { work_id: first.work_id.clone(), ..pass(dir, &first, "b") };
        p.filters.saturation = 0.3;
        let mask = dir.join("blur.png");
        std::fs::write(&mask, b"m").unwrap();
        p.brushes.insert(Tool::Blur, Stroke { mask, amount: 0.5, from: None });
        (items, p)
    }

    /// Every write-back of an edited work item is a save to its `.edits/`,
    /// which outlives the entry; a plain one, and an Outputs one, save nothing.
    #[test]
    fn an_edited_work_item_is_kept_beside_it() {
        let dir = scratch("keep-edits");
        let (items, p) = edited_item(&dir);
        let folder = items.edits_dir(Shelf::Work, "w1");
        let mut r = Retained::with_store(items);
        r.store(1, Slot::Image, Pending { work_id: Some("w1".into()), ..live(&dir, "plain") }, false);
        assert!(!folder.exists(), "nothing edited, nothing kept");
        r.store(2, Slot::Output, Pending { opened_from: Some("o".into()), ..p.clone() }, false);
        assert!(!folder.exists(), "an Outputs entry has Save changes instead");
        r.store(1, Slot::Image, p.clone(), false);
        // Another item takes the slot: the entry's scratch files go, its
        // edits stay.
        r.store(3, Slot::Image, live(&dir, "c"), false);
        assert!(!p.raw.exists());
        let rec = edits::load(&folder).unwrap().unwrap();
        assert_eq!(rec.steps.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), ["Generated", "b"]);
        assert_eq!((rec.at, rec.filters.saturation, rec.brushes.len()), (1, 0.3, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_recovery_open_and_subsequent_edits_preserve_unreadable_history() {
        let dir = scratch("recover");
        let (items, p) = edited_item(&dir);
        let folder = items.edits_dir(Shelf::Work, "w1");
        let mut r = Retained::with_store(items);
        r.store(1, Slot::Image, p, false);
        let mut record = edits::load(&folder).unwrap().unwrap();
        record.version += 1;
        let newer = serde_json::to_vec(&record).unwrap();
        std::fs::write(folder.join("edits.json"), &newer).unwrap();
        let mut original = Pending {
            work_id: Some("w1".into()),
            edits_protected: edits::load(&folder).is_err(),
            ..live(&dir, "original")
        };
        let json = crate::result_json(&original.result(2, vec![], Default::default()));
        let reply: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(reply["edits_protected"], true);
        assert_eq!(reply["edit_key"], original.edit_key());
        r.store(2, Slot::Image, original.clone(), false);
        original.filters.saturation = 0.8;
        assert!(r.update(2, original));
        assert_eq!(std::fs::read(folder.join("edits.json")).unwrap(), newer);
        for step in record.steps {
            assert!(folder.join(step.file).is_file());
        }
        assert_eq!(std::fs::read(folder.join(&record.brushes[0].file)).unwrap(), b"m");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_identifies_the_step_and_repainted_masks_even_at_the_same_depth_and_amount() {
        let dir = scratch("save-key");
        let (_, mut p) = edited_item(&dir);
        let key = p.edit_key();
        let mut branch = p.clone();
        branch.raw = dir.join("other-branch.png");
        assert_ne!(key, branch.edit_key());
        p.brushes.get_mut(&crate::brush::Tool::Blur).unwrap().mask = dir.join("repaint.png");
        let repainted = p.edit_key();
        assert_ne!(key, repainted);
        let mut r = Retained::default();
        r.store(1, Slot::Output, p.clone(), false);
        assert!(r.for_save(1, Some(&key)).is_err_and(|e| e.is::<super::Superseded>()));
        assert!(r.for_save(1, Some(&repainted)).is_ok());
        p.filters.saturation = 0.9;
        assert!(r.update(1, p));
        assert!(r.for_save(1, Some(&repainted)).is_err());
        assert!(r.for_save(1, None).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pass that finishes on an image the user has since switched away from
    /// updates that image, and leaves the one on screen in the slot.
    #[test]
    fn a_late_pass_never_takes_the_slot_back() {
        let dir = scratch("late-pass");
        let (items, p) = edited_item(&dir);
        let folder = items.edits_dir(Shelf::Work, "w1");
        let mut r = Retained::with_store(items);
        r.store(1, Slot::Image, p.clone(), true);
        r.store(2, Slot::Image, live(&dir, "other"), false);
        let after = Pending { work_id: p.work_id.clone(), ..pass(&dir, &p, "refined") };
        r.put_back(1, after);
        assert!(r.get(2, "t").is_ok(), "the picture on screen keeps its slot");
        assert_eq!(r.slot_of(2), Slot::Image);
        assert_eq!(edits::load(&folder).unwrap().unwrap().steps.len(), 3, "the late step is kept");
        r.unpin(1);
        assert!(r.get(1, "t").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A run's image, or one a queued Refine is waiting for, loses its slot to
    /// a reopened work item but keeps its files until the job lets go.
    #[test]
    fn a_pinned_image_outlives_its_slot_until_unpinned() {
        let dir = scratch("pin");
        let mut r = Retained::default();
        let a = live(&dir, "a");
        r.store(1, Slot::Image, a.clone(), false);
        assert!(r.pin(1).is_some());
        r.store(2, Slot::Image, live(&dir, "b"), false);
        assert!(r.get(1, "t").is_ok() && a.raw.exists());
        r.unpin(1);
        assert!(r.get(1, "t").is_err() && !a.raw.exists());
        assert!(r.pin(1).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `goto` and `view_step` read a step through one door: index 0 of a fresh
    /// image is the image itself, every step of a history is its own raw, and
    /// past the end is nothing.
    #[test]
    fn a_step_is_read_from_one_place() {
        let dir = scratch("step");
        let g = live(&dir, "g");
        assert_eq!(g.step(0).map(|s| s.raw), Some(g.raw.clone()));
        assert!(g.step(1).is_none());
        let a = pass(&dir, &g, "a");
        let b = pass(&dir, &a, "b");
        let raws: Vec<_> = (0..3).map(|i| b.step(i).unwrap().raw).collect();
        assert_eq!(raws, [g.raw.clone(), a.raw.clone(), b.raw.clone()]);
        assert!(b.step(3).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pass's prompt is its own when typed, rolled off the seed it was given,
    /// and the image's own otherwise — blank and whitespace included.
    #[test]
    fn a_pass_prompt_falls_back_to_the_images_own() {
        let mut vars = crate::variables::Variables::new();
        vars.insert("color".into(), vec!["red".into(), "blue".into(), "green".into()]);
        let image = "a crab in a red hat";
        assert_eq!(pass_prompt(None, image, &vars, 1).unwrap(), image);
        assert_eq!(pass_prompt(Some("   "), image, &vars, 1).unwrap(), image);
        assert_eq!(pass_prompt(Some(" sharper fabric "), image, &vars, 1).unwrap(), "sharper fabric");
        let rolled = pass_prompt(Some("a {color} scarf"), image, &vars, 5).unwrap();
        assert!(!rolled.contains('{'), "{rolled}");
        assert_eq!(rolled, pass_prompt(Some("a {color} scarf"), image, &vars, 5).unwrap(), "the seed decides");
        assert!(pass_prompt(Some("{nope}"), image, &vars, 1).is_err(), "an unknown name is an error, as everywhere");
    }

    #[test]
    fn a_step_label_says_what_the_pass_was_asked() {
        assert_eq!(step_label("Refine", None), "Refine");
        assert_eq!(step_label("Refine", Some("  ")), "Refine");
        assert_eq!(step_label("Area", Some("an open hand")), "Area: an open hand");
        let long = "x".repeat(60);
        assert_eq!(step_label("Hi-res 2×", Some(&long)), format!("Hi-res 2×: {}…", "x".repeat(40)));
    }

    /// Every pass is a step: the image it replaced stays, and stepping back
    /// then taking a new pass drops the branch that was stepped back from.
    #[test]
    fn a_new_pass_after_stepping_back_drops_the_old_branch() {
        let dir = scratch("history");
        let g = live(&dir, "g");
        let fingers = pass(&dir, &g, "fingers");
        let hat = pass(&dir, &fingers, "hat");
        assert_eq!(hat.history.len(), 3);
        assert_eq!(hat.at, 2);
        assert!(g.raw.exists() && fingers.raw.exists() && hat.raw.exists());
        assert!(!g.display.exists() && !fingers.display.exists(), "displays are remade, not kept");

        // Back to the fingers (what `goto` writes), then a better hat.
        let back = Pending { at: 1, ..fingers.clone() };
        let back = Pending { history: hat.history.clone(), ..back };
        let hat2 = pass(&dir, &back, "hat2");
        let labels: Vec<&str> = hat2.history.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Generated", "fingers", "hat2"]);
        assert!(!hat.raw.exists(), "the bad hat's step is gone");
        assert!(fingers.raw.exists() && g.raw.exists());

        hat2.remove_files();
        assert!(!g.raw.exists() && !fingers.raw.exists() && !hat2.raw.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_keeps_the_original_and_drops_the_oldest_after_it() {
        let dir = scratch("cap");
        let g = live(&dir, "g");
        let mut p = g.clone();
        let mut made = Vec::new();
        for i in 0..MAX_HISTORY + 3 {
            p = pass(&dir, &p, &format!("s{i}"));
            made.push(p.raw.clone());
        }
        assert_eq!(p.history.len(), MAX_HISTORY);
        assert_eq!(p.history[0].label, "Generated");
        assert!(g.raw.exists(), "the original stays");
        // Fifteen passes and the original is sixteen: the four oldest after
        // the original go.
        assert!(!made[0].exists() && !made[3].exists() && made[4].exists());
        assert_eq!(p.at, MAX_HISTORY - 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A step back writes only over the image it read; a pass that landed
    /// meanwhile wins.
    #[test]
    fn a_step_never_writes_over_a_newer_pass() {
        let dir = scratch("replace");
        let mut r = Retained::default();
        let a = live(&dir, "a");
        r.store(1, Slot::Image, a.clone(), false);
        let b = pass(&dir, &a, "b");
        let stepped = Pending { at: 0, ..b.clone() };
        r.store(1, Slot::Image, b.clone(), false);
        assert!(r.replace(1, &b.raw, stepped.clone()));
        assert!(!r.replace(1, &a.raw, stepped), "read a, but b is live");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A slider drag that read the image before a refine replaced it must not
    /// write the old paths back over the new ones.
    #[test]
    fn an_adjust_never_writes_over_a_newer_pass() {
        let dir = scratch("update");
        let mut r = Retained::default();
        let before = live(&dir, "a");
        r.store(1, Slot::Image, before.clone(), false);
        r.store(1, Slot::Image, live(&dir, "a2"), false);
        assert!(!r.update(1, before));
        assert!(!r.update(9, live(&dir, "c")));
        let now = r.get(1, "t").unwrap();
        assert!(r.update(1, now));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Whichever upscaler runs, the image comes out the size EASU would have
    /// made — which is the size the page quoted before the click, and what
    /// `preflight` budgets for. Walked over every factor the box allows and
    /// both model scales sd.cpp can build, at sizes nowhere near round.
    #[test]
    fn an_esrgan_enlarge_lands_on_the_easu_size() {
        for input in [(1024u32, 1024u32), (768, 1344), (832, 1216), (1000, 1373), (97, 61)] {
            for s in [2u32, 4] {
                let got = (input.0 * s, input.1 * s);
                for tenths in 11..=40 {
                    let f = tenths as f32 / 10.0;
                    let want = out_size(input, f);
                    let landed = match after_model(input, got, f).unwrap() {
                        AfterModel::Keep => got,
                        AfterModel::Reduce(w, h) => (w, h),
                        AfterModel::Easu(rest) => out_size(got, rest),
                    };
                    assert_eq!(landed, want, "{input:?} at {f} through a {s}x model");
                }
            }
        }
        // And the common cases take the expected road.
        let i = (1024, 1024);
        assert_eq!(after_model(i, (4096, 4096), 4.0).unwrap(), AfterModel::Keep);
        assert_eq!(after_model(i, (4096, 4096), 2.0).unwrap(), AfterModel::Reduce(2048, 2048));
        assert!(matches!(after_model(i, (2048, 2048), 3.0).unwrap(), AfterModel::Easu(_)));
    }

    /// sd-cli saves the input unchanged and exits 0 when it can't build the
    /// model, so the size is the only thing that says the step didn't happen.
    /// A 1× restoration model looks identical, and is refused for the same
    /// reason: it is not an upscaler.
    #[test]
    fn an_upscale_that_enlarged_nothing_is_an_error() {
        assert!(after_model((1024, 1024), (1024, 1024), 2.0).is_err());
        assert!(after_model((1024, 768), (2048, 768), 2.0).is_err());
    }

    /// *Start from*'s one piece of arithmetic, and the only part of
    /// that pass decidable without a GPU or a checkpoint.
    ///
    /// It matters because the failure is quiet in both directions: fit a source
    /// too large and a phone photo takes the card out of memory minutes in, fit
    /// one that was already fine and every import is silently re-encoded and
    /// re-sampled for nothing.
    #[test]
    fn a_source_image_is_only_shrunk_and_only_when_it_has_to_be() {
        // Inside the budget: returned unchanged, which is what lets the caller
        // copy the bytes instead of resampling them. Includes sizes that are
        // nowhere near a multiple of 64 — being over the budget is the only
        // reason to touch an image, not being untidy.
        for src in [(768, 768), (2048, 1024), (1000, 1373), (2048, 2048), (1, 1)] {
            assert_eq!(fit_to(src, 2048), src, "{src:?} is already affordable");
        }

        // Over it: the long side lands on the budget, snapped down to a clean
        // latent width, and the short side follows the aspect.
        let (w, h) = fit_to((4032, 3024), 2048);
        assert_eq!((w, h), (2048, 1536));
        assert_eq!(w % 64, 0);
        assert!(w.max(h) <= 2048);

        // Portrait: the *long* side is the one that meets the budget, not the
        // width. Getting this backwards fits a tall image to 2048 wide and
        // diffuses 2730 px of height on a budget that said 2048.
        let (w, h) = fit_to((3024, 4032), 2048);
        assert!(w.max(h) <= 2048, "{w}x{h}");
        assert_eq!(h, 2048);

        // Aspect survives to within the snap, which is up to 64 px on the short
        // side of an extreme ratio and much less than that on anything real.
        for (sw, sh) in [(6000u32, 4000u32), (5000, 2000), (3000, 5200), (4096, 4096)] {
            let (w, h) = fit_to((sw, sh), 1536);
            assert!(w.max(h) <= 1536, "{sw}x{sh} -> {w}x{h}");
            assert_eq!(w % 64, 0, "{sw}x{sh} -> {w}x{h}");
            // Tight, because only one axis is snapped. This is the assertion
            // that fails if anyone ever "tidies up" the height as well.
            let want = (sw as f32) / (sh as f32);
            let got = (w as f32) / (h as f32);
            assert!(
                (want - got).abs() / want < 0.002,
                "{sw}x{sh} -> {w}x{h}: aspect moved from {want} to {got}"
            );
        }

        // Never enlarges. A budget is a ceiling, and a 512² thumbnail stretched
        // to 2048² before diffusing is a decision, not something to inherit
        // from a limit.
        assert_eq!(fit_to((512, 512), 3072), (512, 512));

        // Degenerate inputs come back untouched rather than panicking or
        // dividing by zero — `max_side` of 0 is what an empty box would send.
        assert_eq!(fit_to((0, 0), 2048), (0, 0));
        assert_eq!(fit_to((4032, 3024), 0), (4032, 3024));
    }
}

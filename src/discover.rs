//! Identifying model files by what is *inside* them.
//!
//! This started on the video side, where a model is three to five files with
//! distinct roles and the roles are not in the filenames — the file that
//! arrived here called `minimax_h3Comfy.safetensors` is a Qwen3-VL-32B text
//! encoder, which filename matching would have slotted in as a transformer and
//! then failed on minutes into a run.
//!
//! The image side needed it next, for the same reason arriving from the other
//! direction: its scan used to take any `.safetensors` in the models dir as an
//! SDXL checkpoint, so an LTX-2 video transformer dropped there was offered in
//! the Image tab's select. Every image family after SDXL is also a set of files
//! rather than one — a Z-Image is a DiT, a Qwen3 text encoder and Flux's VAE —
//! which is the shape this module already assembles.
//!
//! So nothing here reads a filename to decide *what* a file is. Both formats
//! carry a tensor index in a header at the front — safetensors a JSON blob
//! behind a `u64` length, GGUF a typed key/value block — and the tensor names
//! in it identify the architecture outright. Reading it costs one seek and a
//! few hundred KB against files of 8-20 GB: measured, a `doctor` run that
//! identifies 37 GB across three files takes 7 ms in total, so the scan is
//! redone on every listing rather than cached — a download that finished a
//! minute ago should appear without a restart.
//!
//! The discriminators are sd.cpp's own, from `ModelLoader::get_sd_version`
//! (`src/model_loader.cpp:438-710`), because the only classification that
//! matters is the one the binary we shell out to will agree with. Where this
//! module uses a different tensor to reach the same answer, the comment says
//! which and why.
//!
//! Two things genuinely cannot be read from a header, and both are handled by
//! saying so rather than by guessing:
//!
//! - **Which half of a mixture-of-experts pair a file is.** The high- and
//!   low-noise experts of an A14B are the same architecture with the same
//!   tensor names and the same shapes; they differ only in their weights. That
//!   one falls back to the filename, which is the only place the information
//!   exists — and when the filename doesn't say either, the file becomes a
//!   dense single-expert model rather than a guess about which half it is.
//! - **A file in a format we can't parse.** It is reported as unrecognized,
//!   with its path, rather than assumed to be anything.

use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::config::{Components, ImageFamily, VideoFamily, VideoModel};

/// One tensor's name, shape and stored type.
///
/// `shape` is kept in the file's own order and only ever read through
/// [`Tensors::square_dim`] — which is order-agnostic on purpose, see there — or
/// through [`Tensors::inner_dim`], which needs [`Tensors::layout`] to know which
/// end to take.
///
/// `dtype` is spelled the way **ggml** spells it (`f16`, `bf16`, `q4_K`,
/// `f8_e4m3`), not the way safetensors does (`F16`, `BF16`), because that is the
/// spelling `--type` accepts and the one `crate::convert` compares against.
/// Classification ignores it; the convert tab is what it exists for.
#[derive(Debug, Clone)]
pub struct TensorInfo {
    pub name: String,
    pub shape: Vec<u64>,
    pub dtype: String,
}

/// Which end of `shape` is the fastest-varying dimension.
///
/// safetensors writes a shape in PyTorch order, so a `Linear` weight is
/// `[out, in]` and ggml's `ne[0]` — the contiguous axis a quantization block is
/// laid along — is the **last** entry. GGUF already stores `ne` and so is the
/// **first**. Nothing in classification cares, because `square_dim` only reads
/// square tensors; `crate::convert` does, because whether a tensor can be
/// quantized at all depends on `ne[0] % block_size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// safetensors: `[out, in]`, so `ne[0]` is last.
    PyTorch,
    /// GGUF: already `ne`, so `ne[0]` is first.
    Ggml,
}

/// A file's tensor index, with the lookups classification needs.
#[derive(Debug, Clone)]
pub struct Tensors {
    pub tensors: Vec<TensorInfo>,
    pub layout: Layout,
    /// A GGUF file's `general.architecture`, and `None` for every other
    /// container. Read because the tensor names alone can't tell a text-only
    /// Qwen3-VL GGUF from a Qwen3 one: llama.cpp writes both as `token_embd` and
    /// `blk.N.attn_q_norm` at the same 2560 width, and only this string — `qwen3vl`
    /// against `qwen3` — says which one sd.cpp's Krea 2 or Z-Image would get.
    pub arch: Option<String>,
    /// A safetensors file's `__metadata__.model_version`, which Lightricks
    /// write into every LTX-2 part ("2.3.0", "2.5.0"). The one witness for
    /// which LTX release a VAE, audio VAE or encoder belongs to: 2.3's and
    /// 2.5's have the same tensors at the same shapes. `None` elsewhere, and
    /// for a repackaged file that dropped it.
    pub version: Option<String>,
}

impl Tensors {
    /// Is there a tensor whose name contains this?
    ///
    /// A substring test rather than an exact match because the same checkpoint
    /// ships with and without a `model.diffusion_model.` prefix depending on who
    /// repackaged it, and sd.cpp matches these the same way (`.find(...) !=
    /// npos`) for the same reason.
    pub fn has(&self, needle: &str) -> bool {
        self.tensors.iter().any(|t| t.name.contains(needle))
    }

    /// The dimension of the first tensor matching `needle`, **provided it is
    /// square**.
    ///
    /// Squareness is the point, not a coincidence. safetensors stores a shape in
    /// PyTorch order and GGUF stores it reversed, so any rectangular tensor
    /// means picking the right end of the array per format and being wrong in
    /// one of them. A model's width shows up in plenty of square weights — an
    /// attention projection is `[dim, dim]` — so reading it from one of those
    /// makes the answer independent of the layout question entirely.
    pub fn square_dim(&self, needle: &str) -> Option<u64> {
        self.tensors
            .iter()
            .filter(|t| t.name.contains(needle))
            .find_map(|t| match t.shape.as_slice() {
                // A Conv3d weight is [out, in, kT, kH, kW]; the trailing kernel
                // dims are 1 for the 1x1x1 convolutions this is used on, so the
                // leading pair is what has to match.
                [a, b, rest @ ..] if a == b && rest.iter().all(|&d| d == 1) => Some(*a),
                _ => None,
            })
    }
}

impl Tensors {
    /// The length of the first **one-dimensional** tensor matching `needle`.
    ///
    /// A vector has one axis, so which end of `shape` it is written at cannot
    /// matter — unlike [`Tensors::square_dim`], this is proof against the layout
    /// flip *and* against GGUF's four-dimension cap, which is a second way a
    /// shape fails to round-trip. sd.cpp collapses a 5-D Conv3d weight on
    /// export: `[16, 16, 1, 1, 1]` comes back as `[1, 1, 1, 256]`, element count
    /// preserved and structure gone. Reading a width off the matching `.bias`
    /// instead sidesteps both problems, and biases are never quantized
    /// (`model_loader.cpp:1517`), so they survive a conversion untouched.
    pub fn vector_len(&self, needle: &str) -> Option<u64> {
        self.tensors
            .iter()
            .filter(|t| t.name.contains(needle))
            .find_map(|t| match t.shape.as_slice() {
                [n] => Some(*n),
                _ => None,
            })
    }
}

impl TensorInfo {
    /// ggml's `ne[0]`: the contiguous axis, which is the one a quantization
    /// block is laid along. Which end of `shape` that is depends on the file
    /// format — see [`Layout`].
    pub fn inner_dim(&self, layout: Layout) -> u64 {
        match layout {
            Layout::PyTorch => self.shape.last().copied().unwrap_or(0),
            Layout::Ggml => self.shape.first().copied().unwrap_or(0),
        }
    }

    /// How many weights the tensor holds.
    pub fn elements(&self) -> u64 {
        self.shape.iter().product()
    }
}

/// What a file turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    /// A diffusion transformer, with the family it maps onto when there is one.
    Dit(DitKind),
    /// A Wan VAE. The two are not interchangeable and the wrong one produces
    /// garbage rather than an error, so which one is recorded.
    Vae(VaeKind),
    /// The umt5-xxl text encoder every Wan family shares.
    Umt5,
    /// T5 v1.1 XXL, Flux.1's long text encoder (`--t5xxl`). The same block
    /// layout as umt5 and a different vocabulary — 32128 tokens against
    /// 256384 — which is the only thing that tells the two apart, and the
    /// wrong one is a silent garbage prompt rather than an error.
    T5xxl,
    /// CLIP-L's text tower (`--clip_l`), 768 wide: Flux.1's short encoder.
    ClipL,
    /// A CLIP-Vision tower, wanted by Wan 2.1 I2V and FLF2V.
    ClipVision,
    /// An audio VAE (`--audio-vae`): MiniMax H3's BigVGAN-style decoder, or
    /// LTX-2's audio VAE with its vocoder. Without one H3 still runs and its
    /// clip is silent.
    AudioVae(AudioVaeKind),
    /// LTX-2.3's text projection (`--embeddings-connectors`): what turns its
    /// Gemma 3's 49 layers of hidden states into the video and audio streams'
    /// conditioning. LTX-2.5 carries the same tensors inside its encoder.
    EmbeddingsConnectors,
    /// LTX-2's ×2 latent spatial upsampler (`--hires-upscaler`), which sits
    /// between a small first pass and a short refine at twice the size. The
    /// 2.3 and 2.5 files are the same shape and carry no version.
    LatentUpscaler,
    /// A Hugging Face `tokenizer.json` handed to sd-cli as `--tokenizer` — not a
    /// model at all, and the one part read as JSON rather than tensors. See
    /// [`read_tokenizer`].
    Tokenizer(TokenizerKind),
    /// A LoRA, and the base it was trained against — read off the names of the
    /// weights it patches, the same way a checkpoint's family is. See
    /// [`lora_base`].
    Lora(LoraBase),
    /// An image diffusion model — what the Image tab's select lists.
    ///
    /// `bundled` is whether its VAE and text encoder travel in the same file,
    /// which is the difference between sd.cpp's `-m` and `--diffusion-model`
    /// plus a flag per component. Every SDXL checkpoint on a download site is
    /// bundled; a Z-Image or Flux DiT almost never is.
    Image { family: ImageFamily, bundled: bool },
    /// A VAE in the Stable Diffusion (LDM) layout — `decoder.conv_in`,
    /// `decoder.mid` — told apart by latent width.
    ImageVae(ImageVaeKind),
    /// A causal language model used as a text encoder (`--llm`) — which one,
    /// and how wide, being what decides the family it can condition.
    Llm(LlmKind),
    /// An architecture sd.cpp knows and this build does not run yet, named.
    ///
    /// Distinct from [`Role::Unknown`] because the two call for different
    /// sentences: "nothing matched" is a bad download or a new architecture,
    /// while "this is an LTX-2 video transformer" is a perfectly good file in
    /// the wrong place, or one waiting for its family to be added.
    Unsupported(String),
    /// Parsed, but nothing matched. Carries a short reason for `doctor`.
    Unknown(String),
}

/// What a LoRA patches.
///
/// Needed because sd.cpp takes a LoRA for the wrong model without complaint: it
/// matches tensor names, logs the ones it couldn't place, and renders. An SDXL
/// LoRA on a Z-Image run changes nothing; an SD 1 one on an SDXL run patches the
/// one text encoder the two share and nothing else. Either way the picture comes
/// back looking like the LoRA was there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoraBase {
    /// An image family — runnable here or not; [`LoraBase::fits`] compares it
    /// with the model it would be applied to.
    Image(ImageFamily),
    /// An architecture with no [`ImageFamily`] variant, named: a Flux.2 dev
    /// LoRA.
    Other(&'static str),
    /// A Wan LoRA — video — with the transformer width its attention
    /// projections were read at, when one could be: 3072 the TI2V-5B, 5120 the
    /// 14B models (Wan 2.1 and 2.2 alike), 1536 the 1.3B. See
    /// [`LoraBase::fits_video`].
    Wan(Option<u64>),
    /// A MiniMax H3 LoRA (its `token_refiner`), video too.
    MinimaxH3,
    /// An LTX-2 LoRA, 2.3 or 2.5 alike.
    Ltx,
    /// No marker matched. Offered anyway: refusing a file that works because
    /// this couldn't read it is worse than the mismatch the check exists for.
    Unknown,
}

impl LoraBase {
    /// Whether a LoRA for this base belongs on a `family` model.
    ///
    /// Flux.1 dev and schnell are one architecture distilled two ways, so a Flux
    /// LoRA — which [`flux_lora`] can only ever call `Flux` — fits both. A
    /// FLUX.3 LoRA is always called `Flux3Klein` and fits the base too.
    pub fn fits(self, family: ImageFamily) -> bool {
        match self {
            LoraBase::Image(ImageFamily::Flux) => matches!(family, ImageFamily::Flux | ImageFamily::FluxSchnell),
            // Likewise FLUX.3 Klein and its base: one architecture, and the
            // names can't say which a LoRA was trained on.
            LoraBase::Image(ImageFamily::Flux3Klein) => {
                matches!(family, ImageFamily::Flux3Klein | ImageFamily::Flux3KleinBase)
            }
            LoraBase::Image(f) => f == family,
            LoraBase::Other(_) | LoraBase::Wan(_) | LoraBase::MinimaxH3 | LoraBase::Ltx => false,
            LoraBase::Unknown => true,
        }
    }

    /// Whether a LoRA for this base belongs on a `family` video model. By
    /// width, since a family is a training recipe and the width is what the
    /// weights must match: one 5120-wide LoRA fits every 14B family. VACE and
    /// the dense family come at 1.3B and 14B, so both widths fit them.
    pub fn fits_video(self, family: crate::config::VideoFamily) -> bool {
        use crate::config::VideoFamily as V;
        match self {
            LoraBase::MinimaxH3 => family == V::MinimaxH3,
            LoraBase::Ltx => matches!(family, V::Ltx23 | V::Ltx25),
            LoraBase::Wan(None) => !matches!(family, V::MinimaxH3 | V::Ltx23 | V::Ltx25),
            LoraBase::Wan(Some(3072)) => family == V::Wan22Ti2v5b,
            LoraBase::Wan(Some(5120)) => matches!(family, V::Wan22A14b | V::Wan21Vace | V::WanDense),
            LoraBase::Wan(Some(1536)) => matches!(family, V::Wan21Vace | V::WanDense),
            LoraBase::Unknown => true,
            _ => false,
        }
    }

    /// The base as a name, for the picker and `doctor`; empty when unknown.
    pub fn label(self) -> &'static str {
        match self {
            LoraBase::Image(f) => f.label(),
            LoraBase::Other(name) => name,
            LoraBase::Wan(Some(3072)) => "Wan 2.2 TI2V-5B",
            LoraBase::Wan(Some(5120)) => "Wan 14B",
            LoraBase::Wan(Some(1536)) => "Wan 1.3B",
            LoraBase::Wan(_) => "Wan",
            LoraBase::MinimaxH3 => "MiniMax H3",
            LoraBase::Ltx => "LTX-2",
            LoraBase::Unknown => "",
        }
    }
}

/// The image-side VAEs, by latent channel count — which is what decides which
/// family can decode them, and the one thing about a VAE that is wrong silently
/// rather than loudly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageVaeKind {
    /// 4 latent channels: SD 1.x, SD 2.x and SDXL (whose VAE is a retrain of the
    /// same shape).
    Sd,
    /// 16 latent channels: Flux's `ae`, which Z-Image and Chroma share.
    Flux,
    /// 32 latent channels: Flux.2's own VAE, for every Flux.2 including Klein.
    Flux2,
}

/// The language models the image families use as text encoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmKind {
    /// Qwen3, at the hidden width read from its final norm. Z-Image and Flux.2
    /// Klein 4B want the 4B, which is 2560 wide; Klein 9B wants the 8B (4096).
    /// The width is carried rather than the family decided here, because one
    /// file serves two families.
    Qwen3 { dim: u64 },
    /// Qwen3-VL. Krea 2 wants the 4B (2560); MiniMax H3 the 32B (5120). The
    /// language half is Qwen3's shape exactly, so a text-only GGUF of one is
    /// told from Qwen3 by its `general.architecture` and nothing else.
    Qwen3Vl { dim: u64 },
    /// Qwen2.5-VL — Qwen-Image's encoder, the 7B (3584 wide). Told from Qwen3
    /// by having no `q_norm` on its attention.
    Qwen25Vl { dim: u64 },
    /// Qwen3.5 — MOSS-Image's encoder, the 9B. Three in four of its layers are
    /// linear attention (`linear_attn.` in Hugging Face's names, `ssm_*` in
    /// llama.cpp's), which nothing else here has. Its 9B is 4096 wide, the
    /// width of Klein 9B's Qwen3-8B, so the kind is what keeps each out of the
    /// other's slot.
    Qwen35 { dim: u64 },
    /// Gemma 3, LTX-2.3's encoder (the 12B is 3840 wide). Stock: LTX-2.3's
    /// projection is a file of its own ([`Role::EmbeddingsConnectors`]).
    Gemma3 { dim: u64 },
    /// Lightricks' Gemma 4 12B with LTX-2.5's text projection inside
    /// (`text_embedding_projection.`) — LTX-2.5's encoder. A stock Gemma 4
    /// lacks the projection and is no substitute (sd.cpp's `docs/ltx2.md`).
    Gemma4Ltx { dim: u64 },
}

/// Which tokenizer a `tokenizer.json` is, by its vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenizerKind {
    /// Qwen3.5's BPE, a vocabulary of 248 044 — what MOSS-Image requires,
    /// since sd.cpp's built-in Qwen tokenizer is Qwen3's 151 643.
    Qwen35,
}

/// Which LTX-2 release a file belongs to. The transformer says so in its
/// tensors (2.5 alone has `keyframes_abs_pos_embedding`, 2.3 alone FFN
/// biases); a VAE only in its metadata ([`Tensors::version`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LtxVersion {
    V23,
    V25,
}

impl LtxVersion {
    /// Off a `model_version` string; `None` for anything that isn't one of
    /// the two.
    fn of(v: Option<&str>) -> Option<LtxVersion> {
        match v? {
            v if v.starts_with("2.3") => Some(LtxVersion::V23),
            v if v.starts_with("2.5") => Some(LtxVersion::V25),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            LtxVersion::V23 => "LTX-2.3",
            LtxVersion::V25 => "LTX-2.5",
        }
    }

    /// Whether a part read as `part` belongs to this release: the same one,
    /// or a part that doesn't say (a repackage that dropped the metadata).
    pub fn takes(self, part: Option<LtxVersion>) -> bool {
        part.is_none_or(|p| p == self)
    }
}

/// Whose audio VAE: the two have nothing in common but the flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioVaeKind {
    MinimaxH3,
    Ltx(Option<LtxVersion>),
}

/// The transformer architectures worth telling apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DitKind {
    /// Wan 2.2 TI2V 5B — the only Wan whose width is 3072, and the only one
    /// taking `wan2.2_vae`.
    Wan22Ti2v5b,
    /// A Wan 2.2 A14B expert. Which half is not in the header; see
    /// [`noise_marker`].
    Wan22A14b,
    /// Wan VACE, at whatever width — the `vace_blocks` tensors are the marker
    /// and they are what `--control-video` drives.
    WanVace { dim: u64 },
    /// A Wan transformer at a width that isn't the 5B's or the A14B's — a Wan
    /// 2.1 T2V 14B or 1.3B. Dense, on the 2.1 VAE. The width is carried so
    /// `doctor` can name what it saw.
    WanOther { dim: u64 },
    /// MiniMax H3.
    MinimaxH3,
    /// LTX-2: joint video and audio, 22B, 48 blocks.
    Ltx(LtxVersion),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaeKind {
    /// `wan_2.1_vae`, 16 latent channels. Everything except the TI2V-5B.
    Wan21,
    /// `wan2.2_vae`, 48 latent channels. TI2V-5B only.
    Wan22,
    /// MiniMax H3's own video VAE: a convolutional encoder and a transformer
    /// decoder (`decoder.register_tokens`, `decoder.x_embedder`).
    MinimaxH3,
    /// MiniMax H3 Image's: the video VAE's markers, its decoder 1024 wide
    /// rather than 2048 and patching one frame rather than four — sd.cpp's
    /// `vit_decoder_2d`. Neither decodes the other's latents.
    MinimaxH3Image,
    /// Qwen-Image 2.1's: the Wan layout with 2-D kernels, 64 latent channels,
    /// and four image channels (RGBA). An image VAE that looks like a video
    /// one, so it is a kind here, beside the VAE it is shaped like.
    QwenImage21,
    /// LTX-2's causal video VAE, 128 latent channels at 32× — the
    /// convolutional one; 2.5's *diffusion* decoder is refused by name.
    Ltx(Option<LtxVersion>),
}

impl Role {
    /// One phrase naming what this is, for `doctor` and for the LoRA listing.
    ///
    /// On the enum rather than in `preflight.rs`, where it started, because two
    /// listings now print it and the descriptions are properties of the role
    /// rather than of either listing.
    pub fn describe(&self) -> String {
        match self {
            Role::Umt5 => "umt5-xxl text encoder (shared by every Wan family)".into(),
            Role::T5xxl => "T5-XXL text encoder — Flux.1".into(),
            Role::ClipL => "CLIP-L text encoder — Flux.1".into(),
            Role::ClipVision => "CLIP-Vision tower (Wan 2.1 I2V/FLF2V)".into(),
            Role::AudioVae(AudioVaeKind::MinimaxH3) => "MiniMax H3 audio VAE (video)".into(),
            Role::AudioVae(AudioVaeKind::Ltx(v)) => format!("{} audio VAE (video)", ltx_label(*v)),
            Role::EmbeddingsConnectors => "LTX-2.3 text projection (embeddings connectors)".into(),
            Role::LatentUpscaler => "LTX-2 ×2 latent spatial upscaler (video)".into(),
            Role::Vae(VaeKind::Ltx(v)) => format!("{} video VAE", ltx_label(*v)),
            Role::Dit(DitKind::Ltx(v)) => format!("{} video transformer", v.label()),
            Role::Tokenizer(TokenizerKind::Qwen35) => "Qwen3.5 tokenizer.json — MOSS-Image".into(),
            Role::Vae(VaeKind::MinimaxH3) => "MiniMax H3 video VAE".into(),
            Role::Vae(VaeKind::MinimaxH3Image) => "MiniMax H3 Image VAE".into(),
            Role::Vae(VaeKind::Wan21) => "wan_2.1 VAE — Krea 2, Qwen-Image, and every Wan except the TI2V-5B".into(),
            Role::Vae(VaeKind::Wan22) => "wan2.2 VAE — TI2V-5B only".into(),
            Role::Vae(VaeKind::QwenImage21) => "Qwen-Image 2.1 VAE (64 channels, RGBA)".into(),
            Role::Lora(LoraBase::Unknown) => "LoRA".into(),
            Role::Lora(base) => format!("LoRA for {}", base.label()),
            Role::Dit(DitKind::WanOther { dim }) => {
                format!("a Wan transformer of width {dim}, which is not a family this build runs")
            }
            Role::Dit(_) => "transformer".into(),
            Role::Image { family, bundled: true } => format!("{} checkpoint", family.label()),
            Role::Image { family, bundled: false } => {
                format!("{} diffusion model (VAE and text encoder are separate files)", family.label())
            }
            Role::ImageVae(ImageVaeKind::Sd) => "SD VAE (4 channels) — SD 1.x/2.x/SDXL".into(),
            Role::ImageVae(ImageVaeKind::Flux) => {
                "Flux ae VAE (16 channels) — Flux.1, Z-Image, Chroma".into()
            }
            Role::ImageVae(ImageVaeKind::Flux2) => "Flux.2 VAE (32 channels) — Flux.2 Klein".into(),
            Role::Llm(LlmKind::Qwen3 { dim: 2560 }) => {
                "Qwen3-4B text encoder — Z-Image, Flux.2 Klein 4B".into()
            }
            Role::Llm(LlmKind::Qwen3 { dim: 4096 }) => "Qwen3-8B text encoder — Flux.2 Klein 9B".into(),
            Role::Llm(LlmKind::Qwen3 { dim }) => format!("Qwen3 text encoder ({dim} wide)"),
            Role::Llm(LlmKind::Qwen3Vl { dim: 2560 }) => "Qwen3-VL-4B text encoder — Krea 2".into(),
            Role::Llm(LlmKind::Qwen3Vl { dim: 4096 }) => "Qwen3-VL-8B text encoder — Qwen-Image 2.1, Ideogram 4.6".into(),
            Role::Llm(LlmKind::Qwen3Vl { dim: 5120 }) => {
                "Qwen3-VL-32B text encoder — MiniMax H3 (video) and H3 Image".into()
            }
            Role::Llm(LlmKind::Qwen3Vl { dim }) => format!("Qwen3-VL text encoder ({dim} wide)"),
            Role::Llm(LlmKind::Qwen25Vl { dim: 3584 }) => {
                "Qwen2.5-VL-7B text encoder — Qwen-Image".into()
            }
            Role::Llm(LlmKind::Qwen25Vl { dim }) => format!("Qwen2.5-VL text encoder ({dim} wide)"),
            Role::Llm(LlmKind::Qwen35 { dim: 4096 }) => "Qwen3.5-9B text encoder — MOSS-Image".into(),
            Role::Llm(LlmKind::Qwen35 { dim }) => format!("Qwen3.5 text encoder ({dim} wide)"),
            Role::Llm(LlmKind::Gemma3 { dim: 3840 }) => "Gemma 3 12B text encoder — LTX-2.3 (video)".into(),
            Role::Llm(LlmKind::Gemma3 { dim }) => format!("Gemma 3 text encoder ({dim} wide)"),
            Role::Llm(LlmKind::Gemma4Ltx { dim }) => {
                format!("Gemma 4 text encoder with LTX-2.5's projection ({dim} wide) — LTX-2.5 (video)")
            }
            Role::Unsupported(what) => format!("{what}, which this build doesn't run yet"),
            Role::Unknown(why) => why.clone(),
        }
    }
}

/// A file on disk and what it turned out to be.
#[derive(Debug, Clone)]
pub struct Found {
    pub path: PathBuf,
    pub role: Role,
}

/// Read the tensor index out of a model file's header.
///
/// Dispatches on the magic rather than the extension: a `.gguf` is identified by
/// its first four bytes, a torch file (`.ckpt`, `.pt`) by its zip or pickle
/// magic, and anything else is tried as safetensors. None of them reads past
/// the index.
///
/// The torch branch is [`crate::sr::weights`]'s pickle subset, which exists for
/// `.pth` upscalers and reads a legacy SD 1.x `.ckpt` the same way — names and
/// shapes, no storages. Without it the image scan, which used to list any
/// `.ckpt` on its extension alone, would drop them.
pub fn read_tensors(path: &Path) -> Result<Tensors> {
    let mut f = std::fs::File::open(path)
        .with_context(|| format!("opening {} to identify it", path.display()))?;
    let mut magic = [0u8; 8];
    f.read_exact(&mut magic[..4])
        .with_context(|| format!("{} is too short to be a model file", path.display()))?;
    // All eight for the legacy test, the same as `weights::load`: a
    // safetensors header length can begin with the first four.
    let n = 4 + f.read(&mut magic[4..])?;
    f.seek(SeekFrom::Start(0))?;
    let magic4: [u8; 4] = magic[..4].try_into().unwrap();
    if &magic4 == b"GGUF" {
        read_gguf(&mut f).with_context(|| format!("reading the GGUF header of {}", path.display()))
    } else if &magic4 == b"PK\x03\x04" || (n == 8 && magic == crate::sr::weights::LEGACY_MAGIC) {
        let w = crate::sr::weights::load(path, false)?;
        Ok(Tensors {
            tensors: w
                .map
                .into_iter()
                .map(|(name, t)| TensorInfo {
                    name,
                    shape: t.shape.iter().map(|&d| d as u64).collect(),
                    dtype: String::new(),
                })
                .collect(),
            layout: Layout::PyTorch,
            arch: None,
            version: None,
        })
    } else {
        read_safetensors(&mut f)
            .with_context(|| format!("reading the safetensors header of {}", path.display()))
    }
}

/// Largest header we'll read. The biggest seen in practice is ~230 KB (a 2054
/// tensor Qwen3-VL-32B); 64 MB is four hundred times that and still bounds a
/// corrupt or hostile length field to something a read can survive.
pub(crate) const MAX_HEADER: u64 = 64 * 1024 * 1024;

/// safetensors: `u64` little-endian header length, then that many bytes of JSON
/// mapping tensor name to `{dtype, shape, data_offsets}`, plus an optional
/// `__metadata__` key that is not a tensor.
fn read_safetensors(f: &mut std::fs::File) -> Result<Tensors> {
    let mut len = [0u8; 8];
    f.read_exact(&mut len)?;
    let len = u64::from_le_bytes(len);
    if len == 0 || len > MAX_HEADER {
        bail!("header length {len} is not plausible — is this a safetensors file?");
    }
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf)?;
    let json: BTreeMap<String, serde_json::Value> =
        serde_json::from_slice(&buf).context("the header is not JSON")?;
    let version = json
        .get("__metadata__")
        .and_then(|m| m.get("model_version"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let tensors = json
        .into_iter()
        .filter(|(k, _)| k != "__metadata__")
        .map(|(name, v)| {
            let shape = v
                .get("shape")
                .and_then(|s| s.as_array())
                .map(|a| a.iter().filter_map(|d| d.as_u64()).collect())
                .unwrap_or_default();
            let dtype = v
                .get("dtype")
                .and_then(|d| d.as_str())
                .map(safetensors_dtype)
                .unwrap_or_default();
            TensorInfo { name, shape, dtype }
        })
        .collect();
    Ok(Tensors {
        tensors,
        layout: Layout::PyTorch,
        arch: None,
        version,
    })
}

/// safetensors dtype names in ggml's spelling.
///
/// Only the ones that appear in a checkpoint anyone ships. An unknown name is
/// passed through lowercased rather than rejected: this is used for display and
/// for a size estimate, and neither is worth failing a scan over.
fn safetensors_dtype(s: &str) -> String {
    match s {
        "F64" => "f64",
        "F32" => "f32",
        "F16" => "f16",
        "BF16" => "bf16",
        "F8_E4M3" => "f8_e4m3",
        "F8_E5M2" => "f8_e5m2",
        "I64" => "i64",
        "I32" => "i32",
        "I16" => "i16",
        "I8" => "i8",
        "BOOL" => "bool",
        other => return other.to_ascii_lowercase(),
    }
    .to_string()
}

/// GGUF: magic, version, tensor count, KV count, the KV block, then the tensor
/// index. The KV block has to be walked to be skipped, since its entries are
/// variable width — hence [`skip_gguf_value`].
fn read_gguf(f: &mut std::fs::File) -> Result<Tensors> {
    let mut r = std::io::BufReader::new(f);
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    let version = read_u32(&mut r)?;
    // v1 sized its lengths as u32. It predates every quantization anyone ships
    // today, so it is refused by name rather than supported speculatively.
    if !(2..=3).contains(&version) {
        bail!("GGUF version {version} is not supported (expected 2 or 3)");
    }
    let tensor_count = read_u64(&mut r)?;
    let kv_count = read_u64(&mut r)?;
    if tensor_count > 1_000_000 || kv_count > 1_000_000 {
        bail!("implausible GGUF header: {tensor_count} tensors, {kv_count} metadata keys");
    }
    // Every key is skipped except the architecture. That one is read whatever
    // its position — llama.cpp writes it first, but nothing requires it to be.
    let mut arch = None;
    for _ in 0..kv_count {
        let key = read_gguf_string(&mut r)?;
        let ty = read_u32(&mut r)?;
        if key == "general.architecture" && ty == 8 {
            arch = Some(read_gguf_string(&mut r)?);
        } else {
            skip_gguf_value(&mut r, ty)?;
        }
    }
    let mut tensors = Vec::with_capacity(tensor_count as usize);
    for _ in 0..tensor_count {
        let name = read_gguf_string(&mut r)?;
        let n_dims = read_u32(&mut r)?;
        // ggml holds four, but city96-style writers (QuantStack's Wan 2.2 5B
        // GGUF: `patch_embedding.weight` [2, 2, 1, 48, 3072]) store a conv3d
        // weight's five. sd.cpp folds the extra ones into the fourth
        // (`gguf_reader_ext.h`), so the shape read here is the one it loads.
        if n_dims > 8 {
            bail!("tensor '{name}' claims {n_dims} dimensions");
        }
        let mut shape = Vec::with_capacity(n_dims as usize);
        for _ in 0..n_dims {
            shape.push(read_u64(&mut r)?);
        }
        if shape.len() > 4 {
            let rest: u64 = shape[3..].iter().product();
            shape.truncate(4);
            shape[3] = rest;
        }
        let ty = read_u32(&mut r)?;
        let _offset = read_u64(&mut r)?;
        let dtype = gguf_dtype(ty);
        tensors.push(TensorInfo { name, shape, dtype });
    }
    Ok(Tensors {
        tensors,
        layout: Layout::Ggml,
        arch,
        version: None,
    })
}

/// ggml type ids, in ggml's own spelling.
///
/// The ids are the `ggml_type` enum's numbering and are stable — GGUF files in
/// the wild depend on that. Only the types a diffusion checkpoint is actually
/// shipped in are named; anything else displays as its number, which is enough
/// to say "this is not a type the convert list offers".
fn gguf_dtype(ty: u32) -> String {
    match ty {
        0 => "f32",
        1 => "f16",
        2 => "q4_0",
        3 => "q4_1",
        6 => "q5_0",
        7 => "q5_1",
        8 => "q8_0",
        9 => "q8_1",
        10 => "q2_K",
        11 => "q3_K",
        12 => "q4_K",
        13 => "q5_K",
        14 => "q6_K",
        15 => "q8_K",
        24 => "i8",
        25 => "i16",
        26 => "i32",
        27 => "i64",
        28 => "f64",
        30 => "bf16",
        other => return format!("type{other}"),
    }
    .to_string()
}

pub(crate) fn read_u32(r: &mut impl Read) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

pub(crate) fn read_u64(r: &mut impl Read) -> Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

pub(crate) fn read_gguf_string(r: &mut impl Read) -> Result<String> {
    let len = read_u64(r)?;
    if len > MAX_HEADER {
        bail!("a GGUF string claims to be {len} bytes long");
    }
    let mut buf = vec![0u8; len as usize];
    r.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Advance past one GGUF metadata value of the given type.
///
/// The type numbers are GGUF's own enum. Arrays carry an element type and a
/// count and can hold strings, so this recurses exactly one level — GGUF has no
/// array of arrays.
pub(crate) fn skip_gguf_value(r: &mut impl Read, ty: u32) -> Result<()> {
    let width = match ty {
        0..=1 | 7 => 1, // uint8, int8, bool
        2..=3 => 2,     // uint16, int16
        4..=6 => 4,     // uint32, int32, float32
        10..=12 => 8,   // uint64, int64, float64
        8 => {
            read_gguf_string(r)?;
            return Ok(());
        }
        9 => {
            let elem = read_u32(r)?;
            let count = read_u64(r)?;
            if elem == 9 {
                bail!("nested GGUF arrays are not a thing this reads");
            }
            for _ in 0..count {
                skip_gguf_value(r, elem)?;
            }
            return Ok(());
        }
        other => bail!("unknown GGUF value type {other}"),
    };
    let mut buf = [0u8; 8];
    r.read_exact(&mut buf[..width])?;
    Ok(())
}

/// Decide what a parsed file is.
///
/// Order matters: the most specific marker wins, because several of these
/// architectures share generic tensor names. A VACE checkpoint is also a Wan
/// transformer, and a Wan VAE also has tensors under `encoder.` just as the umt5
/// encoder does.
pub fn classify(t: &Tensors) -> Role {
    // H3 is the pair of patch projections, which nothing else has
    // (`get_sd_version` in `model_loader.cpp`).
    if t.has("video_patch_proj.weight") && t.has("audio_patch_proj.weight") {
        return Role::Dit(DitKind::MinimaxH3);
    }
    // A LoRA before anything else: it carries the base model's tensor names with
    // a suffix, so it would otherwise classify as whatever it patches.
    //
    // The last two are LyCORIS — LoHa's `hada_w1_a` and LoKr's `lokr_w1`, both
    // of which sd.cpp's own adapter loads (`src/model/adapter/lora.hpp`). They
    // are here because without them a LoHa file matches none of the `lora_*`
    // markers and falls through to whatever architecture it patches, so `doctor`
    // reports a 200 MB adapter as a transformer and the LoRA listing hides it.
    if t.has("lora_down")
        || t.has("lora_up")
        || t.has(".lora_A")
        || t.has(".lora_B")
        || t.has(".hada_w1_a")
        || t.has(".lokr_w1")
    {
        let base = lora_base(t);
        // sd.cpp places a DiT LoRA's tensor only under a prefix it knows
        // (`convert_tensor_name`); larryvrh's H3 turbo ships bare `blocks.…`
        // names, which load, match nothing, and render the clip unchanged.
        if base == LoraBase::MinimaxH3 && !t.tensors.iter().any(|x| has_dit_prefix(&x.name)) {
            return Role::Unknown(
                "an H3 LoRA whose tensor names lack the diffusion_model. prefix sd.cpp needs, so it would change nothing"
                    .into(),
            );
        }
        return Role::Lora(base);
    }
    // LTX-2, every part. Ahead of everything below, which several of them
    // would otherwise pass: its audio VAE has the LDM layout
    // (`decoder.conv_in`, `decoder.mid`) and its video VAE Wan's (`decoder.`
    // and `conv2`), and its Gemma 4 encoder reads as a 3840-wide Qwen3.
    if let Some(role) = ltx(t) {
        return role;
    }
    // Architectures sd.cpp names and this build doesn't run. Before everything
    // below, because two of them carry a generic marker a supported family
    // tests for: Hunyuan Video has Flux's `double_blocks`, and an SVD is a UNet.
    if let Some(what) = unsupported(t) {
        return Role::Unsupported(what.into());
    }
    // Wan's marker, `model_loader.cpp:524`.
    if t.has("blocks.0.cross_attn.norm_k.weight") {
        // Width, from a square attention projection rather than from the patch
        // embedding sd.cpp uses. sd.cpp reads `patch_embedding.weight`'s ne[3]
        // and compares it against 147456 and 184320, which are `dim *
        // in_channels` — 3072*48 for the TI2V-5B and 5120*36 for the A14B I2V.
        // The width alone separates the families this build supports and needs
        // no opinion about how a 5D convolution weight is laid out in either
        // container format.
        let dim = t
            .square_dim("blocks.0.self_attn.q.weight")
            .or_else(|| t.square_dim("blocks.0.self_attn.k.weight"))
            .unwrap_or(0);
        if t.has("vace_blocks.") || t.has("vace_patch_embedding") {
            return Role::Dit(DitKind::WanVace { dim });
        }
        return match dim {
            3072 => Role::Dit(DitKind::Wan22Ti2v5b),
            5120 => Role::Dit(DitKind::Wan22A14b),
            d => Role::Dit(DitKind::WanOther { dim: d }),
        };
    }
    // Image models, and **before either VAE test**: a bundled SDXL checkpoint
    // carries its VAE, whose resnets are named `conv1`/`conv2` under
    // `decoder.`, so it would otherwise be read as a Wan VAE of 512 channels.
    if let Some(role) = image_model(t) {
        return role;
    }
    // An image VAE, in the LDM layout. Tested ahead of the Wan VAE for the same
    // reason as above — an LDM VAE has `decoder.` and `conv2.` too — and told
    // apart from it by `conv_in`/`mid`, which Wan's (`conv1`, `middle`) doesn't
    // use. The width comes off `encoder.conv_out.bias`, which is `2 × z` (mean
    // and log-variance) and one-dimensional, so it reads the same in either
    // container — the same reason the Wan branch below reads a bias.
    //
    // `mid_block` is diffusers' name for the same block, which is how Black
    // Forest Labs ship the Flux.2 VAE; read as a Wan VAE it claimed 512
    // latent channels.
    if t.has("decoder.conv_in.") && (t.has("decoder.mid.") || t.has("decoder.mid_block.")) {
        return match t.vector_len("encoder.conv_out.bias") {
            Some(8) => Role::ImageVae(ImageVaeKind::Sd),
            Some(32) => Role::ImageVae(ImageVaeKind::Flux),
            Some(64) => Role::ImageVae(ImageVaeKind::Flux2),
            Some(n) => Role::Unknown(format!("an LDM-style VAE with {} latent channels", n / 2)),
            None => Role::Unknown("an LDM-style VAE with no encoder to read its width from".into()),
        };
    }
    // H3's video VAE, ahead of the Wan arm below: its encoder is
    // convolutional (`encoder.down.N.block.N.conv2`), so it has the Wan shape
    // and read as one with 128 latent channels. The decoder is a transformer,
    // and its register tokens and patch embedder are the marker.
    // H3 Image's is the same shape at half the width: its decoder's patch
    // embedder is 1024 wide where the video one's is 2048 (both off
    // Comfy-Org's headers, 2026-11-25).
    if t.has("decoder.register_tokens") && t.has("decoder.x_embedder.") {
        if t.vector_len("decoder.x_embedder.bias") == Some(1024) {
            return Role::Vae(VaeKind::MinimaxH3Image);
        }
        return Role::Vae(VaeKind::MinimaxH3);
    }
    // H3's audio VAE: a BigVGAN decoder (`activation_post`, its anti-aliased
    // activation) behind a latent projection. Read off Comfy-Org's release.
    if t.has("dec_in_proj.weight") && t.has("decoder.activation_post.") {
        return Role::AudioVae(AudioVaeKind::MinimaxH3);
    }
    // The Wan VAE. `decoder.` plus `conv2` is the shape of it, and the latent
    // width is what separates the two — 16 for 2.1, 48 for the TI2V-5B's — which
    // is the same `z_dim` sd.cpp switches the whole block on
    // (`model/vae/wan_vae.hpp:1016`). Getting it wrong is a silent
    // garbage-output bug rather than an error, so it is read rather than
    // guessed from the filename.
    //
    // Read off `conv2.bias`, which is `[z_dim]`, rather than off
    // `conv2.weight`, which is `[z_dim, z_dim, 1, 1, 1]`. The weight is a 5-D
    // Conv3d kernel and GGUF only has four dimensions, so exporting one folds
    // the trailing axes together — `[16, 16, 1, 1, 1]` becomes `[1, 1, 1, 256]`
    // and the width is no longer in there to read. The bias is one-dimensional
    // and survives both that and the PyTorch/ggml order flip. This is not
    // hypothetical: it is what the convert tab produces.
    if t.has("decoder.") && t.has("conv2.") {
        // The weight is still the fallback, for a file that ships without
        // biases — and it still works for every safetensors VAE.
        let z = t
            .vector_len("conv2.bias")
            .or_else(|| t.square_dim("conv2.weight"));
        return match z {
            Some(48) => Role::Vae(VaeKind::Wan22),
            Some(16) => Role::Vae(VaeKind::Wan21),
            // Qwen-Image 2.1's, off Comfy-Org's release: `conv2.bias` [64].
            Some(64) => Role::Vae(VaeKind::QwenImage21),
            Some(z) => Role::Unknown(format!("a Wan-shaped VAE with {z} latent channels")),
            None => Role::Unknown("a VAE whose latent width could not be read".into()),
        };
    }
    // T5. Its own block naming — `encoder.block.N.layer.0.SelfAttention` in a
    // safetensors, `enc.blk.N` in a llama.cpp GGUF like city96's — which is
    // distinct from a VAE's `encoder.` despite the shared prefix. umt5 (every
    // Wan) and T5 v1.1 XXL (Flux.1) are the same shape; the vocabulary is the
    // one difference, so it is read off the token embedding, `[vocab, 4096]`,
    // at whichever end the container put it.
    if (t.has("encoder.block.") && t.has("SelfAttention")) || t.has("enc.blk.") {
        let vocab = t
            .tensors
            .iter()
            .find(|x| matches!(x.name.as_str(), "shared.weight" | "encoder.embed_tokens.weight" | "token_embd.weight"))
            .and_then(|x| x.shape.iter().copied().max());
        return match vocab {
            Some(32128) => Role::T5xxl,
            // A file whose embedding wasn't readable was umt5 before this split
            // existed, and stays so: every one the Video tab has met was.
            Some(256384) | None => Role::Umt5,
            Some(v) => Role::Unknown(format!("a T5 encoder with a {v}-token vocabulary, which is neither T5-XXL nor umt5")),
        };
    }
    // A Qwen language model: token embeddings plus Qwen's attention, in Hugging
    // Face's names (`embed_tokens`, `self_attn.q_proj`) or llama.cpp's
    // (`token_embd`, `attn_q`). Which Qwen is what decides the family, and the
    // wrong one loads — sd.cpp picks the architecture from the *diffusion*
    // model, not from this file — and conditions on nonsense.
    if (t.has("embed_tokens.weight") && t.has("self_attn.q_")) || (t.has("token_embd.weight") && t.has(".attn_q")) {
        // The final norm is one-dimensional and as wide as the model. Qwen3-VL
        // nests its language half under `language_model.`. MiniMax H3's encoder
        // is exported *without* its final norm (sd.cpp's `docs/minimax_h3.md`),
        // and leejet's GGUF of it carries no metadata either, so the first
        // layer's input norm — the same width — is the fallback.
        let norm = |names: &[&str]| {
            t.tensors
                .iter()
                .find(|x| names.contains(&x.name.as_str()))
                .and_then(|x| match x.shape.as_slice() {
                    [n] => Some(*n),
                    _ => None,
                })
        };
        let dim = norm(&["model.norm.weight", "norm.weight", "output_norm.weight", "model.language_model.norm.weight"])
            .or_else(|| norm(&["model.layers.0.input_layernorm.weight", "blk.0.attn_norm.weight"]));
        let Some(dim) = dim else {
            return Role::Unknown("a Qwen language model whose width could not be read".into());
        };
        // `q_norm` on the attention is Qwen3's and Qwen2.5 has none. The vision
        // tower is `visual.`; a GGUF ships it separately as an mmproj, so there
        // the architecture string is the only witness.
        let q_norm = t.has("self_attn.q_norm.weight") || t.has("attn_q_norm.weight");
        // Transformers' newer Qwen-VL layout nests the language half one level
        // down, `model.language_model.layers.N`, and stable-diffusion.cpp has no
        // rename for it: its LLM names are `model.layers.N`, reached from a
        // GGUF's `blk.N` by `convert_cond_stage_model_name` and from nothing
        // else. Such a file loads into nothing and sd-cli fails on every layer
        // as "not in model metadata" — which is what Comfy's
        // `qwen3vl_4b_bf16.safetensors` did, the very file sd.cpp's own
        // `docs/krea2.md` links. So it is named and kept out of every slot
        // rather than offered.
        if t.has("model.language_model.layers.") {
            return Role::Unknown(format!(
                "a Qwen-VL text encoder ({dim} wide) in the nested `model.language_model.` layout, \
                 which stable-diffusion.cpp can't load — use a GGUF of the same model instead"
            ));
        }
        // Qwen3.5's linear-attention layers, in either container's names.
        // Before the match, which would otherwise read a safetensors Qwen3.5
        // (no `arch`, `q_norm` on its full-attention layers) as a Qwen3 of the
        // same width — Klein 9B's encoder.
        if matches!(t.arch.as_deref(), Some("qwen35" | "qwen3.5")) || t.has("linear_attn.") || t.has(".ssm_a") {
            return Role::Llm(LlmKind::Qwen35 { dim });
        }
        let vision = t.has("visual.");
        return match (t.arch.as_deref(), q_norm, vision) {
            (Some("qwen3vl"), ..) | (None, true, true) => Role::Llm(LlmKind::Qwen3Vl { dim }),
            (Some("qwen3"), ..) | (None, true, false) => Role::Llm(LlmKind::Qwen3 { dim }),
            (Some("qwen2vl"), ..) | (None, false, true) => Role::Llm(LlmKind::Qwen25Vl { dim }),
            (Some(arch), ..) => Role::Unknown(format!("a '{arch}' language model ({dim} wide), which no image family here uses")),
            (None, false, false) => Role::Unknown(format!("a Qwen2-style language model ({dim} wide) with no vision tower")),
        };
    }
    // CLIP's text tower. Its width is the final norm's: 768 for CLIP-L, 1280
    // for SDXL's and SD3's CLIP-G.
    if t.has("text_model.encoder.layers") {
        return match t.vector_len("text_model.final_layer_norm.weight") {
            Some(768) => Role::ClipL,
            Some(1280) => Role::Unsupported("a CLIP-G text encoder (SD3's second encoder)".into()),
            Some(w) => Role::Unknown(format!("a CLIP text encoder {w} wide")),
            None => Role::Unknown("a CLIP text encoder whose width could not be read".into()),
        };
    }
    if t.has("vision_model.encoder.layers") {
        return Role::ClipVision;
    }
    Role::Unknown(format!("{} tensors, no known marker", t.tensors.len()))
}

/// The base a LoRA was trained against, from the names of what it patches.
///
/// **Never from the metadata.** kohya writes `ss_base_model_version` and
/// `modelspec.architecture`, and they lie: a hand-fixing LoRA in the models dir
/// says `stable-diffusion-v1/lora` and every one of its cross-attention keys is
/// 2048 wide, which is SDXL. The names can't be wrong in that way — they are
/// what sd.cpp matches against the model.
///
/// Each marker is tested in two spellings, because the trainers disagree: the
/// dotted original (`diffusion_model.double_blocks.0.…`, what sd.cpp's own
/// names look like) and kohya's flattened one (`lora_unet_double_blocks_0_…`).
/// A substring test catches both when the marker has no separator in it, and
/// the ones that do are spelled out twice.
///
/// Order matters in two places. Krea 2's blocks are `blocks.N.attn`, so it goes
/// before Wan's `blocks.N.cross_attn` would matter; and the UNet test goes
/// before Z-Image's, since a UNet LoRA's text-encoder keys have `layers` in
/// them too.
/// Whether a LoRA tensor's name starts with a prefix sd.cpp maps onto the
/// diffusion model (`convert_tensor_name`'s `prefix_map`), after the `lora.`
/// it may carry; kohya's `lora_unet_` too.
fn has_dit_prefix(name: &str) -> bool {
    let name = name.strip_prefix("lora.").unwrap_or(name);
    ["model.diffusion_model.", "diffusion_model.", "transformer.", "unet.", "lora_unet_"]
        .iter()
        .any(|p| name.starts_with(p))
}

fn lora_base(t: &Tensors) -> LoraBase {
    let either = |dotted: &str, flat: &str| t.has(dotted) || t.has(flat);

    // LTX-2's cross-modal attention and its gates' adaLN, which nothing else
    // has; kohya's flattened spelling has no separator inside either. 2.3's
    // and 2.5's LoRAs patch the same names, so one base fits both.
    if t.has("audio_to_video_attn") || t.has("video_to_audio_attn") || t.has("av_ca_") {
        return LoraBase::Ltx;
    }

    // H3's text refiner, in its own names and diffusers' (`token_refiner.
    // refiner_blocks`). Whole as a path segment: Hunyuan Video's is
    // `individual_token_refiner`.
    if t.tensors.iter().any(|x| x.name.starts_with("token_refiner.") || x.name.contains(".token_refiner."))
        || t.has("unet_token_refiner_")
    {
        return LoraBase::MinimaxH3;
    }

    // `txtfusion` is sd.cpp's own Krea 2 marker and `text_fusion` diffusers'
    // spelling of it. `attn.wq` and `attn.to_gate` catch a LoRA that left the
    // text fusion alone, in the original names and in diffusers' — Krea 2's
    // attention is gated, and nothing else here has a projection by either
    // name.
    if t.has("txtfusion")
        || t.has("text_fusion")
        || either(".attn.wq.", "_attn_wq")
        || either(".attn.to_gate.", "_attn_to_gate")
    {
        return LoraBase::Image(ImageFamily::Krea2);
    }
    // FLUX.3's own stacks. Ahead of the Flux test, which its `single_blocks`
    // and `*_stream_modulations` would pass. No separator inside either
    // marker, so kohya's flattened spelling matches too.
    if t.has("txt_mode_blocks") || t.has("content_mode_blocks") {
        return LoraBase::Image(ImageFamily::Flux3Klein);
    }
    if t.has("double_blocks")
        || t.has("single_blocks")
        || t.has("single_transformer_blocks")
        || t.has("stream_modulation")
    {
        return flux_lora(t);
    }
    // Qwen-Image 2.1's fused up/gate projection, ahead of Qwen-Image's arm,
    // whose `img_mlp` it would otherwise pass (Comfy-Org's turbo LoRA).
    if either(".img_mlp.gate_up.", "_img_mlp_gate_up") || either(".txt_in.text_norm.", "_txt_in_text_norm") {
        return LoraBase::Image(ImageFamily::QwenImage21);
    }
    // Qwen-Image's dual-stream MLPs. Flux's original naming has `img_mlp` too,
    // inside `double_blocks`, which is why this comes second.
    if t.has("img_mlp") || t.has("txt_mlp") || t.has("img_mod") {
        return LoraBase::Image(ImageFamily::QwenImage);
    }
    // Flux in diffusers' spelling, which has no `double_blocks`: its text
    // stream is `ff_context` and `add_q_proj`. Qwen-Image has `add_q_proj` too,
    // and its `img_mlp` has already claimed it above.
    if t.has("ff_context") || t.has("add_q_proj") {
        return flux_lora(t);
    }
    if t.has("cross_attn") {
        // The width off an attention projection's down half, `[rank, dim]` in
        // either order: the rank is far smaller, so the larger side is it.
        let width = t
            .tensors
            .iter()
            .find(|x| {
                x.name.contains("attn.")
                    && (x.name.contains("lora_down") || x.name.contains("lora_A") || x.name.contains("lora.down"))
            })
            .and_then(|x| x.shape.iter().copied().max());
        return LoraBase::Wan(width);
    }
    // MOSS-Image's fused up/gate projection (`moss_image.hpp`). Nothing else
    // here names one so; lodestones' 8-step DMD LoRA patches it in every layer.
    if either(".proj.ffn_up_gate.", "_proj_ffn_up_gate") {
        return LoraBase::Image(ImageFamily::MossImage);
    }
    if let Some(family) = unet_lora(t) {
        return family;
    }
    // Z-Image: `layers.N.attention` and `layers.N.feed_forward`
    // (`z_image.hpp`), plus its two refiner stacks. `attention` with a
    // separator after it, since a diffusers UNet has `attentions`.
    if t.has("noise_refiner")
        || t.has("context_refiner")
        || (t.has("layers") && (either(".attention.", "_attention_") || t.has("feed_forward")))
    {
        return LoraBase::Image(ImageFamily::ZImage);
    }
    LoraBase::Unknown
}

/// Which Flux a Flux-shaped LoRA is for: Flux.1, a Flux.2 Klein, or Flux.2 dev.
///
/// All of them keep `double_blocks`/`single_blocks`, so the names say "Flux"
/// and no more. Two things in a LoRA say which:
///
/// - **The width it projects from**, the model's hidden size, off the down
///   projection of a block's attention — `[rank, hidden]`. 6144 is Flux.2 dev
///   and 4096 Klein 9B; 3072 is Flux.1 *and* Klein 4B.
/// - **For 3072, the blocks it patches.** Flux.1 has 19 double and 38 single
///   blocks and modulates each one (`img_mod`, `modulation.lin`); Klein 4B has
///   5 and 20 and modulates once per stream (`*_stream_modulation`). A LoRA
///   reaching past Klein's blocks, or patching a per-block modulation, is
///   Flux.1; one patching a stream modulation is Klein.
///
/// A 3072-wide LoRA that touches only blocks both have is [`LoraBase::Unknown`]
/// — offered everywhere — rather than a guess.
fn flux_lora(t: &Tensors) -> LoraBase {
    let down = |x: &&TensorInfo| x.name.contains("lora_down") || x.name.contains("lora_A");
    let attn = ["qkv", "linear1", "to_q", "to_k", "to_v"];
    let width = t
        .tensors
        .iter()
        .filter(down)
        .find(|x| x.name.contains("blocks") && attn.iter().any(|a| x.name.contains(a)))
        .map(|x| x.inner_dim(t.layout));
    let flux2 = t.has("stream_modulation");
    // Per-block modulation, in either spelling, is Flux.1's; Flux.2's is per
    // stream and says so in its name.
    let flux1 = t.has("img_mod")
        || t.has("txt_mod")
        || t.tensors.iter().any(|x| x.name.contains("modulation") && !x.name.contains("stream_modulation"));
    match width {
        Some(6144) => return LoraBase::Other("Flux.2 dev"),
        Some(4096) => return LoraBase::Image(ImageFamily::Flux2Klein9b),
        Some(3072) | None => {}
        Some(_) => return LoraBase::Unknown,
    }
    if flux2 && !flux1 {
        return LoraBase::Image(ImageFamily::Flux2Klein4b);
    }
    let double = block_index(
        t,
        &["double_blocks.", "double_blocks_", "transformer_blocks.", "transformer_blocks_"],
    );
    let single = block_index(
        t,
        &["single_blocks.", "single_blocks_", "single_transformer_blocks.", "single_transformer_blocks_"],
    );
    if flux1 || double.is_some_and(|d| d > 4) || single.is_some_and(|s| s > 19) {
        LoraBase::Image(ImageFamily::Flux)
    } else {
        LoraBase::Unknown
    }
}

/// The highest block number after any of `prefixes` — `double_blocks.18.` is
/// 18.
///
/// Diffusers calls the double blocks `transformer_blocks` and the single ones
/// `single_transformer_blocks`, which contains the double prefix, so a match
/// preceded by `single_` is not a double block. The single-block prefixes
/// catch diffusers' spelling as a substring of it.
fn block_index(t: &Tensors, prefixes: &[&str]) -> Option<u32> {
    t.tensors
        .iter()
        .flat_map(|x| {
            prefixes.iter().flat_map(move |p| {
                x.name.match_indices(p).filter_map(move |(at, _)| {
                    if x.name[..at].ends_with("single_") && p.starts_with("transformer") {
                        return None;
                    }
                    let rest = &x.name[at + p.len()..];
                    rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
                })
            })
        })
        .max()
}

/// SD 1.x, SD 2.x or SDXL, for a LoRA with UNet or CLIP keys; `None` when it
/// has neither.
///
/// The same test as the checkpoint's — the width the cross-attention keys are
/// projected from — read off the LoRA's down projection, which is
/// `[rank, context]`. A LoRA can leave cross-attention alone entirely (one in
/// the models dir trains `attn1` only), so the text encoders are the fallback:
/// a second one is SDXL, and a lone one is as wide as its hidden size, 768 for
/// SD 1's CLIP-L and 1024 for SD 2's OpenCLIP-H.
fn unet_lora(t: &Tensors) -> Option<LoraBase> {
    let unet = ["input_blocks", "output_blocks", "down_blocks", "up_blocks", "mid_block"]
        .iter()
        .any(|m| t.has(m));
    let te = t.has("lora_te") || t.has("text_encoder") || t.has("text_model");
    if !unet && !te {
        return None;
    }
    let down = |x: &&TensorInfo| x.name.contains("lora_down") || x.name.contains("lora_A");
    let width = |a: &str, b: &str| {
        t.tensors
            .iter()
            .filter(down)
            .find(|x| x.name.contains(a) && x.name.contains(b))
            .map(|x| x.inner_dim(t.layout))
    };
    let family = match width("attn2", "to_k") {
        Some(768) => ImageFamily::Sd1,
        Some(1024) => ImageFamily::Sd2,
        Some(2048) => ImageFamily::Sdxl,
        _ if t.has("lora_te2") || t.has("text_encoder_2") => ImageFamily::Sdxl,
        _ => match width("self_attn", "k_proj") {
            Some(768) => ImageFamily::Sd1,
            Some(1024) => ImageFamily::Sd2,
            _ => return Some(LoraBase::Unknown),
        },
    };
    Some(LoraBase::Image(family))
}

/// The first tensor whose name ends in `suffix`.
fn tensor<'a>(t: &'a Tensors, suffix: &str) -> Option<&'a TensorInfo> {
    t.tensors.iter().find(|x| x.name.ends_with(suffix))
}

/// An architecture sd.cpp's `get_sd_version` names and this build doesn't run,
/// by the same markers (`model_loader.cpp:427-620`), minus the
/// `model.diffusion_model.` prefix, which a bare DiT on disk usually lacks.
///
/// Every one is a single tensor that nothing supported carries, so the order
/// among them doesn't matter; what matters is that this runs before the
/// supported families are tested — see the call site.
/// LTX-2's parts, or `None`. The transformer is sd.cpp's own test (PixArt
/// shares the timestep embedding and has no audio patchifier); the rest were
/// read off Lightricks' and unsloth's releases.
fn ltx(t: &Tensors) -> Option<Role> {
    let version = LtxVersion::of(t.version.as_deref());
    if t.has("adaln_single.emb.timestep_embedder.linear_1.bias") {
        if !t.has("audio_patchify_proj.weight") {
            return Some(Role::Unsupported("a PixArt transformer".into()));
        }
        // 2.5's learned keyframe position, which 2.3 never had.
        let v = if t.has("keyframes_abs_pos_embedding") { LtxVersion::V25 } else { LtxVersion::V23 };
        return Some(Role::Dit(DitKind::Ltx(v)));
    }
    if t.has("per_channel_statistics.") && t.has("decoder.") {
        // 2.5's default VAE decodes by diffusion, which sd.cpp doesn't
        // implement; its `-conv` sibling is the one that runs.
        if t.has("decoder.diff_blocks.") {
            return Some(Role::Unsupported(
                "LTX-2.5's diffusion video decoder (use ltx-2.5-video-vae-conv-bf16.safetensors instead)".into(),
            ));
        }
        if t.has("audio_vae.") {
            return Some(Role::AudioVae(AudioVaeKind::Ltx(version)));
        }
        if t.has("decoder.up_blocks.") {
            return Some(Role::Vae(VaeKind::Ltx(version)));
        }
    }
    if t.has("upsampler.0.") && t.has("post_upsample_res_blocks.") && t.has("initial_conv.") {
        return Some(Role::LatentUpscaler);
    }
    let lm = (t.has("embed_tokens.weight") && t.has("self_attn.q_")) || (t.has("token_embd.weight") && t.has(".attn_q"));
    if t.has("text_embedding_projection.video_aggregate_embed") && !lm {
        return Some(Role::EmbeddingsConnectors);
    }
    // Gemma: its architecture string in a GGUF; in a safetensors the norm
    // around its feed-forward, which no Qwen has.
    let gemma = matches!(t.arch.as_deref(), Some(a) if a.starts_with("gemma"))
        || (lm && t.has("pre_feedforward_layernorm"));
    if !gemma {
        return None;
    }
    let dim = t
        .tensors
        .iter()
        .find(|x| matches!(x.name.as_str(), "model.norm.weight" | "output_norm.weight" | "norm.weight"))
        .and_then(|x| match x.shape.as_slice() {
            [n] => Some(*n),
            _ => None,
        })
        .unwrap_or(0);
    let gemma4 = t.arch.as_deref() == Some("gemma4") || t.has("layer_scalar");
    Some(match (t.arch.as_deref(), gemma4) {
        (_, true) if t.has("text_embedding_projection.") => Role::Llm(LlmKind::Gemma4Ltx { dim }),
        (_, true) => Role::Unknown(format!(
            "a Gemma 4 language model ({dim} wide) without LTX-2.5's text projection — LTX-2.5 needs \
             Lightricks' gemma4-12b-with-proj file"
        )),
        (Some("gemma3") | None, false) => Role::Llm(LlmKind::Gemma3 { dim }),
        (Some(a), false) => Role::Unknown(format!("a '{a}' language model ({dim} wide), which no family here uses")),
    })
}

fn ltx_label(v: Option<LtxVersion>) -> &'static str {
    v.map_or("LTX-2", LtxVersion::label)
}

fn unsupported(t: &Tensors) -> Option<&'static str> {
    const MARKERS: &[(&str, &str)] = &[
        // Video, but not a family the Video tab has yet.
        ("txt_in.individual_token_refiner.", "a Hunyuan Video transformer"),
        ("input_blocks.8.0.time_mixer.mix_factor", "a Stable Video Diffusion UNet"),
        // Image families not yet added.
        ("joint_blocks.", "an SD3 transformer"),
        ("distilled_guidance_layer.", "a Chroma transformer"),
        ("nerf_final_layer_conv.", "a Chroma Radiance transformer"),
        ("double_blocks.0.img_mlp.gate_proj.weight", "an Ovis-Image transformer"),
        ("layers.0.adaLN_sa_ln.weight", "an ERNIE-Image transformer"),
        ("llm_adapter.blocks.0.cross_attn.q_proj.weight", "an Anima transformer"),
        ("time_text_embed.addition_t_embedding.weight", "a Qwen-Image Layered transformer"),
    ];
    MARKERS
        .iter()
        .find(|(needle, _)| t.has(needle))
        .map(|(_, what)| *what)
}

/// An image diffusion model, or `None` when the file isn't one.
///
/// The DiT markers are sd.cpp's. The UNet split is not, and says why below.
fn image_model(t: &Tensors) -> Option<Role> {
    // A bundled checkpoint carries its own VAE and text encoder; the prefixes
    // are the ones single-file releases use (`first_stage_model.`,
    // `cond_stage_model.`/`conditioner.`) and the ones sd.cpp's own converter
    // writes (`vae.`, `text_encoders.`).
    let bundled = (t.has("first_stage_model.") || t.has("vae.decoder."))
        && (t.has("cond_stage_model.") || t.has("conditioner.") || t.has("text_encoders."));
    let image = |family| Some(Role::Image { family, bundled });

    // Ideogram 4.6, sd.cpp's pair (`get_sd_version`, checked before every other
    // family there): the reference-image path 4.6 added. It also keeps Ideogram
    // 4's `embed_image_indicator`, so 4 is told apart only after it. Read off
    // leejet's Q8_0 GGUF and Comfy-Org's INT8 Ideogram 4 (bare names, 2026-12-10).
    if t.has("reference_latent_indicator.weight") && t.has("ref_latent_proj.weight") {
        return image(ImageFamily::Ideogram46);
    }
    if t.has("embed_image_indicator.weight") {
        return Some(Role::Unsupported(
            "an Ideogram 4 transformer (it needs a second, unconditional model; Ideogram 4.6 is the one yasdig runs)".into(),
        ));
    }

    // H3 Image is H3's transformer without the audio half: the video patch
    // projection and the text `condition_proj`, and no `audio_patch_proj` —
    // `classify` sends the video model (which has it) elsewhere first. sd.cpp's
    // own test for `VERSION_MINIMAX_H3_IMAGE`; read off Comfy-Org's INT8 header
    // (bare names, 2026-11-25).
    if t.has("video_patch_proj.weight") && t.has("condition_proj.weight") {
        return image(ImageFamily::MinimaxH3Image);
    }
    // FLUX.3, sd.cpp's own pair of markers (`model_loader.cpp`, checked
    // before every other family there too). First here as well: it keeps
    // `single_blocks`, which Flux.1's arm below would claim. `ref_time_in` is
    // the distilled Klein's flow-map timestep (`flux3.hpp`'s `flow_map`); the
    // base has none — read off both released GGUFs.
    if t.has("emb_in.image.weight") && t.has("txt_mode_blocks.0.q_proj.weight") {
        return image(if t.has("ref_time_in.in_layer.weight") {
            ImageFamily::Flux3Klein
        } else {
            ImageFamily::Flux3KleinBase
        });
    }
    // MOSS-Image, sd.cpp's pair (checked right after FLUX.3 there too).
    // Base and SFT share every tensor, so they are one family.
    if t.has("video_embedder.weight") && t.has("shared_block_modulation.weight") {
        return image(ImageFamily::MossImage);
    }
    // Iris, sd.cpp's pair: its text embedder's layer pool and the shared
    // modulation cores. Pixel space, so nothing here looks like a VAE.
    if t.has("y_embedder.layer_pool.weight") && t.has("modulation_cores.adaln_img.weight") {
        return image(ImageFamily::Iris);
    }
    if t.has("cap_embedder.0.weight") {
        return image(ImageFamily::ZImage);
    }
    // Krea 2's text-fusion projector, sd.cpp's own marker
    // (`model_loader.cpp:457`). Comfy's repackage spells it `txtfusion`,
    // diffusers `text_fusion`.
    if t.has("txtfusion.projector.weight") || t.has("text_fusion.projector.weight") {
        return image(ImageFamily::Krea2);
    }
    // Flux.2's shared modulation, which Flux.1 has per block instead. Ahead of
    // Flux.1's arm below, since Flux.2 keeps the `double_blocks` names.
    if t.has("double_stream_modulation_img.") {
        // sd.cpp's own split (`model_loader.cpp:642`): dev has 48 single blocks
        // and Klein fewer.
        if t.has("single_blocks.47.") {
            return Some(Role::Unsupported(
                "a Flux.2 dev transformer (its 24B Mistral text encoder doesn't fit beside it on a consumer card)".into(),
            ));
        }
        // Which Klein is which encoder it was trained on, and that is in the
        // file: `txt_in` takes three of the encoder's hidden layers
        // concatenated (`flux.hpp:160`), so its input width is three times the
        // encoder's.
        return match tensor(t, "txt_in.weight").map(|x| x.inner_dim(t.layout)) {
            Some(7680) => image(ImageFamily::Flux2Klein4b),
            Some(12288) => image(ImageFamily::Flux2Klein9b),
            Some(w) => Some(Role::Unknown(format!(
                "a Flux.2 transformer conditioned on {w}-wide text, which is neither Klein"
            ))),
            None => Some(Role::Unknown("a Flux.2 transformer with no readable txt_in".into())),
        };
    }
    // Qwen-Image 2.1: sd.cpp's own marker, the text input's norm. Its blocks
    // are single-stream (no `img_mod`), so the arm below never saw it; ahead
    // of it anyway, as in `get_sd_version`.
    if t.has("txt_in.text_norm.weight") {
        return image(ImageFamily::QwenImage21);
    }
    if t.has("transformer_blocks.0.img_mod.1.weight") {
        // Mage-Flow shares Qwen-Image's block naming and differs in its patch
        // width: `img_in` takes 128 channels where Qwen-Image takes 64.
        if tensor(t, "img_in.weight").map(|x| x.inner_dim(t.layout)) == Some(128) {
            return Some(Role::Unsupported("a Mage-Flow transformer".into()));
        }
        return image(ImageFamily::QwenImage);
    }
    if t.has("double_blocks.") || t.has("single_transformer_blocks.") {
        // The variants that keep Flux's layout and change what goes in: sd.cpp
        // tells them apart by `img_in`'s input width (`model_loader.cpp:589`)
        // and LongCat by its text projection. They need inputs this build
        // doesn't send (a mask, a control image), so they are named rather
        // than offered.
        if tensor(t, "txt_in.weight").map(|x| x.inner_dim(t.layout)) == Some(3584) {
            return Some(Role::Unsupported("a LongCat-Image transformer".into()));
        }
        return match tensor(t, "img_in.weight").map(|x| x.inner_dim(t.layout)) {
            // FLUX.1 Fill: the masked image and the mask go in beside the
            // noise. Runnable — but only for Extend (`ImageFamily::fill_only`).
            Some(384) => image(ImageFamily::FluxFill),
            Some(128) => Some(Role::Unsupported("a Flux Controls transformer".into())),
            Some(196) => Some(Role::Unsupported("a Flex.2 transformer".into())),
            // Dev and every finetune of it (Krea dev, Kontext) embed the
            // distilled guidance scale; schnell was distilled without it. The
            // same tensor sd.cpp keys its flow shift on
            // (`diffusion_engine.cpp:1320`).
            _ if t.has("guidance_in.") => image(ImageFamily::Flux),
            _ => image(ImageFamily::FluxSchnell),
        };
    }
    if t.has("input_blocks.") || t.has("unet.down_blocks.") {
        // The width the cross-attention keys are projected *from* is the text
        // encoder's: CLIP-L's 768 for SD 1.x, OpenCLIP-H's 1024 for SD 2.x, and
        // SDXL's two encoders concatenated to 2048. sd.cpp reads the text
        // encoder's token embedding instead, which only works while the encoder
        // is in the file — this also reads a bare UNet. `inner_dim` because
        // `to_k` is `[inner, context]` and so is rectangular; see [`Layout`].
        let context = tensor(t, "attn2.to_k.weight").map(|x| x.inner_dim(t.layout));
        return match context {
            Some(768) => image(ImageFamily::Sd1),
            Some(1024) => image(ImageFamily::Sd2),
            Some(2048) => image(ImageFamily::Sdxl),
            // SDXL's ADM label embedding, which neither SD 1 nor 2 has, for a
            // file whose attention keys weren't readable.
            _ if t.has("label_emb.") => image(ImageFamily::Sdxl),
            Some(w) => Some(Role::Unknown(format!(
                "a UNet conditioned on {w}-wide text, which is no SD family"
            ))),
            None => Some(Role::Unknown(
                "a UNet whose text-conditioning width could not be read".into(),
            )),
        };
    }
    None
}

/// Walk a directory tree and identify every model file in it.
///
/// Recursive, so the role subdirectories under `models/video/` are a convenience
/// for the person browsing them and not something this depends on: a flat folder
/// discovers exactly the same models. Unreadable files become
/// [`Role::Unknown`] rather than stopping the walk — a half-downloaded 8 GB
/// transformer is a normal thing to find here.
pub fn scan(dir: &Path) -> Vec<Found> {
    scan_excluding(dir, &[])
}

/// [`scan`], skipping the subtrees in `skip`.
///
/// For the image scan, which walks the whole models dir and must leave out the
/// folders that have scans of their own — the video dir, whose transformers
/// are the Video tab's, and the LoRA and upscaler dirs. Compared canonically,
/// so a `video_dir` written as an absolute path still matches the walk's
/// relative one.
pub fn scan_excluding(dir: &Path, skip: &[PathBuf]) -> Vec<Found> {
    let skip: Vec<PathBuf> = skip
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    let mut out = Vec::new();
    walk(dir, 0, &skip, &mut out);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Depth limit is a loop guard for symlinked directories, which people do use to
/// share one copy of a 7 GB encoder between projects.
const MAX_DEPTH: usize = 4;

fn walk(dir: &Path, depth: usize, skip: &[PathBuf], out: &mut Vec<Found>) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !skip.contains(&canon) {
                walk(&path, depth + 1, skip, out);
            }
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        let role = match ext.as_str() {
            "safetensors" | "gguf" | "ckpt" | "pt" | "pth" => identify(&path),
            // Only a tokenizer is listed. A model folder is full of other JSON
            // — configs, indexes, scheduler files — and every one of them as
            // an `Unknown` row in `doctor` would bury what matters.
            "json" => match identify(&path) {
                role @ Role::Tokenizer(_) => role,
                _ => continue,
            },
            _ => continue,
        };
        out.push(Found { path, role });
    }
}

/// What a file is, from its header — or from the memo, if the file hasn't
/// changed since it was last read.
///
/// The memo exists because the image scan now reads a header for every
/// checkpoint, and `Config::registry` runs on every request. An SDXL header is
/// ~2 500 tensor names of JSON, so twenty checkpoints is a parse per request
/// that tells us nothing new. Keyed on length *and* mtime rather than on the
/// path alone, so a download that finishes — same path, new length — is read
/// again: the scan's promise that a new file shows up without a restart is
/// what the memo must not break.
pub fn identify(path: &Path) -> Role {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use std::time::SystemTime;
    type Memo = HashMap<PathBuf, (u64, SystemTime, Role)>;
    static MEMO: LazyLock<Mutex<Memo>> = LazyLock::new(|| Mutex::new(HashMap::new()));

    let stamp = std::fs::metadata(path)
        .ok()
        .and_then(|m| Some((m.len(), m.modified().ok()?)));
    if let Some((len, mtime)) = stamp {
        if let Some((l, m, role)) = MEMO.lock().unwrap().get(path) {
            if (*l, *m) == (len, mtime) {
                return role.clone();
            }
        }
    }
    let json = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"));
    let read = if json { read_tokenizer(path) } else { read_tensors(path).map(|t| classify(&t)) };
    let role = match read {
        Ok(role) => role,
        // The message is kept: "is not JSON" and "too short" are what a
        // partial download looks like, and that is worth telling apart from
        // a file whose architecture we don't know.
        Err(e) => Role::Unknown(format!("could not be read ({e})")),
    };
    if let Some((len, mtime)) = stamp {
        MEMO.lock()
            .unwrap()
            .insert(path.to_path_buf(), (len, mtime, role.clone()));
    }
    role
}

/// A Hugging Face `tokenizer.json`'s kind, or [`Role::Unknown`] for any other
/// JSON — which the walk then leaves out.
///
/// The vocabulary size is what tells tokenizers apart, and the one sd.cpp
/// needs right: MOSS-Image loads any `--tokenizer` it is handed into Qwen3.5's
/// 248 320-row embedding. A 20 MB parse, once per file thanks to the memo in
/// [`identify`]; anything over 64 MB is not a tokenizer and isn't read.
fn read_tokenizer(path: &Path) -> Result<Role> {
    #[derive(serde::Deserialize)]
    struct File {
        model: Model,
    }
    #[derive(serde::Deserialize)]
    struct Model {
        #[serde(rename = "type")]
        kind: String,
        vocab: std::collections::HashMap<String, u32>,
    }
    const MAX: u64 = 64 << 20;
    if std::fs::metadata(path)?.len() > MAX {
        return Ok(Role::Unknown("a JSON file too large to be a tokenizer".into()));
    }
    let Ok(f) = serde_json::from_slice::<File>(&std::fs::read(path)?) else {
        return Ok(Role::Unknown("a JSON file that is not a tokenizer".into()));
    };
    Ok(match (f.model.kind.as_str(), f.model.vocab.len()) {
        ("BPE", 248_044) => Role::Tokenizer(TokenizerKind::Qwen35),
        (kind, n) => Role::Unknown(format!("a {kind} tokenizer with a {n}-entry vocabulary, which no family here uses")),
    })
}

/// Which half of a mixture-of-experts pair this file is, if the name says.
///
/// `Some(true)` for the high-noise expert, `Some(false)` for the low-noise one,
/// and **`None` when the filename doesn't say** — which is a real and common
/// case, not a defensive branch. This is the one classification that cannot come
/// from the header: the two experts have identical tensor names and identical
/// shapes and differ only in their weights, so the publisher's naming is the
/// only signal that exists. A file with no marker is therefore not assumed to be
/// either half; it becomes a [`VideoFamily::WanDense`] model instead, which runs
/// it alone rather than silently passing one expert as both.
///
/// All three spellings in circulation are accepted: `HighNoise` (QuantStack),
/// `high_noise` (Comfy-Org) and `high-noise`.
pub fn noise_marker(path: &Path) -> Option<bool> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let has = |stems: [&str; 3]| stems.iter().any(|s| name.contains(s));
    if has(["highnoise", "high_noise", "high-noise"]) {
        Some(true)
    } else if has(["lownoise", "low_noise", "low-noise"]) {
        Some(false)
    } else {
        None
    }
}

/// The filename its low-noise partner would have, for a high-noise file — and
/// the reverse.
///
/// Used to pair the two halves up, and when only one half has been downloaded,
/// to name the other one in the "still missing" list. That is the whole
/// download-checklist property: fetch either expert and the UI tells you the
/// exact filename of the one it is still waiting for.
pub fn moe_sibling(path: &Path, want_high: bool) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let (from, to): (&[&str], &str) = if want_high {
        (&["LowNoise", "lownoise", "low_noise", "low-noise"], "HighNoise")
    } else {
        (&["HighNoise", "highnoise", "high_noise", "high-noise"], "LowNoise")
    };
    for f in from {
        if name.contains(f) {
            // Keep the publisher's own separator style: swapping `low_noise`
            // for `HighNoise` would name a file nobody ships.
            let replacement = match *f {
                "low_noise" | "high_noise" => {
                    if want_high {
                        "high_noise"
                    } else {
                        "low_noise"
                    }
                }
                "low-noise" | "high-noise" => {
                    if want_high {
                        "high-noise"
                    } else {
                        "low-noise"
                    }
                }
                "lownoise" | "highnoise" => {
                    if want_high {
                        "highnoise"
                    } else {
                        "lownoise"
                    }
                }
                _ => to,
            };
            return path.with_file_name(name.replace(f, replacement));
        }
    }
    path.to_path_buf()
}

/// A file that parsed but matched nothing, or didn't parse at all — surfaced by
/// `doctor` so an unused 8 GB file in the models dir is visible rather than
/// silently ignored.
#[derive(Debug, Clone)]
pub struct Unrecognized {
    pub path: PathBuf,
    pub why: String,
}

/// What [`build`] produced, plus what it couldn't place.
#[derive(Debug, Clone, Default)]
pub struct Discovery {
    pub models: Vec<VideoModel>,
    pub unrecognized: Vec<Unrecognized>,
    /// Files that were identified but aren't a model on their own — the shared
    /// encoder, the VAEs, LoRAs. Kept for `doctor`, which is otherwise unable to
    /// explain why a folder with eight files in it produced two models.
    pub components: Vec<Found>,
}

/// Turn a scanned directory into video models.
///
/// The grouping rules, all of which follow from the family:
///
/// - a TI2V-5B takes the 2.2 VAE, everything else takes the 2.1 VAE;
/// - an A14B is a *pair*, so a low-noise expert claims the matching high-noise
///   file and the high-noise file is not listed on its own;
/// - every Wan family shares the one umt5 encoder, which is why it is picked
///   once here rather than per model.
///
/// When a component isn't in the folder, the model is still listed, pointing at
/// the conventional filename it would have. That is deliberate: `exists` comes
/// out false, the UI greys it out, and `doctor` prints the exact path it wants —
/// so a half-downloaded model is a checklist rather than a silence.
pub fn build(dir: &Path, found: &[Found]) -> Discovery {
    let mut d = Discovery::default();
    for f in found {
        match &f.role {
            Role::Dit(kind) => {
                if let Some(m) = model_for(f, kind, dir, found) {
                    d.models.push(m);
                }
            }
            Role::Unknown(why) => d.unrecognized.push(Unrecognized {
                path: f.path.clone(),
                why: why.clone(),
            }),
            Role::Unsupported(_) => d.unrecognized.push(Unrecognized {
                path: f.path.clone(),
                why: f.role.describe(),
            }),
            _ => d.components.push(f.clone()),
        }
    }
    d.models.sort_by(|a, b| a.name.cmp(&b.name));
    d
}

/// The separate files a video family runs with, picked from a scan: one per
/// [`VideoFamily::slots`] row, the first file that fits, or — for a part the
/// model can't run without — the conventional path in its role folder, so the
/// model lists greyed out and the missing path is also the instruction. An
/// optional part nobody has stays empty. [`image_components`]'s rule.
///
/// The VAE is picked by kind, which is what used to go wrong silently: H3 was
/// handed the Wan 2.2 VAE because there was no other.
pub fn video_components(family: VideoFamily, found: &[Found], dir: &Path) -> Vec<(&'static str, Option<PathBuf>)> {
    family
        .slots()
        .iter()
        .map(|slot| {
            // The conventional file first when it is here: LTX-2.3's and
            // 2.5's upscalers fit either, and only the name the catalog gave
            // each says which belongs to which. Then a GGUF over a
            // safetensors: Convert writes its copy beside the source,
            // and LTX-2.5's bf16 encoder ignored prompts its q8_0 copy followed.
            let fits = |f: &&Found| (slot.fits)(&f.role);
            let named = |f: &&Found| f.path.file_name().is_some_and(|n| n == slot.file);
            let gguf = |f: &&Found| f.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf"));
            let path = found
                .iter()
                .filter(fits)
                .find(named)
                .or_else(|| found.iter().filter(fits).find(gguf))
                .or_else(|| found.iter().find(fits))
                .map(|f| f.path.clone());
            let path = match path {
                Some(p) => Some(p),
                None if slot.optional => None,
                None => Some(dir.join(slot.dir).join(slot.file)),
            };
            (slot.key, path)
        })
        .collect()
}

/// One transformer to one `VideoModel`, or `None` when the file is part of
/// another model rather than a model itself.
fn model_for(f: &Found, kind: &DitKind, dir: &Path, found: &[Found]) -> Option<VideoModel> {
    let fill = |m: &mut VideoModel| {
        for (key, path) in video_components(m.family, found, dir) {
            m.set_part(key, path);
        }
    };
    let stem = f
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video-model")
        .to_string();

    let (family, name, high_noise) = match kind {
        DitKind::Wan22Ti2v5b => (VideoFamily::Wan22Ti2v5b, stem, None),
        DitKind::WanVace { .. } => (VideoFamily::Wan21Vace, stem, None),
        DitKind::MinimaxH3 => (VideoFamily::MinimaxH3, stem, None),
        DitKind::Ltx(LtxVersion::V23) => (VideoFamily::Ltx23, stem, None),
        DitKind::Ltx(LtxVersion::V25) => (VideoFamily::Ltx25, stem, None),
        DitKind::Wan22A14b => {
            let expert = |high: bool| {
                found.iter().find(|o| {
                    matches!(o.role, Role::Dit(DitKind::Wan22A14b))
                        && noise_marker(&o.path) == Some(high)
                })
            };
            match noise_marker(&f.path) {
                // The low-noise expert leads the entry and claims its partner:
                // whichever high-noise file is in the folder, or — when none has
                // been downloaded yet — the name it would have, so the pair
                // lists as one model missing one file.
                Some(false) => {
                    let high = expert(true)
                        .map(|o| o.path.clone())
                        .unwrap_or_else(|| moe_sibling(&f.path, true));
                    // Name the pair, not the half. `LowNoise` in the filename is
                    // an implementation detail of a thing the user thinks of as
                    // one model.
                    (VideoFamily::Wan22A14b, strip_noise_marker(&stem), Some(high))
                }
                // The high-noise expert is normally claimed by its partner. It
                // only leads when the low-noise half isn't here yet, and then it
                // points `diffusion_model` at the file still to be fetched.
                Some(true) => {
                    if expert(false).is_some() {
                        return None;
                    }
                    let mut m = VideoModel::discovered(
                        strip_noise_marker(&stem),
                        VideoFamily::Wan22A14b,
                        moe_sibling(&f.path, false),
                    );
                    m.high_noise_diffusion_model = Some(f.path.clone());
                    fill(&mut m);
                    m.description = Some(describe(kind, &f.path));
                    return Some(m);
                }
                // No marker: which expert this is isn't knowable, so it is not
                // treated as half of anything. Run alone it is a valid dense
                // model, and pairing it with something is a `[[video]]` entry —
                // a decision with information behind it, which this isn't.
                None => (VideoFamily::WanDense, stem, None),
            }
        }
        // A Wan transformer of some other width — a 2.1 T2V 14B or 1.3B. Dense,
        // on the 2.1 VAE, which is exactly what `WanDense` describes.
        DitKind::WanOther { .. } => (VideoFamily::WanDense, stem, None),
    };

    let mut m = VideoModel::discovered(name, family, f.path.clone());
    m.high_noise_diffusion_model = high_noise;
    // Wan 2.1 I2V wants a CLIP-Vision tower and 2.2 doesn't, which is why only
    // VACE's slots list one — and as optional, so a 2.2 model in the same
    // folder never reads as missing it.
    fill(&mut m);
    m.description = Some(describe(kind, &f.path));
    Some(m)
}

/// The separate files an image family runs with, picked from a scan.
///
/// `None` for a family that takes none — a UNet checkpoint is bundled, and so
/// is anything that carries its own VAE and encoder — and for a family that
/// isn't runnable yet. Otherwise every slot the family needs is filled: with
/// the file the scan found, or, when there isn't one, with the conventional
/// path inside the role folder it belongs in. That is `discover::build`'s rule
/// for video — the model is listed greyed out, and `doctor` and the error
/// print a path that is also the instruction.
///
/// The encoder is picked by **width**, not just by kind: Qwen3 comes in 0.6B
/// to 32B, and only the 2560-wide 4B conditions a Z-Image.
pub fn image_components(
    family: ImageFamily,
    bundled: bool,
    found: &[Found],
    models_dir: &Path,
) -> Option<Components> {
    // A bundled checkpoint has its own, and a slot on it is an override that
    // somebody picks — never one the scan helps itself to. A bare UNet was
    // never assembled (it would need CLIP-L and CLIP-G slots too) and still
    // isn't.
    if bundled || family.is_unet() || family.slots().is_empty() {
        return None;
    }
    let mut parts = Components::default();
    for slot in family.slots() {
        let path = found
            .iter()
            .find(|f| (slot.fits)(&f.role))
            .map(|f| f.path.clone())
            .unwrap_or_else(|| models_dir.join(slot.dir).join(slot.file));
        parts.set(slot.key, Some(path));
    }
    Some(parts)
}

/// Drop the expert marker from a pair's name.
fn strip_noise_marker(stem: &str) -> String {
    let mut s = stem.to_string();
    for m in [
        "-LowNoise", "_LowNoise", "-lownoise", "_low_noise", "-low-noise", "LowNoise", "low_noise",
    ] {
        s = s.replace(m, "");
    }
    // A marker in the middle leaves a doubled separator behind.
    s = s.replace("--", "-").replace("__", "_");
    let trimmed = s.trim_matches(['-', '_', ' ']).to_string();
    if trimmed.is_empty() {
        stem.to_string()
    } else {
        trimmed
    }
}

/// The one-line description a discovered model carries into the UI.
fn describe(kind: &DitKind, path: &Path) -> String {
    match kind {
        DitKind::Wan22Ti2v5b => "Wan 2.2 TI2V 5B — one dense transformer".to_string(),
        DitKind::Wan22A14b => match noise_marker(path) {
            Some(true) => "Wan 2.2 A14B high-noise expert".to_string(),
            Some(false) => "Wan 2.2 A14B — mixture-of-experts pair".to_string(),
            // Worth spelling out on the model itself: this is the case where the
            // file could be either expert and is being run on its own.
            None => "Wan 2.2 A14B expert, unpaired (the filename doesn't say                      which half; name both in a [[video]] entry to run them as a pair)"
                .to_string(),
        },
        DitKind::WanVace { dim } => format!("Wan VACE (width {dim}) — frames in, frames out"),
        DitKind::WanOther { dim } => format!("Wan transformer, width {dim} — dense"),
        DitKind::MinimaxH3 => "MiniMax H3".to_string(),
        DitKind::Ltx(v) => format!("{} — video with sound", v.label()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(names: &[(&str, &[u64])]) -> Tensors {
        Tensors {
            tensors: names
                .iter()
                .map(|(n, s)| TensorInfo {
                    name: n.to_string(),
                    shape: s.to_vec(),
                    dtype: "f16".into(),
                })
                .collect(),
            layout: Layout::PyTorch,
            arch: None,
            version: None,
        }
    }

    #[test]
    fn the_five_b_is_told_from_the_a14b_by_width() {
        let five = t(&[
            ("blocks.0.cross_attn.norm_k.weight", &[3072]),
            ("blocks.0.self_attn.q.weight", &[3072, 3072]),
        ]);
        let big = t(&[
            ("blocks.0.cross_attn.norm_k.weight", &[5120]),
            ("blocks.0.self_attn.q.weight", &[5120, 5120]),
        ]);
        assert_eq!(classify(&five), Role::Dit(DitKind::Wan22Ti2v5b));
        assert_eq!(classify(&big), Role::Dit(DitKind::Wan22A14b));
    }

    #[test]
    fn a_vae_survives_the_trip_through_gguf() {
        // The regression the convert tab found in its first minute. sd.cpp's
        // exporter has only four dimensions to work with, so the 5-D Conv3d
        // weight `[16, 16, 1, 1, 1]` comes back as `[1, 1, 1, 256]` — the
        // element count kept, the 16 no longer readable anywhere in it. Reading
        // the width off the one-dimensional bias instead is proof against that
        // *and* against the layout flip, and it is what the real converted file
        // classifies by: before this, `wan_2.1_vae-f16.gguf` came back as "a VAE
        // whose latent width could not be read".
        let converted = Tensors {
            tensors: vec![
                TensorInfo {
                    name: "vae.decoder.conv1.weight".into(),
                    shape: vec![3, 3, 3, 16],
                    dtype: "f16".into(),
                },
                TensorInfo {
                    name: "vae.conv2.weight".into(),
                    shape: vec![1, 1, 1, 256],
                    dtype: "f16".into(),
                },
                TensorInfo {
                    name: "vae.conv2.bias".into(),
                    shape: vec![16],
                    dtype: "f32".into(),
                },
            ],
            layout: Layout::Ggml,
            arch: None,
            version: None,
        };
        assert_eq!(classify(&converted), Role::Vae(VaeKind::Wan21));
    }

    #[test]
    fn the_vae_width_still_reads_without_a_bias() {
        // The fallback has to keep working: a safetensors VAE whose biases were
        // stripped still has the square weight to read.
        let no_bias = t(&[
            ("decoder.conv1.weight", &[96]),
            ("conv2.weight", &[48, 48, 1, 1, 1]),
        ]);
        assert_eq!(classify(&no_bias), Role::Vae(VaeKind::Wan22));
    }

    #[test]
    fn vace_wins_over_the_width_rule() {
        // A VACE checkpoint is also a Wan transformer of some width; the control
        // blocks are the thing that decides what it can do.
        let vace = t(&[
            ("blocks.0.cross_attn.norm_k.weight", &[1536]),
            ("blocks.0.self_attn.q.weight", &[1536, 1536]),
            ("vace_blocks.0.after_proj.weight", &[1536, 1536]),
        ]);
        assert_eq!(classify(&vace), Role::Dit(DitKind::WanVace { dim: 1536 }));
    }

    #[test]
    fn the_two_vaes_are_told_apart_by_latent_width() {
        let v21 = t(&[("decoder.conv1.weight", &[96]), ("conv2.weight", &[16, 16, 1, 1, 1])]);
        let v22 = t(&[("decoder.conv1.weight", &[160]), ("conv2.weight", &[48, 48, 1, 1, 1])]);
        assert_eq!(classify(&v21), Role::Vae(VaeKind::Wan21));
        assert_eq!(classify(&v22), Role::Vae(VaeKind::Wan22));
    }

    #[test]
    fn an_encoder_is_not_a_vae_despite_both_having_one() {
        // Both start their tensor names with `encoder.`, which is exactly the
        // collision that makes filename matching look reasonable until it isn't.
        let umt5 = t(&[
            ("encoder.block.0.layer.0.SelfAttention.q.weight", &[4096, 4096]),
            ("encoder.block.0.layer.1.DenseReluDense.wi_0.weight", &[10240, 4096]),
        ]);
        assert_eq!(classify(&umt5), Role::Umt5);
    }

    #[test]
    fn the_file_called_minimax_h3_is_a_qwen_encoder() {
        // The real one from models/video/: 2054 tensors, a causal LM plus a
        // vision tower. Named for a video model, and not one.
        let qwen = t(&[
            ("model.embed_tokens.weight", &[151936, 5120]),
            ("model.layers.0.self_attn.q_proj.weight", &[8192, 2560]),
            ("model.layers.0.self_attn.q_norm.weight", &[128]),
            ("model.norm.weight", &[5120]),
            ("visual.patch_embed.proj.weight", &[1152, 3, 2, 16, 16]),
        ]);
        assert_eq!(classify(&qwen), Role::Llm(LlmKind::Qwen3Vl { dim: 5120 }));
    }

    #[test]
    fn a_lora_is_not_the_model_it_patches() {
        let lora = t(&[
            ("blocks.0.cross_attn.norm_k.weight.lora_down.weight", &[32, 5120]),
            ("blocks.0.cross_attn.norm_k.weight.lora_up.weight", &[5120, 32]),
        ]);
        assert_eq!(classify(&lora), Role::Lora(LoraBase::Wan(Some(5120))));
    }

    /// A Wan LoRA is placed by its width: the 5B's never reaches a 14B, a
    /// Wan 2.1 14B one fits every 14B family, and none is an image LoRA.
    #[test]
    fn a_wan_lora_fits_the_video_models_of_its_width() {
        use crate::config::VideoFamily as V;
        let at = |w: u64| match classify(&t(&[(
            "diffusion_model.blocks.0.self_attn.q.lora_down.weight",
            &[32, w],
        ), ("diffusion_model.blocks.0.cross_attn.k.lora_down.weight", &[32, w])])) {
            Role::Lora(b) => b,
            other => panic!("{other:?}"),
        };
        let five = at(3072);
        assert!(five.fits_video(V::Wan22Ti2v5b) && !five.fits_video(V::Wan22A14b));
        let big = at(5120);
        assert!(big.fits_video(V::Wan22A14b) && big.fits_video(V::Wan21Vace) && !big.fits_video(V::Wan22Ti2v5b));
        assert!(!big.fits_video(V::MinimaxH3));
        assert!(at(1536).fits_video(V::WanDense) && !at(1536).fits_video(V::Wan22A14b));
        assert!(!big.fits(ImageFamily::Krea2));
        assert!(LoraBase::Unknown.fits_video(V::MinimaxH3));
    }

    /// drbaph's pruned DMD turbo, keys and shapes off its header: an H3 LoRA,
    /// for H3 alone. larryvrh's original names the same layers bare, which
    /// sd.cpp would load and apply none of. Hunyuan Video's refiner is
    /// `individual_token_refiner`, never H3's.
    #[test]
    fn an_h3_lora_fits_h3_only_and_needs_its_prefix() {
        use crate::config::VideoFamily as V;
        let dmd = t(&[
            ("diffusion_model.blocks.0.adaln_proj.linear.lora_A.weight", &[16, 8]),
            ("diffusion_model.blocks.0.attn.qkv_proj.lora_A.weight", &[192, 5376]),
            ("diffusion_model.token_refiner.blocks.0.attn.qkv_proj.lora_A.weight", &[192, 5376]),
        ]);
        assert_eq!(classify(&dmd), Role::Lora(LoraBase::MinimaxH3));
        assert!(LoraBase::MinimaxH3.fits_video(V::MinimaxH3));
        assert!(!LoraBase::MinimaxH3.fits_video(V::Wan22A14b) && !LoraBase::MinimaxH3.fits(ImageFamily::Flux));

        let bare = t(&[
            ("blocks.0.attn.qkv_proj.lora_A.weight", &[64, 5376]),
            ("token_refiner.blocks.0.attn.qkv_proj.lora_A.weight", &[64, 5376]),
        ]);
        assert!(matches!(classify(&bare), Role::Unknown(why) if why.contains("prefix")));

        let hunyuan = t(&[(
            "transformer.txt_in.individual_token_refiner.blocks.0.self_attn_qkv.lora_A.weight",
            &[32, 3072],
        )]);
        assert_ne!(classify(&hunyuan), Role::Lora(LoraBase::MinimaxH3));
    }

    /// LyCORIS carries the base model's tensor names exactly as a LoRA does, so
    /// this one would classify as a Wan transformer without its own marker — and
    /// then be offered for conversion and counted as a model.
    #[test]
    fn a_lycoris_is_still_a_lora() {
        let loha = t(&[
            ("blocks.0.cross_attn.norm_k.weight", &[5120, 5120]),
            ("blocks.0.cross_attn.norm_k.hada_w1_a", &[32, 5120]),
            ("blocks.0.cross_attn.norm_k.hada_w1_b", &[5120, 32]),
        ]);
        assert!(matches!(classify(&loha), Role::Lora(LoraBase::Wan(_))));

        let lokr = t(&[
            ("blocks.0.cross_attn.norm_k.weight", &[5120, 5120]),
            ("blocks.0.cross_attn.norm_k.lokr_w1", &[64, 64]),
            ("blocks.0.cross_attn.norm_k.lokr_w2", &[80, 80]),
        ]);
        assert!(matches!(classify(&lokr), Role::Lora(LoraBase::Wan(_))));
    }

    /// One case per LoRA in the models dir, keys and shapes as they are on disk,
    /// plus the spellings the other trainers use for the families here.
    #[test]
    fn a_lora_names_the_base_it_patches() {
        let base = |names: &[(&str, &[u64])]| match classify(&t(names)) {
            Role::Lora(b) => b,
            other => panic!("not a LoRA: {other:?}"),
        };
        // `hand 5.5`: metadata says SD 1, the cross-attention says SDXL.
        assert_eq!(
            base(&[
                ("lora_te1_text_model_encoder_layers_0_mlp_fc1.lora_down.weight", &[128, 768]),
                ("lora_unet_input_blocks_4_1_transformer_blocks_0_attn2_to_k.lora_down.weight", &[128, 2048]),
            ]),
            LoraBase::Image(ImageFamily::Sdxl)
        );
        // `dark`: diffusers block names, self-attention only, two text encoders.
        assert_eq!(
            base(&[
                ("lora_te1_text_model_encoder_layers_0_self_attn_k_proj.lora_down.weight", &[16, 768]),
                ("lora_te2_text_model_encoder_layers_0_self_attn_k_proj.lora_down.weight", &[16, 1280]),
                ("lora_unet_down_blocks_1_attentions_0_transformer_blocks_0_attn1_to_k.lora_down.weight", &[16, 640]),
            ]),
            LoraBase::Image(ImageFamily::Sdxl)
        );
        assert_eq!(
            base(&[("lora_unet_down_blocks_1_attentions_0_transformer_blocks_0_attn2_to_k.lora_down.weight", &[8, 768])]),
            LoraBase::Image(ImageFamily::Sd1)
        );
        assert_eq!(
            base(&[("lora_te_text_model_encoder_layers_0_self_attn_k_proj.lora_down.weight", &[8, 1024])]),
            LoraBase::Image(ImageFamily::Sd2)
        );
        // The Krea 2 one: peft's lora_A/lora_B under sd.cpp's own names.
        assert_eq!(
            base(&[
                ("diffusion_model.blocks.0.attn.wq.lora_A.weight", &[32, 6144]),
                ("diffusion_model.txtfusion.refiner_blocks.0.attn.wq.lora_A.weight", &[32, 2560]),
            ]),
            LoraBase::Image(ImageFamily::Krea2)
        );
        // FLUX.3: its own stacks win over the `single_blocks` and
        // `*_stream_modulations` that would send it to the Flux test, in both
        // spellings; and it fits Klein and the base alike, nothing else.
        for flux3 in [
            "diffusion_model.txt_mode_blocks.0.q_proj.lora_A.weight",
            "lora_unet_content_mode_blocks_image_0_q_proj.lora_down.weight",
        ] {
            let b = base(&[(flux3, &[16, 3072]), ("diffusion_model.single_blocks.3.q_proj.lora_A.weight", &[16, 3072])]);
            assert_eq!(b, LoraBase::Image(ImageFamily::Flux3Klein), "{flux3}");
            assert!(b.fits(ImageFamily::Flux3Klein) && b.fits(ImageFamily::Flux3KleinBase));
            assert!(!b.fits(ImageFamily::Flux) && !b.fits(ImageFamily::Flux2Klein4b));
        }
        for zimage in [
            "diffusion_model.layers.0.attention.to_q.lora_A.weight",
            "lora_unet_layers_0_attention_qkv.lora_down.weight",
            "diffusion_model.layers.3.feed_forward.w1.lora_A.weight",
        ] {
            assert_eq!(base(&[(zimage, &[16, 3840])]), LoraBase::Image(ImageFamily::ZImage), "{zimage}");
        }
        // Each reaches a block Flux.2 Klein 4B — the other 3072-wide Flux —
        // doesn't have: Klein stops at double block 4 and single block 19.
        for flux in [
            "lora_unet_double_blocks_18_img_attn_qkv.lora_down.weight",
            "transformer.single_transformer_blocks.37.attn.to_q.lora_A.weight",
            "transformer.transformer_blocks.18.attn.add_q_proj.lora_A.weight",
        ] {
            assert_eq!(base(&[(flux, &[16, 3072])]), LoraBase::Image(ImageFamily::Flux), "{flux}");
        }
        assert_eq!(
            base(&[
                ("transformer_blocks.0.attn.add_q_proj.lora_A.weight", &[16, 3072]),
                ("transformer_blocks.0.img_mlp.net.0.proj.lora_A.weight", &[16, 3072]),
            ]),
            LoraBase::Image(ImageFamily::QwenImage)
        );
        assert_eq!(base(&[("mystery.lora_down.weight", &[4, 4])]), LoraBase::Unknown);
        // lodestones' MOSS-Image DMD LoRA, off its header, and kohya's spelling.
        assert_eq!(
            base(&[
                ("diffusion_model.layers.0.proj.q.lora_down.weight", &[128, 3072]),
                ("diffusion_model.layers.0.proj.ffn_up_gate.lora_down.weight", &[128, 3072]),
            ]),
            LoraBase::Image(ImageFamily::MossImage)
        );
        assert_eq!(
            base(&[("lora_unet_layers_0_proj_ffn_up_gate.lora_down.weight", &[128, 3072])]),
            LoraBase::Image(ImageFamily::MossImage)
        );
    }

    /// Flux.1 and every Flux.2 share `double_blocks`, so a Flux LoRA is placed
    /// by its width and, at 3072, by which blocks it patches.
    #[test]
    fn a_flux_lora_is_placed_by_width_and_blocks() {
        let base = |names: &[(&str, &[u64])]| match classify(&t(names)) {
            Role::Lora(b) => b,
            other => panic!("{other:?}"),
        };
        let qkv = "diffusion_model.double_blocks.0.img_attn.qkv.lora_A.weight";
        // Flux.2 dev's turbo LoRA, off its header: 6144 wide.
        assert_eq!(
            base(&[("diffusion_model.single_blocks.0.linear1.lora_A.weight", &[256, 6144])]),
            LoraBase::Other("Flux.2 dev")
        );
        assert_eq!(base(&[(qkv, &[16, 4096])]), LoraBase::Image(ImageFamily::Flux2Klein9b));
        // 3072 wide and patching a stream modulation: Klein 4B.
        assert_eq!(
            base(&[(qkv, &[16, 3072]), ("diffusion_model.double_stream_modulation_img.lin.lora_A.weight", &[16, 3072])]),
            LoraBase::Image(ImageFamily::Flux2Klein4b)
        );
        // A per-block modulation is Flux.1's, in either spelling.
        assert_eq!(
            base(&[(qkv, &[16, 3072]), ("diffusion_model.double_blocks.0.img_mod.lin.lora_A.weight", &[16, 3072])]),
            LoraBase::Image(ImageFamily::Flux)
        );
        assert_eq!(
            base(&[(qkv, &[16, 3072]), ("lora_unet_single_blocks_0_modulation_lin.lora_down.weight", &[16, 3072])]),
            LoraBase::Image(ImageFamily::Flux)
        );
        // Only blocks both have: offered everywhere rather than guessed.
        assert_eq!(
            base(&[(qkv, &[16, 3072]), ("diffusion_model.single_blocks.3.linear1.lora_A.weight", &[16, 3072])]),
            LoraBase::Unknown
        );
        // A double-block search must not read a single block's number: 37 is a
        // Flux.1 single block, and there is no double block 37 to have found.
        assert_eq!(
            block_index(
                &t(&[("transformer.single_transformer_blocks.37.attn.to_q.lora_A.weight", &[16, 3072])]),
                &["transformer_blocks."]
            ),
            None
        );
        // And a Flux LoRA fits schnell as well as dev, and nothing else.
        let flux = LoraBase::Image(ImageFamily::Flux);
        assert!(flux.fits(ImageFamily::Flux));
        assert!(flux.fits(ImageFamily::FluxSchnell));
        assert!(!flux.fits(ImageFamily::Flux2Klein4b));
    }

    #[test]
    fn only_a_lora_for_the_family_fits_it() {
        let sdxl = LoraBase::Image(ImageFamily::Sdxl);
        assert!(sdxl.fits(ImageFamily::Sdxl));
        assert!(!sdxl.fits(ImageFamily::ZImage));
        assert!(!sdxl.fits(ImageFamily::Sd1));
        assert!(!LoraBase::Wan(Some(5120)).fits(ImageFamily::Sdxl));
        assert!(LoraBase::Unknown.fits(ImageFamily::ZImage));
    }

    #[test]
    fn an_unknown_file_says_so_rather_than_guessing() {
        let junk = t(&[("something.weight", &[8])]);
        assert!(matches!(classify(&junk), Role::Unknown(_)));
    }

    /// The three UNet families differ in the width of the text they attend to,
    /// and a bundled checkpoint's VAE must not pull it into the VAE branch —
    /// its `decoder.…conv2` tensors are exactly what that branch looks for.
    #[test]
    fn a_unet_is_told_apart_by_its_text_width_and_its_vae_does_not_leak() {
        let unet = |context: u64| {
            t(&[
                ("model.diffusion_model.input_blocks.0.0.weight", &[320, 4, 3, 3]),
                (
                    "model.diffusion_model.output_blocks.3.1.transformer_blocks.0.attn2.to_k.weight",
                    &[640, context],
                ),
                ("first_stage_model.decoder.conv_in.weight", &[512, 4, 3, 3]),
                ("first_stage_model.decoder.up.0.block.0.conv2.bias", &[128]),
                ("cond_stage_model.transformer.text_model.final_layer_norm.weight", &[768]),
            ])
        };
        for (context, family) in [
            (768, ImageFamily::Sd1),
            (1024, ImageFamily::Sd2),
            (2048, ImageFamily::Sdxl),
        ] {
            assert_eq!(
                classify(&unet(context)),
                Role::Image { family, bundled: true },
                "context width {context}"
            );
        }
        assert!(matches!(classify(&unet(512)), Role::Unknown(_)));
    }

    /// A five-dimensional tensor (QuantStack's Wan 2.2 5B patch embedding)
    /// reads with its extra dimensions folded into the fourth, as sd.cpp
    /// loads it — it used to fail the whole file.
    #[test]
    fn a_gguf_tensor_past_four_dimensions_is_folded() {
        let mut b = Vec::new();
        b.extend_from_slice(b"GGUF");
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&1u64.to_le_bytes()); // tensors
        b.extend_from_slice(&0u64.to_le_bytes()); // metadata keys
        let name = b"patch_embedding.weight";
        b.extend_from_slice(&(name.len() as u64).to_le_bytes());
        b.extend_from_slice(name);
        b.extend_from_slice(&5u32.to_le_bytes());
        for d in [2u64, 2, 1, 48, 3072] {
            b.extend_from_slice(&d.to_le_bytes());
        }
        b.extend_from_slice(&0u32.to_le_bytes()); // f32
        b.extend_from_slice(&0u64.to_le_bytes()); // offset
        let path = std::env::temp_dir().join(format!("yasdig-5d-{}.gguf", std::process::id()));
        std::fs::write(&path, &b).unwrap();
        let got = read_gguf(&mut std::fs::File::open(&path).unwrap());
        let _ = std::fs::remove_file(&path);
        assert_eq!(got.unwrap().tensors[0].shape, [2, 2, 1, 48 * 3072]);
    }

    /// `inner_dim` rather than a guess at which end of the shape to read: the
    /// same `to_k` quantized to GGUF is stored the other way round.
    #[test]
    fn a_gguf_unet_reads_the_same_width() {
        let mut g = t(&[
            ("model.diffusion_model.input_blocks.0.0.weight", &[3, 3, 4, 320]),
            ("input_blocks.4.1.transformer_blocks.0.attn2.to_k.weight", &[2048, 640]),
        ]);
        g.layout = Layout::Ggml;
        assert_eq!(
            classify(&g),
            Role::Image { family: ImageFamily::Sdxl, bundled: false }
        );
    }

    #[test]
    fn the_dits_are_named_by_their_own_markers() {
        let z = t(&[("cap_embedder.0.weight", &[3840, 2560]), ("layers.0.attention.qkv.weight", &[11520, 3840])]);
        assert_eq!(
            classify(&z),
            Role::Image { family: ImageFamily::ZImage, bundled: false }
        );
        let qwen = t(&[
            ("transformer_blocks.0.img_mod.1.weight", &[18432, 3072]),
            ("img_in.weight", &[3072, 64]),
        ]);
        assert_eq!(
            classify(&qwen),
            Role::Image { family: ImageFamily::QwenImage, bundled: false }
        );
        // Dev and its finetunes (Krea dev, Kontext — whose tensors are dev's
        // exactly) embed the distilled guidance; schnell doesn't.
        let flux = |guidance: bool| {
            let mut rows: Vec<(&str, &[u64])> =
                vec![("double_blocks.0.img_attn.qkv.weight", &[9216, 3072]), ("img_in.weight", &[3072, 64])];
            if guidance {
                rows.push(("guidance_in.in_layer.weight", &[3072, 256]));
            }
            t(&rows)
        };
        assert_eq!(
            classify(&flux(true)),
            Role::Image { family: ImageFamily::Flux, bundled: false }
        );
        assert_eq!(
            classify(&flux(false)),
            Role::Image { family: ImageFamily::FluxSchnell, bundled: false }
        );
        // Flux.2 keeps `double_blocks` and adds a shared modulation; which Klein
        // is `txt_in`'s input width, three times the encoder's. These widths are
        // off the released files' headers.
        let klein = |txt: u64, single: &'static str| {
            t(&[
                ("double_stream_modulation_img.lin.weight", &[18432, 3072]),
                ("double_blocks.0.img_attn.qkv.weight", &[9216, 3072]),
                (single, &[27648, 3072]),
                ("txt_in.weight", &[3072, txt]),
            ])
        };
        let single = "single_blocks.19.linear1.weight";
        assert_eq!(
            classify(&klein(7680, single)),
            Role::Image { family: ImageFamily::Flux2Klein4b, bundled: false }
        );
        assert_eq!(
            classify(&klein(12288, single)),
            Role::Image { family: ImageFamily::Flux2Klein9b, bundled: false }
        );
        match classify(&klein(15360, "single_blocks.47.linear1.weight")) {
            Role::Unsupported(what) => assert!(what.contains("Flux.2 dev"), "{what}"),
            other => panic!("{other:?}"),
        }
        let mut gguf = klein(7680, single);
        gguf.layout = Layout::Ggml;
        for x in &mut gguf.tensors {
            x.shape.reverse();
        }
        assert_eq!(
            classify(&gguf),
            Role::Image { family: ImageFamily::Flux2Klein4b, bundled: false }
        );
        let krea = t(&[("blocks.0.attn.wq.weight", &[6144, 6144]), ("txtfusion.projector.weight", &[1, 12])]);
        assert_eq!(
            classify(&krea),
            Role::Image { family: ImageFamily::Krea2, bundled: false }
        );
        // FLUX.3, by the names in the released Q4_K GGUFs (no prefix) and with
        // sd.cpp's: Klein carries `ref_time_in`, its base doesn't. Both have
        // `single_blocks`, which must not make either a Flux.1.
        let flux3 = |prefix: &str, distilled: bool| {
            let mut names = vec![
                format!("{prefix}emb_in.image.weight"),
                format!("{prefix}emb_in.image_cond.weight"),
                format!("{prefix}txt_mode_blocks.0.q_proj.weight"),
                format!("{prefix}content_mode_blocks.image.0.q_proj.weight"),
                format!("{prefix}single_blocks.0.q_proj.weight"),
                format!("{prefix}early_stream_modulations.txt.lin.weight"),
            ];
            if distilled {
                names.push(format!("{prefix}ref_time_in.in_layer.weight"));
            }
            let names: Vec<(&str, &[u64])> = names.iter().map(|n| (n.as_str(), &[3072u64, 3072][..])).collect();
            classify(&t(&names))
        };
        for prefix in ["", "model.diffusion_model."] {
            assert_eq!(flux3(prefix, true), Role::Image { family: ImageFamily::Flux3Klein, bundled: false });
            assert_eq!(flux3(prefix, false), Role::Image { family: ImageFamily::Flux3KleinBase, bundled: false });
        }
        // FLUX.1 Fill: Flux's layout with a 384-wide `img_in` — runnable, for
        // Extend only. The other width variants still need inputs this build
        // doesn't send.
        let fill = t(&[("double_blocks.0.img_attn.qkv.weight", &[9216, 3072]), ("img_in.weight", &[3072, 384])]);
        assert_eq!(classify(&fill), Role::Image { family: ImageFamily::FluxFill, bundled: false });
        assert!(ImageFamily::FluxFill.fill_only() && !ImageFamily::Flux.fill_only());
        let controls = t(&[("double_blocks.0.img_attn.qkv.weight", &[9216, 3072]), ("img_in.weight", &[3072, 128])]);
        assert!(matches!(classify(&controls), Role::Unsupported(_)));
    }

    /// LTX-2's every part, off the names in unsloth's and Lightricks'
    /// releases (read 2026-11-07). The transformer's `adaln_single` alone is
    /// PixArt's too; its audio patchifier is what makes it LTX.
    #[test]
    fn every_ltx_part_is_told_apart_and_by_release() {
        let dit = |extra: &[&str]| {
            let mut names = vec![
                "adaln_single.emb.timestep_embedder.linear_1.bias".to_string(),
                "audio_patchify_proj.weight".to_string(),
                "transformer_blocks.0.attn2.to_k.weight".to_string(),
            ];
            names.extend(extra.iter().map(|s| s.to_string()));
            let names: Vec<(&str, &[u64])> = names.iter().map(|n| (n.as_str(), &[4096u64][..])).collect();
            classify(&t(&names))
        };
        assert_eq!(dit(&["transformer_blocks.0.ff.net.0.proj.bias"]), Role::Dit(DitKind::Ltx(LtxVersion::V23)));
        assert_eq!(dit(&["keyframes_abs_pos_embedding"]), Role::Dit(DitKind::Ltx(LtxVersion::V25)));
        // The file that started this, in the image root: never an SDXL.
        let pixart = t(&[
            ("model.diffusion_model.adaln_single.emb.timestep_embedder.linear_1.bias", &[4096]),
            ("model.diffusion_model.transformer_blocks.0.attn2.to_k.weight", &[4096, 4096]),
        ]);
        assert!(matches!(classify(&pixart), Role::Unsupported(w) if w.contains("PixArt")));

        let versioned = |names: &[&str], v: Option<&str>| {
            let names: Vec<(&str, &[u64])> = names.iter().map(|n| (*n, &[128u64][..])).collect();
            let mut t = t(&names);
            t.version = v.map(str::to_string);
            classify(&t)
        };
        let vae = [
            "decoder.conv_in.conv.weight",
            "decoder.up_blocks.0.res_blocks.0.conv2.conv.weight",
            "encoder.down_blocks.0.res_blocks.0.conv1.conv.weight",
            "per_channel_statistics.mean-of-means",
        ];
        assert_eq!(versioned(&vae, Some("2.3.0")), Role::Vae(VaeKind::Ltx(Some(LtxVersion::V23))));
        assert_eq!(versioned(&vae, Some("2.5.0")), Role::Vae(VaeKind::Ltx(Some(LtxVersion::V25))));
        assert_eq!(versioned(&vae, None), Role::Vae(VaeKind::Ltx(None)));
        let diffusion_decoder = ["decoder.diff_blocks.0.attn.qkv.weight", "decoder.t_embedder.mlp.0.weight", "per_channel_statistics.mean-of-means"];
        assert!(matches!(versioned(&diffusion_decoder, Some("2.5.0")), Role::Unsupported(w) if w.contains("conv")));
        // The audio VAE has the LDM layout, and must not read as one.
        let audio = [
            "audio_vae.decoder.conv_in.weight",
            "audio_vae.decoder.mid.block_1.conv1.weight",
            "audio_vae.per_channel_statistics.mean-of-means",
            "vocoder.conv_pre.weight",
        ];
        assert_eq!(versioned(&audio, Some("2.5.0")), Role::AudioVae(AudioVaeKind::Ltx(Some(LtxVersion::V25))));
        let upscaler = ["initial_conv.weight", "res_blocks.0.conv1.weight", "upsampler.0.weight", "post_upsample_res_blocks.0.conv1.weight", "final_conv.weight"];
        assert_eq!(versioned(&upscaler, None), Role::LatentUpscaler);
        let connectors = ["text_embedding_projection.video_aggregate_embed.weight", "text_embedding_projection.audio_aggregate_embed.weight"];
        assert_eq!(versioned(&connectors, None), Role::EmbeddingsConnectors);

        // Gemma 3 by its GGUF architecture; Lightricks' Gemma 4 by its
        // layer scalars and the projection inside; a stock Gemma 4 is
        // named, never offered.
        let mut gemma3 = t(&[("token_embd.weight", &[3840, 262208]), ("blk.0.attn_q.weight", &[3840, 4096]), ("output_norm.weight", &[3840])]);
        gemma3.arch = Some("gemma3".into());
        gemma3.layout = Layout::Ggml;
        assert_eq!(classify(&gemma3), Role::Llm(LlmKind::Gemma3 { dim: 3840 }));
        let gemma4 = |proj: bool| {
            let mut names = vec![
                ("model.embed_tokens.weight", &[262144u64, 3840][..]),
                ("model.layers.0.self_attn.q_proj.weight", &[4096, 3840][..]),
                ("model.layers.0.self_attn.q_norm.weight", &[256][..]),
                ("model.layers.0.pre_feedforward_layernorm.weight", &[3840][..]),
                ("model.layers.0.layer_scalar", &[1][..]),
                ("model.norm.weight", &[3840][..]),
            ];
            if proj {
                names.push(("text_embedding_projection.video_aggregate_embed.weight", &[4096, 188160][..]));
            }
            classify(&t(&names))
        };
        assert_eq!(gemma4(true), Role::Llm(LlmKind::Gemma4Ltx { dim: 3840 }));
        assert!(matches!(gemma4(false), Role::Unknown(w) if w.contains("projection")));

        // A release's slots take only its own parts, or one that doesn't say.
        let fits = |f: VideoFamily, key: &str, r: &Role| f.slots().iter().any(|s| s.key == key && (s.fits)(r));
        let v23 = Role::Vae(VaeKind::Ltx(Some(LtxVersion::V23)));
        assert!(fits(VideoFamily::Ltx23, "vae", &v23) && !fits(VideoFamily::Ltx25, "vae", &v23));
        assert!(fits(VideoFamily::Ltx25, "vae", &Role::Vae(VaeKind::Ltx(None))));
        let h3_audio = Role::AudioVae(AudioVaeKind::MinimaxH3);
        assert!(!fits(VideoFamily::Ltx25, "audio_vae", &h3_audio) && fits(VideoFamily::MinimaxH3, "audio_vae", &h3_audio));
        assert!(!fits(VideoFamily::Ltx25, "llm", &Role::Llm(LlmKind::Gemma3 { dim: 3840 })));
        assert!(!fits(VideoFamily::Ltx23, "llm", &Role::Llm(LlmKind::Gemma4Ltx { dim: 3840 })));
        assert_eq!(VideoFamily::Ltx23.align_frames(34), 33);
        assert_eq!(VideoFamily::Ltx25.align_frames(121), 121);
        assert_eq!(VideoFamily::Ltx25.align_size(720), 736);
        // Hunyuan Video carries Flux's `double_blocks` and must not be read as a
        // Flux.
        let hunyuan = t(&[
            ("double_blocks.0.img_attn_qkv.weight", &[9216, 3072]),
            ("txt_in.individual_token_refiner.blocks.0.adaLN_modulation.1.weight", &[6144, 3072]),
        ]);
        assert!(matches!(classify(&hunyuan), Role::Unsupported(_)));
    }

    /// An LDM VAE by latent width, and not a Wan VAE despite sharing its
    /// `decoder.`/`conv2.` names.
    #[test]
    fn an_image_vae_is_told_by_its_latent_width() {
        let vae = |two_z: u64| {
            t(&[
                ("decoder.conv_in.weight", &[512, two_z / 2, 3, 3]),
                ("decoder.mid.block_1.conv2.bias", &[512]),
                ("encoder.conv_out.bias", &[two_z]),
            ])
        };
        assert_eq!(classify(&vae(8)), Role::ImageVae(ImageVaeKind::Sd));
        assert_eq!(classify(&vae(32)), Role::ImageVae(ImageVaeKind::Flux));
        assert_eq!(classify(&vae(64)), Role::ImageVae(ImageVaeKind::Flux2));
        // Black Forest Labs ship the Flux.2 VAE in diffusers' layout, whose
        // `mid_block` once sent it down the Wan branch as 512 channels wide.
        let diffusers = t(&[
            ("decoder.conv_in.weight", &[512, 32, 3, 3]),
            ("decoder.mid_block.resnets.0.conv2.bias", &[512]),
            ("encoder.conv_out.bias", &[64]),
        ]);
        assert_eq!(classify(&diffusers), Role::ImageVae(ImageVaeKind::Flux2));
    }

    /// A DiT is only offered once it has both halves: a recipe, since the
    /// user's settings are SDXL's, and the parts it is assembled from. Turning
    /// a family on without either is what this refuses.
    #[test]
    fn a_runnable_dit_has_a_recipe_and_its_parts() {
        let dir = Path::new("/m");
        for f in ImageFamily::ALL {
            if !f.runnable() || f.is_unet() {
                continue;
            }
            assert!(f.recipe().steps.is_some(), "{f:?} is runnable with no recipe");
            let parts = image_components(f, false, &[], dir);
            assert!(parts.is_some(), "{f:?} is runnable with no components");
        }
    }

    /// Found parts are used; a missing one is named at the conventional path
    /// inside its role folder. And the encoder is picked by width — a Qwen3 of
    /// the wrong size is not Z-Image's.
    #[test]
    fn a_z_image_takes_the_right_encoder_or_names_where_it_goes() {
        let dir = Path::new("/m");
        let found = [
            Found {
                path: dir.join("misc/ae.safetensors"),
                role: Role::ImageVae(ImageVaeKind::Flux),
            },
            Found {
                path: dir.join("big_qwen.safetensors"),
                role: Role::Llm(LlmKind::Qwen3 { dim: 4096 }),
            },
        ];
        let c = image_components(ImageFamily::ZImage, false, &found, dir).unwrap();
        assert_eq!(c.vae, Some(dir.join("misc/ae.safetensors")));
        assert_eq!(c.llm, Some(dir.join("text_encoders/qwen_3_4b.safetensors")));
        // Bundled needs nothing, whatever the family.
        assert_eq!(image_components(ImageFamily::ZImage, true, &found, dir), None);
    }

    /// LTX-2.5's encoder: the card's file first; without it a GGUF (a copy
    /// Convert made of the bf16) over the bf16 it was made from.
    #[test]
    fn a_part_prefers_the_cards_file_then_a_gguf() {
        let dir = Path::new("/v");
        let enc = |name: &str| Found {
            path: dir.join("text_encoders").join(name),
            role: Role::Llm(LlmKind::Gemma4Ltx { dim: 3840 }),
        };
        let llm = |found: &[Found]| {
            video_components(VideoFamily::Ltx25, found, dir)
                .into_iter()
                .find(|(k, _)| *k == "llm")
                .and_then(|(_, p)| p)
                .unwrap()
        };
        let bf16 = "gemma4-12b-with-proj-ltx-2.5-bf16.safetensors";
        let q8 = "gemma4-12b-with-proj-ltx-2.5-bf16-q8_0.gguf";
        let card = "LTX-2.5-gemma4-12b-text-encoder-Q4_K_M.gguf";
        assert_eq!(llm(&[enc(bf16), enc(q8)]), dir.join("text_encoders").join(q8));
        assert_eq!(llm(&[enc(bf16), enc(q8), enc(card)]), dir.join("text_encoders").join(card));
        assert_eq!(llm(&[enc(bf16)]), dir.join("text_encoders").join(bf16));
    }

    #[test]
    fn a_qwen3_encoder_is_read_in_either_spelling() {
        let hf = t(&[
            ("model.embed_tokens.weight", &[151936, 2560]),
            ("model.layers.0.self_attn.q_norm.weight", &[128]),
            ("model.norm.weight", &[2560]),
        ]);
        assert_eq!(classify(&hf), Role::Llm(LlmKind::Qwen3 { dim: 2560 }));
        let gguf = t(&[
            ("token_embd.weight", &[2560, 151936]),
            ("blk.0.attn_q_norm.weight", &[128]),
            ("output_norm.weight", &[2560]),
        ]);
        assert_eq!(classify(&gguf), Role::Llm(LlmKind::Qwen3 { dim: 2560 }));
    }

    /// Three Qwens condition three families, and sd.cpp loads whichever it is
    /// handed into the architecture the *diffusion* model asks for. The shapes
    /// here are off the released files' headers.
    #[test]
    fn each_qwen_encoder_is_told_apart() {
        // A Qwen3-VL in the flat layout sd.cpp loads: `q_norm` and a vision
        // tower.
        let qwen3vl = t(&[
            ("model.embed_tokens.weight", &[151936, 2560]),
            ("model.layers.0.self_attn.q_proj.weight", &[4096, 2560]),
            ("model.layers.0.self_attn.q_norm.weight", &[128]),
            ("model.norm.weight", &[2560]),
            ("visual.blocks.0.attn.qkv.weight", &[3072, 1024]),
        ]);
        assert_eq!(classify(&qwen3vl), Role::Llm(LlmKind::Qwen3Vl { dim: 2560 }));
        // Comfy's Krea 2 encoder, off its header: the same model with the
        // language half nested under `language_model.`, which sd.cpp has no
        // rename for. It failed on every layer as "not in model metadata", so
        // it must not fill a slot.
        let nested = t(&[
            ("model.language_model.embed_tokens.weight", &[151936, 2560]),
            ("model.language_model.layers.0.self_attn.q_proj.weight", &[4096, 2560]),
            ("model.language_model.layers.0.self_attn.q_norm.weight", &[128]),
            ("model.language_model.norm.weight", &[2560]),
            ("model.visual.blocks.0.attn.qkv.weight", &[3072, 1024]),
        ]);
        match classify(&nested) {
            Role::Unknown(why) => assert!(why.contains("GGUF"), "{why}"),
            other => panic!("{other:?}"),
        }
        // Qwen-Image's: no `q_norm`, which is Qwen2.5.
        let qwen25 = t(&[
            ("model.embed_tokens.weight", &[152064, 3584]),
            ("model.layers.0.self_attn.q_proj.weight", &[3584, 3584]),
            ("model.norm.weight", &[3584]),
            ("visual.blocks.0.attn.qkv.weight", &[3840, 1280]),
        ]);
        assert_eq!(classify(&qwen25), Role::Llm(LlmKind::Qwen25Vl { dim: 3584 }));
        // A text-only GGUF of Qwen3-VL has Qwen3's tensor names exactly; only
        // `general.architecture` says which it is.
        let gguf = |arch: &str| Tensors {
            arch: Some(arch.into()),
            layout: Layout::Ggml,
            ..t(&[
                ("token_embd.weight", &[2560, 151936]),
                ("blk.0.attn_q.weight", &[2560, 4096]),
                ("blk.0.attn_q_norm.weight", &[128]),
                ("output_norm.weight", &[2560]),
            ])
        };
        assert_eq!(classify(&gguf("qwen3vl")), Role::Llm(LlmKind::Qwen3Vl { dim: 2560 }));
        assert_eq!(classify(&gguf("qwen3")), Role::Llm(LlmKind::Qwen3 { dim: 2560 }));
        assert_eq!(classify(&gguf("qwen2vl")), Role::Llm(LlmKind::Qwen25Vl { dim: 2560 }));
        assert!(matches!(classify(&gguf("llama")), Role::Unknown(_)));
    }

    /// Iris-3B's released `model.safetensors` (fp32, no prefix): read as Iris,
    /// and runnable with an encoder alone — it has no VAE to wait for.
    #[test]
    fn iris_is_read_and_needs_only_its_encoder() {
        let dit = t(&[
            ("blocks.0.attn.q_proj_x.weight", &[2560, 2560]),
            ("modulation_cores.adaln_img.weight", &[15360, 2560]),
            ("pixel_embedder.proj.weight", &[16, 3]),
            ("y_embedder.layer_pool.weight", &[1, 12]),
        ]);
        assert_eq!(classify(&dit), Role::Image { family: ImageFamily::Iris, bundled: false });
        assert!(ImageFamily::Iris.slots().iter().all(|s| s.key != "vae"));
        assert!(ImageFamily::Iris.slots().iter().any(|s| (s.fits)(&Role::Llm(LlmKind::Qwen3Vl { dim: 2560 }))));
    }

    /// Qwen-Image 2.1's parts, off the released headers: leejet's GGUF (no
    /// prefix, single-stream blocks with no `img_mod`), Comfy-Org's VAE (Wan's
    /// layout at 64 channels) and turbo LoRA (whose `img_mlp` Qwen-Image's
    /// arm would claim), and Qwen's Qwen3-VL-8B.
    #[test]
    fn qwen_image_21_and_its_parts_are_read() {
        let dit = Tensors {
            layout: Layout::Ggml,
            ..t(&[
                ("img_in.weight", &[64, 4096]),
                ("transformer_blocks.0.attn.to_q.weight", &[4096, 4096]),
                ("transformer_blocks.0.img_mlp.gate_up.weight", &[4096, 24576]),
                ("txt_in.in_layer.weight", &[4096, 4096]),
                ("txt_in.text_norm.weight", &[4096]),
            ])
        };
        assert_eq!(classify(&dit), Role::Image { family: ImageFamily::QwenImage21, bundled: false });
        let vae = t(&[
            ("conv2.bias", &[64]),
            ("conv2.weight", &[64, 64, 1, 1, 1]),
            ("decoder.conv1.weight", &[1152, 64, 1, 3, 3]),
            ("encoder.conv1.weight", &[96, 4, 1, 3, 3]),
        ]);
        assert_eq!(classify(&vae), Role::Vae(VaeKind::QwenImage21));
        let lora = t(&[
            ("diffusion_model.transformer_blocks.0.attn.to_q.lora_down.weight", &[145, 4096]),
            ("diffusion_model.transformer_blocks.0.img_mlp.gate_up.lora_down.weight", &[190, 4096]),
        ]);
        assert_eq!(classify(&lora), Role::Lora(LoraBase::Image(ImageFamily::QwenImage21)));
        // Three 4096-wide encoders, three families, no crossing.
        let fits = |f: ImageFamily, r: Role| f.slots().iter().any(|s| s.key == "llm" && (s.fits)(&r));
        let vl8 = Role::Llm(LlmKind::Qwen3Vl { dim: 4096 });
        assert!(fits(ImageFamily::QwenImage21, vl8.clone()));
        assert!(!fits(ImageFamily::Flux2Klein9b, vl8.clone()));
        assert!(!fits(ImageFamily::MossImage, vl8));
        assert!(!fits(ImageFamily::QwenImage21, Role::Llm(LlmKind::Qwen3 { dim: 4096 })));
        assert!(!fits(ImageFamily::QwenImage21, Role::Llm(LlmKind::Qwen35 { dim: 4096 })));
        // Nor do the VAEs: Qwen-Image's Wan 2.1 is not 2.1's.
        let vae_fits = |f: ImageFamily, r: Role| f.slots().iter().any(|s| s.key == "vae" && (s.fits)(&r));
        assert!(!vae_fits(ImageFamily::QwenImage21, Role::Vae(VaeKind::Wan21)));
        assert!(!vae_fits(ImageFamily::QwenImage, Role::Vae(VaeKind::QwenImage21)));
    }

    /// Ideogram 4.6 off leejet's Q8_0 GGUF (bare names, GGML order), and
    /// Ideogram 4 — which 4.6 keeps every marker of — named, not run.
    #[test]
    fn ideogram_46_is_read_and_ideogram_4_is_named() {
        let four = [
            ("embed_image_indicator.weight", &[4608u64, 2][..]),
            ("input_proj.weight", &[128, 4608]),
            ("layers.0.attention.qkv.weight", &[4608, 13824]),
            ("llm_cond_proj.weight", &[53248, 4608]),
        ];
        let mut six = four.to_vec();
        six.push(("ref_latent_proj.weight", &[512, 4608]));
        six.push(("reference_latent_indicator.weight", &[4608, 2]));
        let dit = Tensors { layout: Layout::Ggml, ..t(&six) };
        assert_eq!(classify(&dit), Role::Image { family: ImageFamily::Ideogram46, bundled: false });
        assert!(matches!(classify(&Tensors { layout: Layout::Ggml, ..t(&four) }), Role::Unsupported(w) if w.contains("Ideogram 4 ")));
        // Qwen-Image 2.1's encoder and the Klein/MOSS VAE.
        let fits = |key: &str, r: Role| ImageFamily::Ideogram46.slots().iter().any(|s| s.key == key && (s.fits)(&r));
        assert!(fits("llm", Role::Llm(LlmKind::Qwen3Vl { dim: 4096 })));
        assert!(!fits("llm", Role::Llm(LlmKind::Qwen3 { dim: 4096 })));
        assert!(fits("vae", Role::ImageVae(ImageVaeKind::Flux2)));
        assert!(ImageFamily::Ideogram46.takes_references() && ImageFamily::Ideogram46.runnable());
    }

    /// MOSS-Image's parts, off the released files' headers: leejet's SFT GGUF
    /// (no prefix) and unsloth's Qwen3.5-9B, whose first block is linear
    /// attention, so `.attn_q` matches only as part of `attn_qkv`.
    #[test]
    fn moss_image_and_its_qwen35_are_read() {
        let dit = t(&[
            ("video_embedder.weight", &[128, 3072]),
            ("shared_block_modulation.weight", &[3072, 18432]),
            ("text_embedder.proj.weight", &[4096, 3072]),
            ("layers.0.proj.qkv.weight", &[3072, 9216]),
        ]);
        assert_eq!(classify(&dit), Role::Image { family: ImageFamily::MossImage, bundled: false });
        // Comfy-Org's INT8 convrot repack: the same names, plus a scale and a
        // quantization record beside each linear (off its released header).
        let int8 = t(&[
            ("video_embedder.weight", &[128, 3072]),
            ("shared_block_modulation.weight", &[3072, 18432]),
            ("layers.0.proj.qkv.weight", &[3072, 9216]),
            ("layers.0.proj.qkv.weight_scale", &[9216]),
            ("layers.0.proj.qkv.comfy_quant", &[60]),
            ("layers.0.comfy_attention.config", &[30]),
        ]);
        assert_eq!(classify(&int8), Role::Image { family: ImageFamily::MossImage, bundled: false });
        let gguf = Tensors {
            arch: Some("qwen35".into()),
            layout: Layout::Ggml,
            ..t(&[
                ("token_embd.weight", &[4096, 248320]),
                ("blk.0.attn_qkv.weight", &[4096, 8192]),
                ("blk.0.ssm_a", &[32]),
                ("output_norm.weight", &[4096]),
            ])
        };
        assert_eq!(classify(&gguf), Role::Llm(LlmKind::Qwen35 { dim: 4096 }));
        // A safetensors has no architecture string and does have Qwen3's
        // `q_norm` on its full-attention layers; the linear ones decide.
        let hf = t(&[
            ("model.embed_tokens.weight", &[248320, 4096]),
            ("model.layers.0.linear_attn.in_proj_qkv.weight", &[8192, 4096]),
            ("model.layers.3.self_attn.q_proj.weight", &[8192, 4096]),
            ("model.layers.3.self_attn.q_norm.weight", &[256]),
            ("model.norm.weight", &[4096]),
        ]);
        assert_eq!(classify(&hf), Role::Llm(LlmKind::Qwen35 { dim: 4096 }));
    }

    /// H3's two VAEs, off Comfy-Org's headers. The video one has a
    /// convolutional encoder with `conv2`, which the Wan arm would claim.
    #[test]
    fn the_h3_vaes_are_their_own() {
        let video = t(&[
            ("decoder.register_tokens", &[1, 4, 2048]),
            ("decoder.x_embedder.weight", &[2048, 24]),
            ("encoder.down.0.block.0.conv2.bias", &[128]),
            ("encoder.down.0.block.0.conv2.weight", &[128, 128, 3, 3, 3]),
        ]);
        assert_eq!(classify(&video), Role::Vae(VaeKind::MinimaxH3));
        let audio = t(&[
            ("dec_in_proj.weight", &[2048, 32, 1]),
            ("decoder.activation_post.act.alpha", &[8]),
            ("decoder.resblocks.0.convs2.0.weight", &[512, 512, 3]),
            ("encoder.block.0.weight", &[64, 1, 7]),
        ]);
        assert_eq!(classify(&audio), Role::AudioVae(AudioVaeKind::MinimaxH3));
    }

    /// H3 Image off Comfy-Org's headers (2026-11-25): the transformer is H3's
    /// without `audio_patch_proj`, the VAE the video one's markers at 1024
    /// wide. Neither is mistaken for its video twin, nor the twin for it, and
    /// the two VAEs don't fill each other's slot.
    #[test]
    fn h3_image_is_not_h3_video() {
        let image_dit = t(&[
            ("video_patch_proj.weight", &[5376, 96]),
            ("video_patch_proj.bias", &[5376]),
            ("condition_proj.weight", &[5376, 5120]),
            ("token_refiner.blocks.0.attn.qkv_proj.weight", &[21504, 5376]),
            ("blocks.0.attn.qkv_proj.weight", &[21504, 5376]),
            ("final_layer.video_out.weight", &[576, 5376]),
        ]);
        assert_eq!(classify(&image_dit), Role::Image { family: ImageFamily::MinimaxH3Image, bundled: false });
        let video_dit = t(&[
            ("video_patch_proj.weight", &[5376, 96]),
            ("audio_patch_proj.weight", &[5376, 64]),
            ("condition_proj.weight", &[5376, 5120]),
        ]);
        assert_eq!(classify(&video_dit), Role::Dit(DitKind::MinimaxH3));

        let vae = |w: u64| {
            t(&[
                ("decoder.register_tokens", &[1, 4, w]),
                ("decoder.x_embedder.weight", &[w, 24]),
                ("decoder.x_embedder.bias", &[w]),
                ("encoder.down.0.block.0.conv2.weight", &[128, 128, 3, 3, 3]),
            ])
        };
        let image_vae = classify(&vae(1024));
        let video_vae = classify(&vae(2048));
        assert_eq!(image_vae, Role::Vae(VaeKind::MinimaxH3Image));
        assert_eq!(video_vae, Role::Vae(VaeKind::MinimaxH3));
        let image_slot = |r: &Role| ImageFamily::MinimaxH3Image.slots().iter().any(|s| s.key == "vae" && (s.fits)(r));
        let video_slot = |r: &Role| VideoFamily::MinimaxH3.slots().iter().any(|s| s.key == "vae" && (s.fits)(r));
        assert!(image_slot(&image_vae) && !image_slot(&video_vae));
        assert!(video_slot(&video_vae) && !video_slot(&image_vae));

        // One encoder for both H3s, and no other image family takes it.
        let te = Role::Llm(LlmKind::Qwen3Vl { dim: 5120 });
        for f in ImageFamily::ALL {
            let takes = f.slots().iter().any(|s| s.key == "llm" && (s.fits)(&te));
            assert_eq!(takes, f == ImageFamily::MinimaxH3Image, "{f:?}");
        }
        assert!(VideoFamily::MinimaxH3.slots().iter().any(|s| s.key == "llm" && (s.fits)(&te)));
    }

    /// A tokenizer is found by what it holds, and any other JSON in a model
    /// folder is left out of the scan rather than listed as unknown.
    #[test]
    fn a_tokenizer_json_is_a_part_and_other_json_is_skipped() {
        let dir = std::env::temp_dir().join(format!("yasdig-disc-tok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let vocab: Vec<String> = (0..248_044).map(|i| format!("\"t{i}\":{i}")).collect();
        let tok = format!(r#"{{"version":"1.0","model":{{"type":"BPE","vocab":{{{}}},"merges":[]}}}}"#, vocab.join(","));
        std::fs::write(dir.join("tokenizer.json"), tok).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"model_type":"qwen3"}"#).unwrap();
        let small = r#"{"model":{"type":"BPE","vocab":{"a":0}}}"#;
        std::fs::write(dir.join("other_tokenizer.json"), small).unwrap();
        let found = scan(&dir);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].role, Role::Tokenizer(TokenizerKind::Qwen35));
        assert!(matches!(identify(&dir.join("other_tokenizer.json")), Role::Unknown(_)));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// leejet's GGUF of H3's encoder, off its header: Hugging Face names, no
    /// `general.architecture`, and no final norm — its width is the layers'.
    #[test]
    fn the_h3_encoder_without_a_final_norm_is_read() {
        let te = t(&[
            ("model.embed_tokens.weight", &[5120, 151936]),
            ("model.layers.0.input_layernorm.weight", &[5120]),
            ("model.layers.0.self_attn.q_norm.weight", &[128]),
            ("model.layers.0.self_attn.q_proj.weight", &[5120, 8192]),
            ("visual.blocks.0.attn.qkv.weight", &[1152, 3456]),
        ]);
        assert_eq!(classify(&te), Role::Llm(LlmKind::Qwen3Vl { dim: 5120 }));
    }

    /// Flux.1's two encoders. T5-XXL is umt5's shape with a smaller
    /// vocabulary, which is the whole difference, in either container.
    #[test]
    fn flux_encoders_are_named_and_t5_is_not_umt5() {
        let t5 = |vocab: u64| {
            t(&[
                ("encoder.block.0.layer.0.SelfAttention.q.weight", &[4096, 4096]),
                ("shared.weight", &[vocab, 4096]),
            ])
        };
        assert_eq!(classify(&t5(32128)), Role::T5xxl);
        assert_eq!(classify(&t5(256384)), Role::Umt5);
        // city96's GGUF, llama.cpp's names.
        let mut gguf = t(&[("enc.blk.0.attn_q.weight", &[4096, 4096]), ("token_embd.weight", &[4096, 32128])]);
        gguf.layout = Layout::Ggml;
        gguf.arch = Some("t5encoder".into());
        assert_eq!(classify(&gguf), Role::T5xxl);
        let clip = |w: u64| {
            t(&[
                ("text_model.encoder.layers.0.self_attn.q_proj.weight", &[w, w]),
                ("text_model.final_layer_norm.weight", &[w]),
            ])
        };
        assert_eq!(classify(&clip(768)), Role::ClipL);
        assert!(matches!(classify(&clip(1280)), Role::Unsupported(_)));
    }

    /// Every slot of every family names a file a role could fill. A slot
    /// whose `fits` matched nothing would leave a model forever greyed out.
    #[test]
    fn every_slot_is_fillable() {
        let roles = [
            Role::ImageVae(ImageVaeKind::Sd),
            Role::ImageVae(ImageVaeKind::Flux),
            Role::ImageVae(ImageVaeKind::Flux2),
            Role::Vae(VaeKind::Wan21),
            Role::Vae(VaeKind::QwenImage21),
            Role::Vae(VaeKind::MinimaxH3Image),
            Role::ClipL,
            Role::T5xxl,
            Role::Llm(LlmKind::Qwen3 { dim: 2560 }),
            Role::Llm(LlmKind::Qwen3 { dim: 4096 }),
            Role::Llm(LlmKind::Qwen3Vl { dim: 2560 }),
            Role::Llm(LlmKind::Qwen3Vl { dim: 4096 }),
            Role::Llm(LlmKind::Qwen25Vl { dim: 3584 }),
            Role::Llm(LlmKind::Qwen35 { dim: 4096 }),
            Role::Llm(LlmKind::Qwen3Vl { dim: 5120 }),
            Role::Tokenizer(TokenizerKind::Qwen35),
        ];
        for f in ImageFamily::ALL {
            for s in f.slots() {
                assert!(roles.iter().any(|r| (s.fits)(r)), "{f:?}'s {} fits nothing", s.key);
            }
        }
        // And the encoders don't cross: Klein 9B's is not Z-Image's, and
        // Krea 2's Qwen3-VL is not Klein 4B's Qwen3 of the same width.
        let fits = |f: ImageFamily, r: &Role| f.slots().iter().any(|s| s.key == "llm" && (s.fits)(r));
        assert!(!fits(ImageFamily::ZImage, &Role::Llm(LlmKind::Qwen3 { dim: 4096 })));
        assert!(!fits(ImageFamily::Flux2Klein4b, &Role::Llm(LlmKind::Qwen3Vl { dim: 2560 })));
        assert!(fits(ImageFamily::Flux2Klein4b, &Role::Llm(LlmKind::Qwen3 { dim: 2560 })));
        // Qwen3.5-9B and Qwen3-8B are both 4096 wide, and neither fits the
        // other's family.
        assert!(!fits(ImageFamily::Flux2Klein9b, &Role::Llm(LlmKind::Qwen35 { dim: 4096 })));
        assert!(!fits(ImageFamily::MossImage, &Role::Llm(LlmKind::Qwen3 { dim: 4096 })));
        assert!(fits(ImageFamily::MossImage, &Role::Llm(LlmKind::Qwen35 { dim: 4096 })));
    }

    #[test]
    fn a_square_dim_reads_the_same_in_either_layout() {
        // The point of using square tensors: safetensors stores [out, in] and
        // GGUF stores [in, out], and this must not care.
        let a = t(&[("blocks.0.self_attn.q.weight", &[5120, 5120])]);
        assert_eq!(a.square_dim("self_attn.q.weight"), Some(5120));
        // A rectangular one is refused rather than read off the wrong end.
        let b = t(&[("blocks.0.self_attn.q.weight", &[10240, 5120])]);
        assert_eq!(b.square_dim("self_attn.q.weight"), None);
    }

    #[test]
    fn the_moe_pair_is_named_from_the_filename_and_only_there() {
        let low = Path::new("/m/Wan2.2-I2V-A14B-LowNoise-Q4_K_M.gguf");
        let high = Path::new("/m/Wan2.2-I2V-A14B-HighNoise-Q4_K_M.gguf");
        assert_eq!(noise_marker(low), Some(false));
        assert_eq!(noise_marker(high), Some(true));
        assert_eq!(moe_sibling(low, true), high);
        assert_eq!(moe_sibling(high, false), low);
        // The publisher's separator style survives the swap.
        let snake = Path::new("/m/wan2.2_t2v_low_noise_14B_fp8.safetensors");
        assert_eq!(
            moe_sibling(snake, true),
            Path::new("/m/wan2.2_t2v_high_noise_14B_fp8.safetensors")
        );
    }

    #[test]
    fn an_unmarked_expert_is_run_alone_rather_than_paired_with_itself() {
        // The real file that prompted this: a civitai repackaging of a Wan 2.2
        // I2V A14B expert whose name says nothing about which half it is.
        // Treating it as a pair would pass one file as both experts.
        let path = std::path::PathBuf::from("/m/wan22I2vA14bScaledFp8_v10_3169009.safetensors");
        assert_eq!(noise_marker(&path), None);
        let found = vec![Found {
            path: path.clone(),
            role: Role::Dit(DitKind::Wan22A14b),
        }];
        let d = build(Path::new("/m"), &found);
        assert_eq!(d.models.len(), 1);
        let m = &d.models[0];
        assert_eq!(m.family, VideoFamily::WanDense);
        assert_eq!(m.high_noise_diffusion_model, None);
        assert_eq!(m.diffusion_model, path);
    }

    #[test]
    fn a_marked_pair_becomes_one_model_and_a_lone_half_names_the_other() {
        let low = std::path::PathBuf::from("/m/Wan2.2-I2V-A14B-LowNoise-Q4_K_M.gguf");
        let high = std::path::PathBuf::from("/m/Wan2.2-I2V-A14B-HighNoise-Q4_K_M.gguf");
        let dit = |p: &std::path::Path| Found {
            path: p.to_path_buf(),
            role: Role::Dit(DitKind::Wan22A14b),
        };

        // Both halves present: one model, not two.
        let d = build(Path::new("/m"), &[dit(&low), dit(&high)]);
        assert_eq!(d.models.len(), 1);
        assert_eq!(d.models[0].family, VideoFamily::Wan22A14b);
        assert_eq!(d.models[0].diffusion_model, low);
        assert_eq!(d.models[0].high_noise_diffusion_model, Some(high.clone()));
        // Named for the model, not for the half that happened to lead.
        assert!(!d.models[0].name.to_lowercase().contains("lownoise"));

        // Only the high half downloaded: still one model, and it names the file
        // still to fetch — which is the download-checklist property.
        let d = build(Path::new("/m"), &[dit(&high)]);
        assert_eq!(d.models.len(), 1);
        assert_eq!(d.models[0].diffusion_model, low);
        assert_eq!(d.models[0].high_noise_diffusion_model, Some(high));
    }

    #[test]
    fn a_missing_component_is_named_where_it_should_go() {
        // Nothing in the folder but the transformer: the VAE and encoder it
        // needs are still listed, under the role directory they belong in, so
        // `doctor` prints a path that is also an instruction.
        let dit = Found {
            path: PathBuf::from("/m/diffusion_models/wan5b.safetensors"),
            role: Role::Dit(DitKind::Wan22Ti2v5b),
        };
        let d = build(Path::new("/m"), &[dit]);
        let m = &d.models[0];
        assert_eq!(m.vae, PathBuf::from("/m/vae/wan2.2_vae.safetensors"));
        assert_eq!(
            m.t5xxl,
            Some(PathBuf::from("/m/text_encoders/umt5-xxl-encoder-Q8_0.gguf"))
        );
    }

    /// H3 takes its own VAE, never the Wan 2.2 one it was once handed, and
    /// its audio VAE is optional: absent, it is left empty rather than named
    /// as missing.
    #[test]
    fn h3_is_assembled_from_its_own_parts() {
        let f = |p: &str, role: Role| Found { path: PathBuf::from(p), role };
        let found = [
            f("/m/diffusion_models/h3.gguf", Role::Dit(DitKind::MinimaxH3)),
            f("/m/vae/wan2.2_vae.safetensors", Role::Vae(VaeKind::Wan22)),
            f("/m/vae/h3_vae.safetensors", Role::Vae(VaeKind::MinimaxH3)),
            f("/m/te/qwen32.gguf", Role::Llm(LlmKind::Qwen3Vl { dim: 5120 })),
        ];
        let d = build(Path::new("/m"), &found);
        let m = &d.models[0];
        assert_eq!(m.vae, PathBuf::from("/m/vae/h3_vae.safetensors"));
        assert_eq!(m.llm, Some(PathBuf::from("/m/te/qwen32.gguf")));
        assert_eq!(m.audio_vae, None);
        assert_eq!(m.t5xxl, None);
        assert!(m.validate().is_ok());
        assert!(m.missing().iter().all(|p| !p.ends_with("minimax_h3_audio_vae_fp32.safetensors")));
    }

    #[test]
    fn a_pair_is_named_for_the_model_not_the_half() {
        assert_eq!(
            strip_noise_marker("Wan2.2-I2V-A14B-LowNoise-Q4_K_M"),
            "Wan2.2-I2V-A14B-Q4_K_M"
        );
    }

    #[test]
    fn a_safetensors_header_round_trips() {
        let dir = std::env::temp_dir().join(format!("yasdig-disc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tiny.safetensors");
        let json = br#"{"__metadata__":{"x":"y"},"encoder.block.0.layer.0.SelfAttention.q.weight":{"dtype":"F16","shape":[8,8],"data_offsets":[0,128]}}"#;
        let mut buf = (json.len() as u64).to_le_bytes().to_vec();
        buf.extend_from_slice(json);
        buf.extend_from_slice(&[0u8; 128]);
        std::fs::write(&path, &buf).unwrap();

        let t = read_tensors(&path).unwrap();
        // __metadata__ is not a tensor and must not be counted as one.
        assert_eq!(t.tensors.len(), 1);
        assert_eq!(classify(&t), Role::Umt5);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_truncated_file_is_unreadable_rather_than_misread() {
        let dir = std::env::temp_dir().join(format!("yasdig-disc-t-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("partial.safetensors");
        // A header length that promises far more than the file holds — what an
        // interrupted download looks like.
        let mut buf = 4096u64.to_le_bytes().to_vec();
        buf.extend_from_slice(b"{}");
        std::fs::write(&path, &buf).unwrap();
        assert!(read_tensors(&path).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}

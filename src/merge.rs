//! Merging two image models into a third, the way A1111 and Forge's
//! *Checkpoint merger* does, without leaving the app.
//!
//! A merge is elementwise arithmetic on tensors that have the same name and
//! shape in both files, so it needs no ML runtime at all: read a tensor from
//! each, combine, write, next. That is done here, natively and one tensor at a
//! time, so even a 20B Qwen-Image is never resident — the largest tensor in any
//! family we run is a few hundred MB as f32.
//!
//! Two modes, which are the two anyone uses:
//!
//! - **Weighted sum**: `A + α(B − A)`, i.e. `(1 − α)A + αB`. Symmetric up to
//!   `α ↔ 1 − α`; what's *not* symmetric is that anything only A has (its VAE,
//!   its text encoder, a tensor B lacks) comes from A. That's what Forge's form
//!   never said, and why swapping the two "changed the result".
//! - **Add difference**: `A + α(B − C)`, where C is the model B was fine-tuned
//!   from. `B − C` is what the fine-tune learned; A gets α of it.
//!
//! ## Only floats are merged here; quantized files are unpacked first
//!
//! The merge reads f32, f16 and bf16. Anything else — a GGUF at q8_0 or q4_K, an
//! fp8 safetensors — goes through sd-cli's own `-M convert --type f16` first
//! ([`Plan::unpack`]), which dequantizes with ggml's `to_float`
//! (`convert_tensor`, `model_loader.cpp`), the same code that runs the file. A
//! scaled-fp8 input then has its scales folded ([`crate::foldscale`]), exactly as
//! Convert does. Unpacking can't bring back what quantizing threw away, and a
//! quantized *result* is rounded again; the page says both before the button is
//! pressed. A ComfyUI INT8 file is unpacked natively instead
//! ([`crate::int8rot`]: scaled, its rotation undone); a packed W4 one is refused.
//!
//! ## Names
//!
//! sd-cli's converter prefixes every tensor by the slot a file goes in as
//! (`--diffusion-model` → `model.diffusion_model.`, see [`crate::convert`]), so
//! an unpacked bare DiT carries a prefix its safetensors original may not.
//! Tensors are matched on their name with that one prefix stripped ([`key`]);
//! the result keeps A's own names. A merge that matches too little of A is
//! refused rather than written ([`MIN_COVERAGE`]): two files of one family in
//! different layouts (diffusers against original) would otherwise come out as
//! A with a few norms averaged, and look like a merge that "did nothing".

use crate::config::Config;
use crate::convert::{Slot, TYPES};
use crate::discover::{read_gguf_string, read_u32, read_u64, skip_gguf_value};
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The prefix sd-cli's `--diffusion-model` slot adds, and that a bundled
/// checkpoint's UNet already carries. Stripped for matching only.
const DIT_PREFIX: &str = "model.diffusion_model.";

/// Below this share of A's float weights matched in B (and C), the two files
/// aren't the same architecture in the same layout, and the merge is refused.
/// Half, not 99%: a bundled SDXL merged with a bare UNet of the same family
/// matches its UNet (~74% of the file) and keeps its own VAE and encoders,
/// which is a real and useful merge.
const MIN_COVERAGE: f64 = 0.5;

/// The two modes. Serialized as the page sends them.
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    WeightedSum,
    AddDifference,
}

/// Element types the merge reads directly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Float {
    F32,
    F16,
    Bf16,
}

impl Float {
    fn width(self) -> u64 {
        match self {
            Float::F32 => 4,
            Float::F16 | Float::Bf16 => 2,
        }
    }

    fn safetensors_name(self) -> &'static str {
        match self {
            Float::F32 => "F32",
            Float::F16 => "F16",
            Float::Bf16 => "BF16",
        }
    }
}

/// One tensor in an input file: where its bytes are and what they are.
#[derive(Debug, Clone)]
struct Entry {
    name: String,
    /// `Some` for a type the merge reads; `None` for one it only copies (an
    /// integer counter, say) — or, if it reaches the merge at all, a type that
    /// should have been unpacked first.
    float: Option<Float>,
    /// The type's name as the file states it, for the output header and errors.
    dtype: String,
    /// ggml order (`ne[0]` first) whatever the container, trailing 1s dropped,
    /// so a safetensors tensor and its GGUF copy compare equal.
    ne: Vec<u64>,
    offset: u64,
    bytes: u64,
}

impl Entry {
    fn elements(&self) -> u64 {
        self.ne.iter().product()
    }
}

/// An input file's tensor index.
struct Index {
    path: PathBuf,
    entries: Vec<Entry>,
}

fn trim(mut ne: Vec<u64>) -> Vec<u64> {
    while ne.len() > 1 && ne.last() == Some(&1) {
        ne.pop();
    }
    ne
}

impl Index {
    fn read(path: &Path) -> Result<Index> {
        let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut magic = [0u8; 4];
        f.read_exact(&mut magic)
            .with_context(|| format!("{} is too short to be a model file", path.display()))?;
        f.seek(SeekFrom::Start(0))?;
        let entries = if &magic == b"GGUF" {
            read_gguf(f).with_context(|| format!("reading the GGUF index of {}", path.display()))?
        } else {
            read_safetensors(f)
                .with_context(|| format!("reading the safetensors header of {}", path.display()))?
        };
        Ok(Index { path: path.to_path_buf(), entries })
    }

    fn by_key(&self) -> HashMap<&str, &Entry> {
        self.entries.iter().map(|e| (key(&e.name), e)).collect()
    }
}

/// What a tensor is matched on: its name without the DiT prefix.
fn key(name: &str) -> &str {
    name.strip_prefix(DIT_PREFIX).unwrap_or(name)
}

fn read_safetensors(mut f: File) -> Result<Vec<Entry>> {
    let mut len = [0u8; 8];
    f.read_exact(&mut len)?;
    let len = u64::from_le_bytes(len);
    if len == 0 || len > crate::discover::MAX_HEADER {
        bail!("header length {len} is not plausible — is this a safetensors file?");
    }
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf)?;
    let file_len = f.metadata()?.len();
    let base = 8 + len;
    let json: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&buf).context("the header is not JSON")?;
    let mut out = Vec::with_capacity(json.len());
    for (name, v) in json {
        if name == "__metadata__" {
            continue;
        }
        let dtype = v["dtype"].as_str().context("a tensor with no dtype")?.to_string();
        let shape = v["shape"]
            .as_array()
            .context("a tensor with no shape")?
            .iter()
            .map(|d| d.as_u64().context("a non-numeric dimension"))
            .collect::<Result<Vec<_>>>()?;
        let off = v["data_offsets"].as_array().context("a tensor with no offsets")?;
        let (a, b) = (
            off.first().and_then(|x| x.as_u64()).context("bad offsets")?,
            off.get(1).and_then(|x| x.as_u64()).context("bad offsets")?,
        );
        if a > b || base + b > file_len {
            bail!("{name}'s data runs past the end of the file");
        }
        let float = match dtype.as_str() {
            "F32" => Some(Float::F32),
            "F16" => Some(Float::F16),
            "BF16" => Some(Float::Bf16),
            _ => None,
        };
        let mut ne: Vec<u64> = shape.into_iter().rev().collect();
        if ne.is_empty() {
            ne.push(1);
        }
        let e = Entry { name, float, dtype, ne: trim(ne), offset: base + a, bytes: b - a };
        if let Some(fl) = e.float {
            if e.elements() * fl.width() != e.bytes {
                bail!("{} is {} but {} bytes long", e.name, e.dtype, e.bytes);
            }
        }
        out.push(e);
    }
    out.sort_by_key(|e| e.offset);
    Ok(out)
}

/// Bytes per element of the GGUF types an unpacked file can hold. A block
/// type here means the file wasn't unpacked, which [`Plan`] makes impossible;
/// it is refused by name rather than copied at a guessed length.
fn gguf_plain(ty: u32) -> Option<(u64, &'static str, Option<Float>)> {
    Some(match ty {
        0 => (4, "F32", Some(Float::F32)),
        1 => (2, "F16", Some(Float::F16)),
        30 => (2, "BF16", Some(Float::Bf16)),
        24 => (1, "I8", None),
        25 => (2, "I16", None),
        26 => (4, "I32", None),
        27 => (8, "I64", None),
        28 => (8, "F64", None),
        _ => return None,
    })
}

fn read_gguf(f: File) -> Result<Vec<Entry>> {
    let file_len = f.metadata()?.len();
    let mut r = BufReader::new(f);
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    let version = read_u32(&mut r)?;
    if !(2..=3).contains(&version) {
        bail!("GGUF version {version} is not supported (expected 2 or 3)");
    }
    let tensor_count = read_u64(&mut r)?;
    let kv_count = read_u64(&mut r)?;
    if tensor_count > 1_000_000 || kv_count > 1_000_000 {
        bail!("implausible GGUF header: {tensor_count} tensors, {kv_count} metadata keys");
    }
    let mut alignment = 32u64;
    for _ in 0..kv_count {
        let k = read_gguf_string(&mut r)?;
        let ty = read_u32(&mut r)?;
        if k == "general.alignment" && ty == 4 {
            alignment = read_u32(&mut r)?.max(1) as u64;
        } else {
            skip_gguf_value(&mut r, ty)?;
        }
    }
    let mut raw = Vec::with_capacity(tensor_count as usize);
    for _ in 0..tensor_count {
        let name = read_gguf_string(&mut r)?;
        let n_dims = read_u32(&mut r)?;
        if n_dims > 8 {
            bail!("tensor '{name}' claims {n_dims} dimensions");
        }
        let ne = (0..n_dims).map(|_| read_u64(&mut r)).collect::<Result<Vec<_>>>()?;
        let ty = read_u32(&mut r)?;
        let offset = read_u64(&mut r)?;
        raw.push((name, ne, ty, offset));
    }
    let data = r.stream_position()?.div_ceil(alignment) * alignment;
    let mut out = Vec::with_capacity(raw.len());
    for (name, ne, ty, offset) in raw {
        let Some((width, dtype, float)) = gguf_plain(ty) else {
            bail!(
                "tensor '{name}' is stored as ggml type {ty}, which the merge doesn't read — \
                 the file should have been unpacked to f16 first"
            );
        };
        let ne = if ne.is_empty() { vec![1] } else { ne };
        let elements = ne.iter().try_fold(1u64, |a, &d| a.checked_mul(d)).context("a tensor too large to address")?;
        let bytes = elements * width;
        if data + offset + bytes > file_len {
            bail!("{name}'s data runs past the end of the file");
        }
        out.push(Entry {
            name,
            float,
            dtype: dtype.to_string(),
            ne: trim(ne),
            offset: data + offset,
            bytes,
        });
    }
    out.sort_by_key(|e| e.offset);
    Ok(out)
}

fn read_bytes(f: &mut File, e: &Entry) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; e.bytes as usize];
    f.seek(SeekFrom::Start(e.offset))?;
    f.read_exact(&mut buf).with_context(|| format!("reading {}", e.name))?;
    Ok(buf)
}

/// IEEE binary16 → binary32, exactly (every f16 is an f32).
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let man = (h & 0x3ff) as u32;
    let bits = match (exp, man) {
        (0, 0) => sign,
        (0, m) => {
            // Subnormal: normalise it.
            let shift = m.leading_zeros() - 21; // bring the top set bit to bit 10
            let m = (m << shift) & 0x3ff;
            sign | ((127 - 15 + 1 - shift) << 23) | (m << 13)
        }
        (0x1f, m) => sign | 0x7f80_0000 | (m << 13),
        (e, m) => sign | ((e + 127 - 15) << 23) | (m << 13),
    };
    f32::from_bits(bits)
}

/// binary32 → bfloat16, rounding to nearest even; a NaN stays a NaN.
pub fn f32_to_bf16(x: f32) -> u16 {
    let b = x.to_bits();
    if x.is_nan() {
        return ((b >> 16) | 0x40) as u16;
    }
    let round = 0x7fff + ((b >> 16) & 1);
    (b.wrapping_add(round) >> 16) as u16
}

fn decode(bytes: &[u8], ty: Float, out: &mut Vec<f32>) {
    out.clear();
    match ty {
        Float::F32 => out.extend(bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))),
        Float::F16 => out.extend(bytes.chunks_exact(2).map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]])))),
        Float::Bf16 => out.extend(
            bytes.chunks_exact(2).map(|c| f32::from_bits((u16::from_le_bytes([c[0], c[1]]) as u32) << 16)),
        ),
    }
}

fn encode(xs: &[f32], ty: Float, out: &mut Vec<u8>) {
    out.clear();
    match ty {
        Float::F32 => xs.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes())),
        Float::F16 => xs
            .iter()
            .for_each(|x| out.extend_from_slice(&crate::half::f32_to_f16(*x).to_le_bytes())),
        Float::Bf16 => xs.iter().for_each(|x| out.extend_from_slice(&f32_to_bf16(*x).to_le_bytes())),
    }
}

/// The arithmetic, in place on `a`. Kept apart so a test can pin it.
fn combine(mode: Mode, alpha: f32, a: &mut [f32], b: &[f32], c: Option<&[f32]>) {
    match (mode, c) {
        (Mode::AddDifference, Some(c)) => {
            for ((a, b), c) in a.iter_mut().zip(b).zip(c) {
                *a += alpha * (b - c);
            }
        }
        _ => {
            for (a, b) in a.iter_mut().zip(b) {
                *a += alpha * (b - *a);
            }
        }
    }
}

/// What the native merge did, for the result line.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Merged {
    /// Tensors combined from both (all three) models.
    pub merged: usize,
    /// Tensors written as A had them: no match, a different shape, or not a
    /// float.
    pub copied: usize,
    /// Share of A's float weights (by element) that were merged.
    pub coverage: f64,
}

/// Hooks the engine calls between tensors: progress, and whether to stop.
pub trait Watch {
    fn progress(&self, done: u64, total: u64, bytes_per_s: f64);
    fn stopped(&self) -> bool;
}

/// No progress, never stopped.
#[cfg(test)]
pub struct Quiet;
#[cfg(test)]
impl Watch for Quiet {
    fn progress(&self, _: u64, _: u64, _: f64) {}
    fn stopped(&self) -> bool {
        false
    }
}

/// Merge the float files `a`, `b` (and `c`) into `out`, a safetensors file.
///
/// Matrices are written as `ty`; a 1-D tensor A stores as f32 (a norm scale,
/// a bias) stays f32, as sd.cpp's converter keeps those wide. Written through
/// a `.part` and renamed, so a failed or stopped run leaves nothing for the
/// scan to find.
#[allow(clippy::too_many_arguments)]
pub fn merge_files(
    a: &Path,
    b: &Path,
    c: Option<&Path>,
    mode: Mode,
    alpha: f32,
    ty: Float,
    out: &Path,
    note: &str,
    watch: &dyn Watch,
) -> Result<Merged> {
    let ia = Index::read(a)?;
    let ib = Index::read(b)?;
    let ic = c.map(Index::read).transpose()?;
    let kb = ib.by_key();
    let kc = ic.as_ref().map(|i| i.by_key());

    // Decide every tensor's fate up front: the header has to be written first,
    // and coverage is known before a byte is.
    struct Job<'a> {
        a: &'a Entry,
        b: Option<&'a Entry>,
        c: Option<&'a Entry>,
        out: Option<Float>,
    }
    let matches = |e: &Entry, other: Option<&&Entry>| -> bool {
        other.is_some_and(|o| o.float.is_some() && o.ne == e.ne)
    };
    let mut jobs = Vec::with_capacity(ia.entries.len());
    let (mut float_elems, mut merged_elems) = (0u64, 0u64);
    for e in &ia.entries {
        let Some(af) = e.float else {
            jobs.push(Job { a: e, b: None, c: None, out: None });
            continue;
        };
        float_elems += e.elements();
        let mb = kb.get(key(&e.name));
        let mc = kc.as_ref().map(|k| k.get(key(&e.name)));
        let ok = matches(e, mb) && mc.is_none_or(|m| matches(e, m));
        let out_ty = if e.ne.len() == 1 && af == Float::F32 { Float::F32 } else { ty };
        if ok {
            merged_elems += e.elements();
            jobs.push(Job { a: e, b: mb.copied(), c: mc.flatten().copied(), out: Some(out_ty) });
        } else {
            jobs.push(Job { a: e, b: None, c: None, out: Some(out_ty) });
        }
    }
    let coverage = if float_elems == 0 { 0.0 } else { merged_elems as f64 / float_elems as f64 };
    if coverage < MIN_COVERAGE {
        bail!(
            "only {:.0}% of {}'s weights have a tensor of the same name and shape in the \
             other model{} — they aren't the same model in the same layout, so a merge \
             would be {} with a few pieces averaged. Merge files of one family, both \
             as published (not one diffusers-format and one original)",
            coverage * 100.0,
            file_name(a),
            if c.is_some() { "s" } else { "" },
            file_name(a),
        );
    }

    // The header. Offsets are known from the output types alone.
    let mut header = serde_json::Map::new();
    header.insert(
        "__metadata__".into(),
        serde_json::json!({ "format": "pt", "yasdig.merge": note }),
    );
    let mut at = 0u64;
    for j in &jobs {
        let (dtype, len) = match j.out {
            Some(t) => (t.safetensors_name().to_string(), j.a.elements() * t.width()),
            None => (j.a.dtype.clone(), j.a.bytes),
        };
        let shape: Vec<u64> = j.a.ne.iter().rev().copied().collect();
        header.insert(
            j.a.name.clone(),
            serde_json::json!({ "dtype": dtype, "shape": shape, "data_offsets": [at, at + len] }),
        );
        at += len;
    }
    let mut h = serde_json::to_vec(&serde_json::Value::Object(header))?;
    while h.len() % 8 != 0 {
        h.push(b' ');
    }

    let mut part = out.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let total: u64 = at;
    let run = || -> Result<Merged> {
        let mut w = BufWriter::with_capacity(8 << 20, File::create(&part)?);
        w.write_all(&(h.len() as u64).to_le_bytes())?;
        w.write_all(&h)?;
        let mut fa = File::open(&ia.path)?;
        let mut fb = File::open(&ib.path)?;
        let mut fc = ic.as_ref().map(|i| File::open(&i.path)).transpose()?;
        let (mut va, mut vb, mut vc, mut bytes) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut report = Merged { coverage, ..Default::default() };
        let (start, mut written) = (std::time::Instant::now(), 0u64);
        for j in &jobs {
            if watch.stopped() {
                bail!("merge {}", crate::sd::CANCELLED);
            }
            let raw = read_bytes(&mut fa, j.a)?;
            match (j.out, j.a.float) {
                (Some(out_ty), Some(af)) => {
                    decode(&raw, af, &mut va);
                    if let (Some(eb), Some(bf)) = (j.b, j.b.and_then(|e| e.float)) {
                        decode(&read_bytes(&mut fb, eb)?, bf, &mut vb);
                        let c = match (j.c, fc.as_mut()) {
                            (Some(ec), Some(f)) => {
                                decode(&read_bytes(f, ec)?, ec.float.expect("matched on float"), &mut vc);
                                Some(vc.as_slice())
                            }
                            _ => None,
                        };
                        combine(mode, alpha, &mut va, &vb, c);
                        report.merged += 1;
                    } else {
                        report.copied += 1;
                    }
                    encode(&va, out_ty, &mut bytes);
                    w.write_all(&bytes)?;
                    written += bytes.len() as u64;
                }
                _ => {
                    report.copied += 1;
                    w.write_all(&raw)?;
                    written += raw.len() as u64;
                }
            }
            let secs = start.elapsed().as_secs_f64().max(1e-3);
            watch.progress(written, total, written as f64 / secs);
        }
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok(report)
    };
    match run() {
        Ok(r) => {
            std::fs::rename(&part, out).with_context(|| format!("naming {}", out.display()))?;
            Ok(r)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

// ---- What the page is offered ------------------------------------------------

/// A file the Merge panel lists.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Candidate {
    /// The key the page sends back: a path relative to the project root.
    pub id: String,
    pub file: String,
    /// `ImageFamily::as_str`; only files of one family merge.
    pub family: &'static str,
    pub family_label: &'static str,
    pub bundled: bool,
    pub bytes: u64,
    /// The dominant stored type.
    pub dtype: String,
    /// Stored as something the merge can't read directly, so it is unpacked
    /// to f16 by sd-cli first — the page warns about it.
    pub unpack: bool,
    /// Why it can't be merged at all, when it can't.
    pub refused: Option<String>,
    /// Float elements, for the disk estimate.
    #[serde(skip)]
    elements: u64,
    /// A ComfyUI INT8 file, unpacked natively rather than by sd-cli.
    #[serde(skip)]
    int8: bool,
    #[serde(skip)]
    slot: Slot,
}

/// Every type a result can be written as: the two float ones the merge writes
/// itself, then Convert's quantized ones, which sd-cli makes from it.
pub fn output_types() -> Vec<&'static str> {
    let mut v = vec!["f16", "bf16"];
    v.extend(TYPES.iter().map(|t| t.name).filter(|n| *n != "f16" && *n != "bf16"));
    v
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Listing {
    pub types: Vec<&'static str>,
    pub files: Vec<Candidate>,
}

pub fn listing(cfg: &Config) -> Listing {
    Listing { types: output_types(), files: candidates(cfg) }
}

fn is_direct(dtype: &str) -> bool {
    matches!(dtype, "f32" | "f16" | "bf16")
}

/// The registry's image models that exist on disk, once each.
pub fn candidates(cfg: &Config) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for p in cfg.registry().values() {
        if !p.exists {
            continue;
        }
        let canon = p.model.canonicalize().unwrap_or_else(|_| p.model.clone());
        if seen.contains(&canon) {
            continue;
        }
        seen.push(canon);
        let Ok(t) = crate::discover::read_tensors(&p.model) else {
            continue;
        };
        let dtype = crate::convert::dominant_dtype(&t);
        // Any quantized or fp8 tensor at all means the file goes through sd-cli
        // first: the merge reads floats and copies integers, nothing else.
        let unpack = t.tensors.iter().any(|x| {
            !is_direct(&x.dtype) && !matches!(x.dtype.as_str(), "i16" | "i32" | "i64" | "f64" | "bool")
        });
        let int8 = dtype == "i8";
        let refused = match int8.then(|| crate::int8rot::check(&p.model)) {
            Some(Ok(true)) | None => None,
            Some(Ok(false)) => Some("INT8 without the ComfyUI configs that say how to unpack it".to_string()),
            Some(Err(e)) => Some(format!("{e:#}")),
        };
        let (slot, _) = crate::convert::image_slot(p);
        out.push(Candidate {
            id: crate::config::slash_name(&cfg.base_dir, &p.model),
            file: file_name(&p.model),
            family: p.family.as_str(),
            family_label: p.family.label(),
            bundled: p.is_bundled(),
            bytes: std::fs::metadata(&p.model).map(|m| m.len()).unwrap_or(0),
            dtype,
            unpack,
            refused,
            elements: t.tensors.iter().map(|x| x.elements()).sum(),
            int8,
            slot,
        });
    }
    out.sort_by(|a, b| {
        a.family_label
            .cmp(b.family_label)
            .then_with(|| a.file.to_lowercase().cmp(&b.file.to_lowercase()))
    });
    out
}

// ---- A validated request -------------------------------------------------------

/// One input, as the worker needs it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Input {
    pub path: PathBuf,
    pub file: String,
    pub dtype: String,
    /// `Some` when it must be unpacked by sd-cli first: the conversion to run.
    #[serde(skip)]
    pub unpack: Option<crate::convert::Plan>,
}

/// A merge, checked on the connection thread and handed to the worker.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Plan {
    pub mode: Mode,
    pub alpha: f32,
    pub a: Input,
    pub b: Input,
    pub c: Option<Input>,
    /// What the user asked for.
    pub ty: String,
    pub out: PathBuf,
    /// When `ty` is quantized: the f16 file the merge writes, which sd-cli
    /// then converts into `out` through A's slot.
    #[serde(skip)]
    pub quantize: Option<crate::convert::Plan>,
    /// The text written into the result's metadata.
    pub note: String,
}

/// The request as the page sends it.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Request {
    pub mode: Mode,
    pub a: String,
    pub b: String,
    #[serde(default)]
    pub c: Option<String>,
    pub alpha: f32,
    #[serde(rename = "type")]
    pub ty: String,
    pub name: String,
}

/// How a file the merge can't read directly becomes f16 in `work`: sd-cli's
/// convert to a GGUF, or for an INT8 file the native unpack to a safetensors.
fn unpack_plan(c: &Candidate, path: PathBuf, work: &Path, tag: &str) -> crate::convert::Plan {
    crate::convert::Plan {
        source: path,
        slot: c.slot.flag(),
        out: work.join(format!("{tag}-f16.{}", if c.int8 { "safetensors" } else { "gguf" })),
        ty: "f16".into(),
        source_bytes: c.bytes,
        estimated_bytes: c.elements * 2,
        native: false,
        int8: c.int8,
    }
}

/// Where sd-cli's unpacked copies and a quantized result's f16 stage live:
/// `work/` is a sandbox root, so sd-cli may write there.
pub fn work_dir(cfg: &Config) -> PathBuf {
    cfg.base_dir.join("work").join("merge")
}

/// A name is a file name, no more: letters, digits and `-_. ()+`, no leading
/// dot, at most 120 characters. The extension is ours to add.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || " -_.()+".contains(c))
        && name.trim() == name
}

pub fn plan(cfg: &Config, req: &Request) -> Result<Plan> {
    if !req.alpha.is_finite() || !(0.0..=1.0).contains(&req.alpha) {
        bail!("the strength has to be between 0 and 1");
    }
    if !output_types().contains(&req.ty.as_str()) {
        bail!("'{}' is not a type a merge can be written as (one of: {})", req.ty, output_types().join(", "));
    }
    let name = req.name.strip_suffix(".safetensors").or_else(|| req.name.strip_suffix(".gguf")).unwrap_or(&req.name);
    if !valid_name(name) {
        bail!(
            "'{name}' can't be a file name here — use letters, digits, spaces and - _ . ( ) +, \
             not starting with a dot"
        );
    }
    let all = candidates(cfg);
    let find = |id: &str, which: &str| -> Result<&Candidate> {
        let c = all
            .iter()
            .find(|c| c.id == id)
            .with_context(|| format!("model {which} ('{id}') is not an image model this can merge"))?;
        if let Some(why) = &c.refused {
            bail!("{}: {why}", c.file);
        }
        Ok(c)
    };
    let a = find(&req.a, "A")?;
    let b = find(&req.b, "B")?;
    let c = match (req.mode, req.c.as_deref()) {
        (Mode::AddDifference, Some(id)) if !id.is_empty() => Some(find(id, "C")?),
        (Mode::AddDifference, _) => bail!("Add difference needs model C, the model B was trained from"),
        (Mode::WeightedSum, _) => None,
    };
    if a.id == b.id {
        bail!("A and B are the same file — pick two different models");
    }
    if let Some(c) = c {
        if c.id == a.id || c.id == b.id {
            bail!("C has to be a third model, not A or B");
        }
    }
    for x in [Some(b), c].into_iter().flatten() {
        if x.family != a.family {
            bail!(
                "{} is {} and {} is {} — only models of the same family merge",
                a.file, a.family_label, x.file, x.family_label
            );
        }
    }

    let a_path = cfg.resolve(&a.id);
    let dir = a_path.parent().context("model A has no folder")?.to_path_buf();
    let quantized = !matches!(req.ty.as_str(), "f16" | "bf16");
    let out = dir.join(format!("{name}.{}", if quantized { "gguf" } else { "safetensors" }));
    if out.exists() {
        bail!("{} already exists — pick another name, or delete it first", out.display());
    }

    let work = work_dir(cfg);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let input = |c: &Candidate, tag: &str| -> Input {
        let path = cfg.resolve(&c.id);
        let unpack = c.unpack.then(|| unpack_plan(c, path.clone(), &work, &format!("{stamp}-{tag}")));
        Input { path, file: c.file.clone(), dtype: c.dtype.clone(), unpack }
    };
    let ia = input(a, "a");
    let ib = input(b, "b");
    let ic = c.map(|c| input(c, "c"));
    let quantize = quantized.then(|| {
        let stage = work.join(format!("{stamp}-merged-f16.safetensors"));
        crate::convert::Plan {
            source: stage,
            slot: a.slot.flag(),
            out: out.clone(),
            ty: req.ty.clone(),
            source_bytes: a.elements * 2,
            estimated_bytes: 0,
            native: false,
            int8: false,
        }
    });

    // Disk: the unpacked inputs and the merged file exist together, then the
    // f16 stage and the quantized result do. Checked against what's free, so a
    // Qwen-Image merge (~41 GB per unpacked input) fails here, not at 90%.
    let unpacked: u64 = [Some(a), Some(b), c].into_iter().flatten().filter(|x| x.unpack).map(|x| x.elements * 2).sum();
    let merged = a.elements * 2;
    let final_q = if quantized {
        crate::convert::weight_type(&req.ty)
            .and_then(|t| crate::discover::read_tensors(&a_path).ok().map(|tt| crate::convert::estimate(&tt, t)))
            .unwrap_or(merged)
    } else {
        0
    };
    std::fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    check_space(&work, &dir, unpacked, merged, quantized, final_q)?;

    let note = match req.mode {
        Mode::WeightedSum => format!("weighted sum: {} × {:.2} + {} × {:.2}", a.file, 1.0 - req.alpha, b.file, req.alpha),
        Mode::AddDifference => format!(
            "add difference: {} + {:.2} × ({} − {})",
            a.file,
            req.alpha,
            b.file,
            c.map(|c| c.file.as_str()).unwrap_or("")
        ),
    };
    Ok(Plan { mode: req.mode, alpha: req.alpha, a: ia, b: ib, c: ic, ty: req.ty.clone(), out, quantize, note })
}

fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / 1e9)
}

pub(crate) fn check_space(work: &Path, out_dir: &Path, unpacked: u64, merged: u64, quantized: bool, final_q: u64) -> Result<()> {
    let (Some(fw), Some(fo)) = (free_bytes(work), free_bytes(out_dir)) else {
        return Ok(()); // can't tell; the write itself will fail cleanly
    };
    // A little over, for the GGUF padding and what else is writing meanwhile.
    let margin = |n: u64| n + n / 50 + (256 << 20);
    if same_disk(work, out_dir) {
        let need = if quantized {
            (unpacked + merged).max(merged + final_q)
        } else {
            unpacked + merged
        };
        if margin(need) > fw {
            bail!(
                "this needs about {} free on that disk at its peak and {} is free",
                gb(margin(need)),
                gb(fw)
            );
        }
    } else {
        let work_need = unpacked + if quantized { merged } else { 0 };
        let out_need = if quantized { final_q } else { merged };
        if margin(work_need) > fw {
            bail!("this needs about {} free under {} and {} is free", gb(margin(work_need)), work.display(), gb(fw));
        }
        if margin(out_need) > fo {
            bail!("the result needs about {} free under {} and {} is free", gb(margin(out_need)), out_dir.display(), gb(fo));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn same_disk(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev(),
        _ => true,
    }
}

#[cfg(not(unix))]
fn same_disk(a: &Path, b: &Path) -> bool {
    // The drive is the first component on Windows.
    let root = |p: &Path| p.canonicalize().ok().and_then(|p| p.components().next().map(|c| c.as_os_str().to_owned()));
    root(a) == root(b)
}

/// Bytes free to this user on the filesystem holding `dir`.
#[cfg(target_os = "linux")]
fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `s` a zeroed out-struct.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}

#[cfg(windows)]
fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is NUL-terminated; the two null pointers are optional outs.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn free_bytes(_: &Path) -> Option<u64> {
    None
}

/// The float type a plan's merge step writes: what was asked for, or f16 as the
/// stage a quantized result is made from.
pub fn stage_type(plan: &Plan) -> Float {
    match plan.ty.as_str() {
        "bf16" => Float::Bf16,
        _ => Float::F16,
    }
}

// ---- Bake in LoRAs -------------------------------------------------------------

/// *Bake in LoRAs*: a copy of a model with LoRAs merged into its weights, so an
/// always-on LoRA (a house style, a turbo LoRA) costs nothing per step.
///
/// sd-cli does the work, `-M convert` with `<lora:…>` tags in `-p`
/// (`convert_model_in_memory`, `src/convert.cpp`), so the LoRA's key mapping is
/// the one the renderer uses — Flux's fused q/k/v and every kohya spelling
/// included — and its "(n / m) LoRA tensors have been applied" line is the
/// same one [`crate::sd`] reports for a render.
///
/// It merges **a window at a time** (our patch
/// `0002-convert-bake-in-windows.patch`): the model is registered at disk
/// residency, as Stream from SSD renders it, and each ~2 GiB of tensors is
/// read, merged and written before the next, so the peak is a window, not
/// the model. The per-window "(n / m) applied" lines add up in
/// [`crate::sd`]'s report as a merged render's groups do. Byte-identical to
/// the whole-model bake (SDXL, 2026-12-03). At what width a tensor loads
/// depends on the types: a quantized source loads as f16; a half-float one at
/// its own width when the output keeps that type, else at f32 (so the delta is
/// rounded once). So the bake always writes the source's own float type
/// ([`bake_type`]) and a quantized result is a second, streamed sd-cli step.
/// Measured 2026-12-03, windowed: SDXL (6.9 GB, f16) 15 s, 2.7 GB peak (7.3 GB
/// whole); Krea 2 q8_0 (23.9 GB merged) 52 s, 5.9 GB peak (~26 GB whole).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct BakeRequest {
    pub model: String,
    pub loras: Vec<crate::config::LoraRef>,
    #[serde(rename = "type")]
    pub ty: String,
    pub name: String,
}

/// A bake, checked on the connection thread and handed to the worker.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BakePlan {
    /// The model; `unpack` set for a scaled-fp8 one (below).
    pub model: Input,
    #[serde(skip)]
    pub slot: &'static str,
    pub loras: Vec<crate::config::LoraRef>,
    /// What the user asked for.
    pub ty: String,
    /// The float type sd-cli's bake writes: `ty` itself, or the stage's type.
    pub bake_ty: String,
    /// Where the bake writes: `out`, or the stage a quantize reads.
    pub baked: PathBuf,
    pub out: PathBuf,
    #[serde(skip)]
    pub quantize: Option<crate::convert::Plan>,
    /// The RAM the bake was estimated to need, for the error if it dies anyway.
    pub ram: u64,
}

/// At most this many LoRAs in one bake — a guard on the request, not a limit
/// anyone should meet.
const MAX_BAKE_LORAS: usize = 8;

/// The float type the bake step writes when the result is quantized: the
/// source's own half type, so it loads at two bytes a weight. f16 for anything
/// else (a quantized or f32 source).
fn bake_type(dtype: &str) -> &'static str {
    if dtype == "bf16" {
        "bf16"
    } else {
        "f16"
    }
}

/// What `load_model_into_memory` (`src/convert.cpp`) allocates for one tensor
/// when the export is `dst`: a quantized source at f16, f32 as f32, a half one
/// at its own width if the export keeps it and f32 if not.
fn loaded_bytes(x: &crate::discover::TensorInfo, unpacked: bool, dst: &str) -> u64 {
    let src = if unpacked && !is_direct(&x.dtype) { "f16" } else { x.dtype.as_str() };
    let width = match src {
        "f32" | "i32" => 4,
        "f16" | "bf16" if src == dst => 2,
        "f16" | "bf16" => 4,
        "f64" | "i64" => 8,
        "i16" => 2,
        "bool" | "i8" | "u8" => 1,
        _ => 2,
    };
    x.elements() * width
}

/// The whole model at its merge widths: what the bake held before it went
/// window by window, and what the result's float stage weighs.
fn bake_ram(t: &crate::discover::Tensors, unpacked: bool, dst: &str) -> u64 {
    t.tensors.iter().map(|x| loaded_bytes(x, unpacked, dst)).sum()
}

/// The patch's `window_budget`: a window closes before a tensor that would
/// take it past this, so it is this or one tensor bigger.
const BAKE_WINDOW: u64 = 2 << 30;
/// `stream_tensor_data`'s `memory_budget` for converted tensors in flight.
const EXPORT_BUFFER: u64 = 1 << 30;

/// The windowed bake's peak: a window twice (loaded, then staged for the LoRA
/// graph), the export buffer and each LoRA twice (read, then its delta).
/// Krea 2 q8_0 with a 0.2 GB LoRA: 5.8 GB estimated, 5.9 GB measured; SDXL
/// 5.8 against 2.7 (its windows run under the budget).
fn bake_peak(t: &crate::discover::Tensors, unpacked: bool, dst: &str, lora_bytes: u64) -> u64 {
    let largest = t.tensors.iter().map(|x| loaded_bytes(x, unpacked, dst)).max().unwrap_or(0);
    let window = largest.max(BAKE_WINDOW).min(bake_ram(t, unpacked, dst).max(largest));
    2 * window + EXPORT_BUFFER + 2 * lora_bytes
}

/// Whether a file carries scaled-fp8 scales still to fold: a safetensors by
/// name (`.scale_weight`, or `.weight_scale` beside no ComfyUI quant config),
/// a GGUF by value, since a folded one keeps its scales at 1.
fn has_scales(path: &Path, t: &crate::discover::Tensors) -> bool {
    let named = t.tensors.iter().any(|x| {
        x.name.ends_with(".scale_weight")
            || x.name.strip_suffix(".weight_scale").is_some_and(|m| {
                !t.tensors.iter().any(|y| y.name == format!("{m}.comfy_quant"))
            })
    });
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")) {
        named && crate::foldscale::pending(path).unwrap_or(1) > 0
    } else {
        named
    }
}

/// What the system can give a process now, in bytes; `None` where unknown.
fn free_ram() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut s: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        s.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: `s` is a zeroed out-struct with its length set, as the call requires.
        return (unsafe { GlobalMemoryStatusEx(&mut s) } != 0).then_some(s.ullAvailPhys);
    }
    #[cfg(not(windows))]
    crate::sd::available_ram()
}

/// sd.cpp's own headroom on RAM (`ramFits` keeps the same): the larger of
/// 2 GiB and a tenth. The two measured bakes ran 0.5 and 1.5 GB over their
/// tensors, the LoRA and the dequantize buffers.
fn ram_margin(n: u64) -> u64 {
    n + (n / 10).max(2 << 30)
}

pub fn plan_bake(cfg: &Config, req: &BakeRequest) -> Result<BakePlan> {
    if req.loras.is_empty() {
        bail!("pick at least one LoRA to bake in");
    }
    if req.loras.len() > MAX_BAKE_LORAS {
        bail!("at most {MAX_BAKE_LORAS} LoRAs in one bake");
    }
    for l in &req.loras {
        if !l.strength.is_finite() || l.strength.abs() > 4.0 {
            bail!("a LoRA's strength has to be between -4 and 4 ({} has {})", l.name, l.strength);
        }
        if l.strength == 0.0 {
            bail!("{} is at strength 0, which bakes nothing in — raise it or remove it", l.name);
        }
    }
    if !output_types().contains(&req.ty.as_str()) {
        bail!("'{}' is not a type a bake can be written as (one of: {})", req.ty, output_types().join(", "));
    }
    let name = req.name.strip_suffix(".safetensors").or_else(|| req.name.strip_suffix(".gguf")).unwrap_or(&req.name);
    if !valid_name(name) {
        bail!(
            "'{name}' can't be a file name here — use letters, digits, spaces and - _ . ( ) +, \
             not starting with a dot"
        );
    }
    let all = candidates(cfg);
    let m = all
        .iter()
        .find(|c| c.id == req.model)
        .with_context(|| format!("'{}' is not an image model a LoRA can be baked into", req.model))?;
    if let Some(why) = &m.refused {
        bail!("{}: {why}", m.file);
    }
    let family = crate::config::ImageFamily::ALL
        .iter()
        .copied()
        .find(|f| f.as_str() == m.family)
        .context("the model's family is unknown")?;
    cfg.check_loras(&req.loras, family)?;

    let path = cfg.resolve(&m.id);
    let dir = path.parent().context("the model has no folder")?.to_path_buf();
    let quantized = !matches!(req.ty.as_str(), "f16" | "bf16");
    let out = dir.join(format!("{name}.{}", if quantized { "gguf" } else { "safetensors" }));
    if out.exists() {
        bail!("{} already exists — pick another name, or delete it first", out.display());
    }
    let t = crate::discover::read_tensors(&path).with_context(|| format!("reading {}", m.file))?;

    let work = work_dir(cfg);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // A scaled-fp8 file holds its weights divided by a per-tensor scale that
    // sd.cpp applies to the matmul's output (and `foldscale` folds in after a
    // convert). A delta added to the raw weights would be multiplied by it too,
    // so such a file is unpacked and folded first, and the bake reads that. An
    // INT8 file is unpacked natively: sd-cli can't read its weights at all.
    let scaled = !m.int8 && has_scales(&path, &t);
    let unpack = (scaled || m.int8).then(|| unpack_plan(m, path.clone(), &work, &format!("{stamp}-bake-src")));
    let unpacked = scaled || m.int8;
    let dtype = if unpacked { "f16" } else { m.dtype.as_str() };
    let bake_ty = if quantized { bake_type(dtype).to_string() } else { req.ty.clone() };
    let baked = if quantized { work.join(format!("{stamp}-baked-{bake_ty}.safetensors")) } else { out.clone() };
    let quantize = quantized.then(|| crate::convert::Plan {
        source: baked.clone(),
        slot: m.slot.flag(),
        out: out.clone(),
        ty: req.ty.clone(),
        source_bytes: m.elements * 2,
        estimated_bytes: 0,
        native: false,
        int8: false,
    });

    // RAM: a window of the model at a time, so even Qwen-Image at f16 (~41 GB
    // whole) fits on a 32 GB machine. Checked all the same: a busy one can lack even that.
    let lora_bytes: u64 = req
        .loras
        .iter()
        .map(|l| std::fs::metadata(cfg.lora_dir().join(&l.name)).map(|m| m.len()).unwrap_or(0))
        .sum();
    let ram = bake_peak(&t, unpacked, &bake_ty, lora_bytes);
    if let Some(free) = free_ram() {
        if ram_margin(ram) > free {
            bail!(
                "baking LoRAs into {} reads the model a piece at a time, which needs about {} with headroom, \
                 and {} is free. Close other programs to free some.",
                m.file,
                gb(ram_margin(ram)),
                gb(free)
            );
        }
    }
    // Disk: an unpacked source beside the bake, then the stage beside the result.
    let unpacked_bytes = if unpacked { m.elements * 2 } else { 0 };
    let float_bytes = m.elements * if bake_ty == "f32" { 4 } else { 2 };
    let final_q = if quantized {
        crate::convert::weight_type(&req.ty).map(|ty| crate::convert::estimate(&t, ty)).unwrap_or(float_bytes)
    } else {
        0
    };
    std::fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    check_space(&work, &dir, unpacked_bytes, float_bytes, quantized, final_q)?;

    Ok(BakePlan {
        model: Input { path, file: m.file.clone(), dtype: m.dtype.clone(), unpack },
        slot: m.slot.flag(),
        loras: req.loras.clone(),
        ty: req.ty.clone(),
        bake_ty,
        baked,
        out,
        quantize,
        ram,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("yasdig-merge-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A safetensors file of the given tensors: (name, dtype, shape, values).
    fn st(path: &Path, rows: &[(&str, &str, &[u64], &[f32])]) {
        let mut header = serde_json::Map::new();
        let mut data = Vec::new();
        for (name, dtype, shape, vals) in rows {
            let start = data.len();
            for v in *vals {
                match *dtype {
                    "F32" => data.extend_from_slice(&v.to_le_bytes()),
                    "F16" => data.extend_from_slice(&crate::half::f32_to_f16(*v).to_le_bytes()),
                    "BF16" => data.extend_from_slice(&f32_to_bf16(*v).to_le_bytes()),
                    "I32" => data.extend_from_slice(&(*v as i32).to_le_bytes()),
                    _ => unreachable!(),
                }
            }
            header.insert(
                name.to_string(),
                serde_json::json!({ "dtype": dtype, "shape": shape, "data_offsets": [start, data.len()] }),
            );
        }
        let h = serde_json::to_vec(&serde_json::Value::Object(header)).unwrap();
        let mut file = (h.len() as u64).to_le_bytes().to_vec();
        file.extend_from_slice(&h);
        file.extend_from_slice(&data);
        std::fs::write(path, file).unwrap();
    }

    /// Read a tensor back as f32, by name.
    fn get(path: &Path, name: &str) -> (String, Vec<u64>, Vec<f32>) {
        let i = Index::read(path).unwrap();
        let e = i.entries.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("no {name}"));
        let raw = read_bytes(&mut File::open(path).unwrap(), e).unwrap();
        let mut v = Vec::new();
        match e.float {
            Some(f) => decode(&raw, f, &mut v),
            None => v = raw.chunks_exact(4).map(|c| i32::from_le_bytes(c.try_into().unwrap()) as f32).collect(),
        }
        (e.dtype.clone(), e.ne.iter().rev().copied().collect(), v)
    }

    #[test]
    fn f16_and_bf16_round_trip_exactly_where_they_can() {
        for h in [0x0000u16, 0x8000, 0x3c00, 0xc000, 0x7bff, 0x0001, 0x03ff, 0x0400, 0x7c00] {
            assert_eq!(crate::half::f32_to_f16(f16_to_f32(h)), h, "{h:#06x}");
        }
        assert!(f16_to_f32(0x7e00).is_nan());
        assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(f32_to_bf16(1.0), 0x3f80);
        // 1 + 2^-8 is exactly between two bf16s: ties to even (1.0).
        assert_eq!(f32_to_bf16(1.0 + 2f32.powi(-8)), 0x3f80);
        assert_eq!(f32_to_bf16(1.0 + 3.0 * 2f32.powi(-8)), 0x3f82);
        assert!(f32::from_bits((f32_to_bf16(f32::NAN) as u32) << 16).is_nan());
    }

    #[test]
    fn the_two_modes_are_the_formulas_the_page_states() {
        let mut a = vec![1.0, 2.0, -4.0];
        combine(Mode::WeightedSum, 0.25, &mut a, &[5.0, 2.0, 0.0], None);
        assert_eq!(a, [2.0, 2.0, -3.0], "A × 0.75 + B × 0.25");
        let mut a = vec![1.0, 2.0, -4.0];
        combine(Mode::AddDifference, 0.5, &mut a, &[5.0, 2.0, 0.0], Some(&[1.0, 4.0, 0.0]));
        assert_eq!(a, [3.0, 1.0, -4.0], "A + 0.5 × (B − C)");
    }

    /// What the help text promises: A and B swapped at 1 − α is the same merge.
    #[test]
    fn swapping_a_and_b_is_the_same_as_one_minus_alpha() {
        let (a0, b0) = (vec![0.3f32, -1.7, 8.0], vec![2.5f32, 0.1, -3.0]);
        let mut x = a0.clone();
        combine(Mode::WeightedSum, 0.3, &mut x, &b0, None);
        let mut y = b0.clone();
        combine(Mode::WeightedSum, 0.7, &mut y, &a0, None);
        for (x, y) in x.iter().zip(&y) {
            assert!((x - y).abs() < 1e-6, "{x} vs {y}");
        }
    }

    #[test]
    fn a_merge_matches_across_the_dit_prefix_and_keeps_what_only_a_has() {
        let d = dir("prefix");
        let (a, b, out) = (d.join("a.safetensors"), d.join("b.safetensors"), d.join("m.safetensors"));
        st(&a, &[
            ("model.diffusion_model.blk.0.weight", "F16", &[2, 2], &[1.0, 2.0, 3.0, 4.0]),
            ("model.diffusion_model.blk.0.bias", "F32", &[2], &[0.0, 1.0]),
            ("first_stage_model.conv.weight", "F32", &[2], &[9.0, 9.0]),
            ("bn.num_batches_tracked", "I32", &[1], &[7.0]),
        ]);
        // B is a bare DiT, no prefix, in bf16; one tensor at another shape.
        st(&b, &[
            ("blk.0.weight", "BF16", &[2, 2], &[3.0, 4.0, 5.0, 6.0]),
            ("blk.0.bias", "F32", &[3], &[5.0, 5.0, 5.0]),
        ]);
        let r = merge_files(&a, &b, None, Mode::WeightedSum, 0.5, Float::F16, &out, "t", &Quiet).unwrap();
        assert_eq!((r.merged, r.copied), (1, 3));
        assert!((r.coverage - 4.0 / 8.0).abs() < 1e-9, "{}", r.coverage);
        assert!(!d.join("m.safetensors.part").exists());

        let (ty, shape, v) = get(&out, "model.diffusion_model.blk.0.weight");
        assert_eq!((ty.as_str(), shape, v), ("F16", vec![2, 2], vec![2.0, 3.0, 4.0, 5.0]));
        // The bias didn't match B's shape: A's, and a 1-D f32 stays f32.
        assert_eq!(get(&out, "model.diffusion_model.blk.0.bias"), ("F32".into(), vec![2], vec![0.0, 1.0]));
        assert_eq!(get(&out, "first_stage_model.conv.weight").2, vec![9.0, 9.0]);
        assert_eq!(get(&out, "bn.num_batches_tracked"), ("I32".into(), vec![1], vec![7.0]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn two_unrelated_models_are_refused_rather_than_written() {
        let d = dir("unrelated");
        let (a, b, out) = (d.join("a.safetensors"), d.join("b.safetensors"), d.join("m.safetensors"));
        st(&a, &[("x.weight", "F16", &[4], &[1.0; 4]), ("y.weight", "F16", &[4], &[1.0; 4])]);
        st(&b, &[("x.weight", "F16", &[4], &[2.0; 4]), ("z.weight", "F16", &[8], &[1.0; 8])]);
        // Exactly half matches: allowed (a bundled model and a bare UNet).
        merge_files(&a, &b, None, Mode::WeightedSum, 0.5, Float::F16, &out, "t", &Quiet).unwrap();
        std::fs::remove_file(&out).unwrap();
        st(&b, &[("z.weight", "F16", &[8], &[1.0; 8])]);
        let e = merge_files(&a, &b, None, Mode::WeightedSum, 0.5, Float::F16, &out, "t", &Quiet).unwrap_err();
        assert!(e.to_string().contains("0% of a.safetensors"), "{e}");
        assert!(!out.exists() && !d.join("m.safetensors.part").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn add_difference_reads_c_and_writes_bf16() {
        let d = dir("adddiff");
        let p = |n: &str| d.join(n);
        st(&p("a.safetensors"), &[("w", "F32", &[2, 2], &[1.0, 1.0, 1.0, 1.0])]);
        st(&p("b.safetensors"), &[("w", "F16", &[2, 2], &[3.0, 2.0, 1.0, 0.0])]);
        st(&p("c.safetensors"), &[("w", "F16", &[2, 2], &[1.0, 1.0, 1.0, 1.0])]);
        let r = merge_files(
            &p("a.safetensors"),
            &p("b.safetensors"),
            Some(&p("c.safetensors")),
            Mode::AddDifference,
            1.0,
            Float::Bf16,
            &p("m.safetensors"),
            "t",
            &Quiet,
        )
        .unwrap();
        assert_eq!(r.merged, 1);
        assert_eq!(get(&p("m.safetensors"), "w"), ("BF16".into(), vec![2, 2], vec![3.0, 2.0, 1.0, 0.0]));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The shape an sd-cli unpack writes: a GGUF of f16/f32 tensors, `ne`
    /// first, aligned data. It has to match its safetensors twin.
    #[test]
    fn a_gguf_input_matches_its_safetensors_twin() {
        let d = dir("gguf");
        let g = d.join("b.gguf");
        let mut f = Vec::new();
        f.extend_from_slice(b"GGUF");
        f.extend_from_slice(&3u32.to_le_bytes());
        f.extend_from_slice(&1u64.to_le_bytes()); // tensors
        f.extend_from_slice(&0u64.to_le_bytes()); // kv
        let name = b"model.diffusion_model.w";
        f.extend_from_slice(&(name.len() as u64).to_le_bytes());
        f.extend_from_slice(name);
        f.extend_from_slice(&2u32.to_le_bytes());
        f.extend_from_slice(&3u64.to_le_bytes()); // ne[0]: the row
        f.extend_from_slice(&2u64.to_le_bytes());
        f.extend_from_slice(&1u32.to_le_bytes()); // f16
        f.extend_from_slice(&0u64.to_le_bytes());
        while f.len() % 32 != 0 {
            f.push(0);
        }
        for v in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0] {
            f.extend_from_slice(&crate::half::f32_to_f16(v).to_le_bytes());
        }
        std::fs::write(&g, f).unwrap();
        let a = d.join("a.safetensors");
        st(&a, &[("w", "F16", &[2, 3], &[0.0; 6])]);
        let out = d.join("m.safetensors");
        let r = merge_files(&a, &g, None, Mode::WeightedSum, 1.0, Float::F16, &out, "t", &Quiet).unwrap();
        assert_eq!(r.merged, 1);
        assert_eq!(get(&out, "w").2, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0], "α = 1 is B");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_stop_between_tensors_leaves_no_file() {
        struct Stop;
        impl Watch for Stop {
            fn progress(&self, _: u64, _: u64, _: f64) {}
            fn stopped(&self) -> bool {
                true
            }
        }
        let d = dir("stop");
        let (a, b, out) = (d.join("a.safetensors"), d.join("b.safetensors"), d.join("m.safetensors"));
        st(&a, &[("w", "F16", &[2], &[1.0, 2.0])]);
        st(&b, &[("w", "F16", &[2], &[1.0, 2.0])]);
        let e = merge_files(&a, &b, None, Mode::WeightedSum, 0.5, Float::F16, &out, "t", &Stop).unwrap_err();
        assert!(e.to_string().contains(crate::sd::CANCELLED));
        assert!(!out.exists() && !d.join("m.safetensors.part").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_result_name_is_a_file_name_and_nothing_more() {
        for ok in ["my merge", "a-x-b_0.3", "Dragon (v2)+magic"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", ".hidden", "../up", "a/b", "a\\b", " lead", "x:y", &"n".repeat(121)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn every_output_type_is_one_convert_or_the_merge_writes() {
        let t = output_types();
        assert_eq!(&t[..2], ["f16", "bf16"]);
        for q in &t[2..] {
            assert!(crate::convert::weight_type(q).is_some(), "{q}");
        }
    }

    fn tensors(list: &[(&str, u64)]) -> crate::discover::Tensors {
        crate::discover::Tensors {
            tensors: list
                .iter()
                .map(|(dtype, n)| crate::discover::TensorInfo { name: String::new(), shape: vec![*n], dtype: dtype.to_string() })
                .collect(),
            layout: crate::discover::Layout::PyTorch,
            arch: None,
            version: None,
        }
    }

    /// Transcribes `load_model_into_memory`: a quantized source loads at f16,
    /// a half one at its own width only when the export keeps its type.
    #[test]
    fn a_bake_holds_what_sd_cpp_loads() {
        let half = tensors(&[("f16", 1000), ("f32", 10)]);
        assert_eq!(bake_ram(&half, false, "f16"), 2000 + 40);
        assert_eq!(bake_ram(&half, false, "bf16"), 4000 + 40, "a type change merges in f32");
        let q = tensors(&[("q8_0", 1000), ("f32", 10)]);
        assert_eq!(bake_ram(&q, false, "f16"), 2000 + 40);
        let fp8 = tensors(&[("f8_e4m3", 1000)]);
        assert_eq!(bake_ram(&fp8, true, "f16"), 2000, "unpacked first, to f16");
    }

    /// The windowed bake's peak follows the window, not the model: a 26 GB
    /// model costs what a 6 GB one does, and a tensor bigger than the window
    /// is a window of its own.
    #[test]
    fn a_bake_peaks_at_a_window_not_the_model() {
        let (w, e) = (BAKE_WINDOW, EXPORT_BUFFER);
        let big = tensors(&[("q8_0", 6_500_000_000), ("q8_0", 6_500_000_000)]);
        assert_eq!(bake_peak(&big, false, "f16", 100), 2 * 13_000_000_000 + e + 200, "one tensor past the window");
        let many = tensors(&[("f16", 100_000_000); 130]);
        assert_eq!(bake_ram(&many, false, "f16"), 26_000_000_000);
        assert_eq!(bake_peak(&many, false, "f16", 0), 2 * w + e);
        let small = tensors(&[("f16", 1000)]);
        assert_eq!(bake_peak(&small, false, "f16", 0), 2 * 2000 + e, "never more than the model");
    }

    /// The bake writes the source's own half type, so it never loads at f32
    /// on the way to a quantized result.
    #[test]
    fn a_quantized_bake_is_staged_at_the_sources_own_width() {
        assert_eq!(bake_type("bf16"), "bf16");
        assert_eq!(bake_type("f16"), "f16");
        assert_eq!(bake_type("q8_0"), "f16");
        assert_eq!(bake_type("f32"), "f16");
        let half = tensors(&[("bf16", 1000)]);
        assert_eq!(bake_ram(&half, false, bake_type("bf16")), 2000);
    }
}

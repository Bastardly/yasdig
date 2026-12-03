//! ComfyUI's INT8 safetensors (`int8_tensorwise`, with or without `convrot`)
//! unpacked to f16, so Convert, Merge and Bake can take a file sd.cpp otherwise
//! only runs as it is.
//!
//! Each quantized Linear is three tensors (sd.cpp's `docs/guides/int8_convrot.md`):
//! `X.weight` (I8, `[out, in]`), `X.weight_scale` (one scale per output row, or
//! one for the tensor) and `X.comfy_quant` (U8 bytes of a JSON config, e.g.
//! `{"format": "int8_tensorwise", "convrot": true, "convrot_groupsize": 256}`).
//! With `convrot` the stored weight is `W·R`, where `R` is a normalized regular
//! Hadamard rotation applied to each group of `G` input features. `R` is
//! symmetric and orthogonal, its own inverse, so
//!
//! ```text
//! W[o, :] = R · (Q[o, :] × scale[o])     per group of G
//! ```
//!
//! gives back the original weight, up to the INT8 rounding already in the
//! file. [`transform`] is sd.cpp's own (`src/core/cpu/int8.cpp`, and the
//! embedding path `ggml_ext_get_rows_i8`, which un-rotates weights exactly so).
//! sd.cpp's converter has no such step, which is why Convert once refused these.
//!
//! The packed W4 formats (`convrot_w4a4`, `asym_w4a8_int8`) are other layouts
//! (two weights per byte, codebooks) and are refused by [`check`].
//!
//! Streamed a tensor at a time; written to `.part` and renamed.

use crate::merge::Watch;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// One module's `comfy_quant` config, the fields sd.cpp reads.
#[derive(Debug, Clone, PartialEq)]
struct Quant {
    format: String,
    /// 0 when not rotated.
    group: usize,
}

struct Tensor {
    name: String,
    dtype: String,
    shape: Vec<u64>,
    start: u64,
    end: u64,
}

struct File8 {
    tensors: Vec<Tensor>,
    meta: Option<serde_json::Map<String, serde_json::Value>>,
    /// Absolute start of the data section.
    data: u64,
    /// Module name → its config.
    quant: HashMap<String, Quant>,
}

fn read(path: &Path) -> Result<File8> {
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut len = [0u8; 8];
    f.read_exact(&mut len).context("not a safetensors file")?;
    let len = u64::from_le_bytes(len);
    if len == 0 || len > 100 << 20 {
        bail!("{} has no safetensors header", path.display());
    }
    let mut header = vec![0u8; len as usize];
    f.read_exact(&mut header)?;
    let header: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&header).context("reading the safetensors header")?;
    let data = 8 + len;
    let size = f.metadata()?.len();
    let mut tensors = Vec::new();
    let mut meta = None;
    for (name, v) in header {
        if name == "__metadata__" {
            meta = v.as_object().cloned();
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
        let (start, end) = (
            off.first().and_then(|x| x.as_u64()).context("bad offsets")?,
            off.get(1).and_then(|x| x.as_u64()).context("bad offsets")?,
        );
        if start > end || data + end > size {
            bail!("{name}'s data runs past the end of the file");
        }
        tensors.push(Tensor { name, dtype, shape, start, end });
    }
    tensors.sort_by_key(|t| t.start);
    let mut quant = HashMap::new();
    for t in tensors.iter().filter(|t| t.name.ends_with(".comfy_quant")) {
        if t.end - t.start > 64 << 10 {
            bail!("{}: a quantization config of {} bytes", t.name, t.end - t.start);
        }
        f.seek(SeekFrom::Start(data + t.start))?;
        let mut bytes = vec![0u8; (t.end - t.start) as usize];
        f.read_exact(&mut bytes)?;
        let json: serde_json::Value =
            serde_json::from_slice(&bytes).with_context(|| format!("reading {}'s config", t.name))?;
        let format = json["format"].as_str().unwrap_or("").to_string();
        let group = if json["convrot"].as_bool().unwrap_or(false) {
            json["convrot_groupsize"].as_u64().unwrap_or(0) as usize
        } else {
            0
        };
        quant.insert(t.name.trim_end_matches(".comfy_quant").to_string(), Quant { format, group });
    }
    Ok(File8 { tensors, meta, data, quant })
}

/// A valid convrot group: a power of four, 4 to 256 (sd.cpp's limits).
fn valid_group(g: usize) -> bool {
    let mut r = g;
    while r > 1 && r.is_multiple_of(4) {
        r /= 4;
    }
    r == 1 && (4..=256).contains(&g)
}

/// Whether `path` is an INT8 file this can unpack: `Ok(true)` when it holds
/// `int8_tensorwise` modules (rotated or not), `Ok(false)` when it holds none,
/// and an error naming the format when it holds one this can't (packed W4).
pub fn check(path: &Path) -> Result<bool> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("safetensors")) {
        return Ok(false);
    }
    let f = read(path)?;
    if f.quant.is_empty() {
        return Ok(false);
    }
    if let Some(q) = f.quant.values().find(|q| q.format != "int8_tensorwise") {
        bail!(
            "{} weights (packed 4-bit), which can't be unpacked here yet — only INT8 \
             (int8_tensorwise) files can",
            if q.format.is_empty() { "unlabelled quantized" } else { q.format.as_str() }
        );
    }
    if let Some(q) = f.quant.values().find(|q| q.group != 0 && !valid_group(q.group)) {
        bail!("a convrot group of {}, which isn't a power of four up to 256", q.group);
    }
    Ok(true)
}

/// sd.cpp's normalized regular Hadamard transform over one group, in place
/// (`sd_cpu::transform`). Symmetric and its own inverse.
pub fn transform(values: &mut [f32]) {
    let group = values.len();
    let scale = 1.0 / (group as f32).sqrt();
    for v in values.iter_mut() {
        *v *= scale;
    }
    let mut stride = 1;
    while stride < group {
        let mut base = 0;
        while base < group {
            for j in 0..stride {
                let i = base + j;
                let (a, b, c, d) = (values[i], values[i + stride], values[i + 2 * stride], values[i + 3 * stride]);
                values[i] = a + b + c - d;
                values[i + stride] = a + b - c + d;
                values[i + 2 * stride] = a - b + c + d;
                values[i + 3 * stride] = -a + b + c + d;
            }
            base += 4 * stride;
        }
        stride *= 4;
    }
}

fn floats(dtype: &str, bytes: &[u8]) -> Result<Vec<f32>> {
    Ok(match dtype {
        "F32" => bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect(),
        "F16" => bytes.chunks_exact(2).map(|c| crate::merge::f16_to_f32(u16::from_le_bytes([c[0], c[1]]))).collect(),
        "BF16" => bytes.chunks_exact(2).map(|c| f32::from_bits((u16::from_le_bytes([c[0], c[1]]) as u32) << 16)).collect(),
        other => bail!("a weight scale stored as {other}"),
    })
}

fn read_at(f: &mut BufReader<File>, at: u64, len: u64) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(at))?;
    let mut b = vec![0u8; len as usize];
    f.read_exact(&mut b)?;
    Ok(b)
}

/// What [`unpack`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unpacked {
    pub tensors: usize,
    /// INT8 weights turned back into f16.
    pub unpacked: usize,
    /// Of those, the rotated ones.
    pub unrotated: usize,
}

/// Write `src` as `dst` with every INT8 weight as f16 (scaled, and un-rotated
/// where it was rotated); the scales and configs dropped; everything else as it
/// was. Same names, so discovery reads it as the same model.
pub fn unpack(src: &Path, dst: &Path, watch: &dyn Watch) -> Result<Unpacked> {
    check(src)?;
    let file = read(src)?;
    // Each quantized module's helpers, left out of the result.
    let dropped = |name: &str| {
        [".comfy_quant", ".weight_scale", ".input_scale"]
            .iter()
            .any(|s| name.strip_suffix(s).is_some_and(|m| file.quant.contains_key(m)))
    };
    let quant_of = |t: &Tensor| -> Option<&Quant> {
        t.name.strip_suffix(".weight").and_then(|m| file.quant.get(m)).filter(|_| t.dtype == "I8")
    };

    let mut header = serde_json::Map::new();
    let mut meta = file.meta.clone().unwrap_or_default();
    // ComfyUI reads its quantization from this key; the result has none.
    meta.remove("_quantization_metadata");
    meta.insert("yasdig.unpacked".into(), "INT8 weights unpacked to f16 (rotation undone)".into());
    header.insert("__metadata__".into(), serde_json::Value::Object(meta));
    let mut at = 0u64;
    let mut plan: Vec<(&Tensor, Option<&Quant>, u64)> = Vec::new();
    for t in file.tensors.iter().filter(|t| !dropped(&t.name)) {
        let q = quant_of(t);
        let len = match q {
            Some(_) => t.shape.iter().product::<u64>() * 2,
            None => t.end - t.start,
        };
        let dtype = if q.is_some() { "F16" } else { t.dtype.as_str() };
        header.insert(
            t.name.clone(),
            serde_json::json!({ "dtype": dtype, "shape": t.shape, "data_offsets": [at, at + len] }),
        );
        plan.push((t, q, len));
        at += len;
    }
    let total = at;
    let mut h = serde_json::to_vec(&serde_json::Value::Object(header))?;
    while h.len() % 8 != 0 {
        h.push(b' ');
    }

    let mut part = dst.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let started = std::time::Instant::now();
    let mut done = Unpacked { tensors: plan.len(), unpacked: 0, unrotated: 0 };
    let write = |done: &mut Unpacked| -> Result<()> {
        let mut r = BufReader::new(File::open(src)?);
        let mut w = BufWriter::with_capacity(8 << 20, File::create(&part)?);
        w.write_all(&(h.len() as u64).to_le_bytes())?;
        w.write_all(&h)?;
        let mut written = 0u64;
        for (t, q, len) in &plan {
            if watch.stopped() {
                bail!("unpacking {}", crate::sd::CANCELLED);
            }
            let bytes = read_at(&mut r, file.data + t.start, t.end - t.start)?;
            match q {
                None => w.write_all(&bytes)?,
                Some(q) => {
                    let module = t.name.trim_end_matches(".weight");
                    let rows = t.shape.first().copied().unwrap_or(1).max(1) as usize;
                    let cols = (t.shape.iter().product::<u64>() as usize) / rows;
                    if rows * cols != bytes.len() {
                        bail!("{} is {} bytes for a {:?} shape", t.name, bytes.len(), t.shape);
                    }
                    let st = file
                        .tensors
                        .iter()
                        .find(|x| x.name == format!("{module}.weight_scale"))
                        .with_context(|| format!("{} has no weight_scale", t.name))?;
                    let scales = floats(&st.dtype, &read_at(&mut r, file.data + st.start, st.end - st.start)?)?;
                    if scales.len() != rows && scales.len() != 1 {
                        bail!("{}: {} scales for {rows} rows", t.name, scales.len());
                    }
                    if q.group != 0 && !cols.is_multiple_of(q.group) {
                        bail!("{}: {cols} inputs don't divide into groups of {}", t.name, q.group);
                    }
                    let mut row = vec![0f32; cols];
                    let mut out = Vec::with_capacity(cols * 2);
                    for (o, src_row) in bytes.chunks_exact(cols).enumerate() {
                        let s = scales[if scales.len() == 1 { 0 } else { o }];
                        for (v, &b) in row.iter_mut().zip(src_row) {
                            *v = (b as i8) as f32 * s;
                        }
                        if q.group != 0 {
                            for g in row.chunks_exact_mut(q.group) {
                                transform(g);
                            }
                        }
                        out.clear();
                        for v in &row {
                            out.extend_from_slice(&crate::half::f32_to_f16(*v).to_le_bytes());
                        }
                        w.write_all(&out)?;
                    }
                    done.unpacked += 1;
                    if q.group != 0 {
                        done.unrotated += 1;
                    }
                }
            }
            written += len;
            let secs = started.elapsed().as_secs_f64().max(1e-3);
            watch.progress(written, total, written as f64 / secs);
        }
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok(())
    };
    if let Err(e) = write(&mut done) {
        let _ = std::fs::remove_file(&part);
        return Err(e.context(format!("unpacking {}", src.display())));
    }
    std::fs::rename(&part, dst).with_context(|| format!("naming {}", dst.display()))?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The forward rotation as ComfyUI applies it offline: the dense
    /// Kronecker power of H4/2, built independently of [`transform`].
    fn dense(g: usize) -> Vec<Vec<f32>> {
        let h4 = [[1., 1., 1., -1.], [1., 1., -1., 1.], [1., -1., 1., 1.], [-1., 1., 1., 1.]];
        let mut m = vec![vec![1f32]];
        while m.len() < g {
            let n = m.len();
            let mut next = vec![vec![0f32; n * 4]; n * 4];
            for (bi, hr) in h4.iter().enumerate() {
                for (bj, &hv) in hr.iter().enumerate() {
                    for i in 0..n {
                        for j in 0..n {
                            next[bi * n + i][bj * n + j] = hv * 0.5 * m[i][j];
                        }
                    }
                }
            }
            m = next;
        }
        m
    }

    /// [`transform`] is the dense rotation, and applying it twice is the
    /// identity: what makes the stored weights recoverable.
    #[test]
    fn the_rotation_is_the_dense_hadamard_and_its_own_inverse() {
        for g in [4usize, 16, 64] {
            let x: Vec<f32> = (0..g).map(|i| ((i * 37 % 11) as f32 - 5.0) * 0.1).collect();
            let r = dense(g);
            let want: Vec<f32> = (0..g).map(|i| (0..g).map(|j| r[i][j] * x[j]).sum()).collect();
            let mut got = x.clone();
            transform(&mut got);
            for (a, b) in got.iter().zip(&want) {
                assert!((a - b).abs() < 1e-5, "g={g}: {a} vs {b}");
            }
            transform(&mut got);
            for (a, b) in got.iter().zip(&x) {
                assert!((a - b).abs() < 1e-5, "g={g}: twice is not the identity");
            }
        }
    }

    fn write_file(path: &Path, tensors: &[(&str, &str, Vec<u64>, Vec<u8>)]) {
        let mut header = serde_json::Map::new();
        header.insert("__metadata__".into(), serde_json::json!({ "_quantization_metadata": "{}", "format": "pt" }));
        let mut data = Vec::new();
        for (name, dtype, shape, bytes) in tensors {
            header.insert(
                name.to_string(),
                serde_json::json!({ "dtype": dtype, "shape": shape, "data_offsets": [data.len(), data.len() + bytes.len()] }),
            );
            data.extend_from_slice(bytes);
        }
        let h = serde_json::to_vec(&serde_json::Value::Object(header)).unwrap();
        let mut file = (h.len() as u64).to_le_bytes().to_vec();
        file.extend_from_slice(&h);
        file.extend_from_slice(&data);
        std::fs::write(path, file).unwrap();
    }

    /// A rotated INT8 layer, quantized the way ComfyUI does it, comes back as
    /// the original weight within INT8's rounding; a bias and an unrotated
    /// layer come through, and the scales and configs are gone.
    #[test]
    fn a_rotated_int8_layer_comes_back_as_its_weight() {
        let dir = std::env::temp_dir().join(format!("yasdig-int8rot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (rows, cols, g) = (3usize, 32usize, 16usize);
        let w: Vec<Vec<f32>> =
            (0..rows).map(|o| (0..cols).map(|i| ((o * 7 + i * 13) % 17) as f32 * 0.01 - 0.08).collect()).collect();
        // Offline: W_rot = W·R per group, then per-row INT8.
        let mut q = Vec::new();
        let mut scales = Vec::new();
        for row in &w {
            let mut rot = row.clone();
            for c in rot.chunks_exact_mut(g) {
                transform(c);
            }
            let amax = rot.iter().fold(0f32, |m, v| m.max(v.abs()));
            let s = amax / 127.0;
            scales.extend_from_slice(&s.to_le_bytes());
            q.extend(rot.iter().map(|v| (v / s).round().clamp(-127.0, 127.0) as i8 as u8));
        }
        let plain_q: Vec<u8> = vec![10i8 as u8, (-20i8) as u8, 30, 40];
        let cfg = br#"{"format": "int8_tensorwise", "convrot": true, "convrot_groupsize": 16}"#.to_vec();
        let plain_cfg = br#"{"format": "int8_tensorwise"}"#.to_vec();
        let bias: Vec<u8> = [0.5f32, -0.25, 1.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let src = dir.join("m.safetensors");
        write_file(
            &src,
            &[
                ("blk.q.weight", "I8", vec![rows as u64, cols as u64], q),
                ("blk.q.weight_scale", "F32", vec![rows as u64, 1], scales),
                ("blk.q.comfy_quant", "U8", vec![cfg.len() as u64], cfg),
                ("blk.q.bias", "F32", vec![3], bias.clone()),
                ("blk.p.weight", "I8", vec![2, 2], plain_q),
                ("blk.p.weight_scale", "F32", vec![], 0.5f32.to_le_bytes().to_vec()),
                ("blk.p.comfy_quant", "U8", vec![plain_cfg.len() as u64], plain_cfg),
            ],
        );
        assert!(check(&src).unwrap());

        struct Never;
        impl Watch for Never {
            fn progress(&self, _: u64, _: u64, _: f64) {}
            fn stopped(&self) -> bool {
                false
            }
        }
        let dst = dir.join("m-f16.safetensors");
        let r = unpack(&src, &dst, &Never).unwrap();
        assert_eq!(r, Unpacked { tensors: 3, unpacked: 2, unrotated: 1 });

        let out = std::fs::read(&dst).unwrap();
        let hl = u64::from_le_bytes(out[..8].try_into().unwrap()) as usize;
        let head: serde_json::Value = serde_json::from_slice(&out[8..8 + hl]).unwrap();
        let body = &out[8 + hl..];
        let names: Vec<&String> = head.as_object().unwrap().keys().filter(|k| *k != "__metadata__").collect();
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(head["__metadata__"].get("_quantization_metadata").is_none());
        let get = |name: &str| -> Vec<f32> {
            let t = &head[name];
            let (a, b) = (t["data_offsets"][0].as_u64().unwrap() as usize, t["data_offsets"][1].as_u64().unwrap() as usize);
            floats(t["dtype"].as_str().unwrap(), &body[a..b]).unwrap()
        };
        assert_eq!(head["blk.q.weight"]["dtype"], "F16");
        let back = get("blk.q.weight");
        for (o, row) in w.iter().enumerate() {
            let amax = row.iter().fold(0f32, |m, v| m.max(v.abs()));
            for (i, want) in row.iter().enumerate() {
                // INT8 rounding (half a step of the rotated row's scale, spread
                // by the rotation) plus f16's.
                assert!((back[o * cols + i] - want).abs() < amax / 127.0 * 2.0 + 1e-3, "[{o},{i}]");
            }
        }
        assert_eq!(get("blk.p.weight"), [5.0, -10.0, 15.0, 20.0]);
        assert_eq!(get("blk.q.bias"), [0.5, -0.25, 1.0]);
        assert!(!dir.join("m-f16.safetensors.part").exists());

        // A packed W4 file is refused by name.
        let w4 = dir.join("w4.safetensors");
        let cfg = br#"{"format": "asym_w4a8_int8"}"#.to_vec();
        write_file(&w4, &[("x.comfy_quant", "U8", vec![cfg.len() as u64], cfg), ("x.weight", "I8", vec![1, 2], vec![0, 0])]);
        assert!(format!("{:#}", check(&w4).unwrap_err()).contains("asym_w4a8_int8"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

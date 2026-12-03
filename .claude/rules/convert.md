---
paths:
  - "src/convert.rs"
  - "src/foldscale.rs"
  - "src/half.rs"
  - "src/merge.rs"
  - "web/js/convert.js"
  - "web/js/merge.js"
  - "src/int8rot.rs"
---

# Convert

- **Convert** (`src/convert.rs`, `-M convert`; the Models tab's `#panel-gm-convert`,
static markup, its rail button in the Tools fold after Installed (`build()`) — file, type, the
button; role/estimate/dest are the selects' `title`s): a file's on-disk type isn't its run
cost — Vulkan has no fp8 matmul, so `Linear::forward` casts to BF16 in-graph; `q4_K`
is the first type actually multiplied.
- **The component flag renames tensors** (`--diffusion-model` →
  `model.diffusion_model.`, `--vae` → `vae.`, `--t5xxl` → `text_encoders.t5xxl.transformer.`,
  `-m` → none). `Slot::for_role` derives it from the role; roles with no slot
  (`--llm`, `--clip_vision`) aren't listed.
- **VAE f16 saves memory, not decode time.** `Settings::vae_conv_direct` (on,
  page-level) is the decode speedup (Klein 9B VAE 9.3 s → 0.9 s).
- **Safetensors VAE → f16 is native** (`Plan::native`, `half::safetensors_to_f16`),
  since sd.cpp's converter aborts on the Flux.2 VAE's i32 tensor
  (`f32_to_f16_rounds_to_nearest_even`). List grouped by `Candidate::group`.
- **`-t 1` is load-bearing** — sd.cpp's multithreaded converter races the loader's
  `file_data` (aborts ~1 in 3, could write wrong bytes). Revisit if upstream locks.
- **GGUF folds 5-D shapes**, so the Wan VAE's `z_dim` is read off `conv2.bias`
  (`Tensors::vector_len`; `a_vae_survives_the_trip_through_gguf`).
- **Scaled-fp8 scales must be folded** (`foldscale::fold` after `Engine::convert`;
  `fold-scales` for old files; `doctor` names them) — else matmuls run 250–11 000×
  too large and render as a mesh. **Block field offsets in `foldscale::layout` are
  ggml's `block_*` structs** (`a_scaled_fp8_file_folds_into_its_weights`); each
  weight/scale pair is written under a journal.
- **ComfyUI INT8 is unpacked natively** (`src/int8rot.rs`, `Plan::int8`,
  `Engine::convert_step`): `Q × scale` per row, then sd.cpp's own Hadamard `transform`
  per `convrot_groupsize` group (symmetric, its own inverse). `.weight_scale`,
  `.comfy_quant` and `.input_scale` are dropped, as is `_quantization_metadata`. Into
  `out` when that's a `.safetensors` (Merge/Bake's f16 copy), else a `work/merge/` stage
  that sd-cli converts. `check` refuses packed W4 (`asym_w4a8_int8`, `convrot_w4a4`).
  Verified 2026-12-02 against an independent numpy un-rotation (within q8_0 rounding),
  and the un-rotated weights show the outlier channels the rotation had spread.
- **`foldscale` reads GGUF only**, so it never touches INT8 safetensors. Its
  `.weight_scale` pairs would catch INT8's, which aren't fp8 scales. Bake's
  `has_scales` tells them apart by the `.comfy_quant` beside them.
- `estimate` transcribes `tensor_should_be_converted` (within 0.01%). The type table
  is served, not copied into the page.

## Merge

**Merge** (`src/merge.rs`, `Engine::merge`, `#panel-gm-merge`, `merge.js`; rail button
under Convert): weighted sum `A + α(B − A)` or add difference `A + α(B − C)`, native,
a tensor at a time, into a safetensors beside A. Same family only (`plan`).

- **The merge reads floats only.** Any q-type/fp8 tensor marks the file `unpack`:
  sd-cli `-M convert --type f16` through the file's own slot into `work/merge/` (a
  sandbox root), then `foldscale::fold`. A q-type *result* is an f16 stage then
  sd-cli through **A's** slot. `Cleanup` removes every stage on every exit.
- **Matched on the name minus `model.diffusion_model.`** (`key`): an unpacked bare
  DiT gains that prefix. The output keeps A's names. Shapes compare in `ne` order
  with trailing 1s trimmed (GGUF vs safetensors).
- **Under `MIN_COVERAGE` (half of A's float elements) is refused**, not written.
  Half, because a bundled SDXL against a bare UNet matches ~74%.
- **A ComfyUI INT8 input is unpacked natively** (`Candidate::int8`, `unpack_plan`), not
  by sd-cli; packed W4 is `refused` and listed greyed out.
- **A 1-D f32 tensor stays f32** (norms/biases), as sd.cpp keeps them.
- **Stop is native**: `Monitor::begin_native` for the whole job makes `cancel` set the
  flag when no child is running; `merge_files` polls it between tensors. `begin` (an
  sd-cli step) clears `cancelled`, so `Engine::merge` checks it before each step.
- **The disk check is the peak** (`check_space`): unpacked inputs + merged together,
  then stage + quantized; `same_disk` decides whether they add.

## Bake in LoRAs

Merge's third method (`mmode` `bake`, `POST /bake`, `merge::plan_bake`,
`Engine::bake`, `SdRunner::bake`, job kind `bake`; the page's third `loraPicker`):
sd-cli `-M convert` with the tags in `-p` and `--lora-model-dir`
(`convert_model_in_memory`).

- **A window at a time** (our `0002-convert-bake-in-windows.patch`): registered at
  `ResidencyMode::Disk`, and `stream_tensor_data` runs `prepare_params` (load + LoRA),
  writes, then `release_`/`evict_compute_backend_params` per ~2 GiB window. Byte-identical
  to the whole-model bake; SDXL 7.3 → 2.7 GB peak, Krea 2 q8_0 ~26 → 5.9 GB. Per-window
  "(n / m) applied" lines are summed by `lora_report` (Immediate: applied add, `of` is
  the max). `bake_peak` estimates it (two windows, the export buffer, LoRAs twice).
- **A tensor's width is set by the types** (`loaded_bytes` transcribes
  `load_model_into_memory`): quantized → f16; half → its own width if the export keeps
  the type, **else f32**. So the bake writes the source's own float type (`bake_type`)
  and a q-type result is a second, streamed convert. Checked against free RAM
  (`free_ram`: MemAvailable / `GlobalMemoryStatusEx`) with sd.cpp's headroom.
- **Not `-t 1`**: the export reads from memory (`export_tensor_from_memory`), not the
  racing loader; one thread would make the LoRA matmuls crawl.
- **A scaled-fp8 source is unpacked and folded first**: a delta added before
  `foldscale` would be multiplied by the scale. Detected by name (`has_scales`),
  since `foldscale::pending` reads GGUF only. An INT8 source is unpacked natively.
- **The stage is re-converted through the same slot**: `--diffusion-model` on an
  already-prefixed file doesn't prefix twice (checked 2026-12-02).
- **Counts**: a convert prints no apply-mode line, so `run_tail` seeds
  `LoraMode::Immediate` when `-M convert` has `-p`; `prompted` (clears/sets
  `lora_note`) is split from `diffusion` (placement).
- An unidentified LoRA (`LoraBase::Unknown`) is offered for every family and bakes
  "successfully" into the wrong one with a skipped-tensors note (a Qwen-Image 2.1 LoRA
  into Klein 4B: 216 applied, 40 skipped). The note is the only guard.

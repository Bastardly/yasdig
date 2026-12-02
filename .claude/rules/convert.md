---
paths:
  - "src/convert.rs"
  - "src/foldscale.rs"
  - "src/half.rs"
  - "src/merge.rs"
  - "web/js/convert.js"
  - "web/js/merge.js"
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
- **A 1-D f32 tensor stays f32** (norms/biases), as sd.cpp keeps them.
- **Stop is native**: `Monitor::begin_native` for the whole job makes `cancel` set the
  flag when no child is running; `merge_files` polls it between tensors. `begin` (an
  sd-cli step) clears `cancelled`, so `Engine::merge` checks it before each step.
- **The disk check is the peak** (`check_space`): unpacked inputs + merged together,
  then stage + quantized; `same_disk` decides whether they add.
- **LoRA bake-in is sd-cli's** (not wired yet): `-M convert` with `<lora:…>` tags merges
  them (`convert_model_in_memory`), but loads the **whole model in RAM** at f16/f32 —
  a RAM check before offering it on Flux/Qwen-sized models.

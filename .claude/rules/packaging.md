---
paths:
  - "build.rs"
  - "src/bundle.rs"
  - "src/home.rs"
  - "src/startup.rs"
  - ".github/**/*"
  - "packaging/**/*"
  - "patches/**/*"
  - "site/**/*"
  - "llm/CMakeLists.txt"
  - "CHANGELOG.md"
  - "Cargo.toml"
  - "THIRD_PARTY_LICENSES.md"
---

# Packaging, releasing, the website

## Packaging

A release is **one executable** per OS with sd-cli and the page inside it
(`.github/workflows/release.yml` on a `v*` tag), shipped as an **archive holding a
`yasdig/` folder** (the program plus `packaging/README.txt`): a `.zip` on Windows
(Edge's SmartScreen warns far less than for a bare unsigned `.exe`), a `.tar.gz` on
Linux (keeps the executable bit). Double-clicked, it creates its folders beside
itself, starts, opens the browser. Not Tauri (WebKitGTK would be a dependency).
**`cargo build --release` is the whole recipe.** sd.cpp is a gitignored clone at
`./stable-diffusion.cpp/`; `build.rs` builds `sd-cli` into `build-yasdig/` there and a
*release* build embeds it (`build.rs` → `src/bundle.rs`, unpacked to `bin/sd-cli` on
start). Debug builds never embed (link time); a failed sd.cpp build warns in debug,
errors in release. `YASDIG_SD_CLI=<path>` overrides. The repo's `models.toml` names
`build-yasdig/bin/sd-cli`.

**sd.cpp is patched**: `build.rs` applies `patches/stable-diffusion.cpp/*.patch`
(`apply_patches`: applied, or skipped when its reverse applies, else a hard error —
a bump of `SD_CPP_REF` must rebase them). Today three: `0001` LTXAV takes `--control-video`
with `--hires` as the first pass (`flags.control_first_pass` in `video_ltx.dgl`, the
last frame held to 8k+1); `0002` bakes LoRAs a ~2 GiB window at a time
(`convert.md`); `0003` restores `--ref-image-args vae_input_max_pixels` (a reference
area cap). Regenerate a patch with `git -C stable-diffusion.cpp diff -- <files>`.

`build.rs` traps: it **reruns on `.git/logs/HEAD`, not the source tree** (hand edit to
sd.cpp needs `touch build.rs`); **configure is stamped on success**
(`.yasdig-configured`), not judged by `CMakeCache.txt`.

Five things break silently:

- **Home folder is `home::config_path`**: an argument, else `models.toml` in the CWD,
  else this checkout when the exe is inside its `target/`, else the exe's folder —
  never the CWD alone. `home::ensure` creates only what is missing. **An exe folder
  inside `temp_dir()` is refused** (`in_temp`): double-clicking it inside the zip runs
  it from a folder Windows deletes, models and all.
- **`[sd].binary` wins over the bundle**; `Config::load` unpacks only when it's unset.
- **Unpack is keyed on the stamp `bin/sd-cli.version`** (build.rs's hash), not on
  hashing 93 MB. Binary goes through `.part` + rename, stamp written last.
- **The page is served from `web/` when present, else `WEB_FILES`** (`web::serve`).
  `doctor` checks files on disk only when it reads them.
- **The listener binds before the GPU worker starts** (`Engine::new` sweeps `work/`).
  Port is `startup.toml`'s (`src/startup.rs`). A taken port is asked `GET /instance`;
  `startup::bind`: same folder *and* build → hand over (open browser, exit); any other
  yasdig → `POST /shutdown {"clear":false}` and take the port; non-yasdig → never
  touched, try the next of 20. `"app":"rustimage"` is accepted (transitional).
  **`build_id` is read once, first thing in `run`** (re-read, a rebuilt binary hands
  over to a stale server). **Takeover must send `clear:false`**.

**A master push builds Windows alone** (same `release.yml`, the Linux job skipped,
`publish`/`scan` tag-only): a 14-day workflow artifact to try on a Windows PC, and
`cargo test` on Windows. **Not when its commit already has a `v*` tag** (the `tagged`
job, `git ls-remote`): a release pushes both, and the tag's run does it all.
**sd-cli and yasdig-llm are cached** (`native/`, keyed on both refs, the Vulkan
version, `build.rs`, `patches/`, `llm/` and `release.yml`): a hit skips the clones
and C++ builds and the Build step hands them to build.rs as `YASDIG_SD_CLI`/
`YASDIG_LLM` — **that step's env only**, or `cargo test` embeds 93 MB per test binary. Never a rolling pre-release — the site's buttons read
`/releases` with pre-releases included.

**Releasing** (`v*` tag → `release.yml`, ~9 min; pushing `master` also deploys the
site when `site/` or `web/tokens.css` changed):

1. Commit the work. In `CHANGELOG.md` turn `## Unreleased` into `## X.Y.Z — date`;
   bump `version` in `Cargo.toml` and `yasdig`'s entry in `Cargo.lock`; `cargo build`;
   commit "Release vX.Y.Z"; `git tag -a vX.Y.Z -m "yasdig vX.Y.Z"`.
2. `git push origin master vX.Y.Z`.
3. **Write the release page's notes** — never leave only GitHub's generated
   "Full Changelog" link. The version's CHANGELOG section, plus a link to the full
   changelog, into a file, then **right after the push**
   `gh release create vX.Y.Z --verify-tag --title vX.Y.Z --notes-file <file>`: the
   workflow's publish job finds the release and only uploads the archives to it,
   keeping title and notes. If it already ran, `gh release edit vX.Y.Z --notes-file`.
4. Watch it (`gh run watch`); check both archives are on the release, and — about
   20 minutes later — the `scan` job's summary (Linux only) in the run.

**Trust without a certificate**: `publish` also writes `SHA256SUMS` and a build
provenance attestation (`actions/attest-build-provenance`); then the `scan` job
(`.github/workflows/scan.yml`, reusable, also runnable by hand with a tag) uploads
the **Linux** archive and the program inside it to VirusTotal — **Windows isn't
scanned** (dropped 2026-11-01: an unsigned exe drew a 1/69 guess-flag every release
and no certificate is in reach; old releases' notes keep theirs)
(`.github/scripts/virustotal.sh`: bash, curl, jq; secret **`VT_API_KEY`**, Public API
at 4 calls/min). It runs after the release is public and never blocks one.

- **The scan is private to the pipeline** (asked for, 2026-11-25): job summary, a
  `::warning` when an engine flags, `scan.json` as the run's artifact — **never the
  release notes, yasdig.com or a README badge**. v0.13.1's program drew Microsoft's
  `Trojan:Script/Wacatac.C!ml` (1/62; the archive holding it 0/61), and non-technical
  visitors read "1 engine flagged it" as "a trojan". A `!ml` name is a model's guess
  that reappears when the bundled sd-cli/llm changes; submit the hash to Microsoft
  (wdsi file submission, *software developer*) rather than investigating from scratch.
  Releases v0.2.0–v0.13.1 keep their old VirusTotal notes section
  (`<!-- yasdig-scan-begin/end -->`) and `scan.json`/`badge.json` assets, on purpose.
- **`publish` writes the notes' *Checking a download* block** (SHA-256s from
  `SHA256SUMS`, the `sha256sum`/`certutil`/`gh attestation verify` lines) between
  `<!-- yasdig-check-begin/end -->`, below the hand-written notes, replaced on a
  re-run. A later `gh release edit --notes-file` drops it: re-run `publish` or
  keep the block in the file.
- **The site's dialog hash is GitHub's own `digest` of the asset**, there from upload.

`build.rs` is a table of two native builds (`BUILDS`): sd.cpp's `sd-cli`, and the
agent's `yasdig-llm` from our `llm/` against a gitignored `./llama.cpp/` clone (into
`llama.cpp/build-yasdig/`, `cfg(bundled_llm)`, `YASDIG_LLM`). A missing llama.cpp clone
is a warning even in release — the build then has no agent. `src/bundle.rs` is the same
table (`bundle::SD`, `bundle::LLM`). CI pins `LLAMA_CPP_REF` beside `SD_CPP_REF`.

sd.cpp flags in `build.rs` (`GGML_NATIVE=OFF`, `GGML_OPENMP=OFF`, `/MT`) make it
portable; the workflow fails if sd-cli links anything but the Vulkan loader and libc.
Static libstdc++ is a workflow `LDFLAGS` (Fedora lacks `libstdc++.a`; CI's Ubuntu 22.04
is what travels). Model-folder names shown to the page go through `config::slash_name`
so they read `sdxl/x` on Windows too.

## Website, licences

- **Video left nightly**: `nightly_video` is gone from `Settings` (an old file
  with it still loads — no `deny_unknown_fields` — and the key drops on the next save).
  A future unfinished feature can bring the section back.
- **Website**: `site/` (yasdig.com), deployed by `.github/workflows/pages.yml`, kept
  out of `docs/`. **Generated**: `node site/build.mjs` writes `_site/` (gitignored)
  from `layout.html` (the rail, the phone's burger bar), `pages/*.html` (a leading
  comment holds `title:`/`description:`, both required) and `partials/`. Every route
  is a whole static page — no SPA — so crawlers and scripts-off visitors get the text;
  absolute paths throughout (`404.html` is served at any depth).
  - **Preview**: `node site/serve.mjs` (127.0.0.1:8090) rebuilds per page request and
    answers the GitHub API from `site/mock/releases.mjs` — `download.js` points at
    `/mock-api` on localhost; `?mock=prerelease|noattest|nolinux|down`
    shows each dialog state. Mocks never reach `_site/`.
  - **Tokens are the app's**: `web/tokens.css` is copied in as is; the site's own
    tokens (`--sp-8`, `--page-w`, …) are in `site/style.css`'s `:root`. The build
    **fails on a `var(--x)` nothing defines** — a renamed app token shows up here.
  - **`/guide/<id>/` is the site's guide**: `site/pages/guide-{id}.html` per `GUIDE` row
    in `build.mjs` (About and Intro to models pinned, the rest by title). **The app's
    Help tab was retired for it** (asked for, 2026-11-14): the tab row's *Guide ↗* links
    here, tooltips name "yasdig.com's guide", and the footer's *Licences* opens
    `GET /licences`. A guide page is written once, here; the app holds no copy.
  - **`<media src=…>`** in a page: a file from `site/media/` (picture, or a muted
    looping webm that plays while in view). A missing file is a labelled empty frame
    **in the preview only** (`build({preview})`, `--preview`); the deploy leaves it
    out, and both list it. `*.png` is gitignored repo-wide; `site/media/*.png` is excepted.
  - Feature pages (`image`, `refine`, `video`, `assistant`, `cast`, `models`) are
    handwritten from README/`docs/guide.md`: **a feature change that the README
    gets may need the page too.** `sitemap.xml`, `robots.txt`, canonical/OG tags and
    the home page's JSON-LD come from the build.

  The download flow (`site/partials/downloads.html` + `site/js/download.js`, on `/`
  and `/download/`): buttons repoint via `api.github.com/…/releases` (not `releases/latest`, which skips
  pre-releases); failure leaves the Releases link. **Both buttons open a dialog
  first** (`#win-dialog`, `#linux-dialog`, `askFirst`): how to start it, then a
  *Checked* block (`checked()`): version, the SHA-256 with a copy button (no
  VirusTotal line, on purpose: see the scan above), and — when `api.github.com/…/attestations/<digest>` has one — the
  build attestation. Asset names
  (`yasdig-windows-x86_64.zip`, `yasdig-linux-x86_64.tar.gz`; the regexes still match
  the bare files older releases carry) must match `release.yml`. The Windows dialog
  also says what SmartScreen will show and why; a dialog opens only once the script
  found the file, and its own link downloads.
- **Licences**: Apache-2.0. `THIRD_PARTY_LICENSES.md` (sd.cpp, ggml and their bundled
  libs verbatim, plus the crate table from `cargo tree -e normal` × `cargo metadata`)
  is compiled in and served at `GET /licences`. **Regenerate on an sd.cpp or llama.cpp bump or a new
  crate.**

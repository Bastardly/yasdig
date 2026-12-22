# Working on Yasdig

Start with [CLAUDE.md](CLAUDE.md) for invariants, commands and the area index.
Open the relevant files in [.claude/rules/](.claude/rules/) yourself. Their
`paths` front matter may not load automatically, especially when starting
from `src/main.rs`, `src/pipeline.rs` or `src/config.rs`. For Assistant behavior
also read `specs/assistant.md` when available. The local specs are git-ignored.

If the shared mind is connected, use project **Yasdig** and your own agent
identity. Read the relevant subject first and file findings under that subject.

## Trace a change

Search for a route on both sides, for example
`rg -n '/adjust' src web/js`. The app uses Rust and plain ES
modules. The separate public website lives in `site/`.

| Area | Start here | Follow through |
| --- | --- | --- |
| HTTP and page | `src/main.rs` → `route`, `src/agent/routes.rs` | `web/js/app.js` starts the page. Register new assets in `src/web.rs` → `WEB_FILES`. See `.claude/rules/web.md` for the module map. |
| Generate and passes | `Work`, `diffuse`, `run_image` in `src/main.rs` | `src/jobs.rs` → `pipeline::Engine` → `src/sd.rs`. Check the direct reply and the `/jobs/latest` poll in `web/js/jobs.js`. |
| Viewer and saves | `JobKind` on the display worker → `pipeline::Display` | `web/js/viewer.js` shares controls between `image.js` and `outputs.js`. Follow `Retained`, `src/edits.rs` and `src/workitems.rs` for persistence. |
| Models and settings | `src/discover.rs`, `Config::registry`, `src/settings.rs` | Check `.claude/rules/settings.md` for every layer of a new knob. Catalog downloads run separately in `src/downloads.rs`. |
| Video | `src/story.rs` orders scenes and shots | A shot is a `Clip` in `src/videos.rs`. Trace `web/js/storyboard.js` and `video.js` together. |
| Assistant | `src/agent/mod.rs` → `step` | `session.rs` selects the next step, `chat.rs` persists it and `src/llm.rs` runs the driver. |

The diffusion and display workers share retained images and the FSR device.
Distinguish a live `image_id` from a durable work item ID or output stem.
Check the Image, Output and Agent slots when a job can finish after navigation.
Keep scratch ownership separate from user files. Use temporary stores for
tests involving deletes, favorites or recovery.

## Verify

- `cargo test` runs without a GPU, including shader validation. Some HTTP and
  sandbox tests create local listeners. If they fail with `PermissionDenied`,
  check the test environment's socket permissions.
- `node --test web/js/*.test.js` runs the browser module tests without npm.
  Keep the default per-file isolation. `listtools.test.js` stubs `document`
  and `modules.test.js` expects it to be absent. Check interactive flows separately.
- See [docs/building.md](docs/building.md) for native builds and the area
  guides for GPU checks. Keep upstream changes as patches under `patches/`.
- Before launching a server, check `startup.toml` and `src/startup.rs` →
  `bind`. Startup can replace a running instance and clears `work/current/`.

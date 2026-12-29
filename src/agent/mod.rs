//! The Assistant: a local vision-language model that helps with prompts and
//! settings, describes pictures as prompts, and runs a bounded generate →
//! critique → revise loop over a chat's own copy of the Image tab's settings.
//!
//! One turn is one run of the llama.cpp driver ([`crate::llm`]) on the job
//! queue — nothing stays loaded between turns, so sd-cli has the whole card
//! the moment a turn is done. A chat's work is one queue entry, a *leg*, that
//! the worker hands [`step`] a step at a time: a turn, one picture of a round,
//! a pass on a keeper. What the next step is, and what a reply does, is
//! [`session`]'s, decided without a GPU.

pub mod chat;
pub mod check;
pub mod context;
pub mod enhance;
pub mod filmvideo;
pub mod knobs;
pub mod routes;
pub mod schema;
pub mod session;
pub mod skills;
pub mod toolkit;

use crate::agents::{self, AgentModel};
use crate::catalog::Catalog;
use crate::config::Config;
use crate::llm::{self, LlmRunner, Request, Sampling};
use crate::pipeline::{EditRequest, Engine, EscalateRequest, Slot};
use crate::workitems::Shelf;
use anyhow::{anyhow, bail, Context as _, Result};
use chat::{ActionState, ChatStore, ImageRef, Mode, Msg, Next, State};
use session::Step;
use std::path::PathBuf;

/// Tokens a reply may run to. A critique's notes, a row of answers per
/// picture and a reply come to about 600; the rest is room. A storyboard is
/// a cast's looks and prompts and up to twenty shots: several times that.
fn n_predict(mode: Mode) -> u32 {
    if mode == Mode::Story { 3072 } else { 1024 }
}

pub fn store(cfg: &Config) -> ChatStore {
    ChatStore::new(&cfg.base_dir.join("work"), &cfg.user_dir())
}

/// The agent a chat runs on: the one it names, else Settings' default, else
/// the first installed.
pub fn agent_for(cfg: &Config, name: Option<&str>) -> Result<AgentModel> {
    let scan = agents::scan(&cfg.agent_dir());
    let default = crate::settings::Settings::load_or_default(&cfg.user_dir()).agent.agent;
    for n in [name, default.as_deref()].into_iter().flatten() {
        if let Some(m) = scan.models.iter().find(|m| m.name == n) {
            return Ok(m.clone());
        }
    }
    scan.models.into_iter().next().ok_or_else(|| {
        anyhow!(
            "no agent model is installed — Models → Agent models has some, or put a GGUF and its \
             mmproj in a folder of their own under {}",
            cfg.agent_dir().display()
        )
    })
}

/// How a turn runs on `m`: the catalog card's numbers where the file is one
/// of its downloads, the file's own sampling where it says, the defaults else.
pub struct Tuning {
    pub n_ctx: u32,
    pub image_side: u32,
    pub sampling: Sampling,
}

pub fn tuning(cfg: &Config, m: &AgentModel) -> Tuning {
    let card = Catalog::get().agent_for(&cfg.agent_dir(), &m.lm);
    let mut sampling = Sampling::default();
    if let Some(s) = card.and_then(|c| c.sampling) {
        sampling = Sampling { temp: s.temp, top_p: s.top_p, top_k: s.top_k, min_p: s.min_p, seed: 0 };
    } else {
        sampling.temp = m.meta.temp.unwrap_or(sampling.temp);
        sampling.top_p = m.meta.top_p.unwrap_or(sampling.top_p);
        sampling.top_k = m.meta.top_k.unwrap_or(sampling.top_k);
    }
    let n_ctx = card.map_or(8192, |c| c.n_ctx);
    Tuning {
        // Never past what the model was trained to.
        n_ctx: m.n_ctx_train.map_or(n_ctx, |t| n_ctx.min(t as u32)),
        image_side: card.map_or(512, |c| c.image_side),
        sampling,
    }
}

/// A picture shrunk to `side` on its longest edge (never enlarged), as PNG.
pub fn shrink_png(src: &[u8], side: u32) -> Result<Vec<u8>> {
    let img = image::load_from_memory(src).context("reading a picture")?;
    let img = if img.width().max(img.height()) > side {
        img.resize(side, side, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    let mut out = Vec::new();
    img.to_rgb8().write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)?;
    Ok(out)
}

/// The bytes behind one of a chat's pictures, at their best: a work item's
/// archived (unsharpened) PNG while it exists, else the chat's own copy.
fn picture_bytes(cfg: &Config, store: &ChatStore, chat_id: &str, img: &ImageRef) -> Result<Vec<u8>> {
    let items = crate::workitems::Store::new(&cfg.base_dir.join("work"), &cfg.user_dir());
    if img.kind == "item" {
        for shelf in [Shelf::Work, Shelf::Favorites] {
            let p = items.image_path(shelf, &img.id);
            if let Ok(b) = std::fs::read(&p) {
                return Ok(b);
            }
        }
    }
    if img.kind == "output" {
        if let Some(b) = items.find_output(&img.id).and_then(|p| std::fs::read(p).ok()) {
            return Ok(b);
        }
    }
    let folder = if img.kind == "attach" { "att" } else { "img" };
    let p = store.file(chat_id, folder, &img.file).ok_or_else(|| anyhow!("a picture with a bad name"))?;
    std::fs::read(&p).with_context(|| format!("reading {}", p.display()))
}

/// Pictures a turn sees, copied into scratch at `side` (invariant 8: the
/// driver never reads a durable path, and on Windows `user/` isn't a folder
/// its sandbox may open). Removed when dropped.
struct Staged(Vec<PathBuf>);

impl Drop for Staged {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn stage(cfg: &Config, store: &ChatStore, chat_id: &str, imgs: &[ImageRef], side: u32) -> Result<Staged> {
    let dir = crate::pipeline::scratch_dir(&cfg.base_dir.join("work"));
    std::fs::create_dir_all(&dir)?;
    let mut out = Staged(Vec::new());
    for (k, img) in imgs.iter().enumerate() {
        let png = shrink_png(&picture_bytes(cfg, store, chat_id, img)?, side)?;
        let p = dir.join(format!("agent-{chat_id}-{k}.png"));
        std::fs::write(&p, png)?;
        out.0.push(p);
    }
    Ok(out)
}

/// The bytes of a picture a message is about to attach: a work item's or an
/// output's, at full size, for [`keep_picture`].
pub fn attach_bytes(cfg: &Config, kind: &str, id: &str) -> Result<Vec<u8>> {
    if !crate::workitems::valid_id(id) {
        bail!("'{id}' is not a picture id");
    }
    let items = crate::workitems::Store::new(&cfg.base_dir.join("work"), &cfg.user_dir());
    let path = match kind {
        "item" => [Shelf::Work, Shelf::Favorites].into_iter().map(|s| items.image_path(s, id)).find(|p| p.is_file()),
        "output" => items.find_output(id),
        _ => bail!("a picture is a work item or an output, not '{kind}'"),
    };
    let path = path.ok_or_else(|| anyhow!("that picture is gone"))?;
    std::fs::read(&path).with_context(|| format!("reading {}", path.display()))
}

/// Keep a picture in the chat: its own copy under `img/`, and the tile.
pub fn keep_picture(store: &ChatStore, chat_id: &str, name: &str, png: &[u8]) -> Result<()> {
    let dir = store.dir(chat_id);
    std::fs::create_dir_all(dir.join("img"))?;
    std::fs::write(dir.join("img").join(name), shrink_png(png, chat::PREVIEW_SIDE)?)?;
    std::fs::write(store.thumb_path(chat_id), shrink_png(png, 256)?)?;
    Ok(())
}

/// One step of chat `id`'s leg, for the worker. `Ok(true)` goes on (the
/// queue puts the leg back, behind anything waiting), `Ok(false)` ends it.
pub fn step(engine: &mut Engine, queue: &crate::Jobs, id: &str, job: u64) -> Result<bool> {
    let cfg = engine.cfg().clone();
    let store = store(&cfg);
    if queue.stopping(job) {
        end_stopped(&store, id);
        return Ok(false);
    }
    // A round that hasn't begun is begun here, where its seed is drawn.
    let mut chat = store.update(id, |c| {
        if session::needs_round(c) {
            session::start_round(c, (rand_seed() & 0x7fff_ffff) as i64);
        }
        c.session.state = State::Running;
        c.session.job = Some(job);
        Ok(c.clone())
    })?;
    let label = |what: &str| {
        let title = if chat.title.is_empty() { "Agent".to_string() } else { format!("Agent · {}", chat.title) };
        format!("{title} · {what}")
    };
    let step_now = session::next_step(&chat);
    let result = match step_now {
        Step::End => {
            store.update(id, |c| {
                c.session.state = session::finished(c);
                c.session.job = None;
                Ok(())
            })?;
            return Ok(false);
        }
        Step::Turn(mode) => {
            queue.relabel(job, label(match mode {
                Mode::Chat => "reply",
                Mode::Plan => "planning",
                Mode::Critique if chat.session.sweep.is_some() => "comparing",
                Mode::Critique => "looking at the round",
                Mode::Describe => "describing",
                Mode::Verdict => "writing the answer",
                Mode::Story => "writing the storyboard",
                Mode::Take => "watching the shot",
            }));
            // The storyboard as the person left it is what the turn sees.
            if chat.film.as_ref().is_some_and(|f| f.video.is_some()) {
                if let Err(e) = filmvideo::pull(&cfg, &store, id) {
                    eprintln!("[yasdig] agent: reading the film's Video: {e:#}");
                }
                chat = store.load(id)?;
            }
            turn(engine, &store, &mut chat, mode)
        }
        Step::Image { round, k } => {
            queue.relabel(job, label(&format!("round {round}, picture {}/{}", k + 1, session::round_size(&chat))));
            picture(engine, queue, &store, &chat, round, k)
        }
        Step::Escalate(action) => {
            queue.relabel(job, label("finishing a keeper"));
            escalate(engine, &store, &chat, action)
        }
        Step::CastTry => {
            let name = chat.cast.as_ref().map_or(String::new(), |c| c.name.clone());
            queue.relabel(job, label(&format!("drawing {name} for the cast")));
            cast_try(engine, &store, &chat)
        }
        Step::Enhance(k) => {
            let n = chat.film.as_ref().map_or(0, |f| f.shots.len());
            queue.relabel(job, label(&format!("writing part {}/{n} in full", k + 1)));
            enhance_shot(engine, &store, &chat, k)
        }
        Step::CastPicture(_) | Step::CastSheet(_) | Step::Keyframe(_) => {
            queue.relabel(job, label(&board_label(&chat, step_now)));
            board_picture(engine, &store, &chat, step_now)
        }
    };
    // What the film changed is written into its Video.
    // A cast picture is part 1's reference on H3, so it is written too.
    let writes = matches!(
        step_now,
        Step::Turn(Mode::Story) | Step::Enhance(_) | Step::Keyframe(_) | Step::CastPicture(_) | Step::CastSheet(_)
    );
    if result.is_ok() && writes {
        if let Err(e) = filmvideo::push(&cfg, &store, id) {
            let _ = store.update(id, |c| {
                c.note(format!("The film couldn't be written into its video: {e:#}"));
                Ok(())
            });
        }
    }
    match result {
        Ok(()) => {
            let c = store.load(id)?;
            let more = session::next_step(&c) != Step::End && !queue.stopping(job);
            if !more {
                store.update(id, |c| {
                    c.session.state = if queue.stopping(job) {
                        session::close_session(c);
                        State::Stopped
                    } else {
                        session::finished(c)
                    };
                    c.session.job = None;
                    Ok(())
                })?;
            }
            Ok(more)
        }
        Err(e) if queue.stopping(job) || e.to_string().ends_with(crate::sd::CANCELLED) => {
            end_stopped(&store, id);
            Ok(false)
        }
        Err(e) => {
            let msg = format!("{e:#}");
            let _ = store.update(id, |c| {
                c.session.state = State::Failed;
                c.session.job = None;
                c.session.error = Some(msg.clone());
                c.note(format!("Stopped on an error: {msg}"));
                Ok(())
            });
            Err(e)
        }
    }
}

fn end_stopped(store: &ChatStore, id: &str) {
    let _ = store.update(id, |c| {
        c.session.state = State::Stopped;
        c.session.job = None;
        session::close_session(c);
        c.note("Stopped.");
        Ok(())
    });
}

pub(crate) fn rand_seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(chat::now_ms() as u128);
    h.finish()
}

/// One turn of the agent.
fn turn(engine: &mut Engine, store: &ChatStore, chat: &mut chat::Chat, mode: Mode) -> Result<()> {
    let cfg = engine.cfg().clone();
    let model = agent_for(&cfg, chat.agent.as_deref())?;
    let tune = tuning(&cfg, &model);
    let tk = toolkit::resolve(&cfg, chat);
    let (all_skills, _) = skills::load(&user_skills_dir(&cfg));
    // A storyboard is written for the video model as much as the image one.
    let video_family = tk.video.as_ref().map(|v| v.family).filter(|_| mode == Mode::Story);
    let families: Vec<&str> = tk.family.into_iter().chain(video_family).collect();
    let (skill_text, used, _dropped) = skills::select(&all_skills, &families, mode);

    // What it looks at: a session's reference first (the plan and every
    // critique judge against it), then the round to judge, or what the
    // newest message attached.
    let reference: Vec<ImageRef> = match mode {
        Mode::Plan | Mode::Critique => chat.session.reference.clone(),
        _ => Vec::new(),
    };
    let checks: &[String] = &chat.session.checks;
    let own: Vec<ImageRef> = match mode {
        Mode::Critique => chat
            .messages
            .iter()
            .rev()
            .find_map(|m| match m {
                Msg::Batch { round, images, .. } if *round == chat.session.round => Some(images.clone()),
                _ => None,
            })
            .unwrap_or_default(),
        Mode::Chat | Mode::Describe | Mode::Story => chat
            .messages
            .iter()
            .rev()
            .find_map(|m| match m {
                Msg::User { images, .. } => Some(images.clone()),
                _ => None,
            })
            .unwrap_or_default(),
        Mode::Plan | Mode::Verdict | Mode::Take => Vec::new(),
    };
    // Asked to change the cast member it is making, with nothing attached:
    // it sees the newest try.
    let bound = chat.cast.as_ref().filter(|c| !c.id.is_empty() && mode == Mode::Chat);
    let try_shown: Option<ImageRef> = bound.filter(|_| own.is_empty() && model.vision()).and_then(|c| {
        chat.messages.iter().rev().find_map(|m| match m {
            Msg::Cast { id, image, .. } if *id == c.id => Some(image.clone()),
            _ => None,
        })
    });
    let own: Vec<ImageRef> = own.into_iter().chain(try_shown.clone()).collect();
    let images: Vec<ImageRef> = reference.iter().cloned().chain(own.iter().cloned()).collect();
    if !images.is_empty() && !model.vision() {
        bail!(
            "{} has no vision projector, so it can't see pictures — pick one that can beside the message box",
            model.label
        );
    }
    if mode == Mode::Describe && images.is_empty() {
        bail!("there is no picture to describe — attach one first");
    }
    // A plan that will judge the round just drawn sees no pictures yet, but
    // its schema knows the round is there (no prompt is required of it).
    let sweep = chat.session.sweep.as_ref().filter(|_| matches!(mode, Mode::Plan | Mode::Critique | Mode::Verdict));
    let shown = match mode {
        Mode::Plan => session::judgeable(chat).map_or(0, |(_, size)| size),
        Mode::Verdict => sweep.map_or(0, |s| s.values.len() as u32),
        _ => own.len() as u32,
    };
    let mut tk = tk;
    tk.vision = model.vision();
    // What the person said while the session ran, as this turn sees it; the
    // ones that arrive while it runs are the next turn's.
    let steers = if matches!(mode, Mode::Plan | Mode::Critique) { chat.session.steers.len() } else { 0 };
    tk.steering = steers > 0 && mode == Mode::Critique && sweep.is_none();
    let schema = schema::output(mode, &tk, shown, checks.len() as u32, sweep.is_some());
    // A reply is usually a few hundred tokens, so that is what the first try
    // reserves; the grammar allows several times it (`schema::max_tokens`), and
    // a try that was cut off is run once more with room for all of it.
    let mut n_predict = n_predict(mode);
    let mut grown = false;

    let runner = LlmRunner::watched(&cfg, engine.monitor());
    let mut side = tune.image_side;
    let mut history_cap = usize::MAX;
    let reply = loop {
        let staged = stage(&cfg, store, &chat.id, &images, side)?;
        let base = context::Turn {
            mode,
            images: staged.0.clone(),
            reference: reference.len(),
            sweep: sweep.is_some(),
            skills: &skill_text,
            checks,
            goal: &chat.session.goal,
            round: chat.session.round,
            history: history_cap,
            film: chat.film.as_ref(),
            cast: chat.cast.as_ref(),
            cast_shown: try_shown.is_some(),
        };
        let budget = (tune.n_ctx.saturating_sub(n_predict) as usize).saturating_sub(64);
        let keep = context::fit_history(chat, &tk, &base, side, budget).min(history_cap);
        let turn = context::Turn { history: keep, ..base.clone() };
        let req = Request {
            v: llm::PROTOCOL,
            model: model.lm.clone(),
            mmproj: model.mmproj.clone(),
            n_ctx: tune.n_ctx,
            n_predict,
            thinking: false,
            sampling: Sampling { seed: (rand_seed() & 0xffff_ffff) as u32, ..tune.sampling },
            json_schema: Some(schema.clone()),
            messages: context::messages(chat, &tk, &turn),
        };
        match runner.run(&req, &model.label, &chat.id) {
            // Cut off at `n_predict`: half a JSON object. Once more with
            // what the schema can run to, up to half the context (the history
            // is refitted to what is left), on a new seed.
            Ok(r) if r.stats.stop == "length" && !grown => {
                grown = true;
                let roomy = schema::max_tokens(&schema).max(n_predict + n_predict / 2).min(tune.n_ctx / 2);
                if roomy <= n_predict {
                    break r;
                }
                eprintln!("[yasdig] the agent's reply was cut off at {n_predict} tokens; trying again with {roomy}");
                n_predict = roomy;
            }
            Ok(r) => break r,
            // Once, with half the history and smaller pictures: the estimate
            // is an estimate, and the template's own wrapping varies.
            Err(e) if e.downcast_ref::<llm::ContextOverflow>().is_some() && history_cap == usize::MAX => {
                history_cap = (keep / 2).max(1);
                side = (side * 3 / 4).max(224);
            }
            Err(e) => return Err(e),
        }
    };
    if reply.stats.stop == "length" {
        bail!("the agent's reply ran past {n_predict} tokens and was cut off");
    }
    let parsed = session::parse_reply(&reply.content)?;
    let stats = reply.stats.clone();
    store.update(&chat.id, |c| {
        // Re-resolved on the chat as it is now: the person may have changed
        // Settings → Agent while the turn ran.
        let mut tk = toolkit::resolve(&cfg, c);
        tk.vision = model.vision();
        let locks = tk.locks.clone();
        session::apply_reply(c, mode, parsed, &tk, &locks, used.clone(), stats.clone());
        session::steers_taken(c, steers);
        Ok(())
    })?;
    if mode == Mode::Story {
        adopt_cast(&cfg, store, &chat.id)?;
    }
    Ok(())
}

/// A saved cast entry as a film member: its words, and its picture, sheet
/// and voice as the person's (output copies, `cast::CastStore::output_stem`;
/// the pictures copied into the chat as a picked one is), so the film never
/// draws them again. *Add from cast…* and [`adopt_cast`].
pub(crate) fn cast_member(cfg: &Config, store: &ChatStore, chat: &str, id: &str) -> Result<chat::Member> {
    use crate::cast::{CastStore, Which};
    let cast = CastStore::of(cfg);
    let outputs = crate::workitems::Store::new(&cfg.base_dir.join("work"), &cfg.user_dir());
    let e = cast.load(id)?;
    if e.draft {
        bail!("“{}” isn't saved yet", e.name);
    }
    let ms = chat::now_ms();
    let keep = |which: Which, prefix: &str| -> Result<Option<chat::ImageRef>> {
        let Some(stem) = cast.output_stem(id, which, &outputs)? else { return Ok(None) };
        let bytes = std::fs::read(cast.dir(id)?.join(if which == Which::Sheet { "sheet.png" } else { "picture.png" }))?;
        let file = format!("{prefix}{ms}-{id}.png");
        let dir = store.dir(chat).join("img");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(&file), shrink_png(&bytes, chat::PREVIEW_SIDE)?)?;
        Ok(Some(chat::ImageRef { kind: "output".into(), id: stem, file, seed: None }))
    };
    let picture = keep(Which::Picture, "p")?;
    let sheet = keep(Which::Sheet, "s")?;
    Ok(chat::Member {
        name: e.name.trim().to_string(),
        kind: e.kind,
        look: e.look.clone(),
        stem: picture.as_ref().map(|p| p.id.clone()),
        picture,
        sheet_stem: sheet.as_ref().map(|p| p.id.clone()),
        sheet,
        voice: cast.output_stem(id, Which::Voice, &outputs)?,
        cast_id: Some(id.to_string()),
        ..Default::default()
    })
}

/// A try of the cast member the chat is making, into its entry — a draft
/// made by the first draw, or the saved entry it changes — and onto the
/// chat as a card the person opens the cast editor from. Drawn with the
/// entry's model, else the film's, else the chat's, else one that draws
/// turnarounds; a character on one of those gets a turnaround.
fn cast_try(engine: &mut Engine, store: &ChatStore, chat: &chat::Chat) -> Result<()> {
    use crate::cast::{CastStore, DrawRequest, Fields};
    let cfg = engine.cfg().clone();
    let want = chat.cast.clone().ok_or_else(|| anyhow!("the chat isn't making a cast member"))?;
    let casts = CastStore::of(&cfg);
    let entry = Some(want.id.as_str()).filter(|id| !id.is_empty()).and_then(|id| casts.load(id).ok());
    let models = toolkit::runnable(&cfg, &cfg.registry());
    let pick = |n: &str| models.iter().find(|m| m.name == n);
    let film_model = chat.film.as_ref().map_or("", |f| f.image_model.as_str());
    let template = chat.settings.get("template").and_then(serde_json::Value::as_str).unwrap_or("");
    let model = entry
        .as_ref()
        .and_then(|e| pick(&e.image_model))
        .or_else(|| pick(film_model))
        .or_else(|| pick(template))
        .or_else(|| models.iter().find(|m| m.references))
        .or_else(|| models.first())
        .ok_or_else(|| anyhow!("no image model to draw the cast member with: the Models tab has some"))?
        .clone();
    let fields = Fields { name: want.name.clone(), kind: want.kind, look: want.look.clone(), image_model: model.name.clone(), ..Default::default() };
    let id = match &entry {
        Some(e) => e.id.clone(),
        None => casts.create(&fields)?.id,
    };
    // Bound before the draw, so a draw that fails or is stopped leaves the
    // chat on its entry, not a second draft next time.
    store.update(&chat.id, |c| {
        if let Some(cc) = c.cast.as_mut().filter(|cc| cc.id == want.id) {
            cc.id = id.clone();
        }
        Ok(())
    })?;
    let turnaround = want.kind == chat::MemberKind::Character && model.references;
    crate::cast::draw(engine, &DrawRequest { id: id.clone(), fields, turnaround, style: String::new(), loras: Vec::new() })?;
    let e = casts.load(&id)?;
    let t = e.tries.last().ok_or_else(|| anyhow!("the try didn't land"))?;
    let png = std::fs::read(casts.try_path(&id, t.n, false)?)?;
    let file = format!("k{}-{}.png", chat::now_ms(), t.n);
    keep_picture(store, &chat.id, &file, &png)?;
    let image = ImageRef { kind: "cast".into(), id: id.clone(), file, seed: Some(t.seed) };
    let try_n = t.n;
    store.update(&chat.id, |c| {
        let n = c.next_n();
        c.messages.push(Msg::Cast { n, ms: chat::now_ms(), id: id.clone(), name: want.name.clone(), try_n, image: image.clone() });
        c.session.next = Next::Nothing;
        Ok(())
    })?;
    Ok(())
}

/// After a story turn: the members it named from the saved cast
/// (`Member.cast_id`, set by `session::apply_story`) get the entry's
/// picture, sheet and voice where they have none. An entry gone or
/// unreadable leaves the member its words, said on the console.
fn adopt_cast(cfg: &Config, store: &ChatStore, chat_id: &str) -> Result<()> {
    let chat = store.load(chat_id)?;
    let Some(film) = chat.film.as_ref() else { return Ok(()) };
    let wanted: Vec<(String, String, bool)> = film
        .cast
        .iter()
        .filter(|m| m.picture.is_none() || m.voice.is_none())
        .filter_map(|m| m.cast_id.clone().map(|id| (m.name.clone(), id, m.picture.is_none())))
        .collect();
    for (name, id, pictures) in wanted {
        // Only the voice missing: no pictures copied into the chat again.
        let saved = if pictures {
            cast_member(cfg, store, chat_id, &id)
        } else {
            let outputs = crate::workitems::Store::new(&cfg.base_dir.join("work"), &cfg.user_dir());
            crate::cast::CastStore::of(cfg)
                .output_stem(&id, crate::cast::Which::Voice, &outputs)
                .map(|voice| chat::Member { voice, ..Default::default() })
        };
        let saved = match saved {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[yasdig] film member {name}: the saved cast entry couldn't be used: {e:#}");
                continue;
            }
        };
        store.update(chat_id, |c| {
            let Some(m) = c.film.as_mut().and_then(|f| f.cast.iter_mut().find(|m| m.name == name && m.cast_id.as_deref() == Some(&id)))
            else {
                return Ok(());
            };
            if m.picture.is_none() {
                m.picture = saved.picture.clone();
                m.stem = saved.stem.clone();
                m.sheet = saved.sheet.clone();
                m.sheet_stem = saved.sheet_stem.clone();
            }
            if m.voice.is_none() {
                m.voice = saved.voice.clone();
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Picture `k` of round `round`: the chat's settings through `/generate`'s
/// own conversion. An Image chat's lands on the Image tab's stage, as the
/// person's Generate does (published as the latest); a Video chat's in the
/// agent's slot.
fn picture(engine: &mut Engine, queue: &crate::Jobs, store: &ChatStore, chat: &chat::Chat, round: u32, k: u32) -> Result<()> {
    let mut settings = chat.settings.clone();
    with_turbo(engine.cfg(), &mut settings);
    // A chat whose prompt the agent may not write draws the model's empty one.
    if let Some(o) = settings.as_object_mut() {
        o.entry("prompt").or_insert("".into());
    }
    let mut dto: crate::GenerateDto =
        serde_json::from_value(settings).context("the chat's settings aren't a generate request")?;
    dto.seed = Some(session::seed_for(chat, k));
    dto.count = Some(1);
    dto.looping = false;
    dto.update_only = false;
    dto.after = Default::default();
    let (plan, _) = dto.run_plan();
    let crate::Start::Generate(req) = plan.start else {
        bail!("an agent round is a generate");
    };
    let on_stage = chat.context == chat::Pane::Image;
    let r = engine.run_in(&req, false, if on_stage { Slot::Image } else { Slot::Agent })?;
    if on_stage {
        crate::latest(queue, &r);
    }
    let work_id = r.work_id.clone().ok_or_else(|| anyhow!("the picture wasn't archived"))?;
    let trace = crate::workitems::AgentTrace {
        chat: chat.id.clone(),
        title: chat.title.clone(),
        round,
        reason: session::round_reason(chat, round),
    };
    // The trace is a courtesy: a picture that lost it is still the picture.
    let items = crate::workitems::Store::new(&engine.cfg().base_dir.join("work"), &engine.cfg().user_dir());
    if let Err(e) = items.set_agent(&work_id, trace) {
        eprintln!("[yasdig] agent: could not mark work item {work_id} as the agent's: {e:#}");
    }
    let file = format!("r{round}-{k}.png");
    keep_picture(store, &chat.id, &file, &r.png)?;
    store.update(&chat.id, |c| {
        session::image_done(c, ImageRef { kind: "item".into(), id: work_id.clone(), file: file.clone(), seed: Some(r.seed) });
        Ok(())
    })
}

/// The queue's line for a picture of the board.
fn board_label(chat: &chat::Chat, step: Step) -> String {
    let Some(f) = &chat.film else { return "the storyboard".into() };
    match step {
        Step::CastPicture(k) => format!("cast {}/{}: {}", k + 1, f.cast.len(), f.cast.get(k).map_or("", |m| m.name.as_str())),
        Step::CastSheet(k) => format!("turnaround {}/{}: {}", k + 1, f.cast.len(), f.cast.get(k).map_or("", |m| m.name.as_str())),
        Step::Keyframe(k) => format!("keyframe of shot {}", k + 1),
        _ => "the storyboard".into(),
    }
}

/// The film's video model as the board describes it: its size and length.
fn film_video(cfg: &Config, film: &chat::Film) -> Option<toolkit::VideoView> {
    cfg.video_models().into_iter().find(|m| m.name == film.video_model).map(|m| toolkit::VideoView::of(&m))
}

/// How long one of the film's shots runs, at most, in seconds.
pub fn shot_seconds(cfg: &Config, film: &chat::Film) -> f32 {
    film_video(cfg, film).map_or(0.0, |v| v.shot_seconds())
}

/// A cast member's picture or a shot's keyframe: the person's own saved to
/// Outputs, or one drawn and saved there — a video shot's references and
/// first frames are output stems.
fn board_picture(engine: &mut Engine, store: &ChatStore, chat: &chat::Chat, step: Step) -> Result<()> {
    let cfg = engine.cfg().clone();
    let film = chat.film.as_ref().ok_or_else(|| anyhow!("the chat has no storyboard"))?;
    let video = film_video(&cfg, film);
    let secs = video.as_ref().map_or(0.0, toolkit::VideoView::shot_seconds);
    let settings = board_settings(chat, film);
    let ms = chat::now_ms();
    let (picture, stem) = match step {
        Step::CastPicture(k) => {
            let m = film.cast.get(k).ok_or_else(|| anyhow!("that cast member is gone"))?;
            match (&m.picture, &m.sheet_stem) {
                (Some(p), _) => (p.clone(), picture_output(&cfg, store, &chat.id, p)?),
                // Drawn from its own sheet, so the two are one person.
                (None, Some(sheet)) => {
                    let pic = Pic {
                        prompt: with_look(&format!("{FRONT} {}", m.look), &film.every),
                        size: None,
                        refs: vec![sheet.clone()],
                        file: format!("c{ms}-{k}.png"),
                        reason: format!("cast: {}", m.name),
                    };
                    draw(engine, store, chat, &settings, &pic)?
                }
                (None, None) => {
                    let words = if m.prompt.is_empty() { &m.look } else { &m.prompt };
                    let pic = Pic {
                        prompt: with_look(words, &film.every),
                        size: None,
                        refs: Vec::new(),
                        file: format!("c{ms}-{k}.png"),
                        reason: format!("cast: {}", m.name),
                    };
                    draw(engine, store, chat, &settings, &pic)?
                }
            }
        }
        Step::CastSheet(k) => {
            let m = film.cast.get(k).ok_or_else(|| anyhow!("that cast member is gone"))?;
            // The person's picture is who the sheet shows; else the look is.
            let refs: Vec<String> = m.stem.clone().filter(|_| m.theirs()).into_iter().collect();
            let who = if refs.is_empty() { m.look.clone() } else { format!("The character in the reference picture. {}", m.look) };
            let pic = Pic {
                prompt: with_look(&format!("{SHEET} {who}"), &film.every),
                size: board_size(&cfg, &settings, 2.0),
                refs,
                file: format!("t{ms}-{k}.png"),
                reason: format!("turnaround: {}", m.name),
            };
            draw(engine, store, chat, &settings, &pic)?
        }
        Step::Keyframe(k) => {
            let shot = film.shots.get(k).ok_or_else(|| anyhow!("that shot is gone"))?;
            let v = video.as_ref().ok_or_else(|| anyhow!("the film's video model '{}' isn't installed", film.video_model))?;
            // The cast's pictures as references where the image model takes
            // them — a character's sheet, which shows every side — and their
            // looks in words either way.
            let refs: Vec<String> = if film.sheets {
                shot.cast
                    .iter()
                    .filter_map(|n| {
                        let m = film.member(n)?;
                        m.sheet_stem.clone().or_else(|| m.stem.clone())
                    })
                    .take(crate::config::MAX_REFERENCES)
                    .collect()
            } else {
                Vec::new()
            };
            let pic = Pic {
                prompt: keyframe_prompt(film, shot),
                size: board_size(&cfg, &settings, v.width as f64 / v.height.max(1) as f64),
                refs,
                file: format!("k{ms}-{k}.png"),
                reason: format!("keyframe of shot {}", k + 1),
            };
            draw(engine, store, chat, &settings, &pic)?
        }
        _ => bail!("not a picture of the storyboard"),
    };
    store.update(&chat.id, |c| {
        session::board_picture_done(c, step, picture.clone(), stem.clone(), secs);
        Ok(())
    })
}

/// A character's turnaround: the angles the person asked for, one figure
/// each, so every later picture has a side to follow.
pub(crate) const SHEET: &str = "Character turnaround sheet: the same character shown four times side by side on one plain light grey \
                     background, full body and standing — front view, three-quarter view, side view in profile, back \
                     view. The same face, hair and clothes in every view, even light, no text.";

/// A front picture drawn from that sheet.
pub(crate) const FRONT: &str = "The character in the reference picture, alone, seen from the front, full body and standing, on a plain \
                     light grey background.";

/// A prompt with the film's look after it.
/// A shot's first frame as elements, then the scene: a paragraph per cast
/// member in it, then what happens. Sentence models (Flux, Qwen, MOSS) keep
/// several people apart far better this way than with the looks run on after
/// the action, and each paragraph is one thing for the person to edit.
fn keyframe_prompt(film: &chat::Film, shot: &chat::FilmShot) -> String {
    let looks: Vec<String> = shot
        .cast
        .iter()
        .filter_map(|n| film.member(n))
        .filter_map(|m| crate::cast::look_paragraph(&m.name, &m.look))
        .collect();
    // The story's short words: a paragraph written for the video model
    // tells of motion and sound a still can't show.
    crate::cast::compose(&looks, &with_look(shot.words(), film.scene_every(shot.scene)))
}

/// A storyboard shot written out in full for the film's video model, from
/// the story's words, shot 1, the scene's opening and the shot before, the
/// cast's looks and the H3 fields.
/// A failure leaves every shot as the story wrote it, with a note: the board
/// is whole without it. A Stop is still a Stop.
fn enhance_shot(engine: &mut Engine, store: &ChatStore, chat: &chat::Chat, k: usize) -> Result<()> {
    let cfg = engine.cfg().clone();
    let film = chat.film.as_ref().ok_or_else(|| anyhow!("the chat has no storyboard"))?;
    let shot = film.shots.get(k).ok_or_else(|| anyhow!("that shot is gone"))?;
    let result = match cfg.video_models().into_iter().find(|m| m.name == film.video_model) {
        None => Err(anyhow!("the film's video model '{}' isn't installed", film.video_model)),
        Some(v) => {
            let view = toolkit::VideoView::of(&v);
            // The shots before are enhanced already (`next_step` goes in
            // order), so this one is written to match them.
            let groups = film.groups();
            let order: Vec<(usize, Vec<&str>)> =
                groups.iter().map(|g| (film.shots[g.start].scene, film.shots[g.clone()].iter().map(|s| s.text.as_str()).collect())).collect();
            let s = groups.iter().position(|g| g.contains(&k)).unwrap_or(0);
            let n = enhance::part_neighbours(&order, s, k - groups.get(s).map_or(0, |g| g.start));
            // LTX 2.5: the shot's cast looks lead every part's prompt once the
            // part is written naming them (`FilmShot.looks`) — this one is now.
            let adds = v.family.adds_looks();
            let cast: Vec<String> = if adds { film.shot_cast(k).to_vec() } else { shot.cast.clone() };
            let req = enhance::Request {
                kind: "video".into(),
                model: v.name.clone(),
                text: shot.text.clone(),
                every: film.scene_every(shot.scene).to_string(),
                before: n.before,
                first: n.first,
                scene: n.scene,
                then_continues: n.then_continues,
                next: n.next,
                cut: n.cut,
                picture: None,
                seconds: Some(shot.frames.map_or(view.shot_seconds(), |f| f as f32 / view.fps.max(1) as f32)),
                // On H3 a member with a voice sound is voiced by it, not by words.
                looks: cast
                    .iter()
                    .filter_map(|n| film.member(n))
                    .map(|m| (m.name.clone(), if view.sounds && m.voice.is_some() { m.look.clone() } else { m.look_and_voice() }))
                    .collect(),
                // On H3 a part that sends the cast's pictures has each one's
                // look written into its subject lines (`h3prompt::compose`); on
                // LTX 2.5 the shot's looks lead the prompt. Anywhere else the
                // prompt is the only road a look has, so nothing is added.
                added: if adds {
                    film.shot_looks(k).into_iter().map(|m| m.name).collect()
                } else {
                    session::shot_spec(film, k)
                        .0
                        .words
                        .subjects
                        .iter()
                        .filter(|m| !m.look.trim().is_empty())
                        .map(|m| m.name.clone())
                        .collect()
                },
                cast,
                lines: shot.lines.clone(),
                sound: shot.sound.clone(),
                music: shot.music.clone(),
                agent: chat.agent.clone(),
            };
            enhance::run(&cfg, engine.monitor(), &req)
        }
    };
    if let Err(e) = &result {
        if e.to_string().ends_with(crate::sd::CANCELLED) {
            return result.map(|_| ());
        }
    }
    let text = shot.text.clone();
    let looks = !film.shot_looks(k).is_empty()
        && cfg.video_models().into_iter().any(|m| m.name == film.video_model && m.family.adds_looks());
    let result = result.map_err(|e| format!("{e:#}"));
    store.update(&chat.id, |c| {
        session::shot_enhanced(c, k, &text, looks, result.as_ref());
        Ok(())
    })?;
    Ok(())
}

pub(crate) fn with_look(text: &str, every: &str) -> String {
    match (text.trim(), every.trim()) {
        (t, "") => t.to_string(),
        ("", e) => e.to_string(),
        (t, e) => format!("{}. {e}", t.trim_end_matches('.')),
    }
}

/// The settings a board's pictures are drawn on: the chat's, on the board's
/// image model when it has its own (the switch drops the other model's
/// steps, size and LoRAs, as a chat's model change does).
fn board_settings(chat: &chat::Chat, film: &chat::Film) -> serde_json::Value {
    let mut settings = chat.settings.clone();
    if !film.image_model.is_empty() {
        if let Some(k) = knobs::knob("model") {
            knobs::write(&mut settings, k, &serde_json::Value::String(film.image_model.clone()));
        }
    }
    settings
}

/// A picture's size at `aspect` (width over height): the image model's own
/// pixel count, so it draws at the size it knows. A clip fits a keyframe
/// to its own size.
pub(crate) fn board_size(cfg: &Config, settings: &serde_json::Value, aspect: f64) -> Option<(u32, u32)> {
    let template = settings.get("template").and_then(|t| t.as_str()).unwrap_or("");
    let p = cfg.registry().get(template).cloned()?;
    let get = |k: &str, d: u32| settings.get(k).and_then(|v| v.as_u64()).map_or(d, |v| v as u32);
    let area = (get("width", p.width) as f64) * (get("height", p.height) as f64);
    let snap = |x: f64| ((x / 64.0).round() as u32).max(4) * 64;
    let w = snap((area * aspect).sqrt());
    Some((w, snap(area / w as f64)))
}

/// One of the board's pictures: what it is drawn from, and where it is kept.
struct Pic {
    prompt: String,
    size: Option<(u32, u32)>,
    /// Output stems.
    refs: Vec<String>,
    /// Its name under the chat's `img/`.
    file: String,
    /// What the work item's Info says it was for.
    reason: String,
}

/// One picture on `settings`, kept in the chat and saved to Outputs.
/// Returns it and its stem.
fn draw(engine: &mut Engine, store: &ChatStore, chat: &chat::Chat, settings: &serde_json::Value, pic: &Pic) -> Result<(ImageRef, String)> {
    let r = draw_one(engine, settings, &pic.prompt, pic.size, &pic.refs, Vec::new())?;
    let work_id = r.work_id.clone().ok_or_else(|| anyhow!("the picture wasn't archived"))?;
    let items = crate::workitems::Store::new(&engine.cfg().base_dir.join("work"), &engine.cfg().user_dir());
    let trace = crate::workitems::AgentTrace { chat: chat.id.clone(), title: chat.title.clone(), round: 0, reason: pic.reason.clone() };
    if let Err(e) = items.set_agent(&work_id, trace) {
        eprintln!("[yasdig] agent: could not mark work item {work_id} as the agent's: {e:#}");
    }
    keep_picture(store, &chat.id, &pic.file, &r.png)?;
    let picture = ImageRef { kind: "item".into(), id: work_id.clone(), file: pic.file.clone(), seed: Some(r.seed) };
    let stem = picture_output(engine.cfg(), store, &chat.id, &picture)?;
    Ok((picture, stem))
}

/// One picture drawn on `settings` (a `/generate` body: a chat's, or a cast
/// entry's model alone) at a new seed, in `Slot::Agent` so it never takes the
/// Image tab's picture. `refs` are output stems, `ref_paths` files that aren't
/// (`GenRequest::ref_paths`). The storyboard's pictures and the cast editor's
/// tries both come through here.
pub(crate) fn draw_one(
    engine: &mut Engine,
    settings: &serde_json::Value,
    prompt: &str,
    size: Option<(u32, u32)>,
    refs: &[String],
    ref_paths: Vec<PathBuf>,
) -> Result<crate::pipeline::GenResult> {
    let mut settings = settings.clone();
    with_turbo(engine.cfg(), &mut settings);
    // A new chat's settings are its model alone, with no prompt yet.
    if let Some(o) = settings.as_object_mut() {
        o.insert("prompt".into(), prompt.into());
    }
    let mut dto: crate::GenerateDto =
        serde_json::from_value(settings).context("the settings aren't a generate request")?;
    dto.seed = Some((rand_seed() & 0x7fff_ffff) as i64);
    dto.count = Some(1);
    dto.looping = false;
    dto.update_only = false;
    dto.after = Default::default();
    if let Some((w, h)) = size {
        dto.width = Some(w);
        dto.height = Some(h);
    }
    if !refs.is_empty() {
        dto.references = Some(refs.to_vec());
    }
    let (plan, _) = dto.run_plan();
    let crate::Start::Generate(mut req) = plan.start else {
        bail!("a picture drawn alone is a generate");
    };
    req.ref_paths = ref_paths;
    engine.run_in(&req, false, Slot::Agent)
}

/// A chat's picture as an output, saved there if it isn't one: its stem.
fn picture_output(cfg: &Config, store: &ChatStore, chat_id: &str, p: &ImageRef) -> Result<String> {
    let items = crate::workitems::Store::new(&cfg.base_dir.join("work"), &cfg.user_dir());
    match p.kind.as_str() {
        "output" => Ok(p.id.clone()),
        "item" => {
            let shelf = if items.image_path(Shelf::Work, &p.id).is_file() { Shelf::Work } else { Shelf::Favorites };
            let item = items.load(shelf, &p.id).with_context(|| format!("work item {} is gone", p.id))?;
            let embed = crate::settings::Settings::load_or_default(&cfg.user_dir()).embed_png_settings;
            let path = items.save_output(&items.image_path(shelf, &p.id), &item, embed)?;
            Ok(path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string())
        }
        _ => {
            // An upload from before uploads were outputs: the chat's copy.
            let bytes = picture_bytes(cfg, store, chat_id, p)?;
            let img = image::load_from_memory(&bytes).context("reading a picture")?;
            items.import(&bytes, img.width(), img.height())
        }
    }
}

/// A chat that names no LoRAs draws with its model's catalog Turbo LoRA when
/// it is installed, at the steps, CFG and schedule it was distilled to — as
/// the Image tab does with Turbo on, its default. Like that switch it only
/// sets them: steps or CFG the agent has set are kept (`toolkit::locks_for`
/// tells it what the LoRA was tuned for, and locks nothing), and a fixed
/// schedule goes only with the LoRA's own steps. A chat begun on the Image
/// tab's whole body (before chats started from the model alone) carries its
/// own `loras` and is left as it is.
pub(crate) fn with_turbo(cfg: &Config, settings: &mut serde_json::Value) {
    let Some(obj) = settings.as_object_mut() else { return };
    if obj.contains_key("loras") {
        return;
    }
    let template = obj.get("template").and_then(|t| t.as_str()).unwrap_or("");
    let Some(family) = cfg.registry().get(template).map(|p| p.family) else { return };
    let Some(l) = toolkit::turbo_lora(cfg, family) else { return };
    obj.insert("loras".into(), serde_json::json!([{ "name": l.dest, "strength": 1.0 }]));
    let own_steps = !obj.contains_key("steps");
    obj.entry("steps").or_insert(l.turbo.steps.into());
    obj.entry("cfg_scale").or_insert(serde_json::json!(l.turbo.cfg_scale));
    if let (Some(s), true) = (&l.turbo.sigmas, own_steps) {
        obj.insert("sigmas".into(), s.clone().into());
    }
}

/// `loras` onto `settings` that name none, beside the Turbo [`with_turbo`]
/// would have added: a list of any kind stops it, so without this a style
/// LoRA would silently cost the model its few-step one. The Turbo file picked
/// by hand goes at the strength picked, not twice.
pub(crate) fn with_loras(cfg: &Config, settings: &mut serde_json::Value, loras: &[crate::config::LoraRef]) {
    if loras.is_empty() {
        return;
    }
    with_turbo(cfg, settings);
    add_loras(settings, loras);
}

fn add_loras(settings: &mut serde_json::Value, loras: &[crate::config::LoraRef]) {
    let mut all: Vec<serde_json::Value> = settings["loras"].as_array().cloned().unwrap_or_default();
    all.retain(|l| !loras.iter().any(|x| l["name"] == x.name.as_str()));
    all.extend(loras.iter().map(|l| serde_json::json!(l)));
    settings["loras"] = all.into();
}

/// The pass a critique asked for, on its keeper.
fn escalate(engine: &mut Engine, store: &ChatStore, chat: &chat::Chat, action: u64) -> Result<()> {
    let a = chat.actions.iter().find(|a| a.id == action).cloned().ok_or_else(|| anyhow!("that pass is gone"))?;
    let mut run = || -> Result<crate::pipeline::GenResult> {
        let mut display = engine.display();
        let items = crate::workitems::Store::new(&engine.cfg().base_dir.join("work"), &engine.cfg().user_dir());
        // It may have been starred since.
        let shelf = if items.image_path(Shelf::Work, &a.item).is_file() { Shelf::Work } else { Shelf::Favorites };
        let opened = display.open_in(&a.item, shelf, Slot::Agent)?;
        let id = opened.image_id;
        match a.kind.as_str() {
            "hires" => engine.hires(id, 2.0, &EscalateRequest::default()),
            "refine" => engine.refine(id, &EscalateRequest::default()),
            "edit" => engine.edit(id, &EditRequest { prompt: a.instruction.clone(), ..Default::default() }),
            other => bail!("'{other}' is not a pass the agent runs"),
        }
    };
    match run() {
        Ok(r) => {
            let file = format!("x{action}.png");
            keep_picture(store, &chat.id, &file, &r.png)?;
            store.update(&chat.id, |c| {
                if let Some(x) = c.actions.iter_mut().find(|x| x.id == action) {
                    x.state = ActionState::Done;
                    x.result = Some(ImageRef { kind: "item".into(), id: x.item.clone(), file: file.clone(), seed: None });
                }
                if !c.actions.iter().any(|x| x.state == ActionState::Queued) {
                    c.session.next = Next::Nothing;
                }
                c.note(format!(
                    "The {} pass is done. It is a History step on the picture: click the picture to open it.",
                    a.kind
                ));
                Ok(())
            })
        }
        Err(e) => {
            let msg = format!("{e:#}");
            store.update(&chat.id, |c| {
                if let Some(x) = c.actions.iter_mut().find(|x| x.id == action) {
                    x.state = ActionState::Failed;
                    x.error = Some(msg.clone());
                }
                Ok(())
            })?;
            Err(e)
        }
    }
}

/// `yasdig llm-selftest`: one turn outside the server — the driver, the
/// sandbox, the GPU and the reply grammar, with nothing else in the way.
/// With a picture, the agent describes it; without, it answers in text.
pub fn selftest(cfg: &Config, name: Option<&str>, image: Option<&std::path::Path>) -> Result<()> {
    let model = agent_for(cfg, name)?;
    let tune = tuning(cfg, &model);
    println!(
        "[llm-selftest] {} ({}, {}) with {}",
        model.label,
        model.name,
        if model.vision() { "sees pictures" } else { "text only" },
        cfg.llm_binary().display()
    );
    let mut parts = Vec::new();
    let mut staged = Staged(Vec::new());
    if let Some(img) = image {
        if !model.vision() {
            bail!("{} has no vision projector to look at {}", model.label, img.display());
        }
        let png = shrink_png(&std::fs::read(img).with_context(|| format!("reading {}", img.display()))?, tune.image_side)?;
        let dir = crate::pipeline::scratch_dir(&cfg.base_dir.join("work"));
        std::fs::create_dir_all(&dir)?;
        let p = dir.join("agent-selftest.png");
        std::fs::write(&p, png)?;
        staged.0.push(p.clone());
        parts.push(llm::Part::Image { path: p });
        parts.push(llm::Part::Text { text: "Describe this picture in two sentences.".into() });
    } else {
        parts.push(llm::Part::Text { text: "In one sentence: what is a seed in image generation?".into() });
    }
    let schema = serde_json::json!({
        "type": "object",
        "properties": { "notes": { "type": "string", "maxLength": 300 }, "reply": { "type": "string", "maxLength": 600 } },
        "required": ["notes", "reply"],
        "additionalProperties": false
    });
    let req = Request {
        v: llm::PROTOCOL,
        model: model.lm.clone(),
        mmproj: model.mmproj.clone(),
        n_ctx: tune.n_ctx.min(4096),
        n_predict: 512,
        thinking: false,
        sampling: tune.sampling,
        json_schema: Some(schema),
        messages: vec![
            llm::Message::text(llm::Role::System, "You are a helpful assistant. Reply with one JSON object."),
            llm::Message { role: llm::Role::User, content: parts },
        ],
    };
    let monitor = crate::sd::Monitor::default();
    let t = std::time::Instant::now();
    let reply = LlmRunner::watched(cfg, &monitor).run(&req, "selftest", "selftest")?;
    let parsed = session::parse_reply(&reply.content);
    println!("[llm-selftest] reply: {}", reply.content);
    match parsed {
        Ok(r) => println!("[llm-selftest] parsed: {}", r.reply),
        Err(e) => println!("[llm-selftest] NOT the asked-for JSON: {e:#}"),
    }
    let s = &reply.stats;
    println!(
        "[llm-selftest] {} prompt + {} written tokens; load {} ms, read {} ms, write {} ms ({:.1} tok/s); {} s in all; stop: {}",
        s.n_prompt,
        s.n_gen,
        s.load_ms,
        s.read_ms,
        s.gen_ms,
        s.n_gen as f64 / (s.gen_ms.max(1) as f64 / 1000.0),
        t.elapsed().as_secs(),
        s.stop
    );
    Ok(())
}

/// The path of a chat-held file a route serves, or `None` for a bad name.
pub fn chat_file(cfg: &Config, id: &str, folder: &str, name: &str) -> Option<PathBuf> {
    store(cfg).file(id, folder, name)
}

pub fn user_skills_dir(cfg: &Config) -> PathBuf {
    cfg.user_dir().join("skills")
}

#[cfg(test)]
mod tests {
    /// A new chat holds only its model, so a round is the model's saved
    /// defaults (`Engine::run`'s registry profile) plus what the agent set.
    #[test]
    fn a_round_of_a_new_chat_overrides_nothing_it_was_not_told_to() {
        let dto: crate::GenerateDto = serde_json::from_value(serde_json::json!({"template": "sdxl", "prompt": "a fox"})).unwrap();
        let (plan, _) = dto.run_plan();
        let crate::Start::Generate(req) = plan.start else { panic!("a generate") };
        assert_eq!(req.template, "sdxl");
        assert_eq!((req.steps, req.cfg_scale, req.width, req.height), (None, None, None, None));
        let pick = |n: &str, strength| crate::config::LoraRef { name: n.into(), strength };
        let mut s = serde_json::json!({ "template": "m", "loras": [{ "name": "turbo.safetensors", "strength": 1.0 }] });
        super::add_loras(&mut s, &[pick("ink.safetensors", 0.5), pick("turbo.safetensors", 0.5)]);
        let got = s["loras"].as_array().unwrap();
        assert_eq!(got.len(), 2, "beside the Turbo, which isn't put on twice: {got:?}");
        assert_eq!((got[1]["name"].as_str(), got[1]["strength"].as_f64()), (Some("turbo.safetensors"), Some(0.5)));
        assert!(req.loras.is_none(), "no LoRA list: the profile's, and Turbo's to add");
    }

    /// A first frame is each cast member's look on its own, then the shot.
    #[test]
    fn a_keyframe_prompt_is_the_cast_then_the_scene() {
        use super::chat::{Film, FilmShot, Member};
        let m = |name: &str, look: &str| Member { name: name.into(), look: look.into(), ..Default::default() };
        let film = Film {
            every: "cinematic, warm light".into(),
            cast: vec![
                m("Larry", "Larry is a construction worker in a yellow hard hat."),
                m("Lars", "A thin man with square glasses."),
                m("office", "The office is a site office with open blinds."),
                m("Ghost", ""),
            ],
            ..Default::default()
        };
        let shot = |cast: &[&str]| FilmShot {
            text: "Lars shouts at Larry.".into(),
            cast: cast.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        assert_eq!(
            super::keyframe_prompt(&film, &shot(&["Lars", "Larry", "office", "Ghost"])),
            "Lars: A thin man with square glasses.\n\n\
             Larry is a construction worker in a yellow hard hat.\n\n\
             The office is a site office with open blinds.\n\n\
             Lars shouts at Larry. cinematic, warm light"
        );
        assert_eq!(super::keyframe_prompt(&film, &shot(&[])), "Lars shouts at Larry. cinematic, warm light");
    }
}

//! A story's work on the job queue, a step per ticket: one call of the
//! agent's model, forty lines read, one picture. It gives way between steps
//! as an agent's leg does, and every step is on disk before the next, so a
//! Stop, a failure or a restart loses only the step in hand.

use super::{beats, ended, write, write_jpeg, Beat, Pic, PicKind, Tale, TaleStore, What};
use crate::agent::chat::MemberKind;
use crate::cast::{look_paragraph, CastStore};
use crate::config::{CastPick, Config, MAX_REFERENCES};
use crate::pipeline::{Engine, EscalateRequest, GenResult};
use crate::workitems::{Shelf, WorkItem};
use anyhow::{anyhow, bail, Context as _, Result};
use std::path::PathBuf;

/// Lines read in one run of the voice model: a few minutes of speech, so a
/// Stop keeps most of a long story's reading.
const READ_AT_ONCE: usize = 40;
/// The pictures drawn to show the look before the long draw.
const TESTS: usize = 3;
/// How much Enlarge enlarges.
const ENLARGE: f32 = 2.0;

/// One step of story `id`'s run. `Ok(true)` goes on, `Ok(false)` ends it.
pub fn step(engine: &mut Engine, queue: &crate::Jobs, id: &str, job: u64) -> Result<bool> {
    let cfg = engine.cfg().clone();
    const STOPPED: &str = "Stopped. What was done is kept.";
    if queue.stopping(job) {
        ended(&cfg, id, job, STOPPED);
        return Ok(false);
    }
    // Deleted while it waited: nothing to do, and nothing to say it on.
    let Ok(t) = TaleStore::of(&cfg).load_settled(id) else { return Ok(false) };
    let r = one(engine, queue, &t, job);
    match r {
        Ok(true) if !queue.stopping(job) => Ok(true),
        Ok(true) => {
            ended(&cfg, id, job, STOPPED);
            Ok(false)
        }
        // The write that found nothing left has ended the run.
        Ok(false) => Ok(false),
        Err(_) if queue.stopping(job) => {
            ended(&cfg, id, job, STOPPED);
            Ok(false)
        }
        Err(e) => {
            ended(&cfg, id, job, &format!("{e:#}"));
            Err(e)
        }
    }
}

fn one(engine: &mut Engine, queue: &crate::Jobs, t: &Tale, job: u64) -> Result<bool> {
    let Some(run) = &t.run else { return Ok(false) };
    let store = TaleStore::of(engine.cfg());
    let say = |what: String| -> Result<()> {
        queue.relabel(job, format!("{} · {what}", if t.title.is_empty() { "Story" } else { &t.title }));
        store.update(&t.id, |t| {
            if let Some(r) = &mut t.run {
                r.now = what;
            }
            Ok(())
        })?;
        Ok(())
    };
    // What was asked for by hand comes before the run's own steps. Taken
    // inside a write: the list can have changed since `t` was read.
    if !run.todo.is_empty() {
        let (t, d) = store.update(&t.id, |t| Ok(t.begin()))?;
        if let (Some(d), Some(run)) = (d, &t.run) {
            if d.what == What::Member {
                say(format!("drawing {}", d.member))?;
                draw_member(engine, &store, &t, &d.member)?;
            } else {
                say(format!("picture {} of {}", run.done + 1, run.total))?;
                // Joined away or deleted since: on to the next.
                if let Some(b) = t.beats.iter().find(|b| b.id == d.beat) {
                    match d.what {
                        What::Draw => draw(engine, &store, &t, b)?,
                        w => pass(engine, &store, &t, b, w, &d.hires.unwrap_or_default())?,
                    }
                }
            }
        }
        return Ok(store.update(&t.id, |t| Ok(t.go_on(false)))?.1);
    }
    let more = match run.what {
        What::Cast => cast_step(engine, &store, t, &say)?,
        What::Beats => beats_step(engine, &store, t, &say)?,
        _ => false,
    };
    Ok(more || store.update(&t.id, |t| Ok(t.go_on(true)))?.1)
}

// ---- The cast ------------------------------------------------------------------

type Say<'a> = &'a dyn Fn(String) -> Result<()>;

fn cast_step(engine: &mut Engine, store: &TaleStore, t: &Tale, say: Say) -> Result<bool> {
    let cfg = engine.cfg().clone();
    let library = CastStore::of(&cfg);
    if !t.cast_found {
        say("finding the cast".into())?;
        // The person's own cast the story names is used as it is.
        let mut cast: Vec<super::Member> = library
            .list()
            .into_iter()
            .filter(|v| !v.entry.draft && v.picture && crate::agent::toolkit::names(&t.text, &v.entry.name))
            .take(super::MAX_CAST)
            .map(|v| super::Member { name: v.entry.name, kind: v.entry.kind, look: v.entry.look, cast_id: Some(v.entry.id), pick: None })
            .collect();
        let known: Vec<String> = cast.iter().map(|m| m.name.clone()).collect();
        let found = write::find_cast(&cfg, engine.monitor(), t, &known)?;
        cast.extend(found.into_iter().map(|f| super::Member { name: f.name, kind: f.kind, look: f.look, ..Default::default() }));
        store.update(&t.id, |t| {
            t.cast = cast;
            t.cast_found = true;
            t.cast_ok = false;
            Ok(())
        })?;
        return Ok(true);
    }
    // Whoever has no picture yet, one a step.
    let undrawn = t.cast.iter().find(|m| match &m.cast_id {
        None => true,
        Some(id) => library.load(id).map_or(true, |e| e.draft && e.tries.is_empty()),
    });
    let Some(m) = undrawn else { return Ok(false) };
    say(format!("drawing {}", m.name))?;
    draw_member(engine, store, t, &m.name)?;
    Ok(true)
}

/// One more try of a member who is still a draft, made a draft if it is new.
fn draw_member(engine: &mut Engine, store: &TaleStore, t: &Tale, name: &str) -> Result<()> {
    let cfg = engine.cfg().clone();
    let library = CastStore::of(&cfg);
    let m = t.member(name).ok_or_else(|| anyhow!("{name} isn't in the story's cast any more"))?.clone();
    let profile = cfg.registry().get(&t.model).cloned().context("pick an image model that is installed")?;
    // One already saved is drawn from its own look, and only gets a try: the
    // picture other stories and prompts follow changes when the person says.
    let saved = m.cast_id.as_ref().and_then(|id| library.load(id).ok()).filter(|e| !e.draft);
    let fields = crate::cast::Fields {
        name: m.name.clone(),
        kind: saved.as_ref().map_or(m.kind, |e| e.kind),
        look: saved.as_ref().map_or(&m.look, |e| &e.look).clone(),
        speaks: String::new(),
        image_model: t.model.clone(),
    };
    let id = match m.cast_id.filter(|id| library.load(id).is_ok()) {
        Some(id) => id,
        None => {
            // Bound before it is drawn, so a draw that fails leaves no
            // second draft at the next try.
            let id = library.create(&fields)?.id;
            store.update(&t.id, |t| {
                if let Some(x) = t.cast.iter_mut().find(|x| x.name == m.name) {
                    x.cast_id = Some(id.clone());
                }
                Ok(())
            })?;
            id
        }
    };
    let req = crate::cast::DrawRequest { id, fields, turnaround: profile.family.takes_references(), style: t.style.clone(), loras: t.loras.clone() };
    crate::cast::draw(engine, &req)?;
    // A draft shows its newest by itself; a saved one's is put beside the old.
    let pick = if saved.is_some() { library.load(&req.id)?.tries.last().map(|x| x.n) } else { None };
    store.update(&t.id, |t| {
        if let Some(x) = t.cast.iter_mut().find(|x| x.name == m.name) {
            x.pick = pick;
        }
        Ok(())
    })?;
    Ok(())
}

// ---- The reading and the beats --------------------------------------------------

fn beats_step(engine: &mut Engine, store: &TaleStore, t: &Tale, say: Say) -> Result<bool> {
    let cfg = engine.cfg().clone();
    // 1) Read what hasn't been read.
    let lines = t.fresh_lines();
    if lines.is_empty() {
        bail!("there is nothing to read: write or paste a story first");
    }
    let unread: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].seconds <= 0.0).take(READ_AT_ONCE).collect();
    if !unread.is_empty() {
        let done = lines.iter().filter(|l| l.seconds > 0.0).count();
        say(format!("reading aloud, line {} of {}", done + 1, lines.len()))?;
        let read = speak(engine, store, t, &unread.iter().map(|&i| lines[i].text.clone()).collect::<Vec<_>>())?;
        store.update(&t.id, |x| {
            x.read.extend(read);
            Ok(())
        })?;
        return Ok(true);
    }
    // 2) Lay them end to end and cut.
    if t.beats.is_empty() || t.stale() || !store.dir(&t.id)?.join("narration.wav").is_file() {
        say("cutting the story into pictures".into())?;
        lay(store, &t.id, &lines)?;
        store.update(&t.id, |t| {
            t.lines = lines;
            t.recut();
            Ok(())
        })?;
        return Ok(true);
    }
    // 3) Write the pictures.
    let blank: Vec<usize> = (0..t.beats.len()).filter(|&k| t.beats[k].prompt.is_empty()).take(write::BATCH).collect();
    if let Some(first) = blank.first() {
        say(format!("writing the pictures, {} of {}", first + 1, t.beats.len()))?;
        let wrote = write::pictures(&cfg, engine.monitor(), t, &blank)?;
        store.update(&t.id, |t| {
            take_written(t, wrote);
            Ok(())
        })?;
        return Ok(true);
    }
    // 4) Three pictures, spread over the story, to judge the look by.
    let drawn = t.beats.iter().filter(|b| !b.pics.is_empty()).count();
    let want = TESTS.min(t.beats.len());
    if drawn < want {
        let n = t.beats.len();
        let spots = (0..want).map(|i| i * n / want);
        if let Some(k) = spots.chain(0..n).find(|&k| t.beats[k].pics.is_empty()) {
            say(format!("drawing a test picture, {} of {want}", drawn + 1))?;
            draw(engine, store, t, &t.beats[k])?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// The written pictures onto their beats, a "same" one joined to the beat
/// before when the picture isn't then held past [`beats::HOLD`]. Indexes are
/// into the beats as they were asked about, so joins wait until all are in.
fn take_written(t: &mut Tale, wrote: Vec<(usize, write::Written)>) {
    let mut held: Vec<u32> = Vec::new();
    for (k, w) in wrote {
        let known: Vec<String> = w.cast.iter().filter_map(|n| t.member(n).map(|m| m.name.clone())).collect();
        let Some(b) = t.beats.get_mut(k).filter(|b| b.prompt.is_empty()) else { continue };
        b.prompt = w.picture;
        b.cast = known;
        b.cast.dedup();
        // A paragraph was asked to have its own picture.
        if w.same && b.pics.is_empty() && t.cut_pace == super::Pace::Quick {
            held.push(b.id);
        }
    }
    for id in held {
        let Some(k) = t.beats.iter().position(|b| b.id == id).filter(|k| *k > 0) else { continue };
        let (at, total) = t.times();
        let end = at.get(k + 1).copied().unwrap_or(total);
        if end - at[k - 1] <= beats::HOLD {
            let _ = t.join(k);
        }
    }
}

/// `texts` read into the story's `voice/`: each one's file and length.
fn speak(engine: &mut Engine, store: &TaleStore, t: &Tale, texts: &[String]) -> Result<Vec<(String, f64)>> {
    let cfg = engine.cfg().clone();
    let voice = crate::voices::scan(&cfg.voice_dir())
        .models
        .into_iter()
        .find(|v| v.name == t.voice_model)
        .context("pick a voice model to read the story (Models → Voice models has some)")?;
    if !t.language.is_empty() && !voice.languages.contains(&t.language) {
        bail!("{} doesn't read that language: pick another language or voice model", voice.label);
    }
    let scratch = crate::pipeline::scratch_dir(&cfg.base_dir.join("work"));
    std::fs::create_dir_all(&scratch)?;
    // Everything the driver touches is in scratch (invariant 8, and all the
    // Windows sandbox lets it write).
    let mut staged = Staged(Vec::new());
    let speaker = store.voice(&t.id, "speaker.wav")?;
    let speaker = if !t.speaker.is_empty() && speaker.is_file() {
        let p = scratch.join(format!("story-{}-speaker.wav", t.id));
        std::fs::copy(&speaker, &p).context("staging the voice")?;
        staged.0.push(p.clone());
        Some(p)
    } else {
        None
    };
    let mut pieces = Vec::new();
    for (i, text) in texts.iter().enumerate() {
        let file = t.line_file(text);
        let out = scratch.join(format!("story-{}-{i}.wav", t.id));
        staged.0.push(out.clone());
        pieces.push(crate::llm::Piece {
            text: crate::narration::speakable(text),
            speaker: speaker.clone(),
            // From the file's name, which a "read again" changes.
            seed: u32::from_str_radix(&file[..8], 16).unwrap_or(1),
            n_predict: crate::narration::MAX_PIECE_FRAMES,
            out,
        });
    }
    let req = crate::llm::SpeakRequest {
        v: crate::llm::PROTOCOL,
        task: "speak",
        model: voice.lm.clone(),
        mmproj: voice.mmproj.clone(),
        lang: t.language.clone(),
        sampling: crate::llm::Sampling {
            temp: voice.temp.unwrap_or(0.9),
            top_p: voice.top_p.unwrap_or(1.0),
            top_k: voice.top_k.unwrap_or(50),
            min_p: 0.0,
            seed: 0,
        },
        pieces,
    };
    crate::llm::LlmRunner::watched(&cfg, engine.monitor()).speak(&req, "story narration")?;
    let mut out = Vec::new();
    for (text, piece) in texts.iter().zip(&req.pieces) {
        let audio = crate::avi::read_wav(&piece.out)?;
        let seconds = f64::from(audio.seconds());
        if seconds <= 0.0 {
            bail!("the voice model read nothing for “{text}”");
        }
        let file = t.line_file(text);
        std::fs::copy(&piece.out, store.voice(&t.id, &file)?).context("keeping the reading")?;
        out.push((file, seconds));
    }
    Ok(out)
}

struct Staged(Vec<PathBuf>);

impl Drop for Staged {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// `narration.wav`: the lines with their pauses, exactly as
/// [`beats::words`] times them.
fn lay(store: &TaleStore, id: &str, lines: &[beats::Line]) -> Result<()> {
    let mut all: Option<crate::avi::Audio> = None;
    let mut t = 0.0f64;
    for l in lines {
        let a = crate::avi::read_wav(&store.voice(id, &l.file)?)?;
        let out = all.get_or_insert_with(|| crate::avi::Audio { sample_rate: a.sample_rate, channels: a.channels, pcm: Vec::new() });
        if (a.sample_rate, a.channels) != (out.sample_rate, out.channels) {
            bail!("the story's readings aren't at one sample rate: pick the voice again to read it afresh");
        }
        let align = usize::from(out.channels) * 2;
        out.pcm.extend_from_slice(&a.pcm[..a.pcm.len() / align * align]);
        t += l.seconds + if l.ends { beats::PARAGRAPH_GAP } else { beats::LINE_GAP };
        // Padded to the time from the start, so rounding never adds up.
        let want = (t * f64::from(out.sample_rate)).round() as usize * align;
        out.pcm.resize(want.max(out.pcm.len()), 0);
    }
    let audio = all.context("the story has no reading")?;
    let dst = store.dir(id)?.join("narration.wav");
    let part = store.dir(id)?.join("narration.wav.part");
    crate::avi::write_wav(&part, &audio)?;
    std::fs::rename(&part, &dst).context("writing narration.wav")
}

// ---- The pictures --------------------------------------------------------------

/// What a beat is drawn from: its words and the style, its cast as picks
/// (their looks lead the prompt; the first few's pictures are followed on a
/// model that takes references).
fn picks(cfg: &Config, t: &Tale, b: &Beat, references: bool) -> (String, Vec<CastPick>) {
    let library = CastStore::of(cfg);
    let mut picks = Vec::new();
    let mut words = Vec::new();
    let mut members: Vec<&super::Member> = b.cast.iter().filter_map(|n| t.member(n)).collect();
    // People first: a face is what a missing reference is noticed on.
    members.sort_by_key(|m| match m.kind {
        MemberKind::Character => 0,
        MemberKind::Thing => 1,
        MemberKind::Place => 2,
    });
    for m in members {
        let entry = m.cast_id.as_ref().and_then(|id| library.load(id).ok()).filter(|e| !e.draft);
        match entry {
            Some(e) => picks.push(CastPick { id: e.id, name: e.name, words: true, picture: references && picks.len() < MAX_REFERENCES }),
            // Deleted from the cast since: its look is still the story's.
            None => words.extend(look_paragraph(&m.name, &m.look)),
        }
    }
    (crate::cast::compose(&words, &crate::agent::with_look(&b.prompt, &t.style)), picks)
}

fn draw(engine: &mut Engine, store: &TaleStore, t: &Tale, b: &Beat) -> Result<()> {
    let cfg = engine.cfg().clone();
    let profile = cfg.registry().get(&t.model).cloned().context("the story's image model isn't installed any more: pick another")?;
    if b.prompt.trim().is_empty() {
        bail!("picture “{}” has no description yet", b.text);
    }
    let (prompt, cast) = picks(&cfg, t, b, profile.family.takes_references());
    let mut settings = serde_json::json!({ "template": t.model, "cast": cast, "upscale_factor": 1.0 });
    crate::agent::with_loras(&cfg, &mut settings, &t.loras);
    let size = super::draft_size(&t.aspect, profile.width * profile.height);
    let clock = std::time::Instant::now();
    let r = crate::agent::draw_one(engine, &settings, &prompt, Some(size), &[], Vec::new())?;
    let ms = clock.elapsed().as_millis() as u64;
    let items = crate::workitems::Store::new(&cfg.base_dir.join("work"), &cfg.user_dir());
    let work_id = r.work_id.clone().ok_or_else(|| anyhow!("the picture couldn't be kept: is the disk full?"))?;
    let item = items.load(Shelf::Work, &work_id)?;
    keep(engine, store, t, b, &r, PicKind::Draft, None, ms, &item)?;
    // The story has its own copy; two hundred of them would bury Current.
    if let Err(e) = items.delete(Shelf::Work, &work_id) {
        eprintln!("[yasdig] story: could not take work item {work_id} out of Current: {e:#}");
    }
    Ok(())
}

/// Hi-res or Enlarge, on the unfiltered draft of the picture shown.
fn pass(engine: &mut Engine, store: &TaleStore, t: &Tale, b: &Beat, what: What, set: &super::HiresSet) -> Result<()> {
    let Some(src) = b.draft().cloned() else { return Ok(()) };
    let item: WorkItem = serde_json::from_slice(&std::fs::read(store.pic(&t.id, b.id, src.n, ".json")?).context("the picture's record is gone")?)
        .context("reading the picture's record")?;
    let raw = store.pic(&t.id, b.id, src.n, ".png")?;
    let clock = std::time::Instant::now();
    let opened = engine.display().open_file(&raw, item.clone())?;
    let (r, kind) = if what == What::Hires {
        let cfg = engine.cfg().clone();
        let other = Some(&set.model).filter(|m| !m.is_empty() && **m != item.profile.name);
        let profile = match other {
            Some(m) => cfg.registry().get(m).cloned().with_context(|| format!("{m} isn't installed any more: pick another Hi-res model"))?,
            None => item.profile.clone(),
        };
        // A model with no hi-res steps of its own takes its usual ones, as
        // the page's fold would send (invariant 7).
        let own = if profile.hires_steps > 0 { profile.hires_steps } else { profile.steps };
        let over = EscalateRequest {
            template: other.cloned(),
            hires_steps: Some(set.steps.unwrap_or(own)),
            hires_strength: set.strength,
            hires_cfg_scale: set.cfg.map(Some),
            ..Default::default()
        };
        (engine.hires(opened.image_id, set.scale, &over)?, PicKind::Hires)
    } else {
        (engine.upscale(opened.image_id, ENLARGE, None)?, PicKind::Enlarged)
    };
    let from = Some((src.n, (what == What::Hires).then(|| set.clone())));
    keep(engine, store, t, b, &r, kind, from, clock.elapsed().as_millis() as u64, &item)
}

/// A finished picture into the story, and shown on its beat.
#[allow(clippy::too_many_arguments)]
fn keep(
    engine: &Engine,
    store: &TaleStore,
    t: &Tale,
    b: &Beat,
    r: &GenResult,
    kind: PicKind,
    from: Option<(u32, Option<super::HiresSet>)>,
    ms: u64,
    item: &WorkItem,
) -> Result<()> {
    let n = b.pics.iter().map(|p| p.n).max().unwrap_or(0) + 1;
    let retained = engine.retained();
    let raw = crate::pipeline::lock(&retained).raw_path(r.image_id).ok_or_else(|| anyhow!("the picture is gone from memory"))?;
    std::fs::copy(&raw, store.pic(&t.id, b.id, n, ".png")?).context("keeping the picture")?;
    std::fs::write(store.pic(&t.id, b.id, n, ".json")?, serde_json::to_vec(item)?)?;
    let shown = image::load_from_memory(&r.png).context("reading the finished picture")?;
    write_jpeg(&shown, u32::MAX, 92, &store.pic(&t.id, b.id, n, ".jpg")?)?;
    write_jpeg(&shown, 320, 82, &store.pic(&t.id, b.id, n, "-t.jpg")?)?;
    let (from, hires) = from.map_or((None, None), |(n, h)| (Some(n), h));
    let pic = Pic { n, kind, width: r.width, height: r.height, seed: r.seed, ms, hires, from };
    store.update(&t.id, |t| {
        if let Some(x) = t.beats.iter_mut().find(|x| x.id == b.id) {
            x.pics.push(pic);
            x.shown = n;
        }
        Ok(())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tale::Member;

    fn written(who: &[&str], same: bool) -> write::Written {
        write::Written { same, cast: who.iter().map(|s| s.to_string()).collect(), picture: "p".into() }
    }

    fn tale(seconds: &[f64]) -> Tale {
        let mut t = Tale { cut_pace: crate::tale::Pace::Quick, cast: vec![Member { name: "Bob".into(), ..Default::default() }], ..Default::default() };
        for (i, s) in seconds.iter().enumerate() {
            let text = format!("Line {i}.");
            t.lines.push(beats::Line { text: text.clone(), seconds: *s, ..Default::default() });
            t.beats.push(Beat { id: i as u32 + 1, at: i * 2, text, ..Default::default() });
        }
        t
    }

    #[test]
    fn a_moment_that_goes_on_is_held_but_not_for_ever() {
        let mut t = tale(&[3.0, 3.0, 3.0, 3.0]);
        take_written(&mut t, vec![(0, written(&["bob", "Zed"], true)), (1, written(&[], true)), (2, written(&[], true)), (3, written(&[], false))]);
        // The first can't join anything; 2 joins 1 (6.25 s); 3 would make 9.5 s.
        assert_eq!(t.beats.iter().map(|b| b.id).collect::<Vec<_>>(), [1, 3, 4]);
        assert_eq!(t.beats[0].text, "Line 0. Line 1.");
        assert_eq!(t.beats[0].cast, ["Bob"], "only names the story has, as it spells them");
    }

    #[test]
    fn a_beat_the_person_wrote_meanwhile_is_theirs() {
        let mut t = tale(&[3.0]);
        t.beats[0].prompt = "mine".into();
        take_written(&mut t, vec![(0, written(&[], false))]);
        assert_eq!(t.beats[0].prompt, "mine");
    }
}

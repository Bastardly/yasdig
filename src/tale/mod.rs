//! The Story tab: a written story made into a narrated picture story — read
//! aloud word for word, with a new picture every 3–4 seconds, its people and
//! places kept the same from the cast library.
//!
//! (`crate::story` is something else: the Video tab's storyboards.)
//!
//! **Two stops for the person** (asked for, 2026-12-28): the cast is drawn
//! and waits; approved, the story is read, cut into beats and each beat's
//! picture written, and waits again, with three pictures drawn as a test.
//! Only then is the long draw started.
//!
//! **Cheap first**: every picture is drawn once, small. Hi-res and Enlarge
//! are passes on the pictures the person picks, from the unfiltered draft
//! (invariant 1), and the draft is kept.
//!
//! One folder per story under `user/stories/{id}/` — under `user/` because a
//! story is hours of GPU and nothing sweeps that folder:
//!
//! ```text
//! story.json            the record ([`Tale`])
//! narration.wav         the whole reading
//! voice/speaker.wav     the voice it is read in, copied in
//! voice/{hash}.wav      one line read; kept while its words and voice are the same
//! pics/{beat}-{n}.png   a picture as diffused, unfiltered: what a pass reads
//! pics/{beat}-{n}.jpg   the same as shown ({beat}-{n}-t.jpg its thumbnail)
//! pics/{beat}-{n}.json  its work item, so a pass runs on what it was made with
//! ```
//!
//! A picture is copied in and its work item in Current removed: a story's two
//! hundred would bury everything else there.

pub mod beats;
pub mod routes;
pub mod run;
pub mod write;

use crate::agent::chat::{now_ms, MemberKind};
use crate::config::Config;
use crate::workitems::valid_id;
use anyhow::{anyhow, bail, Context as _, Result};
use beats::Line;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Characters a story may run to: about 5000 words, half an hour read aloud.
pub const MAX_TEXT: usize = 30_000;
pub const MAX_CAST: usize = 10;
const MAX_LOOK: usize = 600;

/// One lock over record writes: the worker adds pictures while the person
/// edits prompts.
static LOCK: Mutex<()> = Mutex::new(());

/// Someone or something the story keeps the same, bound to a cast entry.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Member {
    pub name: String,
    #[serde(default)]
    pub kind: MemberKind,
    #[serde(default)]
    pub look: String,
    /// The cast entry: a draft until the cast is approved, or one the person
    /// already had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast_id: Option<String>,
    /// The try to keep, of a draft; none is the newest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<u32>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PicKind {
    Draft,
    Hires,
    Enlarged,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Pic {
    pub n: u32,
    pub kind: PicKind,
    pub width: u32,
    pub height: u32,
    pub seed: i64,
    /// How long it took, for the estimate of the rest.
    #[serde(default)]
    pub ms: u64,
    /// What a Hi-res was run with, so its time says how long the next takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hires: Option<HiresSet>,
    /// The draft a pass was run on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u32>,
}

/// One stretch of the narration and the picture held over it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Beat {
    pub id: u32,
    /// The word it begins at ([`beats::words`]); it ends where the next begins.
    pub at: usize,
    /// Its words, to find it again when the story is edited.
    pub text: String,
    #[serde(default)]
    pub prompt: String,
    /// Members in the picture, by name.
    #[serde(default)]
    pub cast: Vec<String>,
    #[serde(default)]
    pub pics: Vec<Pic>,
    /// The picture shown, by its `n`.
    #[serde(default)]
    pub shown: u32,
    /// Picked by the person for a pass.
    #[serde(default)]
    pub marked: bool,
}

impl Beat {
    pub fn pic(&self) -> Option<&Pic> {
        self.pics.iter().find(|p| p.n == self.shown).or(self.pics.last())
    }

    /// The draft a pass starts from: the shown picture's own.
    pub fn draft(&self) -> Option<&Pic> {
        let p = self.pic()?;
        match p.from {
            Some(n) => self.pics.iter().find(|x| x.n == n),
            None => Some(p),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum What {
    /// Find the cast and draw who is new.
    Cast,
    /// One more try of [`Run::member`].
    Member,
    /// Read the story, cut it, write the pictures and draw three.
    Beats,
    Draw,
    Hires,
    Enlarge,
}

/// One picture waiting to be made: a beat's, or a try of a cast member.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Todo {
    pub what: What,
    #[serde(default)]
    pub beat: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub member: String,
    /// As they were when it was asked for: a later choice is a later pass's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hires: Option<HiresSet>,
    /// Being made now.
    #[serde(default)]
    pub begun: bool,
    /// Its beat was marked, and is again if this is never made.
    #[serde(default)]
    pub marked: bool,
}

impl Todo {
    fn same(&self, o: &Todo) -> bool {
        (self.what, self.beat, &self.member) == (o.what, o.beat, &o.member)
    }
}

/// What a Hi-res pass is run with. What is unset is the model's own.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HiresSet {
    /// A model other than the one the picture was drawn with; empty is that one.
    #[serde(default)]
    pub model: String,
    pub scale: f32,
    #[serde(default)]
    pub steps: Option<u32>,
    #[serde(default)]
    pub strength: Option<f32>,
    #[serde(default)]
    pub cfg: Option<f32>,
}

impl Default for HiresSet {
    fn default() -> Self {
        HiresSet { model: String::new(), scale: 2.0, steps: None, strength: None, cfg: None }
    }
}

/// The work a job on the queue does, a step at a time ([`run::step`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Run {
    pub what: What,
    /// Pictures still to make, the next one first. More are added while it
    /// runs, to a cast or beats run too, and those go before its own steps.
    #[serde(default)]
    pub todo: Vec<Todo>,
    #[serde(default)]
    pub done: u32,
    #[serde(default)]
    pub total: u32,
    /// How many at the front of `todo`, after the one being made, were picked
    /// by hand.
    #[serde(default)]
    pub soon: u32,
    pub job: u64,
    /// What it is doing now, for the page.
    #[serde(default)]
    pub now: String,
}

impl Run {
    /// Where the next one picked by hand goes.
    fn front(&self) -> usize {
        (usize::from(self.todo.first().is_some_and(|d| d.begun)) + self.soon as usize).min(self.todo.len())
    }
}

/// How often the picture changes.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Pace {
    /// With every paragraph: the default since the first story tried was
    /// restless at a picture every few seconds.
    #[default]
    Paragraph,
    /// Every 3–4 s ([`beats::TARGET`]).
    Quick,
}

/// What a story from before there was a choice was cut at.
fn first_pace() -> Pace {
    Pace::Quick
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Tale {
    pub id: String,
    pub created_ms: u64,
    /// Moves on every write: the page's cache-buster.
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub text: String,
    /// The look every picture shares ("watercolour, soft light").
    #[serde(default)]
    pub style: String,
    /// The image model.
    #[serde(default)]
    pub model: String,
    /// LoRAs every picture and new cast member is drawn with, for one style.
    /// The model's Turbo is added when drawing and isn't listed here.
    #[serde(default)]
    pub loras: Vec<crate::config::LoraRef>,
    /// `16:9`, `9:16`, `1:1` or `4:3`.
    #[serde(default)]
    pub aspect: String,
    #[serde(default = "first_pace")]
    pub pace: Pace,
    /// The pace `beats` were cut at.
    #[serde(default = "first_pace")]
    pub cut_pace: Pace,
    /// Drawn beats the present pace has no place for, kept for a change back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aside: Vec<Beat>,
    /// The voice model's name under the voices folder.
    #[serde(default)]
    pub voice_model: String,
    #[serde(default)]
    pub language: String,
    /// What the voice in `voice/speaker.wav` is called; empty is the model's own.
    #[serde(default)]
    pub speaker: String,
    /// Moves when `speaker.wav` changes, so lines are read again.
    #[serde(default)]
    pub speaker_rev: u32,
    #[serde(default)]
    pub cast: Vec<Member>,
    /// The cast has been looked for.
    #[serde(default)]
    pub cast_found: bool,
    #[serde(default)]
    pub cast_ok: bool,
    #[serde(default)]
    pub lines: Vec<Line>,
    /// Every line read so far, by its file, and how long it is. Apart from
    /// `lines`, which stay what `narration.wav` says until it is laid again.
    #[serde(default)]
    pub read: std::collections::BTreeMap<String, f64>,
    /// Lines the person asked to hear again, by text: how many times.
    #[serde(default)]
    pub takes: std::collections::BTreeMap<String, u32>,
    #[serde(default)]
    pub beats: Vec<Beat>,
    #[serde(default)]
    pub next_beat: u32,
    /// The Hi-res settings last used, which the dialog opens with.
    #[serde(default)]
    pub hires: HiresSet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Run>,
    /// Why the last run ended early.
    #[serde(default)]
    pub note: String,
}

impl Tale {
    /// Put `items` on the run's list. A few picked by hand go `soon`: after
    /// the one being made and the others picked, before a long draw's rest.
    /// One already waiting is moved, not made twice.
    pub fn enqueue(&mut self, items: Vec<Todo>, soon: bool) {
        let Some(r) = &mut self.run else { return };
        // One press on the picture being made means "once more, as it is
        // now"; a whole list has it covered.
        let lone = items.len() == 1;
        for mut d in items {
            if !lone && r.todo.iter().any(|x| x.begun && x.same(&d)) {
                continue;
            }
            if let Some(b) = self.beats.iter_mut().find(|b| d.beat != 0 && b.id == d.beat) {
                d.marked = std::mem::take(&mut b.marked);
            }
            if let Some(k) = r.todo.iter().position(|x| !x.begun && x.same(&d)) {
                d.marked |= r.todo.remove(k).marked;
                r.total -= 1;
                r.soon -= u32::from(k < r.front());
            }
            r.total += 1;
            if soon {
                let k = r.front();
                r.todo.insert(k, d);
                r.soon += 1;
            } else {
                r.todo.push(d);
            }
        }
    }

    /// The next picture on the list, now being made.
    pub fn begin(&mut self) -> Option<Todo> {
        let r = self.run.as_mut()?;
        let d = r.todo.first_mut()?;
        if !d.begun {
            d.begun = true;
            r.soon = r.soon.saturating_sub(1);
        }
        Some(d.clone())
    }

    /// The one being made is done (`main` false), or the run's own steps are
    /// (`main` true). Whether there is more; if not, the run ends in this
    /// same write, so nothing can be added to a list nobody will read.
    pub fn go_on(&mut self, main: bool) -> bool {
        let Some(r) = &mut self.run else { return false };
        if main {
            r.what = r.todo.first().map_or(What::Draw, |d| d.what);
        } else if r.todo.first().is_some_and(|d| d.begun) {
            r.todo.remove(0);
            r.done += 1;
        }
        let more = !r.todo.is_empty() || matches!(r.what, What::Cast | What::Beats);
        if !more {
            self.run = None;
        }
        more
    }

    /// Take a waiting picture off the list.
    pub fn unqueue(&mut self, what: What, beat: u32, member: &str) {
        let Some(r) = &mut self.run else { return };
        let Some(k) = r.todo.iter().position(|d| !d.begun && d.what == what && d.beat == beat && d.member == member) else { return };
        r.soon -= u32::from(k < r.front());
        r.todo.remove(k);
        r.total -= 1;
    }

    /// The run is over before its end: what it never got to is marked again.
    fn halt(&mut self, note: &str) {
        for d in self.run.take().into_iter().flat_map(|r| r.todo).filter(|d| d.marked) {
            if let Some(b) = self.beats.iter_mut().find(|b| b.id == d.beat) {
                b.marked = true;
            }
        }
        self.note = note.to_string();
    }

    pub fn member(&self, name: &str) -> Option<&Member> {
        self.cast.iter().find(|m| m.name.eq_ignore_ascii_case(name.trim()))
    }

    /// The file a line is read into: the same words in the same voice are the
    /// same file, so an edited story only reads what changed.
    pub fn line_file(&self, text: &str) -> String {
        let take = self.takes.get(text).copied().unwrap_or(0);
        let key = format!("{}\n{}\n{}\n{take}\n{text}", self.voice_model, self.language, self.speaker_rev);
        format!("{:016x}.wav", fnv(&key))
    }

    /// The lines the story has now, with the readings that still fit.
    pub fn fresh_lines(&self) -> Vec<Line> {
        let mut out = beats::lines(&self.text);
        for l in &mut out {
            let file = self.line_file(&l.text);
            if let Some(seconds) = self.read.get(&file) {
                l.seconds = *seconds;
                l.file = file;
            }
        }
        out
    }

    /// The narration no longer says what the story does, or is cut at
    /// another pace than the one picked.
    pub fn stale(&self) -> bool {
        !self.beats.is_empty() && (self.pace != self.cut_pace || self.fresh_lines() != self.lines)
    }

    /// Give the beats their words after a change of text: cut anew, a beat
    /// whose words are unchanged keeping its prompt and pictures. When the
    /// words are all the same (another voice), nothing moves but the times.
    /// Another pace cuts anew whatever the words, and sets the drawn beats it
    /// has no use for aside: hours of pictures shouldn't go for a try of it.
    pub fn recut(&mut self) {
        let (words, total) = beats::words(&self.lines);
        let n = words.len();
        let same = !self.beats.is_empty()
            && (0..self.beats.len()).all(|i| {
                let to = self.beats.get(i + 1).map_or(n, |b| b.at);
                beats::text(&words, self.beats[i].at, to) == self.beats[i].text
            });
        let paced = std::mem::replace(&mut self.cut_pace, self.pace) != self.pace;
        if same && !paced {
            return;
        }
        let cuts = match self.pace {
            Pace::Paragraph => beats::cut_paragraphs(&words, total),
            Pace::Quick => beats::cut(&words, total),
        };
        let mut had = std::mem::take(&mut self.beats);
        let own = had.len();
        had.append(&mut self.aside);
        // Only a beat that was on show goes for a change of words, as before.
        let mut from_aside: Vec<u32> = had[own..].iter().map(|b| b.id).collect();
        if paced {
            from_aside.extend(had[..own].iter().filter(|b| !b.pics.is_empty()).map(|b| b.id));
        }
        for (i, &at) in cuts.iter().enumerate() {
            let text = beats::text(&words, at, cuts.get(i + 1).copied().unwrap_or(n));
            let mut b = match had.iter().position(|b| b.text == text) {
                Some(k) => had.remove(k),
                None => {
                    self.next_beat += 1;
                    Beat { id: self.next_beat, text, ..Default::default() }
                }
            };
            b.at = at;
            self.beats.push(b);
        }
        had.retain(|b| from_aside.contains(&b.id));
        self.aside = had;
    }

    /// Beat `k` joined onto the one before, whose picture is held over both.
    pub fn join(&mut self, k: usize) -> Result<()> {
        if k == 0 || k >= self.beats.len() {
            bail!("there is no beat before this one to join it to");
        }
        let gone = self.beats.remove(k);
        let b = &mut self.beats[k - 1];
        b.text = format!("{} {}", b.text, gone.text);
        // The one that had something to show is what is kept.
        if b.prompt.is_empty() {
            b.prompt = gone.prompt;
            b.cast = gone.cast;
        }
        Ok(())
    }

    /// Beat `k` cut in two near its middle; the new half starts with the same
    /// prompt and no picture.
    pub fn split(&mut self, k: usize) -> Result<u32> {
        let (words, total) = beats::words(&self.lines);
        let a = self.beats.get(k).context("that beat is gone")?.at;
        let b = self.beats.get(k + 1).map_or(words.len(), |b| b.at);
        let end = words.get(b).map_or(total, |w| w.at);
        let m = beats::middle(&words, a, b, end).context("one word can't be split")?;
        self.next_beat += 1;
        let id = self.next_beat;
        let first = &mut self.beats[k];
        first.text = beats::text(&words, a, m);
        let new = Beat {
            id,
            at: m,
            text: beats::text(&words, m, b),
            prompt: first.prompt.clone(),
            cast: first.cast.clone(),
            ..Default::default()
        };
        self.beats.insert(k + 1, new);
        Ok(id)
    }

    /// Each beat's start, and the end of the last.
    pub fn times(&self) -> (Vec<f64>, f64) {
        let (words, total) = beats::words(&self.lines);
        (self.beats.iter().map(|b| words.get(b.at).map_or(total, |w| w.at)).collect(), total)
    }
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// The size a draft is drawn at: about 0.6 MP, a third of what most of these
/// models are made for and still enough to judge a picture by; the first
/// generation (SD 1.x and 2.x, 512² models) smaller, or it draws two of
/// everything. Every size is a multiple of 64, and a pass keeps the shape.
pub fn draft_size(aspect: &str, native: u32) -> (u32, u32) {
    let small = native < 600 * 600;
    match (aspect, small) {
        ("9:16", false) => (576, 1024),
        ("9:16", true) => (384, 640),
        ("1:1", false) => (768, 768),
        ("1:1", true) => (512, 512),
        ("4:3", false) => (896, 640),
        ("4:3", true) => (576, 448),
        (_, false) => (1024, 576),
        (_, true) => (640, 384),
    }
}

pub struct TaleStore {
    root: PathBuf,
}

impl TaleStore {
    pub fn of(cfg: &Config) -> TaleStore {
        TaleStore { root: cfg.user_dir().join("stories") }
    }

    /// The only place an id becomes a path.
    pub fn dir(&self, id: &str) -> Result<PathBuf> {
        if !valid_id(id) {
            bail!("'{id}' is not a story");
        }
        Ok(self.root.join(id))
    }

    pub fn load(&self, id: &str) -> Result<Tale> {
        let path = self.dir(id)?.join("story.json");
        let text = std::fs::read_to_string(&path).map_err(|_| anyhow!("that story is gone"))?;
        let mut t: Tale = serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
        t.id = id.to_string();
        Ok(t)
    }

    /// [`TaleStore::load`] once no write is under way: a run is queued inside
    /// the write that records it, so its first step must wait that write out.
    pub fn load_settled(&self, id: &str) -> Result<Tale> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.load(id)
    }

    fn write(&self, t: &mut Tale) -> Result<()> {
        let dir = self.dir(&t.id)?;
        t.rev += 1;
        let part = dir.join("story.json.part");
        std::fs::write(&part, serde_json::to_vec_pretty(t)?).with_context(|| format!("writing {}", part.display()))?;
        std::fs::rename(&part, dir.join("story.json")).context("writing story.json")
    }

    pub fn create(&self, mut t: Tale) -> Result<Tale> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        t.id = format!("t{}", crate::agent::chat::new_id());
        t.created_ms = now_ms();
        std::fs::create_dir_all(self.dir(&t.id)?.join("pics"))?;
        std::fs::create_dir_all(self.dir(&t.id)?.join("voice"))?;
        self.write(&mut t)?;
        Ok(t)
    }

    pub fn update<T>(&self, id: &str, f: impl FnOnce(&mut Tale) -> Result<T>) -> Result<(Tale, T)> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut t = self.load(id)?;
        let out = f(&mut t)?;
        self.write(&mut t)?;
        Ok((t, out))
    }

    /// Every story, newest first.
    pub fn list(&self) -> Vec<Tale> {
        let Ok(dirs) = std::fs::read_dir(&self.root) else { return Vec::new() };
        let mut out: Vec<Tale> =
            dirs.flatten().filter_map(|d| d.file_name().to_str().map(str::to_string)).filter_map(|id| self.load(&id).ok()).collect();
        out.sort_by(|a, b| b.created_ms.cmp(&a.created_ms));
        out
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let dir = self.dir(id)?;
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("deleting {}", dir.display())),
        }
    }

    /// `pics/{beat}-{n}{tail}`.
    pub fn pic(&self, id: &str, beat: u32, n: u32, tail: &str) -> Result<PathBuf> {
        Ok(self.dir(id)?.join("pics").join(format!("{beat}-{n}{tail}")))
    }

    pub fn voice(&self, id: &str, file: &str) -> Result<PathBuf> {
        Ok(self.dir(id)?.join("voice").join(file))
    }

    /// Nothing is queued at a start, so no story has a job.
    pub fn settle(&self) {
        for t in self.list() {
            if t.run.is_some() {
                let _ = self.update(&t.id, |t| {
                    t.halt("yasdig was closed while this story was being worked on. What was done is kept.");
                    Ok(())
                });
            }
        }
    }
}

/// Run `job` ended early, said on the story. Its finished work stays. By its
/// job, since the story can be on its next run by the time this is said.
pub fn ended(cfg: &Config, id: &str, job: u64, note: &str) {
    let _ = TaleStore::of(cfg).update(id, |t| {
        if t.run.as_ref().is_some_and(|r| r.job == job) {
            t.halt(note);
        }
        Ok(())
    });
}

/// `src` as a JPEG at most `side` on its longest side.
fn write_jpeg(src: &image::DynamicImage, side: u32, quality: u8, dst: &Path) -> Result<()> {
    let small = src.width().max(src.height()) > side;
    let img = if small { src.resize(side, side, image::imageops::FilterType::Lanczos3) } else { src.clone() };
    let mut out = std::io::BufWriter::new(std::fs::File::create(dst).with_context(|| format!("writing {}", dst.display()))?);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode_image(&img.to_rgb8())?;
    std::io::Write::flush(&mut out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tale(text: &str) -> Tale {
        let mut t = Tale { text: text.into(), pace: Pace::Quick, ..Default::default() };
        read(&mut t);
        t.recut();
        t
    }

    fn read(t: &mut Tale) {
        for l in t.fresh_lines() {
            t.read.insert(t.line_file(&l.text), l.text.chars().count() as f64 / 15.0);
        }
        t.lines = t.fresh_lines();
    }

    const TEXT: &str = "Bob bought a boat on Saturday morning, and it leaked a little.\n\nGary came along with two rods and \
        far too much bait for one afternoon.\n\nBy noon the shore was a thin green line behind them both.";

    #[test]
    fn an_edit_keeps_the_beats_it_didnt_touch() {
        let mut t = tale(TEXT);
        let first = t.beats[0].clone();
        for b in &mut t.beats {
            b.prompt = format!("picture of {}", b.text);
        }
        assert!(!t.stale());
        t.text = TEXT.replace("a thin green line", "gone");
        assert!(t.stale());
        let kept = t.fresh_lines().iter().filter(|l| l.seconds > 0.0).count();
        assert!(kept >= 2, "only what changed is read again");
        read(&mut t);
        t.recut();
        assert!(!t.stale());
        assert_eq!((t.beats[0].id, t.beats[0].prompt.is_empty()), (first.id, false));
        assert!(t.beats.last().unwrap().prompt.is_empty(), "new words want a new picture");
    }

    #[test]
    fn another_voice_moves_the_times_and_keeps_the_persons_cuts() {
        let mut t = tale(TEXT);
        t.join(1).unwrap();
        let beats = t.beats.clone();
        t.speaker_rev += 1;
        assert!(t.stale());
        read(&mut t);
        t.recut();
        assert_eq!(t.beats, beats);
    }

    #[test]
    fn a_try_of_another_pace_loses_no_pictures() {
        let mut t = tale(&TEXT.replace("little.", "little. He bailed it out with his hat, sang to himself, and rowed on until the church was out of sight."));
        let pic = Pic { n: 1, kind: PicKind::Draft, width: 1, height: 1, seed: 1, ms: 0, hires: None, from: None };
        for b in &mut t.beats {
            b.pics = vec![pic.clone()];
        }
        let quick = t.beats.clone();
        assert!(quick.len() > 3, "{quick:?}");
        t.pace = Pace::Paragraph;
        assert!(t.stale());
        t.recut();
        assert!(!t.stale());
        assert_eq!(t.beats.len(), 3, "one a paragraph");
        t.pace = Pace::Quick;
        t.recut();
        assert_eq!(t.beats, quick);
    }

    #[test]
    fn a_new_story_goes_by_paragraph_and_an_old_one_stays_as_it_was_cut() {
        assert_eq!(Tale::default().pace, Pace::Paragraph);
        let old: Tale = serde_json::from_str(r#"{"id":"t1","created_ms":1}"#).unwrap();
        assert_eq!((old.pace, old.cut_pace), (Pace::Quick, Pace::Quick));
    }

    #[test]
    fn a_join_and_a_split_keep_every_word() {
        let mut t = tale(TEXT);
        let all = |t: &Tale| t.beats.iter().map(|b| b.text.clone()).collect::<Vec<_>>().join(" ");
        let said = all(&t);
        let n = t.beats.len();
        t.beats[0].prompt = "a boat".into();
        t.join(1).unwrap();
        assert_eq!((t.beats.len(), all(&t)), (n - 1, said.clone()));
        let id = t.split(0).unwrap();
        assert_eq!((t.beats.len(), all(&t)), (n, said));
        assert_eq!((t.beats[1].id, t.beats[1].prompt.as_str()), (id, "a boat"));
        assert!(t.join(0).is_err());
        let (at, total) = t.times();
        assert!(at.windows(2).all(|w| w[0] < w[1]) && *at.last().unwrap() < total);
    }

    #[test]
    fn pictures_are_added_to_a_run_while_it_draws() {
        let d = |beat| Todo { what: What::Draw, beat, member: String::new(), hires: None, begun: false, marked: false };
        let b = |id| Beat { id, ..Default::default() };
        let mut t = Tale { beats: (1..=5).map(b).collect(), ..Default::default() };
        t.run = Some(Run { what: What::Draw, todo: Vec::new(), done: 0, total: 0, soon: 0, job: 1, now: String::new() });
        let ids = |t: &Tale| t.run.as_ref().unwrap().todo.iter().map(|d| d.beat).collect::<Vec<_>>();
        t.enqueue(vec![d(1), d(2), d(3), d(4)], false);
        assert_eq!(t.begin().unwrap().beat, 1);
        t.enqueue(vec![d(5)], true);
        t.enqueue(vec![d(4)], true);
        assert_eq!(ids(&t), [1, 5, 4, 2, 3], "picked ones next, in the order picked, none twice");
        t.enqueue(vec![d(1)], true);
        assert_eq!(ids(&t), [1, 5, 4, 1, 2, 3], "the one being made, once more");
        t.enqueue((1..=5).map(d).collect(), false);
        assert_eq!(ids(&t).len(), 6);
        t.unqueue(What::Draw, 1, "");
        assert_eq!(ids(&t)[0], 1, "the one being made isn't taken away");
        assert!(t.go_on(false));
        let r = t.run.as_ref().unwrap();
        assert_eq!((r.done, r.total as usize), (1, r.todo.len() + 1));
        for _ in 0..3 {
            t.begin();
            assert!(t.go_on(false));
        }
        t.begin();
        assert!(!t.go_on(false) && t.run.is_none(), "over in the same write as its last picture");
    }

    #[test]
    fn a_run_with_steps_of_its_own_goes_on_after_what_was_added() {
        let d = Todo { what: What::Hires, beat: 1, member: String::new(), hires: None, begun: false, marked: false };
        let mut t = Tale { beats: vec![Beat { id: 1, marked: true, ..Default::default() }], ..Default::default() };
        t.run = Some(Run { what: What::Beats, todo: Vec::new(), done: 0, total: 0, soon: 0, job: 1, now: String::new() });
        t.enqueue(vec![d.clone()], true);
        t.begin();
        assert!(t.go_on(false), "its own steps are left");
        assert!(!t.beats[0].marked, "made, so the mark is spent");
        t.beats[0].marked = true;
        t.enqueue(vec![d], true);
        assert!(t.go_on(true), "one was added during its last step");
        assert!(!t.beats[0].marked);
        t.halt("Stopped.");
        assert!(t.beats[0].marked && t.run.is_none(), "never made, so marked again");
    }

    #[test]
    fn a_pass_starts_from_the_shown_pictures_draft() {
        let p = |n, kind, from| Pic { n, kind, width: 1, height: 1, seed: 1, ms: 0, hires: None, from };
        let mut b = Beat { pics: vec![p(1, PicKind::Draft, None), p(2, PicKind::Draft, None), p(3, PicKind::Hires, Some(1))], shown: 3, ..Default::default() };
        assert_eq!(b.draft().unwrap().n, 1);
        b.shown = 2;
        assert_eq!(b.draft().unwrap().n, 2);
    }

    #[test]
    fn draft_sizes_are_what_every_model_can_draw() {
        for a in ["16:9", "9:16", "1:1", "4:3"] {
            for native in [512 * 512, 1024 * 1024] {
                let (w, h) = draft_size(a, native);
                assert!(w % 64 == 0 && h % 64 == 0, "{a}");
            }
        }
    }
}

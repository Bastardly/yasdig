//! A chat on disk: `work/chats/{id}/` (Current) or `user/favorite_chats/{id}/`
//! (Favorites), holding `chat.json`, the pictures it shows and a thumbnail.
//!
//! The same shape as `videos::VideoStore`: an id names one chat wherever it
//! lives ([`ChatStore::dir`] looks in both), a favourite is a **move**, and
//! *Delete all* and Close server's clear reach the Current shelf only.
//!
//! **A chat owns copies of every picture it shows** (`img/`, at most
//! [`PREVIEW_SIDE`]), and uploads (`att/`): deleting a work item never breaks
//! a chat, and a turn stages from these into scratch (invariant 8), never from
//! a durable folder.
//!
//! Two threads write a chat — the worker (a turn's reply) and connection
//! threads (the person's edits) — so every write is [`ChatStore::update`]:
//! read, change, write a `.part`, rename, under one process-wide lock.

use crate::workitems::{valid_id, Shelf};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The longest side of a chat's own copy of a picture.
pub const PREVIEW_SIDE: u32 = 512;

static WRITES: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Chat {
    #[serde(default = "one")]
    pub v: u32,
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created_ms: u64,
    #[serde(default)]
    pub updated_ms: u64,
    /// Moves on every write, so the page knows to re-read and a stale
    /// settings edit is refused (409).
    #[serde(default)]
    pub rev: u64,
    /// The agent model's name (`agents::AgentModel::name`).
    #[serde(default)]
    pub agent: Option<String>,
    /// The chat's copy of the Image tab: a `/generate` body.
    #[serde(default = "empty_object")]
    pub settings: Value,
    /// Moves with every change to `settings`; a batch records the one it ran.
    #[serde(default)]
    pub settings_rev: u64,
    #[serde(default)]
    pub messages: Vec<Msg>,
    #[serde(default)]
    pub changes: Vec<Change>,
    #[serde(default)]
    pub actions: Vec<ActionRec>,
    #[serde(default)]
    pub session: Session,
    /// The Video tab's model when the person last wrote: what a film is
    /// shot on. `None` in a chat begun before films, or with no video model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<String>,
    /// The Video tab's Generation panel as the person last wrote (a
    /// `/video` body, its shots ignored): what a film's shots are planned
    /// with (`filmvideo::push`). The film's Video lock wins once it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_settings: Option<serde_json::Value>,
    /// The movie this chat is making, once the agent has written a storyboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub film: Option<Film>,
    /// The tab whose Assistant panel holds it. A chat from before the panels
    /// is the Image tab's, unless it has a film (`ChatStore::load`).
    #[serde(default)]
    pub context: Pane,
    /// The cast member this chat is making (the agent's `cast` action): the
    /// entry it draws into and the words it is drawn from. The person's
    /// edits in the bound editor are written here too (`/chats/cast`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast: Option<ChatCast>,
    /// Moves when the agent writes `cast`, so the page opens the editor.
    #[serde(default)]
    pub cast_rev: u64,
    /// Where it was read from; never stored.
    #[serde(skip)]
    pub favorite: bool,
}

fn one() -> u32 {
    1
}

/// Two settings bodies alike, a number alike whatever its JSON spelling (the
/// page's `7` is the agent's `7.0`).
fn same_settings(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same_settings(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same_settings(v, w)),
        _ => a == b,
    }
}

/// Which tab a chat works on. An Image chat's settings *are* the Image tab's
/// controls (the page writes them in, `ChatStore::take_settings`, and follows
/// the agent's writes), and its pictures land on the stage; a Video chat makes
/// films, its board pictures in the agent's own slot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pane {
    #[default]
    Image,
    Video,
}
fn empty_object() -> Value {
    Value::Object(Map::new())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// An answer, maybe a settings change and a batch.
    #[default]
    Chat,
    /// The start of a session: checks for the goal, maybe a prompt rewrite.
    Plan,
    /// A look at a batch: checks answered per picture, keepers, what next.
    Critique,
    /// A picture described as a prompt. Never started now (describing is a
    /// chat action); kept so older chats read.
    Describe,
    /// The end of a comparison: which value answered the question, from the
    /// server's count of the checks.
    Verdict,
    /// A storyboard written, or rewritten whole: the film's cast and shots.
    Story,
    /// A look at a shot just filmed. Never started now (the Video tab
    /// films a board); kept so older chats read.
    Take,
}

/// A movie the chat makes (`session::apply_story`): who and what is in it,
/// and its shots. **Every picture it uses is also an output** (`stem`,
/// `key_stem`), because a video shot's references and first frames are
/// output stems — so the clip, reopened in the Video tab, has them too.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Film {
    #[serde(default)]
    pub title: String,
    /// The look of a board from before scenes (the old Shots panel's *Every
    /// shot*): its one scene's description when `scenes` is empty.
    #[serde(default)]
    pub every: String,
    /// Its scenes, in order; a part's `scene` indexes them. Empty on a
    /// board from before scenes, which is one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenes: Vec<FilmScene>,
    #[serde(default)]
    pub cast: Vec<Member>,
    #[serde(default)]
    pub shots: Vec<FilmShot>,
    /// The video model it is shot on, as the board was written.
    #[serde(default)]
    pub video_model: String,
    /// Whether that model's cuts follow the cast's pictures (H3's
    /// references) rather than start from a keyframe drawn first (Wan).
    #[serde(default)]
    pub references: bool,
    /// The image model the board's pictures are drawn with; empty is the
    /// chat's.
    #[serde(default)]
    pub image_model: String,
    /// That model follows reference pictures, so characters get a
    /// turnaround sheet and a front picture drawn from it.
    #[serde(default)]
    pub sheets: bool,
    #[serde(default)]
    pub phase: Phase,
    /// The press being drawn may draw keyframes too: *Draw the first
    /// frames*. *Draw the cast* stops at the cast, so a member can be redrawn
    /// without drawing every frame they are in each time.
    #[serde(default)]
    pub frames: bool,
    /// The chat's own Video (`filmvideo`): the board is its storyboard,
    /// written there after every change and read back before every turn.
    /// An older chat's `clip` is the same id, which the conversion kept.
    #[serde(default, alias = "clip", skip_serializing_if = "Option::is_none")]
    pub video: Option<String>,
    /// Shots of that Video a story turn left out that were never generated:
    /// removed by the next write. A generated one is never removed by a turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drop: Vec<String>,
}

/// A scene of a film: its header and description, and the Video scene it
/// was written to (empty until then).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FilmScene {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub every: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Its pictures are being drawn.
    #[default]
    Board,
    /// Every picture is there: it may be sent to the Video tab. An older
    /// board the agent was filming, or had filmed, reads as one.
    #[serde(alias = "shooting", alias = "done")]
    Ready,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberKind {
    #[default]
    Character,
    Place,
    Thing,
}

/// The cast member a chat is making. `id` is empty until the first draw
/// makes the entry (a draft), or names a saved entry being changed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ChatCast {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: MemberKind,
    pub look: String,
}

/// Someone or something that must look the same in every shot.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Member {
    pub name: String,
    #[serde(default)]
    pub kind: MemberKind,
    /// How it looks, in words: what a shot without its picture is told.
    #[serde(default)]
    pub look: String,
    /// What its picture is drawn from: a sheet on a plain background.
    #[serde(default)]
    pub prompt: String,
    /// How a character who speaks sounds, in words ("a woman in her sixties,
    /// low and dry"): Enhance is told it beside the look, so every part
    /// voices them alike. Never drawn — a picture prompt takes the look only.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub speaks: String,
    /// Its picture: drawn (`item`), or the person's (`output`, `attach`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<ImageRef>,
    /// The picture as an output, once saved there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stem: Option<String>,
    /// A character's turnaround sheet — front, three-quarter, side and back
    /// in one picture — when the board's image model follows references:
    /// what its front picture is drawn from, and what keyframes follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<ImageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_stem: Option<String>,
    /// A character's voice on H3: a sound output's stem (`.wav`), sent with
    /// a shot it speaks in that follows references, as H3's voice-timbre
    /// reference for them. The person's pick; the agent never sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// The saved cast entry it is (`crate::cast`): added from it, or named
    /// as one by a story turn. Its look is the entry's, and its picture,
    /// sheet and voice are copied in from it ([`super::cast_member`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast_id: Option<String>,
}

impl Member {
    /// Its picture is the person's, not drawn by the agent.
    pub fn theirs(&self) -> bool {
        self.picture.as_ref().is_some_and(|p| p.kind != "item")
    }

    /// What Enhance is told of them: the look, then how they speak — the
    /// channel `agent-check`'s pair case showed reaching every part word
    /// for word (3 of 3 seeds, 2026-11-14).
    pub fn look_and_voice(&self) -> String {
        look_with_voice(&self.name, &self.look, &self.speaks)
    }
}

/// A look, then "Name speaks: …" when there are words for the voice: what
/// Enhance is told of a film member or a saved cast entry.
pub fn look_with_voice(name: &str, look: &str, speaks: &str) -> String {
    match speaks.trim() {
        "" => look.to_string(),
        v => {
            let voice = format!("{} speaks: {}.", name.trim(), v.trim_end_matches('.'));
            match look.trim().trim_end_matches('.') {
                "" => voice,
                look => format!("{look}. {voice}"),
            }
        }
    }
}

/// A line spoken in a shot: by a member (by name) or the narrator.
pub use crate::videos::Line;

// `Default` by hand: a shot's seed is −1 (a new one each time), never 0.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FilmShot {
    pub text: String,
    /// The scene it is in (`Film.scenes`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub scene: usize,
    /// The Video shot it is a part of, once written there
    /// (`filmvideo::push`); every part of a shot holds the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shot: Option<String>,
    /// That shot is generated: read back with the Video, for the story turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drawn: bool,
    /// The members in it, by name.
    #[serde(default)]
    pub cast: Vec<String>,
    /// The first part of a shot (a cut from the one before), rather than
    /// going on from the part before. Never the film's first.
    #[serde(default)]
    pub cut: bool,
    /// The picture it starts from, on a model whose cuts need one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyframe: Option<ImageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_stem: Option<String>,
    /// The cast pictures the keyframe was drawn with ([`Film::cast_marks`]):
    /// one changed since makes it stale. `None` on a board from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_cast: Option<Vec<String>>,
    /// The shot starts from its words, no first frame drawn: the person
    /// removed it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_key: bool,
    /// On H3, which films sound: what is said, what is heard, and the
    /// score (`h3prompt`). Empty sound is silence, empty music none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<Line>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sound: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub music: String,
    /// The Shots row's seed and length: −1 is a new seed each time, `None`
    /// the model's length. A reworded shot goes back to −1.
    #[serde(default = "new_seed")]
    pub seed: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<u32>,
    /// Pictures and sounds the person picked for the shot by hand (output
    /// stems), sent after the cast's own (`session::shot_spec`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<String>,
    /// The story turn's own words for the shot, when `text` is them written
    /// out in full (`agent::enhance`): what the next story turn is shown and
    /// matched on, and what a keyframe is drawn from. Empty: `text` is the
    /// words as written, by the agent or the person.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub brief: String,
    /// Waiting to be written out in full (`Next::Enhance`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enhance: bool,
    /// The person wrote it, or changed it on the storyboard since the agent
    /// did (`filmvideo::read_back`): a story turn is told so, and leaving it
    /// out never removes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub theirs: bool,
    /// Its words name its shot's cast, whose looks lead its prompt
    /// (`ShotWords::looks`, LTX 2.5): set when it is enhanced so. A part
    /// written before has the looks in its prose and none added.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub looks: bool,
}

impl FilmShot {
    /// The short words: the story's, or the text when nothing enhanced it.
    pub fn words(&self) -> &str {
        if self.brief.is_empty() { &self.text } else { &self.brief }
    }
}

fn new_seed() -> i64 {
    -1
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl Default for FilmShot {
    fn default() -> Self {
        FilmShot {
            text: String::new(),
            scene: 0,
            shot: None,
            drawn: false,
            cast: Vec::new(),
            cut: false,
            keyframe: None,
            key_stem: None,
            key_cast: None,
            no_key: false,
            lines: Vec::new(),
            sound: String::new(),
            music: String::new(),
            seed: -1,
            frames: None,
            references: Vec::new(),
            audio: Vec::new(),
            brief: String::new(),
            enhance: false,
            theirs: false,
            looks: false,
        }
    }
}

impl Film {
    /// Who is in part `k`'s shot: its first part's cast (a continue has none
    /// of its own).
    pub fn shot_cast(&self, k: usize) -> &[String] {
        let start = self.groups().into_iter().find(|g| g.contains(&k)).map_or(k, |g| g.start);
        self.shots.get(start).map_or(&[], |s| s.cast.as_slice())
    }

    /// Part `k`'s shot's cast with a look, as `ShotWords::looks` sends them.
    pub fn shot_looks(&self, k: usize) -> Vec<crate::videos::Subject> {
        self.shot_cast(k)
            .iter()
            .filter_map(|n| self.member(n))
            .filter(|m| !m.look.trim().is_empty())
            .map(|m| crate::videos::Subject { name: m.name.clone(), look: m.look.trim().to_string() })
            .collect()
    }

    /// Its parts grouped into shots, in order: a shot starts at the first
    /// part and at every cut.
    pub fn groups(&self) -> Vec<std::ops::Range<usize>> {
        let mut out: Vec<std::ops::Range<usize>> = Vec::new();
        for (k, s) in self.shots.iter().enumerate() {
            match out.last_mut() {
                Some(g) if !s.cut => g.end = k + 1,
                _ => out.push(k..k + 1),
            }
        }
        out
    }

    /// Scene `si`'s description: its own, or a board from before scenes'
    /// look.
    pub fn scene_every(&self, si: usize) -> &str {
        self.scenes.get(si).map_or(self.every.as_str(), |s| s.every.as_str())
    }

    /// Whether shot `k` starts from a keyframe drawn first: shot 1 and every
    /// cut, on a model without references.
    pub fn needs_keyframe(&self, k: usize) -> bool {
        // A shot with no words yet has nothing to draw from.
        !self.references && self.shots.get(k).is_some_and(|s| !s.no_key && (k == 0 || s.cut) && !s.text.trim().is_empty())
    }

    /// The pictures shot `k`'s keyframe is drawn with, one mark per member
    /// in it: their front picture and turnaround.
    pub fn cast_marks(&self, k: usize) -> Vec<String> {
        self.shots.get(k).map_or(Vec::new(), |s| {
            s.cast
                .iter()
                .map(|n| self.member(n).map_or(String::new(), |m| {
                    format!("{}|{}", m.stem.as_deref().unwrap_or(""), m.sheet_stem.as_deref().unwrap_or(""))
                }))
                .collect()
        })
    }

    /// Shot `k` has no keyframe it can start from: none drawn, or one drawn
    /// with a cast picture that has changed since.
    pub fn keyframe_missing(&self, k: usize) -> bool {
        self.needs_keyframe(k)
            && self.shots.get(k).is_some_and(|s| {
                s.key_stem.is_none() || s.key_cast.as_ref().is_some_and(|c| *c != self.cast_marks(k))
            })
    }

    /// Whether member `m` gets a turnaround sheet: a character, on a model
    /// that can draw its front picture from it.
    pub fn wants_sheet(&self, m: &Member) -> bool {
        self.sheets && m.kind == MemberKind::Character
    }

    /// The member named `name`, matched as a person would.
    pub fn member(&self, name: &str) -> Option<&Member> {
        self.cast.iter().find(|m| m.name.eq_ignore_ascii_case(name.trim()))
    }
}

/// A comparison: one round per value of one knob, the same seeds throughout,
/// so the difference between rounds is the value (`session::start_sweep`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Sweep {
    /// The knob's key (`knobs::KNOBS`).
    pub knob: String,
    /// Checked and brought inside its bounds when the comparison began.
    pub values: Vec<Value>,
    /// What the knob held before, put back when the verdict picks nothing.
    pub before: Value,
}

/// A session proposed and not yet started: what `session::begin` is handed
/// on *Start*.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Proposal {
    /// The agent message that proposed it, which the card is drawn under.
    pub n: u32,
    pub goal: String,
    /// A comparison's knob and values; `per_round` and `rounds` are its.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sweep: Option<Sweep>,
    #[serde(default)]
    pub per_round: u32,
    #[serde(default)]
    pub rounds: u32,
    /// An improvement's first prompt, as the agent wrote it with the
    /// proposal: shown on the card, set when the person starts the session
    /// or draws one picture of it (`session::draw_proposal`). Nothing is
    /// changed while the proposal waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// A wholesale rework the agent offers rather than draws (a "rethink"):
/// the person presses *Just do it* (`/agent/rethink`), or answers, which
/// sets it aside as a new message sets a proposal aside. Asked for
/// 2026-11-16: a dramatic redo comes as key suggestions first.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Rethink {
    /// The agent message that offered it, which the card is drawn under.
    pub n: u32,
    /// The prompt *Just do it* draws.
    pub prompt: String,
}

/// A film asked for while the Video tab's model can't make one: the
/// person picks the model from the card's buttons (`/agent/film-model`),
/// and the story turn runs on it. The agent only recommends.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VideoPick {
    /// The agent message that asked, which the card is drawn under.
    pub n: u32,
    /// The installed models that can make a film, in their usual order.
    pub choices: Vec<PickChoice>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PickChoice {
    pub name: String,
    pub label: String,
    /// What it is for (`VideoFeatures::about`).
    pub about: String,
    /// The agent's recommendation: tagged in place, never moved first.
    #[serde(default)]
    pub recommended: bool,
}

/// A picture a message shows.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageRef {
    /// `item` (a work item, `id` its work id), `output` (a saved output's
    /// stem) or `attach` (an upload, `id` its file name under `att/`).
    pub kind: String,
    pub id: String,
    /// The chat's own copy under `img/` (or `att/` for an upload).
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
}

/// One picture's answers to the session's checks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CheckRow {
    /// 1-based, as the agent was shown them.
    pub image: u32,
    pub results: Vec<bool>,
}

// An agent message is the big one by far, and the common one: boxing it would
// buy nothing for a list of a few dozen and cost every match a deref.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Msg {
    User {
        n: u32,
        #[serde(default)]
        ms: u64,
        text: String,
        #[serde(default)]
        images: Vec<ImageRef>,
    },
    Agent {
        n: u32,
        #[serde(default)]
        ms: u64,
        mode: Mode,
        #[serde(default)]
        reply: String,
        /// The model's scratchpad: what earlier turns are shortened to.
        #[serde(default)]
        notes: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<CheckRow>,
        /// The pictures it picked, 1-based in the batch it saw.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keepers: Vec<u32>,
        /// The pictures every check said yes to, by the server's count.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        passed: Vec<u32>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        changes: Vec<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<u64>,
        /// The reply's own `action` word ("draw", "compare", "done"…), where
        /// its mode has one: what a later turn is shown this one did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        did: Option<String>,
        /// A Describe turn's prompt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        negative: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skills: Vec<String>,
        #[serde(default)]
        stats: crate::llm::Stats,
    },
    Batch {
        n: u32,
        #[serde(default)]
        ms: u64,
        round: u32,
        settings_rev: u64,
        /// What the round ran with, in a line — what a later turn is told
        /// instead of being shown the pictures again.
        #[serde(default)]
        summary: String,
        /// How many pictures the round holds when whole; 0 in chats written
        /// before a round could be sized, which meant the default four
        /// (`session::SESSION_BATCH`).
        #[serde(default)]
        size: u32,
        images: Vec<ImageRef>,
    },
    /// A film, done: the clip in the Video tab.
    Clip {
        n: u32,
        #[serde(default)]
        ms: u64,
        id: String,
        #[serde(default)]
        title: String,
    },
    /// A try drawn for the cast member the chat is making: the cast
    /// editor's try `try_n` of entry `id`, its picture kept in the chat.
    Cast {
        n: u32,
        #[serde(default)]
        ms: u64,
        id: String,
        name: String,
        #[serde(default)]
        try_n: u32,
        image: ImageRef,
    },
    /// A line from yasdig itself: stopped, a failure, a clamp.
    Note {
        n: u32,
        #[serde(default)]
        ms: u64,
        text: String,
    },
}

impl Msg {
    pub fn n(&self) -> u32 {
        match self {
            Msg::User { n, .. }
            | Msg::Agent { n, .. }
            | Msg::Batch { n, .. }
            | Msg::Clip { n, .. }
            | Msg::Cast { n, .. }
            | Msg::Note { n, .. } => *n,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeState {
    #[default]
    Applied,
    /// Set aside; also what an ask-first proposal of an older chat reads as.
    #[serde(alias = "pending")]
    Rejected,
    Undone,
}

/// A settings change: the agent's, or the person's undo.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Change {
    pub id: u64,
    /// `agent` or `user`.
    pub by: String,
    pub state: ChangeState,
    /// Knob key → value (`knobs::value_of`'s spelling).
    pub set: Map<String, Value>,
    #[serde(default)]
    pub before: Map<String, Value>,
    #[serde(default)]
    pub reason: String,
    /// The message it came with.
    #[serde(default)]
    pub msg: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionState {
    #[default]
    Queued,
    Done,
    #[serde(alias = "pending")]
    Rejected,
    Failed,
}

/// A pass the agent asked for on one of its pictures.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActionRec {
    pub id: u64,
    /// `hires`, `refine` or `edit`.
    pub kind: String,
    /// The work item it runs on.
    pub item: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    pub state: ActionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ImageRef>,
    #[serde(default)]
    pub msg: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Also what an older chat paused on an ask-first proposal reads as.
    #[default]
    #[serde(alias = "awaiting")]
    Idle,
    Queued,
    Running,
    Done,
    Stopped,
    Failed,
    /// It was queued or running when the server stopped.
    Interrupted,
}

/// What the agent does next, when its leg resumes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Next {
    /// Answer the newest message.
    #[default]
    Turn,
    /// Draw the next round.
    Batch,
    /// Look at the round just drawn.
    Critique,
    /// Run the queued pass.
    Escalate,
    /// Draw the film's next missing picture: a cast member's, then a keyframe.
    Film,
    /// Draw a try of the cast member the chat is making.
    Cast,
    /// Write the storyboard's new shots out in full, one at a time.
    Enhance,
    /// An older chat filming its board, or looking at a shot, stops there.
    #[serde(alias = "shoot", alias = "take")]
    Nothing,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub state: State,
    /// The mode the next turn runs in.
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub next: Next,
    /// A session's goal, in the person's words; empty for plain chat.
    #[serde(default)]
    pub goal: String,
    /// Yes/no questions the pictures are judged by, from the plan turn.
    #[serde(default)]
    pub checks: Vec<String>,
    /// Rounds drawn in this chat so far — chat rounds and session rounds
    /// alike, so a round's number is never reused.
    #[serde(default)]
    pub round: u32,
    /// The rounds drawn before this session began; `round - first_round` is
    /// how many of its `rounds` the session has used.
    #[serde(default)]
    pub first_round: u32,
    /// The seed picture 1 of the latest round started from; picture k is
    /// `base_seed + k`.
    #[serde(default)]
    pub base_seed: i64,
    /// The next round's size; 0 is the session's `per_round`.
    #[serde(default)]
    pub count: u32,
    /// Rounds this session may draw (the plan's, from the goal); 0 is
    /// `session::SESSION_ROUNDS`.
    #[serde(default)]
    pub rounds: u32,
    /// Pictures per round of this session; 0 is `session::SESSION_BATCH`.
    #[serde(default)]
    pub per_round: u32,
    /// The next round draws new seeds rather than the last round's.
    #[serde(default)]
    pub fresh: bool,
    /// The person sized the session on its card (`rounds`, `per_round`), so
    /// the plan turn's own sizes are not taken.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sized: bool,
    /// The session began by changing the prompt (its proposal's), so the
    /// round drawn before it answers another prompt and is not judged
    /// first (`session::judgeable`). Until the plan turn lands.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub redraw_first: bool,
    /// A comparison, when this session is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sweep: Option<Sweep>,
    /// *Just show me* on a comparison: each value drawn once on the same
    /// seed, nothing judged, the setting put back after (`show_proposal`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shown: bool,
    /// The pictures the person attached when the session began: what the
    /// plan and every critique judge against.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reference: Vec<ImageRef>,
    /// A session the agent wants to run, waiting for the person's *Start* or
    /// *No thanks* (`session::propose`, `/agent/session`): a session draws
    /// round after round on its own, so it never starts unasked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Proposal>,
    /// A film waiting for the person to pick its video model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<VideoPick>,
    /// A rework waiting for *Just do it*.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rethink: Option<Rethink>,
    /// What the person said while the session ran, not yet taken up by a
    /// turn (`routes::send`'s steer): the next plan or critique turn makes
    /// checks of it and acts on it. Asked for 2026-11-23: a knight with two
    /// shields, looking the wrong way, could only be pointed out after.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steers: Vec<String>,
    /// The job carrying the session now, while queued or running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Session {
    /// Whether a job is carrying the chat.
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Queued | State::Running)
    }

    /// A message now joins the running session rather than waiting: an
    /// improve session's, not a comparison's (its checks must be the same
    /// for every value, or its table compares nothing).
    pub fn steerable(&self) -> bool {
        self.busy() && matches!(self.mode, Mode::Plan | Mode::Critique) && self.sweep.is_none()
    }
}

impl Chat {
    /// The Image tab's controls as the page reads them (a `/generate` body),
    /// written over an Image chat's settings — the person's edit wins, and the
    /// agent works from it from its next round or turn. Same settings are no
    /// write (the page sends back what it just applied); `true` when it wrote.
    pub fn take_settings(&mut self, v: Value) -> bool {
        if !v.is_object() || same_settings(&self.settings, &v) {
            return false;
        }
        self.settings = v;
        self.settings_rev += 1;
        true
    }

    pub fn new(id: String, settings: Value, agent: Option<String>) -> Chat {
        let ms = now_ms();
        Chat {
            v: 1,
            id,
            title: String::new(),
            created_ms: ms,
            updated_ms: ms,
            rev: 0,
            agent,
            settings,
            settings_rev: 0,
            messages: Vec::new(),
            changes: Vec::new(),
            actions: Vec::new(),
            session: Session::default(),
            video: None,
            video_settings: None,
            film: None,
            context: Pane::Image,
            cast: None,
            cast_rev: 0,
            favorite: false,
        }
    }

    pub fn next_n(&self) -> u32 {
        self.messages.iter().map(Msg::n).max().map_or(0, |n| n + 1)
    }

    pub fn next_change_id(&self) -> u64 {
        self.changes.iter().map(|c| c.id).max().map_or(1, |n| n + 1)
    }

    pub fn next_action_id(&self) -> u64 {
        self.actions.iter().map(|a| a.id).max().map_or(1, |n| n + 1)
    }

    pub fn note(&mut self, text: impl Into<String>) {
        let n = self.next_n();
        self.messages.push(Msg::Note { n, ms: now_ms(), text: text.into() });
    }

    /// A title from the first thing the person said, if there is none yet.
    pub fn name_from(&mut self, text: &str) {
        if self.title.is_empty() {
            let t: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            self.title = t.chars().take(60).collect();
        }
    }

    /// What the Chats dialog's search matches: the title, what the person
    /// typed, and the agent's replies and prompts — the words someone would
    /// remember a chat by. Capped, so a long film chat doesn't make the
    /// listing heavy; the first words are the ones a chat is remembered by.
    pub fn search_text(&self) -> String {
        const CAP: usize = 8_000;
        let mut out = self.title.clone();
        for m in &self.messages {
            let parts: [&str; 2] = match m {
                Msg::User { text, .. } => [text, ""],
                Msg::Agent { reply, prompt, .. } => [reply, prompt.as_deref().unwrap_or("")],
                _ => continue,
            };
            for p in parts.into_iter().filter(|p| !p.is_empty()) {
                out.push(' ');
                out.push_str(p);
            }
            if out.len() >= CAP {
                break;
            }
        }
        // On a char boundary: a cut through a multi-byte letter would panic.
        if out.len() > CAP {
            let mut end = CAP;
            while !out.is_char_boundary(end) {
                end -= 1;
            }
            out.truncate(end);
        }
        out
    }

    /// The newest picture the chat shows, for its tile.
    pub fn newest_image(&self) -> Option<&ImageRef> {
        self.messages.iter().rev().find_map(|m| match m {
            Msg::Batch { images, .. } | Msg::User { images, .. } => images.last(),
            _ => None,
        })
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A chat's id: `{ms}-{counter}`, so two in the same millisecond differ.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    format!("{}-{}", now_ms(), N.fetch_add(1, Ordering::Relaxed))
}

/// A name of a file a chat holds: `[a-z0-9-]+.png`, nothing else — the
/// whitelist the routes that serve them use.
pub fn valid_file(name: &str) -> bool {
    name.strip_suffix(".png").is_some_and(|stem| {
        !stem.is_empty() && stem.len() <= 64 && stem.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

pub struct ChatStore {
    root: PathBuf,
    favorites: PathBuf,
}

impl ChatStore {
    pub fn new(work_dir: &Path, user_dir: &Path) -> ChatStore {
        let s = ChatStore { root: work_dir.join("chats"), favorites: user_dir.join("favorite_chats") };
        std::fs::create_dir_all(&s.root).ok();
        std::fs::create_dir_all(&s.favorites).ok();
        s
    }

    fn shelf_dir(&self, shelf: Shelf) -> &Path {
        match shelf {
            Shelf::Work => &self.root,
            Shelf::Favorites => &self.favorites,
        }
    }

    /// Where chat `id` is: starred, or in `work/chats/` (also where a new one goes).
    pub fn dir(&self, id: &str) -> PathBuf {
        let fav = self.favorites.join(id);
        if fav.is_dir() {
            fav
        } else {
            self.root.join(id)
        }
    }

    /// A picture the chat holds: `img/` for its own copies, `att/` for uploads.
    pub fn file(&self, id: &str, folder: &str, name: &str) -> Option<PathBuf> {
        (valid_id(id) && valid_file(name) && matches!(folder, "img" | "att"))
            .then(|| self.dir(id).join(folder).join(name))
    }

    pub fn thumb_path(&self, id: &str) -> PathBuf {
        self.dir(id).join("thumb.png")
    }

    pub fn load(&self, id: &str) -> Result<Chat> {
        if !valid_id(id) {
            bail!("'{id}' is not a chat id");
        }
        let path = self.dir(id).join("chat.json");
        let bytes = std::fs::read(&path).with_context(|| format!("that chat is gone ({})", path.display()))?;
        let mut chat: Chat = serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
        chat.favorite = path.starts_with(&self.favorites);
        // Written before the panels: a film was the Agent tab's, which the
        // Video tab's panel takes over.
        if chat.film.is_some() {
            chat.context = Pane::Video;
        }
        Ok(chat)
    }

    /// Write a new chat. Refuses an id already taken.
    pub fn create(&self, chat: &Chat) -> Result<()> {
        if !valid_id(&chat.id) {
            bail!("'{}' is not a chat id", chat.id);
        }
        let _w = WRITES.lock().unwrap_or_else(|p| p.into_inner());
        let dir = self.dir(&chat.id);
        if dir.exists() {
            bail!("a chat called {} already exists", chat.id);
        }
        std::fs::create_dir_all(dir.join("img"))?;
        std::fs::create_dir_all(dir.join("att"))?;
        self.write(chat)
    }

    /// Change a chat: read it, hand it to `f`, write it back with `rev`
    /// moved. What `f` returns is passed on.
    pub fn update<T>(&self, id: &str, f: impl FnOnce(&mut Chat) -> Result<T>) -> Result<T> {
        let _w = WRITES.lock().unwrap_or_else(|p| p.into_inner());
        let mut chat = self.load(id)?;
        let out = f(&mut chat)?;
        chat.rev += 1;
        chat.updated_ms = now_ms();
        self.write(&chat)?;
        Ok(out)
    }

    fn write(&self, chat: &Chat) -> Result<()> {
        let dir = self.dir(&chat.id);
        let path = dir.join("chat.json");
        let tmp = dir.join("chat.json.part");
        std::fs::write(&tmp, serde_json::to_vec_pretty(chat)?).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
    }

    /// The chats on one shelf, newest change first. One that can't be read is
    /// skipped, not fatal to the grid.
    pub fn list(&self, shelf: Shelf) -> Vec<Chat> {
        let Ok(entries) = std::fs::read_dir(self.shelf_dir(shelf)) else {
            return Vec::new();
        };
        let mut out: Vec<Chat> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .filter_map(|e| self.load(e.file_name().to_str()?).ok())
            .collect();
        out.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
        out
    }

    /// Current is both shelves (a starred chat flagged `favorite`); Favorites
    /// its own alone — `VideoStore::listing`'s rule.
    pub fn listing(&self, shelf: Shelf) -> Vec<Chat> {
        if shelf == Shelf::Favorites {
            return self.list(Shelf::Favorites);
        }
        let mut out = self.list(Shelf::Favorites);
        let starred: std::collections::HashSet<String> = out.iter().map(|c| c.id.clone()).collect();
        out.extend(self.list(Shelf::Work).into_iter().filter(|c| !starred.contains(&c.id)));
        out.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
        out
    }

    /// Remove a chat from one shelf. Missing is not an error.
    pub fn delete(&self, shelf: Shelf, id: &str) -> Result<()> {
        if !valid_id(id) {
            bail!("'{id}' is not a chat id");
        }
        let _w = WRITES.lock().unwrap_or_else(|p| p.into_inner());
        let dir = self.shelf_dir(shelf).join(id);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("deleting {}", dir.display())),
        }
    }

    pub fn favorite(&self, id: &str) -> Result<()> {
        self.shelve(id, Shelf::Work, Shelf::Favorites)
    }

    pub fn unfavorite(&self, id: &str) -> Result<()> {
        self.shelve(id, Shelf::Favorites, Shelf::Work)
    }

    fn shelve(&self, id: &str, from: Shelf, to: Shelf) -> Result<()> {
        if !valid_id(id) {
            bail!("'{id}' is not a chat id");
        }
        let _w = WRITES.lock().unwrap_or_else(|p| p.into_inner());
        let (src, dest) = (self.shelf_dir(from).join(id), self.shelf_dir(to).join(id));
        if !src.is_dir() {
            if dest.is_dir() {
                return Ok(());
            }
            bail!("that chat is gone ({})", src.display());
        }
        if dest.exists() {
            bail!("{} is already there", dest.display());
        }
        if std::fs::rename(&src, &dest).is_ok() {
            return Ok(());
        }
        crate::videos::copy_tree(&src, &dest)
            .with_context(|| format!("copying {} to {}", src.display(), dest.display()))?;
        std::fs::remove_dir_all(&src).with_context(|| format!("removing {}", src.display()))
    }

    /// Settle chats a stopped server left mid-turn: a session `queued` or
    /// `running` with no job behind it is `interrupted`. Called on start,
    /// when no job can be carrying one.
    pub fn settle_all(&self) {
        for shelf in [Shelf::Work, Shelf::Favorites] {
            for c in self.list(shelf) {
                if c.session.busy() {
                    let _ = self.update(&c.id, |c| {
                        c.session.state = State::Interrupted;
                        c.session.job = None;
                        c.note("The server stopped while the agent was working. Send again to go on.");
                        Ok(())
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (ChatStore, PathBuf) {
        let d = std::env::temp_dir().join(format!("yasdig-chats-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        (ChatStore::new(&d.join("work"), &d.join("user")), d)
    }

    fn chat(id: &str) -> Chat {
        Chat::new(id.into(), serde_json::json!({"prompt": "a cat", "template": "sdxl"}), None)
    }

    // The Chats dialog searches the title and what was said, and a chat of
    // any length comes back capped — on a letter, never through one.
    #[test]
    fn search_text_holds_the_words_and_stops_on_a_letter() {
        let mut c = chat("a");
        c.title = "Red hat".into();
        c.messages.push(Msg::User { n: 1, ms: 0, text: "give him a hat".into(), images: Vec::new() });
        let t = c.search_text();
        assert!(t.starts_with("Red hat") && t.contains("give him a hat"), "{t}");
        c.messages.push(Msg::User { n: 2, ms: 0, text: "æ".repeat(9_000), images: Vec::new() });
        let t = c.search_text();
        assert!(t.len() <= 8_000 && t.len() > 7_000, "{}", t.len());
    }

    #[test]
    fn the_image_tabs_controls_are_written_in_only_when_they_differ() {
        let mut c = chat("a");
        let page = serde_json::json!({"prompt": "a cat", "template": "sdxl", "cfg_scale": 7, "loras": []});
        assert!(c.take_settings(page.clone()));
        assert_eq!(c.settings_rev, 1);
        // The agent's 7.0 is the page's 7: what was just applied comes back.
        c.settings["cfg_scale"] = serde_json::json!(7.0);
        assert!(!c.take_settings(page), "no write, so nothing moves under the person");
        assert!(!c.take_settings(serde_json::json!("not a body")));
        assert!(c.take_settings(serde_json::json!({"prompt": "a dog", "template": "sdxl", "cfg_scale": 7, "loras": []})));
        assert_eq!(c.settings_rev, 2);
    }

    #[test]
    fn a_chat_from_before_the_panels_is_the_image_tabs_unless_it_has_a_film() {
        let (st, d) = store("pane");
        let mut c = chat("a");
        let mut v = serde_json::to_value(&c).unwrap();
        v.as_object_mut().unwrap().remove("context");
        st.create(&serde_json::from_value(v.clone()).unwrap()).unwrap();
        assert_eq!(st.load("a").unwrap().context, Pane::Image);
        c.id = "b".into();
        c.film = Some(Film::default());
        st.create(&c).unwrap();
        assert_eq!(st.load("b").unwrap().context, Pane::Video, "a film was the Agent tab's, now the Video tab's");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_chat_round_trips_and_every_write_moves_its_rev() {
        let (s, _d) = store("rt");
        s.create(&chat("1-0")).unwrap();
        s.update("1-0", |c| {
            c.name_from("  a red   hat on a fox ");
            c.note("hello");
            Ok(())
        })
        .unwrap();
        let c = s.load("1-0").unwrap();
        assert_eq!(c.title, "a red hat on a fox");
        assert_eq!(c.rev, 1);
        assert!(matches!(&c.messages[0], Msg::Note { text, .. } if text == "hello"));
        assert!(s.create(&chat("1-0")).is_err(), "an id is never written over");
    }

    #[test]
    fn a_favourite_moves_and_a_delete_reaches_one_shelf() {
        let (s, _d) = store("fav");
        s.create(&chat("2-0")).unwrap();
        s.create(&chat("3-0")).unwrap();
        s.favorite("2-0").unwrap();
        assert!(s.load("2-0").unwrap().favorite);
        assert_eq!(s.listing(Shelf::Work).len(), 2, "Current lists both");
        assert_eq!(s.list(Shelf::Work).len(), 1, "Delete all sees only its own");
        s.delete(Shelf::Work, "2-0").unwrap();
        assert!(s.load("2-0").is_ok(), "the favourite survives a Current delete");
        s.unfavorite("2-0").unwrap();
        assert!(!s.load("2-0").unwrap().favorite);
    }

    #[test]
    fn a_chat_left_mid_turn_is_interrupted_on_start() {
        let (s, _d) = store("settle");
        let mut c = chat("4-0");
        c.session.state = State::Running;
        c.session.job = Some(7);
        s.create(&c).unwrap();
        s.settle_all();
        let c = s.load("4-0").unwrap();
        assert_eq!(c.session.state, State::Interrupted);
        assert_eq!(c.session.job, None);
    }

    /// A chat written while ask-first existed: its own permissions, a
    /// proposal and a pass waiting, the session paused on them.
    #[test]
    fn a_chat_from_before_the_whitelist_still_reads() {
        let old = serde_json::json!({
            "id": "5-0", "settings": {"prompt": "a cat"},
            "permissions": {"batch": 4, "rounds": 3, "knobs": {"prompt": {"perm": "ask"}}},
            "changes": [{"id": 1, "by": "agent", "state": "pending", "set": {"prompt": "a dog"}}],
            "actions": [{"id": 1, "kind": "hires", "item": "a", "state": "pending"}],
            "session": {"state": "awaiting"},
        });
        let c: Chat = serde_json::from_value(old).unwrap();
        assert_eq!(c.changes[0].state, ChangeState::Rejected);
        assert_eq!(c.actions[0].state, ActionState::Rejected);
        assert_eq!(c.session.state, State::Idle);
    }

    #[test]
    fn only_a_plain_png_name_is_a_chat_file() {
        assert!(valid_file("b2-0.png"));
        for bad in ["../x.png", "a.PNG", "x.json", ".png", "a/b.png", "A.png"] {
            assert!(!valid_file(bad), "{bad}");
        }
        let (s, _d) = store("file");
        assert!(s.file("1-0", "img", "a.png").is_some());
        assert!(s.file("1-0", "..", "a.png").is_none());
        assert!(s.file("../1", "img", "a.png").is_none());
    }
}

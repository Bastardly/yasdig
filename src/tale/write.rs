//! What the agent's model is asked for a story: who is in it, and a picture
//! for each beat. Never the narration — the person's words are read as
//! written, and our code cuts them ([`super::beats`]).

use super::{Tale, MAX_CAST, MAX_LOOK};
use crate::agent::chat::MemberKind;
use crate::agent::context::text_tokens;
use crate::agent::{agent_for, rand_seed, tuning};
use crate::config::{Config, ImageFamily};
use crate::llm::{self, LlmRunner, Message, Role, Sampling};
use crate::sd::Monitor;
use anyhow::{bail, Context as _, Result};
use serde::Deserialize;
use serde_json::{json, Value};

/// Beats written in one call: enough that a scene is written in one go, few
/// enough that a small model still keeps to the shape.
pub const BATCH: usize = 10;
const CAST_TOKENS: u32 = 2048;
const BEATS_TOKENS: u32 = 3072;
/// The `place` answer for somewhere the cast has no entry for.
const ELSEWHERE: &str = "elsewhere";

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Found {
    pub name: String,
    pub kind: MemberKind,
    #[serde(default)]
    pub look: String,
}

/// A beat's picture, put together from an [`Answer`].
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    /// The moment before goes on: its picture is held.
    pub same: bool,
    /// Everyone and everything of the cast in it, the place too: what is
    /// named here is what the picture gets the look of.
    pub cast: Vec<String>,
    pub picture: String,
}

/// The checklist the model fills in for a beat. Fields rather than rules: told
/// in prose that every picture says where it is, a 95-picture story left the
/// place out of most of its close-ups, and never once listed a place among
/// its cast. A field the schema requires can't be forgotten.
#[derive(Debug, Clone, Default, Deserialize)]
struct Answer {
    n: usize,
    #[serde(default)]
    same: bool,
    #[serde(default)]
    place: String,
    #[serde(default)]
    setting: String,
    #[serde(default)]
    who: Vec<String>,
    #[serde(default)]
    things: Vec<String>,
    #[serde(default)]
    view: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    changed: String,
}

impl Answer {
    /// The description the picture is drawn from: how it is framed, what
    /// happens, where, and what isn't as the cast's looks say.
    fn written(self, tags: bool) -> Option<Written> {
        // A brace is a prompt variable, and an unknown one fails the draw.
        let clean = |s: &str| s.replace(['{', '}'], "").replace("**", "").trim().trim_end_matches(['.', ',']).to_string();
        let action = clean(&self.action);
        if action.is_empty() {
            return None;
        }
        let changed = Some(clean(&self.changed)).filter(|c| !["none", "nothing", "no"].contains(&c.to_lowercase().as_str()));
        let bits: Vec<String> =
            [clean(&self.view), action, clean(&self.setting), changed.unwrap_or_default()].into_iter().filter(|b| !b.is_empty()).collect();
        let picture = if tags { bits.join(", ") } else { bits.iter().map(|b| capital(b) + ".").collect::<Vec<_>>().join(" ") };
        let mut cast = Vec::new();
        for n in self.who.into_iter().chain(self.things).chain(Some(self.place).filter(|p| p != ELSEWHERE && !p.is_empty())) {
            if !cast.contains(&n) {
                cast.push(n);
            }
        }
        Some(Written { same: self.same, cast, picture })
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn tags(family: ImageFamily) -> bool {
    matches!(family, ImageFamily::Sd1 | ImageFamily::Sd2 | ImageFamily::Sdxl)
}

/// One call of the agent's model, its answer read as `T`.
fn ask<T: serde::de::DeserializeOwned>(
    cfg: &Config,
    monitor: &Monitor,
    label: &str,
    system: String,
    user: String,
    schema: Value,
    n_predict: u32,
) -> Result<T> {
    let model = agent_for(cfg, None)?;
    let tune = tuning(cfg, &model);
    let mut last = String::new();
    // Once more on another seed when the answer is cut off or isn't the shape.
    for _ in 0..2 {
        let req = llm::Request {
            v: llm::PROTOCOL,
            model: model.lm.clone(),
            mmproj: None,
            n_ctx: tune.n_ctx,
            n_predict,
            thinking: false,
            sampling: Sampling { seed: (rand_seed() & 0xffff_ffff) as u32, ..tune.sampling },
            json_schema: Some(schema.clone()),
            messages: vec![Message::text(Role::System, system.clone()), Message::text(Role::User, user.clone())],
        };
        let reply = LlmRunner::watched(cfg, monitor).run(&req, label, "story")?;
        if reply.stats.stop == "length" {
            last = "its answer was cut off".into();
            continue;
        }
        let s = reply.content.trim();
        let body = match (s.find('{'), s.rfind('}')) {
            (Some(a), Some(b)) if a < b => &s[a..=b],
            _ => s,
        };
        match serde_json::from_str(body) {
            Ok(v) => return Ok(v),
            Err(e) => last = format!("its answer couldn't be read ({e})"),
        }
    }
    bail!("the agent ({}) couldn't do this part: {last}. Try again, or pick a larger agent model in Settings", model.label)
}

/// Tokens a call has for the story itself, beside `fixed` of everything else.
fn room(cfg: &Config, fixed: usize, n_predict: u32) -> Result<usize> {
    let model = agent_for(cfg, None)?;
    let n_ctx = tuning(cfg, &model).n_ctx as usize;
    Ok(n_ctx.saturating_sub(n_predict as usize + fixed + 200).max(600))
}

/// The story in parts that each fit `budget` tokens, cut at paragraphs.
fn parts(text: &str, budget: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for p in text.lines().map(str::trim).filter(|p| !p.is_empty()) {
        let cur = out.last_mut().expect("never empty");
        if !cur.is_empty() && text_tokens(cur) + text_tokens(p) > budget {
            out.push(p.to_string());
        } else {
            if !cur.is_empty() {
                cur.push_str("\n\n");
            }
            cur.push_str(p);
        }
    }
    out
}

const CAST_RULES: &str = "You prepare a story to be told in pictures. List who and what must look the same in every \
picture: the people and animals who matter, the places the story returns to, and an object the story turns on (a \
boat, a letter). Leave out anyone or anything seen only once.

For each:
- `name`: the name the story uses, or a short one if it has none (\"the harbour\").
- `kind`: character, place or thing. An animal is a character.
- `look`: one or two sentences that begin with the name and say only what can be seen. For a person: age, build, skin, \
hair, face, and the one outfit they wear throughout. For a place: its layout, materials and colours. For a thing: its \
shape, size, material and colour. Keep to what the story says and decide the rest yourself, precisely: \"Bob is a \
stocky man of fifty with a red beard, in a yellow raincoat and green boots\". No mood, no actions, nothing about the \
style of the picture.

Answer with one JSON object.";

fn cast_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "cast": { "type": "array", "maxItems": MAX_CAST, "items": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "minLength": 1, "maxLength": 60 },
                "kind": { "type": "string", "enum": ["character", "place", "thing"] },
                "look": { "type": "string", "minLength": 1, "maxLength": MAX_LOOK },
            },
            "required": ["name", "kind", "look"],
            "additionalProperties": false,
        } } },
        "required": ["cast"],
        "additionalProperties": false,
    })
}

/// Who and what the story keeps the same. `known` are the person's own cast
/// the story names: told, so they aren't invented twice.
pub fn find_cast(cfg: &Config, monitor: &Monitor, t: &Tale, known: &[String]) -> Result<Vec<Found>> {
    #[derive(Deserialize)]
    struct Reply {
        cast: Vec<Found>,
    }
    let mut out: Vec<Found> = Vec::new();
    for part in parts(&t.text, room(cfg, text_tokens(CAST_RULES) + 300, CAST_TOKENS)?) {
        let names: Vec<String> = known.iter().cloned().chain(out.iter().map(|f| f.name.clone())).collect();
        let told = if names.is_empty() { String::new() } else { format!("\n\nAlready known, leave these out: {}.", names.join(", ")) };
        let r: Reply =
            ask(cfg, monitor, "story cast", CAST_RULES.into(), format!("The story:\n\n{part}{told}"), cast_schema(), CAST_TOKENS)?;
        for mut f in r.cast {
            f.name = f.name.split_whitespace().collect::<Vec<_>>().join(" ");
            let dup = names.iter().any(|n| n.eq_ignore_ascii_case(&f.name)) || out.iter().any(|x| x.name.eq_ignore_ascii_case(&f.name));
            if !dup && !f.name.is_empty() && out.len() + known.len() < MAX_CAST {
                out.push(f);
            }
        }
    }
    Ok(out)
}

fn beat_rules(t: &Tale, family: ImageFamily) -> String {
    let how = if tags(family) { "short comma-separated phrases" } else { "plain sentences" };
    let mut s = format!(
        "You turn a narrated story into pictures: while a voice reads each numbered stretch, one still picture is shown. \
Fill in the checklist below for every stretch you are given.

Each picture is drawn on its own by a model that has not read the story and remembers no other picture. What the \
checklist doesn't say will not be in it. Show the one moment the words tell, as a camera could see it; when they \
tell several, the one the rest turns on. When the words \
are speech, a thought or a summary, show who or what they are about, doing something, where they are at that point. \
Follow the story: the same place, weather and time of day until it moves on, and nothing shown before it happens.

The checklist, written in {how}:
- `same`: true only when the stretch adds nothing new to see and the picture before should simply stay up. Rarely.
- `place`: which of the cast's places it is in, or \"{ELSEWHERE}\".
- `setting`: 10 to 25 words, and never left out, least of all in a close-up. Name the place, two or three things of it \
that can be seen around or behind them, the time of day and where the light comes from: \"in the harbour at dawn, wet \
nets and a blue boat blurred behind him, low sun from the left\".
- `who`: the people and animals from the cast that can be seen, even partly.
- `things`: the things from the cast that can be seen.
- `view`: how it is framed. Never the same twice in a row, and at most one close-up or detail in three pictures; a face \
alone only when the face is the story.
- `action`: 12 to 30 words. Who does what, with their hands and body, to what or whom, and the look on their face. Not \
only an expression: \"Bob hauls the rope in with both hands, grinning at Gary\". No text or speech bubbles.
- `changed`: what is no longer as the cast list says at this point of the story, such as a hat taken off, wet clothes or \
a broken window: \"Bob is bareheaded, his raincoat torn\". Keep it in every later picture until it changes back. Empty \
when nothing is different."
    );
    if t.cast.is_empty() {
        s.push_str("\n\nDescribe people the same way each time.\n");
    } else {
        s.push_str("\n\nCall the cast by name and do not describe how they look: that is added for you.\n\nThe cast:\n");
        for m in &t.cast {
            s.push_str(&format!("- {} ({}): {}\n", m.name, kind_word(m.kind), m.look.trim()));
        }
    }
    if !t.style.trim().is_empty() {
        s.push_str(&format!("\nThe style is added to every picture for you; don't write it: {}\n", t.style.trim()));
    }
    s.push_str("\nAnswer with one JSON object, one entry per numbered stretch, in order.");
    s
}

fn kind_word(k: MemberKind) -> &'static str {
    match k {
        MemberKind::Character => "character",
        MemberKind::Place => "place",
        MemberKind::Thing => "thing",
    }
}

fn beat_schema(cast: &[super::Member], count: usize) -> Value {
    let of = |kind| cast.iter().filter(|m| m.kind == kind).map(|m| m.name.as_str()).collect::<Vec<_>>();
    let some = |names: Vec<&str>| {
        if names.is_empty() {
            json!({ "type": "array", "maxItems": 0, "items": { "type": "string" } })
        } else {
            json!({ "type": "array", "maxItems": 5, "items": { "type": "string", "enum": names } })
        }
    };
    let mut places = of(MemberKind::Place);
    places.push(ELSEWHERE);
    // In the order they are written: where it is comes before what is done
    // there, so a close-up is decided with its surroundings already set.
    json!({
        "type": "object",
        "properties": { "beats": { "type": "array", "minItems": count, "maxItems": count, "items": {
            "type": "object",
            "properties": {
                "n": { "type": "integer" },
                "same": { "type": "boolean" },
                "place": { "type": "string", "enum": places },
                "setting": { "type": "string", "minLength": 30, "maxLength": 240 },
                "who": some(of(MemberKind::Character)),
                "things": some(of(MemberKind::Thing)),
                "view": { "type": "string", "enum": ["wide shot", "full shot", "medium shot", "over-the-shoulder shot", "close-up", "detail shot"] },
                "action": { "type": "string", "minLength": 20, "maxLength": 320 },
                "changed": { "type": "string", "maxLength": 160 },
            },
            "required": ["n", "same", "place", "setting", "who", "things", "view", "action", "changed"],
            "additionalProperties": false,
        } } },
        "required": ["beats"],
        "additionalProperties": false,
    })
}

/// The call for beats `ks` (indexes into the story's): the story around
/// them, the pictures just before, and the stretches, numbered from 1.
fn beat_brief(t: &Tale, ks: &[usize], budget: usize) -> String {
    let (at, total) = t.times();
    let mut stretches = String::new();
    for &k in ks {
        let secs = at.get(k + 1).copied().unwrap_or(total) - at[k];
        stretches.push_str(&format!("{}. ({secs:.0} s) {}\n", k + 1, t.beats[k].text));
    }
    let before: Vec<String> = t.beats[..ks[0]]
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, b)| !b.prompt.is_empty())
        .take(3)
        .map(|(k, b)| format!("{}. {}", k + 1, b.prompt))
        .collect();
    let before = if before.is_empty() {
        String::new()
    } else {
        format!("The pictures just before these:\n{}\n\n", before.into_iter().rev().collect::<Vec<_>>().join("\n"))
    };
    let left = budget.saturating_sub(text_tokens(&stretches) + text_tokens(&before));
    format!("The story, for context:\n\n{}\n\n{before}Write the picture for each of these:\n{stretches}", around(t, ks, left))
}

/// The whole story when it fits, else the beats around `ks`, more of what
/// comes before than after.
fn around(t: &Tale, ks: &[usize], budget: usize) -> String {
    if text_tokens(&t.text) <= budget {
        return t.text.trim().to_string();
    }
    let (mut a, mut b) = (ks[0], ks[ks.len() - 1] + 1);
    let cost = |k: usize| text_tokens(&t.beats[k].text);
    let mut left = budget.saturating_sub((a..b).map(cost).sum());
    let mut turn = 0;
    loop {
        let back = a > 0 && cost(a - 1) <= left;
        let on = b < t.beats.len() && cost(b) <= left;
        if !back && !on {
            break;
        }
        if back && (turn % 3 != 2 || !on) {
            a -= 1;
            left -= cost(a);
        } else {
            left -= cost(b);
            b += 1;
        }
        turn += 1;
    }
    let said = t.beats[a..b].iter().map(|x| x.text.as_str()).collect::<Vec<_>>().join(" ");
    format!("{}{said}{}", if a > 0 { "… " } else { "" }, if b < t.beats.len() { " …" } else { "" })
}

/// Pictures for beats `ks`, the numbers in the answer turned back to indexes.
pub fn pictures(cfg: &Config, monitor: &Monitor, t: &Tale, ks: &[usize]) -> Result<Vec<(usize, Written)>> {
    #[derive(Deserialize)]
    struct Reply {
        beats: Vec<Answer>,
    }
    let family = cfg.registry().get(&t.model).map(|p| p.family).context("the story's image model isn't installed any more: pick another")?;
    let system = beat_rules(t, family);
    let budget = room(cfg, text_tokens(&system), BEATS_TOKENS)?;
    let r: Reply = ask(cfg, monitor, "story pictures", system, beat_brief(t, ks, budget), beat_schema(&t.cast, ks.len()), BEATS_TOKENS)?;
    let out = place(r.beats, ks, tags(family));
    if out.is_empty() {
        bail!("the agent wrote no pictures for these words. Try again, or pick a larger agent model in Settings");
    }
    Ok(out)
}

/// Each written picture with the beat it is for. A model that numbers from 1
/// whatever it was shown is taken by place when it wrote exactly as many.
fn place(got: Vec<Answer>, ks: &[usize], tags: bool) -> Vec<(usize, Written)> {
    let by_place = got.len() == ks.len() && got.iter().any(|w| !ks.contains(&w.n.wrapping_sub(1)));
    let mut out: std::collections::BTreeMap<usize, Written> = Default::default();
    for (i, a) in got.into_iter().enumerate() {
        let k = if by_place { ks[i] } else { a.n.wrapping_sub(1) };
        if let Some(w) = a.written(tags).filter(|_| ks.contains(&k)) {
            out.entry(k).or_insert(w);
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tale::{Beat, Member};

    fn w(n: usize) -> Answer {
        Answer { n, action: format!("p{n} {{x}}"), ..Default::default() }
    }

    #[test]
    fn answers_land_on_their_beats_however_they_are_numbered() {
        let on = |got, ks: &[usize]| place(got, ks, true).into_iter().map(|(k, w)| (k, w.picture)).collect::<Vec<_>>();
        assert_eq!(on(vec![w(11), w(12)], &[10, 11]), [(10, "p11 x".into()), (11, "p12 x".into())], "and no variables");
        assert_eq!(on(vec![w(1), w(2)], &[10, 11]), [(10, "p1 x".into()), (11, "p2 x".into())], "renumbered from 1");
        assert_eq!(on(vec![w(12), w(40)], &[10, 11, 12]), [(11, "p12 x".into())], "a stray number is dropped");
    }

    #[test]
    fn a_picture_says_everything_on_the_checklist() {
        let a = Answer {
            n: 1,
            place: "the kitchen".into(),
            setting: "in the kitchen at night, the stove glowing behind him".into(),
            who: vec!["Bob".into()],
            things: vec!["the hat".into(), "the hat".into()],
            view: "close-up".into(),
            action: "Bob wipes soup off his glasses.".into(),
            changed: "his hat is gone".into(),
            ..Default::default()
        };
        let got = a.clone().written(false).unwrap();
        assert_eq!(got.picture, "Close-up. Bob wipes soup off his glasses. In the kitchen at night, the stove glowing behind him. His hat is gone.");
        assert_eq!(got.cast, ["Bob", "the hat", "the kitchen"], "the place too, so its look is drawn");
        let b = Answer { place: ELSEWHERE.into(), changed: "None.".into(), ..a };
        let got = b.written(true).unwrap();
        assert_eq!(got.picture, "close-up, Bob wipes soup off his glasses, in the kitchen at night, the stove glowing behind him");
        assert_eq!(got.cast, ["Bob", "the hat"]);
    }

    #[test]
    fn the_checklist_cannot_be_left_unfilled() {
        let m = |name: &str, kind| Member { name: name.into(), kind, ..Default::default() };
        let s = beat_schema(&[m("Bob", MemberKind::Character), m("the lake", MemberKind::Place)], 3);
        let item = &s["properties"]["beats"]["items"];
        assert_eq!(item["required"].as_array().unwrap().len(), item["properties"].as_object().unwrap().len());
        assert_eq!(item["properties"]["place"]["enum"], json!(["the lake", ELSEWHERE]));
        assert_eq!(item["properties"]["who"]["items"]["enum"], json!(["Bob"]));
        assert_eq!(item["properties"]["things"]["maxItems"], 0);
    }

    fn tale(n: usize) -> Tale {
        let text = (0..n).map(|k| format!("Sentence number {k} goes here.")).collect::<Vec<_>>();
        Tale {
            text: text.join(" "),
            beats: text.into_iter().enumerate().map(|(k, text)| Beat { id: k as u32, at: k * 5, text, ..Default::default() }).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_long_story_is_shown_around_the_beats_and_a_short_one_whole() {
        let t = tale(200);
        let s = around(&t, &[100, 101], 300);
        assert!(s.contains("number 100 ") && s.contains("number 95 ") && s.contains("number 103 "));
        assert!(!s.contains("number 5 ") && text_tokens(&s) < 340, "{s}");
        assert!(around(&t, &[100], 100_000).starts_with("Sentence number 0"));
    }

    #[test]
    fn the_rules_name_the_cast_and_leave_the_look_to_the_program() {
        let mut t = tale(2);
        t.style = "watercolour".into();
        t.cast = vec![Member { name: "Bob".into(), look: "Bob is stocky.".into(), ..Default::default() }];
        let r = beat_rules(&t, ImageFamily::Flux);
        assert!(r.contains("- Bob (character): Bob is stocky.") && r.contains("don't write it: watercolour"));
        assert!(beat_rules(&t, ImageFamily::Sdxl).contains("comma-separated"));
        assert!(r.contains("`setting`") && r.contains("`changed`"));
    }

    #[test]
    fn a_story_is_parted_at_its_paragraphs() {
        let text = vec!["word ".repeat(100); 6].join("\n\n");
        let p = parts(&text, 400);
        assert!(p.len() > 1 && p.iter().all(|x| text_tokens(x) <= 420));
        assert_eq!(p.join(" ").split_whitespace().count(), 600);
    }
}

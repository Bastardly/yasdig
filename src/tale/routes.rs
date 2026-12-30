//! The Story tab's routes. Everything but `/stories/run` (and the two
//! approvals, which start the next run) is a file read or write on the
//! connection thread.

use super::{Member, PicKind, Run, Tale, TaleStore, Todo, What};
use crate::agent::chat::MemberKind;
use crate::cast::{CastStore, Fields, Pick};
use crate::config::Config;
use crate::http::Connection;
use crate::{error_json, jobs, parse_json, Lanes, Work};
use anyhow::{anyhow, bail, Context as _, Result};
use serde::Deserialize;
use serde_json::{json, Value};

pub fn route(conn: &mut Connection, method: &str, path: &str, body: &[u8], cfg: &Config, lanes: &Lanes) -> Option<Result<()>> {
    if path != "/stories" && !path.starts_with("/stories/") {
        return None;
    }
    let store = TaleStore::of(cfg);
    Some(match (method, path) {
        ("GET", "/stories") => listing(conn, &store),
        ("GET", "/stories/options") => options(conn, cfg),
        ("POST", _) => {
            let v: Value = match parse_json(conn, body) {
                Ok(Some(v)) => v,
                Ok(None) => return Some(Ok(())),
                Err(e) => return Some(Err(e)),
            };
            match change(cfg, lanes, &store, &path["/stories/".len()..], v) {
                Ok(v) => ok(conn, v),
                Err(e) => conn.respond(400, "application/json", error_json(&format!("{e:#}")).as_bytes()),
            }
        }
        ("GET", p) => {
            let parts: Vec<&str> = p["/stories/".len()..].split('/').collect();
            match parts.as_slice() {
                [id] => match store.load(id) {
                    Ok(t) => ok(conn, view(cfg, lanes, &t)),
                    Err(e) => conn.respond(404, "application/json", error_json(&format!("{e:#}")).as_bytes()),
                },
                [id, "narration.wav"] => media(conn, store.dir(id).ok().map(|d| d.join("narration.wav")), "audio/wav"),
                [id, "pics", f] => media(conn, pic_name(f).and_then(|(b, n, tail)| store.pic(id, b, n, tail).ok()), "image/jpeg"),
                _ => return None,
            }
        }
        _ => return None,
    })
}

/// `{beat}-{n}.jpg` or `{beat}-{n}-t.jpg`: two numbers are all the name holds.
fn pic_name(f: &str) -> Option<(u32, u32, &'static str)> {
    let (stem, tail) = match f.strip_suffix("-t.jpg") {
        Some(s) => (s, "-t.jpg"),
        None => (f.strip_suffix(".jpg")?, ".jpg"),
    };
    let (b, n) = stem.split_once('-')?;
    Some((b.parse().ok()?, n.parse().ok()?, tail))
}

fn ok(conn: &mut Connection, v: Value) -> Result<()> {
    conn.respond(200, "application/json", v.to_string().as_bytes())
}

fn media(conn: &mut Connection, path: Option<std::path::PathBuf>, ty: &str) -> Result<()> {
    match path.and_then(|p| std::fs::read(p).ok()) {
        Some(b) => conn.respond(200, ty, &b),
        None => conn.respond(404, "text/plain", b"not found"),
    }
}

fn listing(conn: &mut Connection, store: &TaleStore) -> Result<()> {
    let all: Vec<Value> = store
        .list()
        .iter()
        .map(|t| {
            let cover = t.beats.iter().find_map(|b| b.pic().map(|p| format!("{}-{}-t.jpg", b.id, p.n)));
            json!({ "id": t.id, "title": t.title, "created_ms": t.created_ms, "beats": t.beats.len(),
                "drawn": t.beats.iter().filter(|b| !b.pics.is_empty()).count(), "cover": cover })
        })
        .collect();
    ok(conn, json!(all))
}

/// What the tab can pick from: the voice models with their languages, and
/// whether there is an agent to write the pictures.
fn options(conn: &mut Connection, cfg: &Config) -> Result<()> {
    let voices: Vec<Value> = crate::voices::scan(&cfg.voice_dir())
        .models
        .iter()
        .map(|v| json!({ "name": v.name, "label": v.label, "languages": crate::narration::offered(&v.languages) }))
        .collect();
    ok(conn, json!({ "voices": voices, "agent": crate::agent::agent_for(cfg, None).ok().map(|a| a.label) }))
}

/// Whether the story's job is still on the queue: the queue's word, not the
/// record's, so nothing is ever stuck "running".
fn running(lanes: &Lanes, t: &Tale) -> bool {
    t.run.as_ref().is_some_and(|r| lanes.queue.snapshot().jobs.iter().any(|j| j.id == r.job))
}

fn view(cfg: &Config, lanes: &Lanes, t: &Tale) -> Value {
    let library = CastStore::of(cfg);
    let (at, total) = t.times();
    let beats: Vec<Value> = t
        .beats
        .iter()
        .zip(&at)
        .map(|(b, s)| {
            let mut v = json!(b);
            v["start"] = json!(s);
            v
        })
        .collect();
    let cast: Vec<Value> = t
        .cast
        .iter()
        .map(|m| {
            let e = m.cast_id.as_ref().and_then(|id| library.load(id).ok());
            let draft = e.as_ref().is_none_or(|e| e.draft);
            let mut tries: Vec<u32> = e.iter().flat_map(|e| e.tries.iter().map(|t| t.n)).collect();
            let mut shown = m.pick.filter(|p| tries.contains(p));
            if draft {
                shown = shown.or(tries.last().copied());
            } else if shown.is_none() {
                // A saved one's tries count once one was drawn here: others
                // are the cast editor's, open somewhere.
                tries.clear();
            }
            let picture = e.as_ref().and_then(|e| match (e.draft, shown) {
                (false, None) => Some(format!("/cast/{}/picture.png?v={}", e.id, e.rev)),
                (_, Some(n)) => Some(format!("/cast/{}/tries/{n}.png", e.id)),
                _ => None,
            });
            json!({ "name": m.name, "kind": m.kind, "look": m.look, "cast_id": e.as_ref().map(|e| &e.id),
                "draft": draft, "tries": tries, "shown": shown, "picture": picture })
        })
        .collect();
    // The estimate: the middle one of the drafts drawn on this story, so one
    // slow first load doesn't decide it.
    let middle = |k: PicKind| {
        let mut ms: Vec<u64> = t.beats.iter().flat_map(|b| &b.pics).filter(|p| p.kind == k).map(|p| p.ms).collect();
        ms.sort_unstable();
        ms.get(ms.len() / 2).copied()
    };
    // Hi-res by the settings last used: a 3x says nothing about a 2x.
    let hires_ms = {
        let same = |p: &&super::Pic| p.kind == PicKind::Hires && p.hires.clone().unwrap_or_default() == t.hires;
        let mut ms: Vec<u64> = t.beats.iter().flat_map(|b| &b.pics).filter(same).map(|p| p.ms).collect();
        ms.sort_unstable();
        ms.get(ms.len() / 2).copied()
    };
    // Which narration this is: the page fetches it again when it moves.
    let sound = super::fnv(&t.lines.iter().map(|l| l.file.as_str()).collect::<Vec<_>>().join(" "));
    let run = t.run.as_ref().filter(|_| running(lanes, t));
    json!({
        "id": t.id, "rev": t.rev, "title": t.title, "text": t.text, "style": t.style, "model": t.model, "aspect": t.aspect, "pace": t.pace, "loras": t.loras,
        "voice_model": t.voice_model, "language": t.language, "speaker": t.speaker, "cast": cast,
        "cast_found": t.cast_found, "cast_ok": t.cast_ok, "beats": beats, "total": total, "stale": t.stale(), "sound": format!("{sound:016x}"),
        "run": run, "note": t.note, "draft_ms": middle(PicKind::Draft), "hires": t.hires, "hires_ms": hires_ms,
    })
}

/// The settings a save may change; what is absent stays.
#[derive(Default, Deserialize)]
struct Save {
    title: Option<String>,
    text: Option<String>,
    style: Option<String>,
    model: Option<String>,
    aspect: Option<String>,
    pace: Option<super::Pace>,
    loras: Option<Vec<crate::config::LoraRef>>,
    voice_model: Option<String>,
    language: Option<String>,
}

impl Save {
    fn apply(self, t: &mut Tale) -> Result<()> {
        if let Some(v) = self.text {
            if v.chars().count() > super::MAX_TEXT {
                bail!("a story is at most {} characters (about 5000 words); make a second story of the rest", super::MAX_TEXT);
            }
            t.text = v;
        }
        if let Some(v) = self.title {
            t.title = v.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
        }
        t.pace = self.pace.unwrap_or(t.pace);
        if let Some(v) = self.loras {
            t.loras = v;
        }
        if let Some(v) = self.style {
            t.style = v.trim().chars().take(400).collect();
        }
        for (to, v) in [
            (&mut t.model, self.model),
            (&mut t.aspect, self.aspect),
            (&mut t.voice_model, self.voice_model),
            (&mut t.language, self.language),
        ] {
            if let Some(v) = v {
                *to = v;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Of {
    id: String,
    /// A beat's id.
    #[serde(default)]
    beat: u32,
    /// A member's name.
    #[serde(default)]
    name: String,
}

fn change(cfg: &Config, lanes: &Lanes, store: &TaleStore, what: &str, v: Value) -> Result<Value> {
    if what == "new" {
        let mut t = Tale::default();
        serde_json::from_value::<Save>(v)?.apply(&mut t)?;
        return Ok(view(cfg, lanes, &store.create(t)?));
    }
    let of: Of = serde_json::from_value(v.clone()).context("which story?")?;
    let id = of.id.as_str();
    let now = store.load(id)?;
    let busy = running(lanes, &now);
    // What a run is in the middle of reading or cutting isn't pulled from
    // under it; prompts, marks and which picture is shown can change any time.
    let idle = || if busy { bail!("this story is being worked on: wait for it, or press Stop") } else { Ok(()) };
    let t = match what {
        "save" => {
            let s: Save = serde_json::from_value(v)?;
            if s.text.as_ref().is_some_and(|x| *x != now.text) || s.pace.is_some() || s.voice_model.is_some() || s.language.is_some() {
                idle()?;
            }
            store.update(id, |t| s.apply(t))?.0
        }
        "voice" => {
            idle()?;
            set_voice(cfg, store, id, v)?
        }
        "delete" => {
            idle()?;
            // Drafts are the story's own; a saved member is the person's.
            let library = CastStore::of(cfg);
            for m in &now.cast {
                drop_draft(&library, m);
            }
            store.delete(id)?;
            return Ok(json!({ "deleted": true }));
        }
        "member" => {
            // How they look and which try is kept don't touch what is being
            // drawn; who they are does.
            let small = v.as_object().is_some_and(|o| o.keys().all(|k| matches!(k.as_str(), "id" | "name" | "look" | "kind" | "pick")));
            if of.name.is_empty() || !small || !now.cast_found {
                idle()?;
            }
            set_member(cfg, store, id, &of.name, v)?
        }
        // A saved member redrawn here: the try shown takes the place of its
        // picture in the cast, or the tries go and the old one stays.
        "member-settle" => {
            if now.run.iter().flat_map(|r| &r.todo).any(|d| d.member == of.name) {
                idle()?;
            }
            #[derive(Deserialize)]
            struct Dto {
                keep_new: bool,
            }
            let d: Dto = serde_json::from_value(v)?;
            let library = CastStore::of(cfg);
            let m = now.member(&of.name).with_context(|| format!("{} isn't in this story any more", of.name))?;
            let e = library.load(m.cast_id.as_deref().unwrap_or_default())?;
            if e.draft {
                bail!("{} isn't saved yet: approve the cast to save it", e.name);
            }
            if d.keep_new {
                let n = m.pick.context("there is no new picture to use")?;
                let fields = Fields { name: e.name.clone(), kind: e.kind, look: e.look.clone(), speaks: e.speaks.clone(), image_model: now.model.clone() };
                let items = crate::workitems::Store::new(&cfg.base_dir.join("work"), &cfg.user_dir());
                library.save(&e.id, &fields, Some(&Pick::Try(n)), None, &items)?;
            } else {
                library.discard(&e.id)?;
            }
            store
                .update(id, |t| {
                    if let Some(x) = t.cast.iter_mut().find(|x| x.name == of.name) {
                        x.pick = None;
                    }
                    Ok(())
                })?
                .0
        }
        "approve-cast" => {
            idle()?;
            approve_cast(cfg, store, &now)?;
            start(cfg, lanes, store, id, What::Beats, Vec::new(), "")?
        }
        "run" => {
            #[derive(Deserialize)]
            struct Dto {
                what: What,
                /// The beats a picture run is for; none is every one it fits.
                #[serde(default)]
                beats: Vec<u32>,
                #[serde(default)]
                hires: Option<super::HiresSet>,
            }
            let d: Dto = serde_json::from_value(v)?;
            if matches!(d.what, What::Cast | What::Beats) {
                idle()?;
            } else {
                // Pictures can be added to a run, but not to one on its way out.
                if busy && now.run.as_ref().is_some_and(|r| lanes.queue.stopping(r.job)) {
                    bail!("it is stopping: try again when it has");
                }
            }
            if let Some(h) = d.hires {
                check_hires(cfg, &h)?;
                store.update(id, |t| {
                    t.hires = h;
                    Ok(())
                })?;
            }
            start(cfg, lanes, store, id, d.what, d.beats, &of.name)?
        }
        "unqueue" => {
            #[derive(Deserialize)]
            struct Dto {
                what: What,
            }
            let d: Dto = serde_json::from_value(v)?;
            store
                .update(id, |t| {
                    t.unqueue(d.what, of.beat, &of.name);
                    Ok(())
                })?
                .0
        }
        "beat" => set_beat(store, id, of.beat, v)?,
        "join" | "split" => {
            idle()?;
            store
                .update(id, |t| {
                    let k = t.beats.iter().position(|b| b.id == of.beat).context("that picture is gone")?;
                    if what == "join" { t.join(k) } else { t.split(k).map(|_| ()) }
                })?
                .0
        }
        // The line (or lines) a beat is read from, read once more.
        "reread" => {
            idle()?;
            store
                .update(id, |t| {
                    let k = t.beats.iter().position(|b| b.id == of.beat).context("that picture is gone")?;
                    let (from, to) = (t.beats[k].at, t.beats.get(k + 1).map_or(usize::MAX, |b| b.at));
                    let mut w = 0;
                    let mut again = Vec::new();
                    for l in &t.lines {
                        let n = l.text.split_whitespace().count();
                        if w < to && w + n > from {
                            again.push(l.text.clone());
                        }
                        w += n;
                    }
                    for text in again {
                        *t.takes.entry(text).or_insert(0) += 1;
                    }
                    Ok(())
                })?;
            start(cfg, lanes, store, id, What::Beats, Vec::new(), "")?
        }
        // Descriptions written afresh: the named beats', or every one's. The
        // pictures drawn from the old ones stay until redrawn.
        "rewrite" => {
            idle()?;
            #[derive(Deserialize)]
            struct Dto {
                #[serde(default)]
                beats: Vec<u32>,
            }
            let d: Dto = serde_json::from_value(v)?;
            // Asked before anything is cleared: without an agent the old ones
            // would be gone for nothing.
            crate::agent::agent_for(cfg, None)?;
            store.update(id, |t| {
                for b in t.beats.iter_mut().filter(|b| d.beats.is_empty() || d.beats.contains(&b.id)) {
                    b.prompt.clear();
                }
                Ok(())
            })?;
            start(cfg, lanes, store, id, What::Beats, Vec::new(), "")?
        }
        // One picture to Outputs, unfiltered as every saved picture's source is.
        "output" => {
            let b = now.beats.iter().find(|b| b.id == of.beat).context("that picture is gone")?;
            let p = b.pic().context("it has no picture yet")?;
            let png = std::fs::read(store.pic(id, b.id, p.n, ".png")?).context("the picture's file is gone")?;
            let items = crate::workitems::Store::new(&cfg.base_dir.join("work"), &cfg.user_dir());
            return Ok(json!({ "stem": items.import(&png, p.width, p.height)? }));
        }
        _ => bail!("'{what}' is nothing a story can do"),
    };
    Ok(view(cfg, lanes, &t))
}

fn set_voice(cfg: &Config, store: &TaleStore, id: &str, v: Value) -> Result<Tale> {
    #[derive(Deserialize)]
    struct Dto {
        /// A sound in Outputs; none is the model's own voice.
        #[serde(default)]
        stem: Option<String>,
        #[serde(default)]
        label: Option<String>,
    }
    let d: Dto = serde_json::from_value(v)?;
    let dst = store.voice(id, "speaker.wav")?;
    let name = match &d.stem {
        Some(stem) => {
            let items = crate::workitems::Store::new(&cfg.base_dir.join("work"), &cfg.user_dir());
            let src = items.find_audio_output(stem).ok_or_else(|| anyhow!("that sound is gone from Outputs: pick another"))?;
            let secs = crate::avi::read_wav(&src)?.seconds();
            let (lo, hi) = crate::pipeline::REF_AUDIO_SECONDS;
            if !(lo - 0.05..=hi + 0.05).contains(&secs) {
                bail!("that sound is {secs:.1} s long; a voice must be {lo:.0} to {hi:.0} s");
            }
            // Copied in: deleting the output later doesn't change the reader.
            std::fs::copy(&src, &dst).context("keeping the voice")?;
            d.label.filter(|l| !l.trim().is_empty()).unwrap_or_else(|| stem.clone())
        }
        None => String::new(),
    };
    Ok(store
        .update(id, |t| {
            t.speaker = name;
            t.speaker_rev += 1;
            Ok(())
        })?
        .0)
}

fn drop_draft(library: &CastStore, m: &Member) {
    if let Some(id) = &m.cast_id {
        if library.load(id).is_ok_and(|e| e.draft) {
            let _ = library.delete(id);
        }
    }
}

/// Change, add, remove or bind the member `name` (empty adds one).
fn set_member(cfg: &Config, store: &TaleStore, id: &str, name: &str, v: Value) -> Result<Tale> {
    #[derive(Deserialize)]
    struct Dto {
        #[serde(default)]
        rename: Option<String>,
        #[serde(default)]
        look: Option<String>,
        #[serde(default)]
        kind: Option<MemberKind>,
        /// The try to keep.
        #[serde(default)]
        pick: Option<u32>,
        #[serde(default)]
        remove: bool,
        /// A saved cast entry to be this member instead.
        #[serde(default)]
        cast_id: Option<String>,
    }
    let d: Dto = serde_json::from_value(v)?;
    let library = CastStore::of(cfg);
    Ok(store
        .update(id, |t| {
            let k = if name.is_empty() {
                if t.cast.len() >= super::MAX_CAST {
                    bail!("a story has at most {} in its cast", super::MAX_CAST);
                }
                t.cast.push(Member::default());
                t.cast_found = true;
                t.cast.len() - 1
            } else {
                t.cast.iter().position(|m| m.name == name).ok_or_else(|| anyhow!("{name} isn't in this story any more"))?
            };
            if d.remove {
                let gone = t.cast.remove(k);
                drop_draft(&library, &gone);
                for b in &mut t.beats {
                    b.cast.retain(|n| *n != gone.name);
                }
                return Ok(());
            }
            let mut to = t.cast[k].clone();
            if let Some(cid) = &d.cast_id {
                let e = library.load(cid)?;
                if e.draft {
                    bail!("“{}” isn't saved yet", e.name);
                }
                drop_draft(&library, &to);
                to = Member { name: e.name, kind: e.kind, look: e.look, cast_id: Some(e.id), pick: None };
            }
            if let Some(n) = &d.rename {
                to.name = n.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(crate::cast::MAX_NAME).collect();
            }
            if to.name.is_empty() {
                bail!("give it a name: the pictures find it by its name");
            }
            if t.cast.iter().enumerate().any(|(i, m)| i != k && m.name.eq_ignore_ascii_case(&to.name)) {
                bail!("the story already has a “{}”", to.name);
            }
            if let Some(l) = &d.look {
                to.look = l.trim().chars().take(super::MAX_LOOK).collect();
            }
            to.kind = d.kind.unwrap_or(to.kind);
            to.pick = d.pick.or(to.pick);
            // Someone new, or changed before being saved, is reviewed again.
            if to.cast_id.as_ref().and_then(|id| library.load(id).ok()).is_none_or(|e| e.draft) {
                t.cast_ok = false;
            }
            let old = std::mem::replace(&mut t.cast[k], to.clone());
            if !old.name.is_empty() && old.name != to.name {
                for b in &mut t.beats {
                    for n in b.cast.iter_mut().filter(|n| **n == old.name) {
                        *n = to.name.clone();
                    }
                    b.prompt = b.prompt.replace(&old.name, &to.name);
                }
            }
            Ok(())
        })?
        .0)
}

/// The cast is right: every draft saved to the cast library with the try
/// picked, so the pictures (and any later story) can follow it.
fn approve_cast(cfg: &Config, store: &TaleStore, t: &Tale) -> Result<()> {
    let library = CastStore::of(cfg);
    let items = crate::workitems::Store::new(&cfg.base_dir.join("work"), &cfg.user_dir());
    for m in &t.cast {
        let e = m.cast_id.as_ref().and_then(|id| library.load(id).ok());
        let Some(e) = e else { bail!("{} has no picture yet: draw it, or take it out of the story", m.name) };
        if !e.draft {
            continue;
        }
        let n = m
            .pick
            .filter(|p| e.tries.iter().any(|x| x.n == *p))
            .or(e.tries.last().map(|x| x.n))
            .ok_or_else(|| anyhow!("{} has no picture yet: draw it, or take it out of the story", m.name))?;
        let fields = Fields { name: m.name.clone(), kind: m.kind, look: m.look.clone(), speaks: e.speaks.clone(), image_model: t.model.clone() };
        library.save(&e.id, &fields, Some(&Pick::Try(n)), None, &items)?;
    }
    store.update(&t.id, |t| {
        t.cast_ok = true;
        Ok(())
    })?;
    Ok(())
}

fn set_beat(store: &TaleStore, id: &str, beat: u32, v: Value) -> Result<Tale> {
    #[derive(Deserialize)]
    struct Dto {
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default)]
        cast: Option<Vec<String>>,
        #[serde(default)]
        shown: Option<u32>,
        #[serde(default)]
        marked: Option<bool>,
    }
    let d: Dto = serde_json::from_value(v)?;
    Ok(store
        .update(id, |t| {
            let known: Vec<String> = t.cast.iter().map(|m| m.name.clone()).collect();
            let b = t.beats.iter_mut().find(|b| b.id == beat).context("that picture is gone")?;
            if let Some(p) = d.prompt {
                b.prompt = p.trim().chars().take(2000).collect();
            }
            if let Some(c) = d.cast {
                b.cast = c.into_iter().filter(|n| known.contains(n)).collect();
            }
            if let Some(n) = d.shown.filter(|n| b.pics.iter().any(|p| p.n == *n)) {
                b.shown = n;
            }
            b.marked = d.marked.unwrap_or(b.marked);
            Ok(())
        })?
        .0)
}

/// Said before it is queued rather than at the first picture's turn.
fn check_hires(cfg: &Config, h: &super::HiresSet) -> Result<()> {
    if !h.model.is_empty() && !cfg.registry().contains_key(&h.model) {
        bail!("{} isn't installed any more: pick another Hi-res model", h.model);
    }
    if !(1.0..=crate::pipeline::MAX_UPSCALE).contains(&h.scale) {
        bail!("Hi-res scale is 1 to {}", crate::pipeline::MAX_UPSCALE);
    }
    if h.steps.is_some_and(|s| !(1..=100).contains(&s)) {
        bail!("Hi-res steps are 1 to 100");
    }
    if h.strength.is_some_and(|s| !(0.05..=crate::config::MAX_STRENGTH).contains(&s)) {
        bail!("Hi-res strength is 0.05 to {}", crate::config::MAX_STRENGTH);
    }
    if h.cfg.is_some_and(|c| !(0.0..=30.0).contains(&c)) {
        bail!("Hi-res CFG is 0 to 30");
    }
    Ok(())
}

/// Queue a run, or add its pictures to the one under way. The lock is held
/// over the push, so the worker's first step finds the run it belongs to.
fn start(cfg: &Config, lanes: &Lanes, store: &TaleStore, id: &str, what: What, only: Vec<u32>, member: &str) -> Result<Tale> {
    let t = store.load(id)?;
    if t.text.trim().is_empty() {
        bail!("write or paste a story first");
    }
    let Some(family) = cfg.registry().get(&t.model).map(|p| p.family) else { bail!("pick an image model to draw with") };
    // Now rather than at the first picture, which can be minutes of reading
    // and writing away.
    cfg.check_loras(&t.loras, family)?;
    if what == What::Member {
        let m = t.member(member).with_context(|| format!("{member} isn't in this story any more"))?;
        if m.look.is_empty() {
            bail!("say how {member} looks first: the picture is drawn from it");
        }
    }
    if matches!(what, What::Cast | What::Beats) {
        crate::agent::agent_for(cfg, None)?;
    }
    if what == What::Beats && t.voice_model.is_empty() {
        bail!("pick a voice model to read the story (Models → Voice models has some)");
    }
    let pictures = matches!(what, What::Draw | What::Hires | What::Enlarge);
    if pictures && t.stale() {
        bail!("the story changed since it was read: press “Read and cut again” first");
    }
    let title = if t.title.is_empty() { "Story".to_string() } else { t.title.clone() };
    let (t, ()) = store.update(id, |t| {
        // Asked of the queue again in here: the run seen before this write may
        // have ended since.
        let on = running(lanes, t);
        let waiting = |b: &super::Beat| on && t.run.iter().flat_map(|r| &r.todo).any(|d| d.what == what && d.beat == b.id);
        let one = |beat, member: &str| Todo {
            what,
            beat,
            member: member.to_string(),
            hires: (what == What::Hires).then(|| t.hires.clone()),
            begun: false,
            marked: false,
        };
        let todo: Vec<Todo> = match what {
            What::Member => vec![one(0, member)],
            _ if !pictures => Vec::new(),
            _ => t
                .beats
                .iter()
                .filter(|b| {
                    if only.is_empty() { fits(what, b) && !waiting(b) } else { only.contains(&b.id) && (what == What::Draw || !b.pics.is_empty()) }
                })
                .map(|b| one(b.id, ""))
                .collect(),
        };
        if todo.is_empty() && pictures {
            bail!("there is no picture left to do that to");
        }
        // Drawn first when picked by hand; "all of them" waits its turn.
        let soon = what == What::Member || (!only.is_empty() && todo.len() < t.beats.len());
        if on && !pictures && what != What::Member {
            bail!("this story is being worked on: wait for it, or press Stop");
        }
        if !on {
            if what == What::Cast {
                // Found again only when asked for with nobody in it.
                t.cast_found = t.cast_found && !t.cast.is_empty();
            }
            let job = lanes.queue.push(jobs::Kind::Story, title, None, Work::Story { id: id.to_string() }, None, false);
            // A run whose job went without a word gives its marks back.
            t.halt("");
            t.run = Some(Run { what, todo: Vec::new(), done: 0, total: 0, soon: 0, job, now: String::new() });
        }
        t.enqueue(todo, soon);
        Ok(())
    })?;
    Ok(t)
}

/// Which beats a picture run is for when none are named: the undrawn; those
/// still showing a draft.
fn fits(what: What, b: &super::Beat) -> bool {
    match what {
        What::Draw => b.pics.is_empty(),
        What::Hires | What::Enlarge => b.pic().is_some_and(|p| p.kind == PicKind::Draft),
        What::Cast | What::Member | What::Beats => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_path_is_two_numbers() {
        assert_eq!(pic_name("12-3.jpg"), Some((12, 3, ".jpg")));
        assert_eq!(pic_name("12-3-t.jpg"), Some((12, 3, "-t.jpg")));
        for bad in ["12.jpg", "a-3.jpg", "1-2.png", "../1-2.jpg", "1-2-3.jpg", "story.json"] {
            assert_eq!(pic_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_run_with_no_beats_named_takes_the_ones_it_fits() {
        let p = |kind| super::super::Pic { n: 1, kind, width: 1, height: 1, seed: 1, ms: 1, hires: None, from: None };
        let bare = super::super::Beat::default();
        let draft = super::super::Beat { pics: vec![p(PicKind::Draft)], shown: 1, ..Default::default() };
        let hires = super::super::Beat { pics: vec![p(PicKind::Hires)], shown: 1, ..Default::default() };
        let on = |w| [&bare, &draft, &hires].map(|b| fits(w, b));
        assert_eq!(on(What::Draw), [true, false, false]);
        assert_eq!(on(What::Hires), [false, true, false]);
    }
}

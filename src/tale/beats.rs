//! A story cut for its narration: the lines a voice reads, when each word is
//! said, and the beats — the stretches one picture is held for. Pure.
//!
//! **The voice comes first and the pictures are laid over it.** A narrated
//! still in the Video tab is spoken a shot at a time with a pause after each;
//! at a picture every 3–4 s that would stop the reader every nine words. Here
//! whole sentences are read, and a picture may change in the middle of one.
//!
//! The voice models give no word times, so a word's time is its share of its
//! line's *measured* length by characters. A line is one or two sentences, so
//! the estimate starts again from a measured point every few seconds and the
//! error never adds up.

use crate::narration::{fit, split_after};
use serde::{Deserialize, Serialize};

/// What a beat aims for, in seconds (asked for: 3–4, an average).
pub const TARGET: f64 = 3.5;
/// Shorter than this a picture is a flicker.
const SHORTEST: f64 = 1.8;
/// The longest the cutter makes one; a held beat ([`HOLD`]) may be longer.
const LONGEST: f64 = 6.0;
/// The longest a picture is held when the writer says the moment goes on.
pub const HOLD: f64 = 8.0;
/// Sentences are read together up to this many characters: "No." alone is
/// read badly, and a longer line makes the word times inside it rougher.
const LINE_CHARS: usize = 90;
/// Silence after a line, and after a paragraph.
pub const LINE_GAP: f64 = 0.25;
pub const PARAGRAPH_GAP: f64 = 0.7;

/// One stretch the voice reads in one go.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Line {
    pub text: String,
    /// The last of its paragraph: a longer pause follows.
    #[serde(default)]
    pub ends: bool,
    /// Its WAV under the story's `voice/`, once read.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
    /// The WAV's length; 0 until read.
    #[serde(default)]
    pub seconds: f64,
}

/// `text` as lines, every word kept in order.
pub fn lines(text: &str) -> Vec<Line> {
    let mut out = Vec::new();
    for para in paragraphs(text) {
        let mut cur = String::new();
        let mut own: Vec<String> = Vec::new();
        for sentence in split_after(&para, &['.', '!', '?', '…']) {
            for part in fit(&sentence) {
                if !cur.is_empty() && cur.chars().count() + 1 + part.chars().count() > LINE_CHARS {
                    own.push(std::mem::take(&mut cur));
                }
                if !cur.is_empty() {
                    cur.push(' ');
                }
                cur.push_str(&part);
            }
        }
        if !cur.is_empty() {
            own.push(cur);
        }
        let n = own.len();
        out.extend(own.into_iter().enumerate().map(|(i, text)| Line { text, ends: i + 1 == n, ..Default::default() }));
    }
    out
}

/// Blank lines part paragraphs; a single newline does too, unless the text
/// has blank lines (then it is a hard wrap).
fn paragraphs(text: &str) -> Vec<String> {
    let text = text.replace("\r\n", "\n");
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut paras: Vec<String> = Vec::new();
    let mut cur = String::new();
    let blank = text.trim().lines().any(|l| l.trim().is_empty());
    for l in text.lines() {
        if l.trim().is_empty() || !blank {
            paras.push(squash(&cur));
            cur.clear();
        }
        cur.push(' ');
        cur.push_str(l);
    }
    paras.push(squash(&cur));
    paras.retain(|p| p.chars().any(char::is_alphanumeric));
    paras
}

/// One word of the narration and when it begins, in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub at: f64,
    /// How good a place it is to change the picture *before* this word: 0 the
    /// start of a paragraph, up to 3 mid-phrase.
    cost: f64,
}

/// Every word with its time, and the narration's length.
pub fn words(lines: &[Line]) -> (Vec<Word>, f64) {
    let mut out: Vec<Word> = Vec::new();
    let mut t = 0.0;
    let mut cost = 0.0;
    for l in lines {
        let ws: Vec<&str> = l.text.split_whitespace().collect();
        let total: usize = ws.iter().map(|w| weight(w)).sum::<usize>().max(1);
        let mut said = 0;
        for w in &ws {
            out.push(Word { text: w.to_string(), at: t + l.seconds * said as f64 / total as f64, cost });
            said += weight(w);
            cost = match w.trim_end_matches(['"', '\'', '”', '’', ')']).chars().last() {
                Some('.' | '!' | '?' | '…') => 0.3,
                Some(',' | ';' | ':' | '—' | '–') => 1.0,
                _ => 3.0,
            };
        }
        cost = if l.ends { 0.0 } else { 0.2 };
        t += l.seconds + if l.ends { PARAGRAPH_GAP } else { LINE_GAP };
    }
    (out, t)
}

/// A word's share of its line: its letters, the space, and the pause its
/// punctuation takes.
fn weight(w: &str) -> usize {
    let pause = match w.chars().last() {
        Some('.' | '!' | '?' | '…') => 6,
        Some(',' | ';' | ':') => 3,
        _ => 0,
    };
    w.chars().count() + 1 + pause
}

/// Where the beats begin, as indexes into `words`: the cuts whose lengths are
/// nearest [`TARGET`] and whose places are kindest, over the whole story at
/// once (a greedy cutter leaves a stub at the end of every paragraph).
pub fn cut(words: &[Word], total: f64) -> Vec<usize> {
    let n = words.len();
    if n == 0 {
        return Vec::new();
    }
    let at = |i: usize| if i < n { words[i].at } else { total };
    let mut best = vec![f64::INFINITY; n + 1];
    let mut from = vec![0usize; n + 1];
    best[0] = 0.0;
    for end in 1..=n {
        for start in (0..end).rev() {
            let len = at(end) - at(start);
            // One word may be longer than any beat should be; it is still one.
            if len > LONGEST && start + 1 < end {
                break;
            }
            let short = if len < SHORTEST { 12.0 } else { 0.0 };
            let place = if end < n { words[end].cost } else { 0.0 };
            let c = best[start] + (len - TARGET).powi(2) + place + short;
            if c < best[end] {
                best[end] = c;
                from[end] = start;
            }
        }
    }
    let mut cuts = Vec::new();
    let mut i = n;
    while i > 0 {
        i = from[i];
        cuts.push(i);
    }
    cuts.reverse();
    cuts
}

/// Where the beats begin when each paragraph is one. A paragraph too short to
/// be seen ("Yes?") shares its picture with the next, the last with the one
/// before; a long one is held for as long as it takes.
pub fn cut_paragraphs(words: &[Word], total: f64) -> Vec<usize> {
    let starts: Vec<usize> = (0..words.len()).filter(|&i| i == 0 || words[i].cost == 0.0).collect();
    let mut cuts: Vec<usize> = Vec::new();
    for (i, &s) in starts.iter().enumerate() {
        let short = cuts.last().is_some_and(|&c| words[s].at - words[c].at < SHORTEST);
        let stub = i > 0 && i + 1 == starts.len() && total - words[s].at < SHORTEST;
        if !short && !stub {
            cuts.push(s);
        }
    }
    cuts
}

/// The best place to split the beat holding words `a..b`: near its middle, at
/// the kindest word. `None` for one word.
pub fn middle(words: &[Word], a: usize, b: usize, end: f64) -> Option<usize> {
    let mid = (words.get(a)?.at + end) / 2.0;
    (a + 1..b.min(words.len())).min_by(|&x, &y| {
        let c = |i: usize| (words[i].at - mid).abs() + words[i].cost * 0.4;
        c(x).total_cmp(&c(y))
    })
}

/// Words `a..b` as text.
pub fn text(words: &[Word], a: usize, b: usize) -> String {
    let b = b.min(words.len());
    words[a.min(b)..b].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paragraph_is_one_beat_unless_it_is_a_flicker() {
        let mut ls = lines("It rained. It rained some more, all through the long afternoon and into the evening, on the lake.\n\nYes?\n\nThen it stopped.\n\nOh.");
        for l in &mut ls {
            l.seconds = if l.text.len() < 6 { 0.5 } else { 9.0 };
        }
        let (w, total) = words(&ls);
        let cuts = cut_paragraphs(&w, total);
        let said: Vec<String> = cuts.iter().enumerate().map(|(i, &a)| text(&w, a, cuts.get(i + 1).copied().unwrap_or(w.len()))).collect();
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].starts_with("It rained.") && said[0].ends_with("the lake."), "however long");
        assert_eq!(said[1], "Yes? Then it stopped. Oh.");
        assert!(cut_paragraphs(&[], 0.0).is_empty());
    }

    const STORY: &str = "Bob had wanted a boat since he was nine years old. On Saturday, with his savings in an \
        envelope, he drove down to the harbour and bought one. It was small, blue, and leaked a little.\n\n\
        “She's beautiful,” said Gary. He was lying. They packed sandwiches, two rods and far too much bait, and by \
        noon the shore was a thin green line behind them.";

    /// As read at about 15 characters a second.
    fn read(text: &str) -> Vec<Line> {
        let mut ls = lines(text);
        for l in &mut ls {
            l.seconds = l.text.chars().count() as f64 / 15.0;
        }
        ls
    }

    #[test]
    fn lines_keep_every_word_and_know_their_paragraph() {
        let ls = lines(STORY);
        let said: Vec<&str> = ls.iter().flat_map(|l| l.text.split_whitespace()).collect();
        assert_eq!(said, STORY.split_whitespace().collect::<Vec<_>>());
        assert_eq!(ls.iter().filter(|l| l.ends).count(), 2);
        assert!(ls.last().unwrap().ends);
        assert!(lines(" \n\n * \n").is_empty(), "nothing to say is no lines");
        assert_eq!(lines("One.\nTwo.").iter().filter(|l| l.ends).count(), 2);
        assert_eq!(lines("One\nstill one.\n\nTwo.").iter().filter(|l| l.ends).count(), 2, "a hard wrap");
    }

    #[test]
    fn words_go_forward_and_restart_on_each_lines_measured_time() {
        let ls = read(STORY);
        let (ws, total) = words(&ls);
        assert!(ws.windows(2).all(|w| w[0].at < w[1].at));
        assert!(ws.last().unwrap().at < total);
        let second = ls[0].text.split_whitespace().count();
        assert!((ws[second].at - (ls[0].seconds + LINE_GAP)).abs() < 1e-9);
    }

    #[test]
    fn beats_average_the_target_and_none_flickers() {
        let ls = read(&[STORY; 6].join("\n\n"));
        let (ws, total) = words(&ls);
        let cuts = cut(&ws, total);
        assert_eq!(cuts[0], 0);
        assert!(cuts.windows(2).all(|c| c[0] < c[1]));
        let ends = cuts.iter().skip(1).map(|&i| ws[i].at).chain([total]);
        let lens: Vec<f64> = cuts.iter().zip(ends).map(|(&i, e)| e - ws[i].at).collect();
        let mean = lens.iter().sum::<f64>() / lens.len() as f64;
        assert!((3.0..=4.2).contains(&mean), "{mean}");
        assert!(lens.iter().all(|l| (SHORTEST..=LONGEST).contains(l)), "{lens:?}");
        assert!(cut(&[], 0.0).is_empty());
    }

    #[test]
    fn a_split_lands_inside_the_beat() {
        let (ws, total) = words(&read(STORY));
        let m = middle(&ws, 0, 10, ws[10].at).unwrap();
        assert!((1..10).contains(&m));
        assert_eq!(middle(&ws, 3, 4, total), None, "one word can't be split");
        assert_eq!(text(&ws, 0, 3), "Bob had wanted");
    }
}

//! Splitting recordings that ran all day into a piece for each session.
//!
//! A recorder left running, an ATEM Mini Extreme ISO above all, writes one file per
//! input for the whole day. Where each session starts and ends in those files is worked
//! out from up to four things. Each is optional, and they are weighed together:
//!
//! - **the clock**: the recording's start (its timecode or creation time, or one set by
//!   hand) puts each session's slot in the schedule at a place in the file. Everything
//!   else only moves an edge within a window around that place;
//! - **the sound**: a changeover is a stretch in which no one talks;
//! - **the picture**, in a box of a chosen file (the slides input, or the programme with
//!   its background art): a holding slide on screen, and the moment the picture in the
//!   box changes outright;
//! - **the words**: tesseract reads a box (a title card, a lower third, the art behind the
//!   speaker), and words of a session's title or speakers show that session is on.
//!
//! Every file recorded with the one looked at (the same space, started within a few
//! seconds of it) is cut at the same times. Nothing is cut until asked, an edge set by
//! hand is kept when the rest is found again, and the recordings themselves are never
//! changed: the pieces are new files, and a piece made again sets the one before aside.

use crate::db::{self, f, i, s};
use crate::jobs::{self, Job};
use crate::{dsp, finish, keep, scheme, storage, talks, Ctx};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// A session's slot, in seconds from the start of the recording.
#[derive(Debug, Clone)]
pub struct Slot {
    pub session_id: i64,
    pub start: i64,
    pub end: i64,
    /// the words of its title and speakers that tell it from the other sessions of the day
    pub words: Vec<String>,
}

/// What was measured in a recording.
#[derive(Debug, Default, Clone)]
pub struct Signals {
    /// the recording's length, in seconds
    pub len: i64,
    /// the loudness of each second, in dB; empty where nothing was listened to
    pub levels: Vec<f32>,
    /// seconds between two looks at the picture
    pub step: i64,
    /// for each look: how far the box changed since the look before (0–255)
    pub change: Vec<f32>,
    /// for each look: a holding slide in the box
    pub held: Vec<bool>,
    /// what was read on screen, and when
    pub words: Vec<(i64, String)>,
}

#[derive(Debug, Clone)]
pub struct Opt {
    /// a second at or under this is quiet
    pub quiet_db: f64,
    /// a second this far under the recording's usual speaking level is quiet too
    pub rel_db: f64,
    /// the shortest stretch without talk that is a changeover
    pub min_gap: i64,
    /// how far either side of its time in the schedule a changeover is looked for
    pub search: i64,
    /// how far the box must change at once to be a new picture
    pub change: f64,
    /// seconds kept either side of a piece
    pub handle: i64,
    /// the shortest piece
    pub min_piece: i64,
}

impl Opt {
    pub fn of(st: &Value) -> Opt {
        let n = |k: &str, d: f64| st[k].as_f64().unwrap_or(d);
        Opt {
            quiet_db: n("quiet_db", -50.0),
            rel_db: n("rel_db", 25.0),
            min_gap: n("min_gap", 20.0) as i64,
            search: n("search", 900.0) as i64,
            change: n("change", 30.0),
            handle: n("handle", 5.0) as i64,
            min_piece: n("min_piece", 300.0) as i64,
        }
    }
}

/// A session's piece of the recording, in seconds from its start, and how each edge
/// was found: clock, sound, holding slide, picture, words, recording edge or hand.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub session_id: i64,
    pub start: i64,
    pub end: i64,
    pub start_by: String,
    pub end_by: String,
    pub notes: Vec<String>,
}

/// A piece shorter than this is the edge of a session that is in another recording, and
/// is not cut.
pub const SHORTEST: i64 = 60;

/// A stretch in which no one talks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gap {
    pub a: i64,
    pub b: i64,
    /// a holding slide was on screen for most of it
    pub held: bool,
}

/// The stretches without talk: quiet seconds and seconds with a holding slide on screen,
/// with blips of up to three seconds bridged, at least `min_gap` long.
pub fn gaps(sig: &Signals, o: &Opt) -> Vec<Gap> {
    let n = sig.len.max(0) as usize;
    let mut loud: Vec<f32> = sig.levels.iter().copied().filter(|v| *v > o.quiet_db as f32).collect();
    loud.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // the usual level of speech: three quarters of the way up the seconds that are not silent
    let usual = loud.get(loud.len() * 3 / 4).copied().map(|v| v as f64);
    let held_at = |t: usize| sig.step > 0 && sig.held.get(t / sig.step as usize).copied().unwrap_or(false);
    let quiet_at = |t: usize| match sig.levels.get(t) {
        Some(v) => (*v as f64) <= o.quiet_db || usual.map(|u| (*v as f64) <= u - o.rel_db).unwrap_or(false),
        None => false,
    };
    let off: Vec<bool> = (0..n).map(|t| quiet_at(t) || held_at(t)).collect();
    let mut out = Vec::new();
    let mut t = 0;
    while t < n {
        if !off[t] {
            t += 1;
            continue;
        }
        let a = t;
        let mut b = t;
        let mut k = t;
        while k < n {
            if off[k] {
                b = k;
                k += 1;
            } else if k - b <= 3 {
                k += 1;
            } else {
                break;
            }
        }
        if (b - a + 1) as i64 >= o.min_gap {
            let held = (a..=b).filter(|x| held_at(*x)).count() * 2 > b - a + 1;
            out.push(Gap { a: a as i64, b: b as i64 + 1, held });
        }
        t = b + 1;
    }
    out
}

/// The moments the picture in the box changed outright, in seconds.
pub fn cuts(sig: &Signals, o: &Opt) -> Vec<i64> {
    let mut out: Vec<i64> = sig.change.iter().enumerate().skip(1).filter(|(_, v)| **v as f64 >= o.change).map(|(k, _)| k as i64 * sig.step).collect();
    // a holding slide that comes or goes is a new picture whatever it measured
    for k in 1..sig.held.len() {
        if sig.held[k] != sig.held[k - 1] {
            out.push(k as i64 * sig.step);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The words of a title and its speakers worth reading for: four letters or more, and
/// not one of the common ones.
pub fn words_of(title: &str, speakers: &str) -> Vec<String> {
    const COMMON: &[&str] = &["with", "from", "your", "that", "this", "what", "when", "into", "about", "their", "there", "using", "build", "building", "panel", "talk", "keynote", "session", "break", "lunch", "coffee", "welcome"];
    let mut out: Vec<String> = format!("{title} {speakers}")
        .split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.chars().count() >= 4 && !COMMON.contains(&w.as_str()))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Which slot each reading points at: the one with the most of its own words in it, two
/// different ones at least (a single word, however long, turns up in other talks' slides),
/// and only where no other slot has as many.
pub fn readings(sig: &Signals, slots: &[Slot]) -> Vec<(i64, usize)> {
    // a word every session shares tells nothing
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for sl in slots {
        for w in &sl.words {
            *seen.entry(w.as_str()).or_default() += 1;
        }
    }
    let mut out = Vec::new();
    for (t, text) in &sig.words {
        let read: HashSet<String> = text.split(|c: char| !c.is_alphanumeric()).map(|w| w.to_lowercase()).collect();
        let score = |sl: &Slot| -> (usize, usize) {
            let hit: Vec<&String> = sl.words.iter().filter(|w| seen.get(w.as_str()) == Some(&1) && read.contains(*w)).collect();
            (hit.len(), hit.iter().map(|w| if w.chars().count() >= 7 { 2 } else { 1 }).sum())
        };
        let mut best: Vec<(usize, usize)> = slots.iter().enumerate().map(|(k, sl)| (score(sl), k)).filter(|((n, _), _)| *n >= 2).map(|((_, sc), k)| (sc, k)).collect();
        best.sort_by_key(|b| std::cmp::Reverse(b.0));
        match best.as_slice() {
            [(a, k), (b, _), ..] if a > b => out.push((*t, *k)),
            [(_, k)] => out.push((*t, *k)),
            _ => {}
        }
    }
    out
}

/// One changeover: where the piece before it ends and the piece after it starts, and how
/// that was found. `want`: the time the schedule gives; `lo`..`hi`: where it may be.
fn changeover(want: i64, lo: i64, hi: i64, gaps: &[Gap], cuts: &[i64], o: &Opt) -> Option<(i64, i64, String)> {
    if hi <= lo {
        return None;
    }
    // the best stretch without talk: long, held, and near where the schedule puts it
    let pick = gaps
        .iter()
        .filter(|g| g.b > lo && g.a < hi)
        .map(|g| {
            let (a, b) = (g.a.max(lo), g.b.min(hi));
            let mid = (a + b) / 2;
            let score = ((b - a).min(600) as f64) / 60.0 + if g.held { 3.0 } else { 0.0 } - ((mid - want).abs() as f64) / 300.0;
            (score, g.a, g.b, g.held)
        })
        .max_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    // a new picture close to an edge is where that edge is, to the look
    let near = |t: i64, lo: i64, hi: i64| cuts.iter().copied().filter(|c| *c >= lo && *c <= hi).min_by_key(|c| (c - t).abs());
    if let Some((_, a, b, held)) = pick {
        let how = if held { "holding slide" } else { "sound" };
        let (end, end_pic) = match near(a, a - 15, a + 15) { Some(c) => (c, true), None => (a, false) };
        let (start, start_pic) = match near(b, b - 15, b + 15) { Some(c) => (c, true), None => (b, false) };
        let by = if end_pic || start_pic { format!("{how}, picture") } else { how.to_string() };
        return Some(((end + o.handle).min(start.max(end)), (start - o.handle).max(end), by));
    }
    near(want, lo, hi).map(|c| (c, c, "picture".to_string()))
}

/// Where each session is in the recording. `hand`: edges set by hand, by session.
pub fn plan(slots: &[Slot], sig: &Signals, o: &Opt, hand: &HashMap<i64, (Option<i64>, Option<i64>)>) -> Vec<Piece> {
    let len = sig.len;
    let mut slots: Vec<&Slot> = slots.iter().filter(|sl| sl.end.min(len) - sl.start.max(0) >= 60).collect();
    slots.sort_by_key(|sl| (sl.start, sl.session_id));
    let (gs, cs) = (gaps(sig, o), cuts(sig, o));
    let owned: Vec<Slot> = slots.iter().map(|s| (*s).clone()).collect();
    let read = readings(sig, &owned);
    // when each session was last and first read on screen
    let seen = |k: usize| {
        let ts: Vec<i64> = read.iter().filter(|(_, x)| *x == k).map(|(t, _)| *t).collect();
        (ts.iter().min().copied(), ts.iter().max().copied())
    };
    let mut pieces: Vec<Piece> = slots
        .iter()
        .map(|sl| Piece { session_id: sl.session_id, start: sl.start, end: sl.end, start_by: "clock".into(), end_by: "clock".into(), notes: vec![] })
        .collect();
    for k in 0..=slots.len() {
        let before = k.checked_sub(1).map(|j| slots[j]);
        let after = slots.get(k).copied();
        let want = match (before, after) {
            (Some(p), Some(n)) if p.end <= n.start => (p.end + n.start) / 2,
            (Some(_), Some(n)) => n.start,
            (Some(p), None) => p.end,
            (None, Some(n)) => n.start,
            (None, None) => continue,
        };
        let mut lo = (want - o.search).max(before.map(|p| p.start + o.min_piece).unwrap_or(0)).max(0);
        let mut hi = (want + o.search).min(after.map(|n| n.end - o.min_piece).unwrap_or(len)).min(len);
        // a session still read on screen has not ended; one already read has begun
        let mut by_words = false;
        let mut first_read = None;
        if let Some(j) = k.checked_sub(1) {
            if let (_, Some(last)) = seen(j) {
                if last > lo && last < hi {
                    lo = last;
                    by_words = true;
                }
            }
        }
        if after.is_some() {
            if let (Some(first), _) = seen(k) {
                if first < hi && first > lo {
                    hi = first;
                    first_read = Some(first);
                    by_words = true;
                }
            }
        }
        let found = changeover(want, lo, hi, &gs, &cs, o);
        let (end, mut start, mut by) = match found {
            Some(x) => x,
            None if by_words => (lo + o.handle, hi - o.handle, "words".to_string()),
            None => (before.map(|p| p.end).unwrap_or(0), after.map(|n| n.start).unwrap_or(len), "clock".to_string()),
        };
        // a stretch without talk that runs on after the next session is read on screen ends there
        if let Some(first) = first_read {
            start = start.min(first);
        }
        if by_words && by != "words" {
            by = format!("{by}, words");
        }
        if k > 0 {
            let p = &mut pieces[k - 1];
            p.end = end.clamp(p.start + 1, len);
            p.end_by = by.clone();
        }
        if k < slots.len() {
            let n = &mut pieces[k];
            n.start = start.clamp(0, len);
            n.start_by = by;
        }
    }
    for (k, p) in pieces.iter_mut().enumerate() {
        if let Some((a, b)) = hand.get(&p.session_id) {
            if let Some(a) = a {
                p.start = (*a).clamp(0, len);
                p.start_by = "hand".into();
            }
            if let Some(b) = b {
                p.end = (*b).clamp(0, len);
                p.end_by = "hand".into();
            }
        }
        if p.start <= o.handle {
            p.start = 0;
            p.notes.push("starts with the recording: the session may have begun before it".into());
            p.start_by = "recording edge".into();
        }
        if p.end >= len - o.handle {
            p.end = len;
            p.notes.push("runs to the end of the recording: the session may have gone on after it".into());
            p.end_by = "recording edge".into();
        }
        if p.end <= p.start {
            p.notes.push("no room left for it between the sessions either side: set it by hand".into());
            p.end = p.start;
        } else if p.end - p.start < SHORTEST {
            p.notes.push(format!("only {} s of it is in this recording: no piece is cut for it", p.end - p.start));
        }
        // the words on screen inside a piece point at another session
        let other: Vec<usize> = read.iter().filter(|(t, x)| *t > p.start + 60 && *t < p.end - 60 && *x != k).map(|(_, x)| *x).collect();
        if other.len() >= 2 {
            let names: Vec<String> = other.iter().map(|x| slots[*x].session_id.to_string()).collect::<HashSet<_>>().into_iter().collect();
            p.notes.push(format!("the words on screen inside it point at another session ({}): look", names.join(", ")));
        }
    }
    pieces
}

// ------------------------------------------------------------------ measuring

/// The recordings made together with `lead`: the same space, started within `within`
/// seconds of it, the lead first.
fn together(c: &rusqlite::Connection, lead: &Value, within: i64) -> Result<Vec<Value>> {
    let start = finish::start_of(lead).ok_or_else(|| anyhow!("{} has no start time: set one under Recordings", s(lead, "file_name")))?;
    let mut out = vec![lead.clone()];
    for a in db::q(
        c,
        "SELECT * FROM assets WHERE show_id=? AND space_id IS ? AND id<>? AND kind IN ('video','audio') AND status NOT IN ('duplicate','excluded','replaced')",
        &[lead["show_id"].clone(), lead["space_id"].clone(), lead["id"].clone()],
    )? {
        if finish::start_of(&a).map(|t| (t - start).num_seconds().abs() <= within).unwrap_or(false) {
            out.push(a);
        }
    }
    Ok(out)
}

/// The kind of picture a recording holds (programme, camera, slides, audio), from its type.
fn content(c: &rusqlite::Connection, a: &Value) -> String {
    db::one(c, "SELECT content FROM recording_types WHERE id=?", &[a["type_id"].clone()]).ok().flatten().map(|t| s(&t, "content")).unwrap_or_default()
}

/// The sessions of the recording's space and day, as slots in it.
fn slots_of(c: &rusqlite::Connection, lead: &Value) -> Result<Vec<Slot>> {
    let start = finish::start_of(lead).ok_or_else(|| anyhow!("no start time"))?;
    let date = start.date().format("%Y-%m-%d").to_string();
    let t0 = talks::sod(&start.time().format("%H:%M:%S").to_string()).unwrap_or(0);
    let rows = db::q(c, "SELECT * FROM sessions WHERE show_id=? AND space_id IS ? AND date=? ORDER BY start_time, id", &[lead["show_id"].clone(), lead["space_id"].clone(), json!(date)])?;
    Ok(rows
        .iter()
        .filter_map(|se| {
            let (a, b) = (talks::sod(&s(se, "start_time"))?, talks::sod(&s(se, "end_time"))?);
            Some(Slot { session_id: i(se, "id")?, start: a - t0, end: b - t0, words: words_of(&s(se, "title"), &s(se, "speakers")) })
        })
        .collect())
}

/// A box of the frame by its name (a box of the show's set-up), or the whole frame.
fn box_of(show: &Value, a: &Value, name: &str) -> Option<finish::Win> {
    if name.is_empty() {
        return None;
    }
    finish::windows_of(show, i(a, "width").unwrap_or(0), i(a, "height").unwrap_or(0)).into_iter().find(|w| w.name.eq_ignore_ascii_case(name) || w.content.eq_ignore_ascii_case(name))
}

fn crop(w: &Option<finish::Win>) -> String {
    w.as_ref().map(|w| format!("crop={}:{}:{}:{},", w.w, w.h, w.x, w.y)).unwrap_or_default()
}

/// Read the words in a box of one frame, with tesseract.
fn read_frame(path: &Path, at: i64, w: &Option<finish::Win>, lang: &str, tmp: &Path) -> Result<String> {
    let out = crate::tool_cmd("ffmpeg")?
        .args(["-hide_banner", "-nostdin", "-v", "error", "-y", "-ss", &at.to_string(), "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-vf", &format!("{}scale=iw*2:ih*2:flags=bicubic,format=gray", crop(w))])
        .arg(tmp)
        .output()?;
    if !out.status.success() || !tmp.is_file() {
        bail!("no frame at {at} s");
    }
    let t = crate::tool_cmd("tesseract")?.arg(tmp).args(["stdout", "-l", lang, "--psm", "6"]).stderr(std::process::Stdio::null()).output()?;
    Ok(String::from_utf8_lossy(&t.stdout).split_whitespace().collect::<Vec<_>>().join(" "))
}

fn st_of(show: &Value) -> Value {
    finish::section(show, "split")
}

/// Find where each session is in a recording that ran all day, and in the ones recorded
/// with it. Writes the plan; cuts nothing.
pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let lead_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let (show, group, slots, look, hear, holds, before) = {
        let c = ctx.db();
        let lead = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(lead_id)], "recording")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[lead["show_id"].clone()], "show")?;
        let st = st_of(&show);
        let group = together(&c, &lead, st["together_s"].as_i64().unwrap_or(5))?;
        let slots = slots_of(&c, &lead)?;
        let pick = |want: &str, video: bool| -> Option<(Value, PathBuf)> {
            let mut order: Vec<&Value> = group.iter().filter(|a| !video || s(a, "kind") == "video").collect();
            order.sort_by_key(|a| (content(&c, a) != want, i(a, "id") != Some(lead_id)));
            order.into_iter().find_map(|a| storage::readable(&c, a).ok().flatten().map(|p| (a.clone(), p)))
        };
        let look = pick(&s(&st, "look"), true);
        let hear = pick(&s(&st, "hear"), false).filter(|(a, _)| !s(a, "acodec").is_empty());
        let holds: Vec<PathBuf> = db::q(&c, "SELECT path FROM graphics WHERE show_id=? AND role='holding' ORDER BY id", &[show["id"].clone()])?.iter().map(|g| PathBuf::from(s(g, "path"))).filter(|p| p.is_file()).collect();
        let before = db::one(&c, "SELECT detail FROM outputs WHERE kind='split_plan' AND asset_id=?", &[json!(lead_id)])?.map(|o| o["detail"].clone());
        (show, group, slots, look, hear, holds, before)
    };
    if slots.is_empty() {
        bail!("no session of this space is in the schedule on the day this recording started");
    }
    let st = st_of(&show);
    let o = Opt::of(&st);
    let lead = &group[0];
    let len = f(lead, "duration").unwrap_or(0.0).round() as i64;
    if len <= 0 {
        bail!("the recording's length is not known: inspect it first");
    }
    let mut sig = Signals { len, step: st["step"].as_i64().unwrap_or(2).max(1), ..Default::default() };
    let mut used = json!({});
    // the sound
    if let Some((a, path)) = &hear {
        let mut tick = |secs: usize| {
            jobs::progress(ctx, job.id, 0.4 * (secs as f64 / len as f64).min(1.0), &format!("listening to {}", s(a, "file_name")));
            !ctx.cancelled(job.id)
        };
        let key = format!("{}-{}", i(a, "id").unwrap_or(0), i(a, "size").unwrap_or(0));
        sig.levels = talks::cached(&ctx.data_dir.join("levels").join(format!("{key}.lv")), || dsp::levels(path, &mut tick), |v: &f32| v.to_le_bytes(), f32::from_le_bytes)?;
        used["hear"] = json!(s(a, "file_name"));
    }
    if ctx.cancelled(job.id) {
        bail!("stopped");
    }
    // the picture
    if let Some((a, path)) = &look {
        jobs::progress(ctx, job.id, 0.45, &format!("looking at {}", s(a, "file_name")));
        let w = box_of(&show, a, &s(&st, "box"));
        let looks = talks::thumbs(path, &format!("fps=1/{},{}", sig.step, crop(&w)), true, None)?;
        sig.change = std::iter::once(0.0).chain(looks.windows(2).map(|p| p[0].iter().zip(&p[1]).map(|(x, y)| (x - y).abs()).sum::<f32>() / p[0].len().max(1) as f32)).collect();
        if !holds.is_empty() {
            let refs = talks::holding_refs(&holds);
            let m = finish::settings(&show)["talks"]["hold_match"].as_f64().unwrap_or(25.0);
            sig.held = looks.iter().map(|x| refs.iter().any(|r| r.iter().zip(x).map(|(a, b)| (a - b).abs() as f64).sum::<f64>() / (x.len().max(1) as f64) < m)).collect();
        }
        used["look"] = json!(s(a, "file_name"));
        used["box"] = json!(w.map(|w| w.name).unwrap_or_else(|| "the whole frame".into()));
    }
    if ctx.cancelled(job.id) {
        bail!("stopped");
    }
    // the words
    if st["ocr"].as_bool().or_else(|| st["ocr"].as_i64().map(|v| v != 0)).unwrap_or(false) {
        let (a, path) = look.as_ref().ok_or_else(|| anyhow!("words are to be read, but no recording of the group has a picture that can be read"))?;
        if crate::tool("tesseract").is_none() {
            bail!("words are to be read, but tesseract is not installed: brew install tesseract, or turn reading words off");
        }
        let w = box_of(&show, a, &s(&st, "ocr_box"));
        let every = st["ocr_every"].as_i64().unwrap_or(30).max(5);
        let lang = Some(s(&st, "lang")).filter(|l| !l.is_empty()).unwrap_or_else(|| "eng".into());
        let tmp = ctx.data_dir.join("tmp").join(format!("split-{}.png", job.id));
        std::fs::create_dir_all(tmp.parent().unwrap_or(Path::new(".")))?;
        let mut t = every / 2;
        while t < len {
            jobs::progress(ctx, job.id, 0.6 + 0.35 * t as f64 / len as f64, &format!("reading the words at {}", talks::hms(t)));
            if ctx.cancelled(job.id) {
                bail!("stopped");
            }
            if let Ok(text) = read_frame(path, t, &w, &lang, &tmp) {
                if !text.is_empty() {
                    sig.words.push((t, text));
                }
            }
            t += every;
        }
        let _ = std::fs::remove_file(&tmp);
        used["words_read"] = json!(sig.words.len());
    }
    // edges set by hand before are kept
    let mut hand: HashMap<i64, (Option<i64>, Option<i64>)> = HashMap::new();
    for p in before.as_ref().and_then(|b| b["pieces"].as_array().cloned()).unwrap_or_default() {
        let (a, b) = ((s(&p, "start_by") == "hand").then(|| i(&p, "start")).flatten(), (s(&p, "end_by") == "hand").then(|| i(&p, "end")).flatten());
        if a.is_some() || b.is_some() {
            hand.insert(i(&p, "session_id").unwrap_or(0), (a, b));
        }
    }
    let pieces = plan(&slots, &sig, &o, &hand);
    let gaps_n = gaps(&sig, &o).len();
    let cuts_n = cuts(&sig, &o).len();
    let detail = json!({
        "pieces": pieces.iter().map(piece_json).collect::<Vec<_>>(),
        "group": group.iter().map(|a| json!({"id": a["id"], "name": a["file_name"]})).collect::<Vec<_>>(),
        "len": len, "start": finish::start_of(lead).map(|t| t.format("%Y-%m-%dT%H:%M:%S").to_string()),
        "used": used, "gaps": gaps_n, "cuts": cuts_n,
    });
    let c = ctx.db();
    finish::put_output(&c, i(&show, "id").unwrap_or(0), Some(lead_id), None, "split_plan", "", None, "done", None, detail)?;
    Ok(())
}

fn piece_json(p: &Piece) -> Value {
    json!({"session_id": p.session_id, "start": p.start, "end": p.end, "start_by": p.start_by, "end_by": p.end_by, "notes": p.notes})
}

/// Set one piece's edges by hand (seconds from the start of the recording; null: as found).
pub fn set_piece(c: &rusqlite::Connection, lead_id: i64, session_id: i64, start: Option<i64>, end: Option<i64>) -> Result<Value> {
    let row = db::must(c, "SELECT * FROM outputs WHERE kind='split_plan' AND asset_id=?", &[json!(lead_id)], "split plan")?;
    let mut d = row["detail"].clone();
    let len = i(&d, "len").unwrap_or(i64::MAX);
    let ps = d["pieces"].as_array_mut().ok_or_else(|| anyhow!("the plan has no pieces"))?;
    let p = ps.iter_mut().find(|p| i(p, "session_id") == Some(session_id)).ok_or_else(|| anyhow!("that session is not in this recording's plan"))?;
    if let Some(a) = start {
        p["start"] = json!(a.clamp(0, len));
        p["start_by"] = json!("hand");
    }
    if let Some(b) = end {
        p["end"] = json!(b.clamp(0, len));
        p["end_by"] = json!("hand");
    }
    if i(p, "end") <= i(p, "start") {
        bail!("the end must come after the start");
    }
    db::exec(c, "UPDATE outputs SET detail=? WHERE id=?", &[d.clone(), row["id"].clone()])?;
    Ok(d)
}

// ------------------------------------------------------------------ cutting

/// Make the pieces: every recording of the group cut at the plan's times, each into the
/// show's split folder. The pieces are copied out of the file as it was recorded (no
/// new encode), so a piece starts at the key frame at or before its start.
pub fn make(ctx: &Ctx, job: &Job) -> Result<()> {
    let lead_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let (show, plan, work) = {
        let c = ctx.db();
        let lead = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(lead_id)], "recording")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[lead["show_id"].clone()], "show")?;
        let plan = db::must(&c, "SELECT detail FROM outputs WHERE kind='split_plan' AND asset_id=?", &[json!(lead_id)], "split plan: find the sessions first")?["detail"].clone();
        let root = storage::work_root(&c, &show)?.ok_or_else(|| anyhow!("no storage location of this show is mounted on this machine to write to"))?;
        let mut work = Vec::new();
        for g in plan["group"].as_array().cloned().unwrap_or_default() {
            let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[g["id"].clone()], "recording")?;
            let src = storage::readable(&c, &a)?.ok_or_else(|| anyhow!("no copy of {} can be read from this machine", s(&a, "file_name")))?;
            let tok = scheme::made_from(&c, &a, &show)?;
            let folder = root.join(scheme::render(&s(&st_of(&show), "folder"), &tok));
            for p in plan["pieces"].as_array().cloned().unwrap_or_default() {
                let se = db::one(&c, "SELECT * FROM sessions WHERE id=?", &[p["session_id"].clone()])?.unwrap_or(json!({}));
                work.push((a.clone(), src.clone(), folder.clone(), tok.get("stem").cloned().unwrap_or_default(), p, se));
            }
        }
        (show, plan, work)
    };
    let start = plan["start"].as_str().and_then(finish::parse_ts);
    let show_id = i(&show, "id").unwrap_or(0);
    let mut failed = Vec::new();
    for (k, (a, src, folder, stem, p, se)) in work.iter().enumerate() {
        jobs::progress(ctx, job.id, k as f64 / work.len().max(1) as f64, &format!("cutting {} for {}", s(a, "file_name"), s(se, "title")));
        if ctx.cancelled(job.id) {
            bail!("stopped");
        }
        let (from, to) = (i(p, "start").unwrap_or(0), i(p, "end").unwrap_or(0));
        if to - from < SHORTEST {
            continue;
        }
        let at = start.map(|t| (t + chrono::Duration::seconds(from)).format("%H%M").to_string()).unwrap_or_else(|| talks::hms(from).replace(':', ""));
        let ext = src.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "mov".into());
        let name = crate::handoff::safe(&format!("{stem} - {at} {}", s(se, "title")));
        let dst = folder.join(format!("{name}.{ext}"));
        let res = cut(src, from, to - from, &dst);
        let c = ctx.db();
        match res {
            Ok(put) => {
                let mut d = json!({"start": from, "end": to, "start_by": p["start_by"], "end_by": p["end_by"], "lead": lead_id});
                if let Some(said) = put.said(&name) {
                    d["note"] = json!(said);
                }
                finish::put_output(&c, show_id, i(a, "id"), i(p, "session_id"), "split", "", Some(dst.to_string_lossy().to_string()), "done", None, d)?;
            }
            Err(e) => {
                failed.push(format!("{}: {e}", dst.file_name().unwrap_or_default().to_string_lossy()));
                finish::put_output(&c, show_id, i(a, "id"), i(p, "session_id"), "split", "", None, "failed", Some(&e.to_string()), json!({"start": from, "end": to}))?;
            }
        }
    }
    if !failed.is_empty() {
        bail!("{} of {} pieces could not be made: {}", failed.len(), work.len(), failed.join("; "));
    }
    Ok(())
}

/// Copy `len` seconds from `from` out of `src` into `dst`, never over a different file
/// that is there: that one is set aside.
fn cut(src: &Path, from: i64, len: i64, dst: &Path) -> Result<keep::Put> {
    std::fs::create_dir_all(dst.parent().unwrap_or(Path::new(".")))?;
    let ext = dst.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    let part = dst.with_file_name(format!(".{}.part.{ext}", dst.file_stem().unwrap_or_default().to_string_lossy()));
    let mut cmd = crate::tool_cmd("ffmpeg")?;
    cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-y", "-ss", &from.to_string(), "-i"]).arg(src).args(["-t", &len.to_string(), "-map", "0", "-c", "copy", "-avoid_negative_ts", "make_zero"]);
    if matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v") {
        cmd.args(["-movflags", "+faststart"]);
    }
    let out = cmd.arg(&part).output()?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&part);
        bail!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("failed"));
    }
    Ok(keep::replace(&part, dst)?)
}

// ------------------------------------------------------------------ the API

use crate::api::{R, S};
use axum::extract::{Path as UrlPath, State};
use axum::routing::{get, post, put};
use axum::{Json, Router};

pub fn routes() -> Router<std::sync::Arc<Ctx>> {
    Router::new()
        .route("/api/shows/{id}/split", get(list))
        .route("/api/assets/{id}/split", post(queue))
        .route("/api/assets/{id}/split/piece", put(piece))
}

/// The recordings that run across two sessions or more, grouped with the ones made with
/// them, each with its plan and the pieces made from it.
async fn list(State(c): S, UrlPath(id): UrlPath<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let st = st_of(&show);
    let within = st["together_s"].as_i64().unwrap_or(5);
    let mut assets = db::q(
        &conn,
        "SELECT * FROM assets WHERE show_id=? AND kind IN ('video','audio') AND space_id IS NOT NULL AND status NOT IN ('duplicate','excluded','replaced') ORDER BY space_id, rec_start, id",
        &[json!(id)],
    )?;
    assets.retain(|a| finish::start_of(a).is_some() && f(a, "duration").unwrap_or(0.0) > 0.0);
    let mut groups: Vec<Vec<Value>> = Vec::new();
    for a in assets {
        let t = finish::start_of(&a);
        match groups.iter_mut().find(|g| g[0]["space_id"] == a["space_id"] && finish::start_of(&g[0]).zip(t).map(|(x, y)| (x - y).num_seconds().abs() <= within).unwrap_or(false)) {
            Some(g) => g.push(a),
            None => groups.push(vec![a]),
        }
    }
    let look = s(&st, "look");
    let mut out = Vec::new();
    for mut g in groups {
        // the one looked at leads, unless a plan was made with another
        let planned = g.iter().position(|a| db::one(&conn, "SELECT id FROM outputs WHERE kind='split_plan' AND asset_id=?", &[a["id"].clone()]).ok().flatten().is_some());
        match planned {
            Some(k) => g.swap(0, k),
            None => g.sort_by_key(|a| (s(a, "kind") != "video", content(&conn, a) != look, i(a, "id"))),
        }
        let lead = &g[0];
        let len = f(lead, "duration").unwrap_or(0.0) as i64;
        let slots: Vec<Slot> = slots_of(&conn, lead)?.into_iter().filter(|sl| sl.end.min(len) - sl.start.max(0) >= 60).collect();
        if slots.len() < 2 {
            continue;
        }
        let plan = db::one(&conn, "SELECT * FROM outputs WHERE kind='split_plan' AND asset_id=?", &[lead["id"].clone()])?;
        let ids: Vec<Value> = g.iter().map(|a| a["id"].clone()).collect();
        let made = db::q(&conn, &format!("SELECT id, asset_id, session_id, path, status, error, detail, at FROM outputs WHERE kind='split' AND asset_id IN ({})", vec!["?"; ids.len()].join(",")), &ids)?;
        out.push(json!({
            "lead": {"id": lead["id"], "name": lead["file_name"], "space_id": lead["space_id"], "start": finish::start_of(lead).map(|t| t.format("%Y-%m-%dT%H:%M:%S").to_string()), "duration": lead["duration"]},
            "members": g.iter().map(|a| json!({"id": a["id"], "name": a["file_name"], "content": content(&conn, a), "kind": a["kind"]})).collect::<Vec<_>>(),
            "sessions": slots.iter().map(|sl| sl.session_id).collect::<Vec<_>>(),
            "plan": plan, "made": made,
        }));
    }
    Ok(Json(json!({"groups": out, "settings": st, "tesseract": crate::tool("tesseract").is_some()})))
}

/// Find the sessions in a recording (`make`: false), or cut the pieces (`make`: true).
async fn queue(State(c): S, UrlPath(id): UrlPath<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let a = db::must(&conn, "SELECT * FROM assets WHERE id=?", &[json!(id)], "recording")?;
    let make = body["make"].as_bool().unwrap_or(false);
    let (kind, what) = if make { ("split_make", "cut the sessions out of") } else { ("split", "find the sessions in") };
    let job = jobs::enqueue(&conn, kind, i(&a, "show_id").unwrap_or(0), Some(id), None, None, &format!("{what} {}", s(&a, "file_name")))?;
    Ok(Json(json!({"job": job})))
}

/// Set a piece's start or end by hand, as a time of day ("" leaves it as it is).
async fn piece(State(c): S, UrlPath(id): UrlPath<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let plan = db::must(&conn, "SELECT detail FROM outputs WHERE kind='split_plan' AND asset_id=?", &[json!(id)], "split plan")?["detail"].clone();
    let t0 = plan["start"].as_str().and_then(finish::parse_ts).ok_or_else(|| anyhow!("the plan has no start time"))?;
    let base = talks::sod(&t0.time().format("%H:%M:%S").to_string()).unwrap_or(0);
    let at = |k: &str| -> anyhow::Result<Option<i64>> {
        let v = s(&body, k);
        if v.trim().is_empty() {
            return Ok(None);
        }
        talks::sod(&v).map(|x| Some(x - base)).ok_or_else(|| anyhow!("{v} is not a time of day (HH:MM:SS)"))
    };
    let d = set_piece(&conn, id, i(&body, "session_id").ok_or_else(|| anyhow!("which session?"))?, at("start")?, at("end")?)?;
    Ok(Json(d))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt() -> Opt {
        Opt { quiet_db: -50.0, rel_db: 25.0, min_gap: 20, search: 900, change: 30.0, handle: 5, min_piece: 300 }
    }

    /// A day of sound: talking at -20 dB, with silence over each of `quiet`.
    fn day(len: i64, quiet: &[(i64, i64)]) -> Signals {
        let levels = (0..len).map(|t| if quiet.iter().any(|(a, b)| t >= *a && t < *b) { -70.0 } else { -20.0 - (t % 7) as f32 }).collect();
        Signals { len, levels, step: 2, ..Default::default() }
    }

    fn slot(id: i64, a: i64, b: i64, words: &[&str]) -> Slot {
        Slot { session_id: id, start: a, end: b, words: words.iter().map(|w| w.to_string()).collect() }
    }

    #[test]
    fn changeovers_are_found_in_the_sound_near_where_the_schedule_puts_them() {
        // three talks of 40 minutes with 15 minutes between; the room ran ten minutes late all day
        let late = 600;
        let quiet = [(0, 300), (2400 + late, 3300 + late), (5700 + late, 6600 + late), (9000 + late, 10200)];
        let sig = day(10200, &quiet);
        let slots = [slot(1, 300, 2400, &[]), slot(2, 3300, 5700, &[]), slot(3, 6600, 9000, &[])];
        let ps = plan(&slots, &sig, &opt(), &HashMap::new());
        let edges: Vec<(i64, i64)> = ps.iter().map(|p| (p.start, p.end)).collect();
        assert_eq!(edges, vec![(295, 3005), (3895, 6305), (7195, 9605)]);
        assert!(ps.iter().all(|p| p.start_by == "sound" && p.end_by == "sound"), "{ps:?}");
    }

    #[test]
    fn a_short_pause_inside_a_talk_is_not_a_changeover() {
        // a 30 s pause for questions at 1500, and the real changeover at 2400–3300
        let sig = day(6000, &[(1500, 1530), (2400, 3300)]);
        let slots = [slot(1, 0, 2400, &[]), slot(2, 3300, 5700, &[])];
        let ps = plan(&slots, &sig, &opt(), &HashMap::new());
        assert_eq!((ps[0].end, ps[1].start), (2405, 3295));
    }

    #[test]
    fn walk_in_music_is_a_changeover_when_a_holding_slide_is_up() {
        // the room plays music between talks (loud), but the break slide is in the box
        let mut sig = day(6000, &[]);
        sig.held = (0..3000).map(|k| (1300..1500).contains(&k)).collect(); // 2600–3000 s
        let slots = [slot(1, 0, 2700, &[]), slot(2, 2900, 5600, &[])];
        let ps = plan(&slots, &sig, &opt(), &HashMap::new());
        assert_eq!((ps[0].end, ps[1].start), (2600 + 5, 3000 - 5));
        assert_eq!(ps[1].start_by, "holding slide, picture");
    }

    #[test]
    fn a_change_of_background_art_places_an_edge_when_the_sound_cannot() {
        // talking without a break all day; the art behind the speaker changes at 3130
        let mut sig = day(6000, &[]);
        sig.change = (0..3000).map(|k| if k == 1565 { 80.0 } else { 2.0 }).collect();
        let slots = [slot(1, 0, 3000, &[]), slot(2, 3000, 6000, &[])];
        let ps = plan(&slots, &sig, &opt(), &HashMap::new());
        assert_eq!((ps[0].end, ps[1].start, ps[1].start_by.as_str()), (3130, 3130, "picture"));
    }

    #[test]
    fn words_on_screen_keep_a_changeover_out_of_a_talk_that_is_still_on() {
        // two silences fit; the first is a pause in talk 1, whose title is still on screen after it
        let mut sig = day(7000, &[(2600, 2660), (3400, 3500)]);
        sig.words = vec![(1000, "Gradle caching explained".into()), (2900, "Gradle caching explained".into()), (3600, "Compose performance tips".into())];
        let slots = [slot(1, 0, 2700, &["gradle", "caching", "explained"]), slot(2, 2800, 6000, &["compose", "performance", "tips"])];
        let ps = plan(&slots, &sig, &opt(), &HashMap::new());
        assert_eq!((ps[0].end, ps[1].start), (3405, 3495));
        assert_eq!(ps[1].start_by, "sound, words");
    }

    #[test]
    fn without_any_signal_the_clock_decides_and_a_hand_set_edge_wins() {
        let sig = Signals { len: 6000, step: 2, ..Default::default() };
        let slots = [slot(1, 100, 2700, &[]), slot(2, 2900, 5600, &[])];
        let mut hand = HashMap::new();
        hand.insert(2, (Some(2950), None));
        let ps = plan(&slots, &sig, &opt(), &hand);
        assert_eq!((ps[0].start, ps[0].end, ps[0].end_by.as_str()), (100, 2700, "clock"));
        assert_eq!((ps[1].start, ps[1].start_by.as_str(), ps[1].end), (2950, "hand", 5600));
    }

    #[test]
    fn sessions_outside_the_recording_are_left_out_and_edges_kept_inside_it() {
        // the recording started late: the first session is gone, the second half there
        let sig = day(3000, &[]);
        let slots = [slot(1, -4000, -1000, &[]), slot(2, -500, 1500, &[]), slot(3, 1800, 4000, &[])];
        let ps = plan(&slots, &sig, &opt(), &HashMap::new());
        assert_eq!(ps.iter().map(|p| p.session_id).collect::<Vec<_>>(), vec![2, 3]);
        assert_eq!((ps[0].start, ps[0].start_by.as_str()), (0, "recording edge"));
        assert_eq!((ps[1].end, ps[1].end_by.as_str()), (3000, "recording edge"));
    }

    #[test]
    fn a_few_seconds_of_a_session_at_the_start_are_noted_and_not_cut() {
        // the recording starts in the changeover after a talk that is in the file before it
        let sig = day(3000, &[(0, 130)]);
        let slots = [slot(1, -1100, 70, &[]), slot(2, 970, 3000, &[])];
        let ps = plan(&slots, &sig, &opt(), &HashMap::new());
        assert_eq!((ps[0].start, ps[0].end, ps[1].start), (0, 5, 125));
        assert!(ps[0].notes.iter().any(|n| n.contains("no piece is cut")), "{:?}", ps[0].notes);
    }

    #[test]
    fn reading_names_a_session_only_from_words_no_other_session_has() {
        let slots = [slot(1, 0, 10, &["android", "gradle", "caching"]), slot(2, 10, 20, &["android", "compose", "animation"])];
        let sig = Signals { words: vec![(5, "ANDROID gradle".into()), (6, "android".into()), (7, "Compose Animation, android".into()), (8, "animation everywhere".into())], ..Default::default() };
        assert_eq!(readings(&sig, &slots), vec![(7, 1)]);
        assert_eq!(words_of("Smooth entrance: a new text rabbit hole", "Paco Martínez"), vec!["entrance", "hole", "martínez", "paco", "rabbit", "smooth", "text"]);
    }
}

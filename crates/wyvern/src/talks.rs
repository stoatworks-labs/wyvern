//! Where each talk really starts and ends, from the programme's sound.
//!
//! The programme's sound is measured second by second. Around each session's slot the
//! main block of continuous sound is the talk: pauses up to a set length are bridged,
//! and a second in which the slide box shows one of the show's holding slides is not
//! the talk whatever the room sounds like. It cannot tell speech from walk-in music:
//! where the recording already has sound in its first seconds, or still has at its
//! last, the edge is marked as being at the recording's edge and wants a look. A start
//! or end set by hand on the session always wins.

use crate::db::{self, f, i, s};
use crate::jobs::{self, Job};
use crate::{dsp, finish, storage, Ctx};
use anyhow::{anyhow, Result};
use chrono::Timelike;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Opt {
    /// a second at or below this is silence
    pub quiet_db: f64,
    /// ... or this far below the talk's own level (rooms with an open ambience mic)
    pub rel_db: f64,
    /// pauses up to this long do not end the talk
    pub bridge: i64,
    /// a block shorter than this is not a talk
    pub min_block: i64,
    pub look_before: i64,
    pub look_after: i64,
    pub hold_match: f64,
}

impl Opt {
    pub fn of(settings: &Value) -> Opt {
        let t = &settings["talks"];
        Opt {
            quiet_db: f(t, "quiet_db").unwrap_or(-58.0),
            rel_db: f(t, "rel_db").unwrap_or(10.0),
            bridge: i(t, "bridge").unwrap_or(45),
            min_block: i(t, "min_block").unwrap_or(120),
            look_before: i(t, "look_before").unwrap_or(900).max(0),
            look_after: i(t, "look_after").unwrap_or(1200).max(0),
            hold_match: f(t, "hold_match").unwrap_or(25.0),
        }
    }
}

/// Seconds between looks at the slide box.
pub const HOLD_STEP: usize = 2;
/// The size the slide box and the holding slides are compared at.
const TW: usize = 32;
const TH: usize = 18;

/// One programme recording on the day's clock: when it started (seconds of the day)
/// and how loud each of its seconds is.
pub struct Rec {
    pub id: i64,
    pub start: i64,
    pub lv: Vec<f32>,
}

#[derive(Debug, PartialEq)]
pub struct Bounds {
    /// seconds of the day
    pub start: i64,
    pub end: i64,
    /// was the recorder running, and quiet, just outside the edge?
    pub start_clean: bool,
    pub end_clean: bool,
    /// Is the recording's sound dead (not quiet: nothing at all) for a minute or more
    /// right up to the start, with the start two minutes or more into the slot? Then
    /// the talk may have begun in the dead part. The same after the end.
    pub start_dead: bool,
    pub end_dead: bool,
    pub quiet_below: f64,
    /// where the recording stops and another carries on, inside the talk
    pub breaks: Vec<i64>,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// nothing was recorded in the session's slot
    NoRecording,
    /// no clear block of sound in the slot
    NoBlock,
    Found(Bounds),
}

/// A second of sound at or below this is dead: no signal, not a quiet room. (A second
/// with a holding slide up is marked far lower still, and is not dead sound.)
pub const DEAD_DB: f64 = -80.0;
/// Dead sound against an edge counts from this many seconds of it...
const DEAD_RUN: usize = 60;
/// ... when the edge is this far inside the scheduled slot.
const DEAD_INSIDE: i64 = 120;

/// Runs of sound, with gaps up to `bridge` bridged: first and last second of each.
fn blocks(lv: &[f32], thr: f64, bridge: i64) -> Vec<(i64, i64)> {
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (k, v) in lv.iter().enumerate() {
        if (*v as f64) > thr {
            let k = k as i64;
            match out.last_mut() {
                Some(b) if k - b.1 <= bridge => b.1 = k,
                _ => out.push((k, k)),
            }
        }
    }
    out
}

/// Find the talk scheduled from `s0` to `s1` (seconds of the day) in the recordings of
/// its space.
pub fn bounds(recs: &[Rec], s0: i64, s1: i64, o: &Opt) -> Outcome {
    let (lo, hi) = (s0 - o.look_before, s1 + o.look_after);
    let n = (hi - lo).max(0) as usize;
    let mut lv = vec![-200.0f32; n];
    let mut recd = vec![false; n];
    for r in recs {
        let a = r.start - lo;
        let (i0, i1) = (a.max(0), (a + r.lv.len() as i64).min(n as i64));
        if i1 > i0 {
            lv[i0 as usize..i1 as usize].copy_from_slice(&r.lv[(i0 - a) as usize..(i1 - a) as usize]);
            recd[i0 as usize..i1 as usize].iter_mut().for_each(|x| *x = true);
        }
    }
    let slot = (o.look_before, o.look_before + (s1 - s0));
    if !recd[(slot.0 as usize).min(n)..(slot.1 as usize).min(n)].iter().any(|x| *x) {
        return Outcome::NoRecording;
    }
    let shared = |b: &(i64, i64)| b.1.min(slot.1) - b.0.max(slot.0);
    // the talk is the block that shares the most time with the slot (the first of equals)
    let pick = |thr: f64| -> Option<(i64, i64)> {
        let mut best: Option<(i64, i64)> = None;
        for b in blocks(&lv, thr, o.bridge).into_iter().filter(|b| b.1 - b.0 >= o.min_block) {
            if best.map(|x| shared(&b) > shared(&x)).unwrap_or(true) {
                best = Some(b);
            }
        }
        best
    };
    let mut thr = o.quiet_db;
    let Some(mut best) = pick(o.quiet_db) else { return Outcome::NoBlock };
    // Rooms with an open ambience mic are never silent: treat anything well under the
    // talk's own level as quiet and look again. The start comes from that second look
    // (which drops walk-in ambience), the end from the first, so that a quiet Q&A after
    // the talk is kept.
    let mut loud: Vec<f32> = lv[best.0 as usize..=best.1 as usize].iter().copied().filter(|v| (*v as f64) > o.quiet_db).collect();
    if !loud.is_empty() {
        loud.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let m = loud.len() / 2;
        let median = if loud.len() % 2 == 1 { loud[m] as f64 } else { (loud[m - 1] as f64 + loud[m] as f64) / 2.0 };
        thr = o.quiet_db.max(median - o.rel_db);
        let rel = pick(thr).unwrap_or(best);
        if best.0 <= rel.0 && rel.0 <= best.1 {
            best.0 = rel.0;
        }
    }
    if shared(&best) < 60 {
        return Outcome::NoBlock;
    }
    let (a, b) = (best.0 as usize, best.1 as usize);
    let start_clean = a >= 5 && recd[a - 5..a].iter().all(|x| *x);
    let end_clean = b + 6 <= n && recd[b + 1..b + 6].iter().all(|x| *x);
    let breaks = (a..b).filter(|k| recd[*k] && !recd[*k + 1]).map(|k| k as i64 + lo).collect();
    let dead = |k: &usize| recd[*k] && (lv[*k] as f64) <= DEAD_DB && lv[*k] > -199.0;
    let start_dead = (0..a).rev().take_while(dead).count() >= DEAD_RUN && a as i64 - slot.0 >= DEAD_INSIDE;
    let end_dead = (b + 1..n).take_while(dead).count() >= DEAD_RUN && slot.1 - (b as i64 + 1) >= DEAD_INSIDE;
    Outcome::Found(Bounds { start: a as i64 + lo, end: b as i64 + 1 + lo, start_clean, end_clean, start_dead, end_dead, quiet_below: (thr * 10.0).round() / 10.0, breaks })
}

/// How a talk opens against how it goes on: for telling a start that sits on a cough, a
/// microphone check or the room's murmur from one that sits on the first words.
#[derive(Debug, PartialEq)]
pub struct Opening {
    /// the talk's usual level: the middle of its seconds that are not silence
    pub usual_db: f64,
    /// the middle of its first seconds
    pub first_db: f64,
    /// about where the talk's level is reached (seconds of the day): the first whole
    /// minute whose middle is within 3 dB of the usual level, and the biggest step up
    /// around its start. None if no minute of the talk is at its usual level.
    pub steady_at: Option<i64>,
}

/// Seconds looked at together for an opening.
pub const OPEN_LOOK: usize = 10;
/// First seconds this far under the talk's usual level are not yet the talk.
pub const OPEN_UNDER: f64 = 8.0;
/// ... if the talk's level is only reached this many seconds after the start.
pub const OPEN_LATE: i64 = 15;

/// Look at how the talk from `start` to `end` (seconds of the day) opens. None where
/// there is too little sound in it to say.
pub fn opening(recs: &[Rec], start: i64, end: i64, quiet_db: f64) -> Option<Opening> {
    let n = (end - start).max(0) as usize;
    if n < 120 {
        return None;
    }
    let mut lv = vec![-200.0f32; n];
    for r in recs {
        let a = r.start - start;
        let (i0, i1) = (a.max(0), (a + r.lv.len() as i64).min(n as i64));
        if i1 > i0 {
            lv[i0 as usize..i1 as usize].copy_from_slice(&r.lv[(i0 - a) as usize..(i1 - a) as usize]);
        }
    }
    let middle = |v: &mut Vec<f32>| -> f64 {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let m = v.len() / 2;
        if v.len() % 2 == 1 { v[m] as f64 } else { (v[m - 1] as f64 + v[m] as f64) / 2.0 }
    };
    let mut loud: Vec<f32> = lv.iter().copied().filter(|v| (*v as f64) > quiet_db).collect();
    if loud.len() < 60 {
        return None;
    }
    let usual = middle(&mut loud);
    let first = middle(&mut lv[..OPEN_LOOK].to_vec()).max(-120.0);
    // Where the talk's level is reached. A room that murmurs before a talk sits only a few dB under a quiet
    // speaker, so single seconds cannot say: the first whole minute at the talk's level can, and the biggest step
    // up near where that minute begins is where the speaker starts.
    let minute = (0..n.saturating_sub(60)).find(|k| middle(&mut lv[*k..*k + 60].to_vec()) >= usual - 3.0);
    let steady_at = minute.map(|k60| {
        let floor = (usual - 30.0) as f32;
        let mean = |a: usize, b: usize| lv[a..b].iter().map(|v| v.max(floor) as f64).sum::<f64>() / (b - a) as f64;
        let (mut best, mut by) = (k60, 0.0);
        for k in OPEN_LOOK.max(k60.saturating_sub(30))..(k60 + 60).min(n - OPEN_LOOK) {
            let rise = mean(k, k + OPEN_LOOK) - mean(k - OPEN_LOOK, k);
            if rise > by {
                (best, by) = (k, rise);
            }
        }
        (if by >= 4.0 { best } else { k60 }) as i64 + start
    });
    Some(Opening { usual_db: (usual * 10.0).round() / 10.0, first_db: (first * 10.0).round() / 10.0, steady_at })
}

/// An opening as it is kept with a session's bounds: `of` is the start it was looked at
/// for, `late` how long after it the sound holds at the talk's level.
fn opening_json(start: i64, o: &Opening) -> Value {
    json!({"of": start, "usual_db": o.usual_db, "first_db": o.first_db, "steady_at": o.steady_at, "late": o.steady_at.map(|t| t - start)})
}

/// Does a session's start want a look: was its opening looked at for the start it has
/// now, are its first seconds well under the talk's usual level, and is that level only
/// reached some time after it? About where it is reached, if it ever is.
pub fn opens_quietly(session: &Value) -> Option<Option<i64>> {
    let (start, _, _, _) = cut_of(session)?;
    let o = &session["bounds"]["opening"];
    if i(o, "of") != Some(start) {
        return None;
    }
    if f(o, "first_db").unwrap_or(0.0) > f(o, "usual_db").unwrap_or(0.0) - OPEN_UNDER {
        return None;
    }
    match i(o, "steady_at") {
        None => Some(None),
        Some(t) if t - start >= OPEN_LATE => Some(Some(t)),
        _ => None,
    }
}

/// Look again at how a session opens, after its start or end was set by hand, from the
/// levels already measured (nothing is measured here: a recording not yet listened to
/// is left out). The answer goes into the session's bounds.
pub fn recheck(c: &rusqlite::Connection, data_dir: &Path, session_id: i64) -> Result<()> {
    let se = db::must(c, "SELECT * FROM sessions WHERE id=?", &[json!(session_id)], "session")?;
    if !se["bounds"].is_object() {
        return Ok(());
    }
    let show_id = i(&se, "show_id").unwrap_or(0);
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let opt = Opt::of(&finish::settings(&show));
    let cache = data_dir.join("levels");
    let mut recs = Vec::new();
    for a in programme(c, show_id)? {
        let Some(start) = finish::start_of(&a) else { continue };
        if a["space_id"] != se["space_id"] || start.date().format("%Y-%m-%d").to_string() != s(&se, "date") {
            continue;
        }
        let id = i(&a, "id").unwrap_or(0);
        let key = format!("{id}-{}", i(&a, "size").unwrap_or(0));
        let replaced = db::one(c, "SELECT path, detail FROM outputs WHERE kind='soundfix' AND status='done' AND asset_id=?", &[json!(id)])?
            .filter(|o| camera_laid(&o["detail"])).map(|o| PathBuf::from(s(&o, "path"))).filter(|p| p.is_file());
        let file = match replaced {
            Some(p) => cache.join(format!("{key}-cam{}.lv", std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0))),
            None => cache.join(format!("{key}.lv")),
        };
        if let Ok(raw) = std::fs::read(&file) {
            let lv = raw.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            recs.push(Rec { id, start: start.time().num_seconds_from_midnight() as i64, lv });
        }
    }
    let mut b = se["bounds"].clone();
    b["opening"] = match cut_of(&se) {
        Some((a, e, _, _)) => opening(&recs, a, e, opt.quiet_db).map(|o| opening_json(a, &o)).unwrap_or(Value::Null),
        None => Value::Null,
    };
    db::exec(c, "UPDATE sessions SET bounds=? WHERE id=?", &[b, json!(session_id)])?;
    Ok(())
}

/// A picture as a small colour thumbnail, one per second of it when it moves.
/// `span`: only this stretch of it (from, length, in seconds).
pub(crate) fn thumbs(path: &Path, filters: &str, keys_only: bool, span: Option<(f64, f64)>) -> Result<Vec<Vec<f32>>> {
    let mut cmd = crate::tool_cmd("ffmpeg")?;
    cmd.args(["-hide_banner", "-nostdin", "-v", "error"]);
    if let Some((from, len)) = span {
        cmd.args(["-ss", &format!("{from:.3}"), "-t", &format!("{len:.3}")]);
    }
    if keys_only {
        // a holding slide stands for minutes: the key frames alone show it, at a
        // twentieth of the work of decoding every frame
        cmd.args(["-skip_frame", "nokey"]);
    }
    cmd.arg("-i").arg(path).args(["-map", "0:v:0", "-vf", &format!("{filters}scale={TW}:{TH}:flags=area"), "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]);
    let out = cmd.output()?;
    Ok(out.stdout.chunks_exact(TW * TH * 3).map(|c| c.iter().map(|v| *v as f32).collect()).collect())
}

/// The show's holding slides (break, lunch, welcome), small.
pub fn holding_refs(paths: &[PathBuf]) -> Vec<Vec<f32>> {
    let mut out = Vec::new();
    for p in paths {
        let moving = matches!(p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(), Some("mp4" | "mov" | "m4v" | "mkv" | "webm"));
        if let Ok(t) = thumbs(p, if moving { "fps=1," } else { "" }, false, None) {
            out.extend(t);
        }
    }
    out
}

/// For each `HOLD_STEP` seconds of a recording: does its slide box show a holding slide?
pub fn holding(path: &Path, slides: &finish::Win, refs: &[Vec<f32>], hold_match: f64) -> Result<Vec<bool>> {
    let look = format!("fps=1/{HOLD_STEP},crop={}:{}:{}:{},", slides.w, slides.h, slides.x, slides.y);
    let is = |x: &Vec<f32>| refs.iter().any(|r| r.iter().zip(x).map(|(a, b)| (a - b).abs() as f64).sum::<f64>() / (x.len() as f64) < hold_match);
    let mut held: Vec<bool> = thumbs(path, &look, true, None)?.iter().map(is).collect();
    // A key frame stands in for every frame up to the next one, so a slide that came or
    // went is seen up to that much late. Where the answer changes, every frame of the
    // stretch before it is looked at.
    const BACK: usize = 8;
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for k in 1..held.len() {
        if held[k] != held[k - 1] {
            let a = k.saturating_sub(BACK);
            match spans.last_mut() {
                Some(l) if a <= l.1 + 1 => l.1 = k,
                _ => spans.push((a, k)),
            }
        }
    }
    for (a, b) in spans.into_iter().take(500) {
        let exact = thumbs(path, &look, false, Some(((a * HOLD_STEP) as f64, ((b - a + 1) * HOLD_STEP) as f64)))?;
        for (j, x) in exact.iter().enumerate().take(b - a + 1) {
            held[a + j] = is(x);
        }
    }
    Ok(held)
}

pub fn sod(v: &str) -> Option<i64> {
    let mut p = v.trim().split(':').map(|x| x.trim().parse::<f64>().ok());
    let (h, m, sec) = (p.next()??, p.next()??, p.next().flatten().unwrap_or(0.0));
    Some((h * 3600.0 + m * 60.0 + sec).round() as i64)
}

pub fn hms(t: i64) -> String {
    let t = t.max(0);
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

/// A session's start and end as they stand, in seconds of its day: set by hand where
/// they have been, otherwise as found. With `how` for each edge.
pub fn cut_of(session: &Value) -> Option<(i64, i64, String, String)> {
    let b = &session["bounds"];
    let hand = |k: &str| sod(&s(session, k));
    let found = |k: &str| i(b, k);
    let start = hand("cut_start").or(found("start"))?;
    let end = hand("cut_end").or(found("end"))?;
    if end <= start {
        return None;
    }
    let how = |hk: &str, ek: &str| if hand(hk).is_some() { "set by hand".to_string() } else { s(b, ek) };
    Some((start, end, how("cut_start", "start_edge"), how("cut_end", "end_edge")))
}

/// A file of little-endian numbers kept beside the database, so that a recording is
/// only measured once.
pub(crate) fn cached<T: Copy>(path: &Path, make: impl FnOnce() -> Result<Vec<T>>, to: fn(&T) -> [u8; 4], from: fn([u8; 4]) -> T) -> Result<Vec<T>> {
    if let Ok(raw) = std::fs::read(path) {
        if !raw.is_empty() && raw.len() % 4 == 0 {
            return Ok(raw.chunks_exact(4).map(|b| from([b[0], b[1], b[2], b[3]])).collect());
        }
    }
    let v = make()?;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, v.iter().flat_map(to).collect::<Vec<u8>>())?;
    Ok(v)
}

/// Was the camera's sound laid into this repaired sound: over the whole of a recording
/// that came in far too quiet, or into stretches where it went dead? Then the repaired
/// sound is what a talk can be heard in.
fn camera_laid(detail: &Value) -> bool {
    detail["sound_replaced"] == json!(true) || detail["camera"].as_array().map(|a| !a.is_empty()).unwrap_or(false)
}

/// The programme recordings of a show that have a space, a time and sound.
fn programme(c: &rusqlite::Connection, show_id: i64) -> Result<Vec<Value>> {
    db::q(
        c,
        "SELECT a.* FROM assets a JOIN recording_types t ON t.id=a.type_id
         WHERE a.show_id=? AND t.content='programme' AND a.kind IN ('video','audio') AND IFNULL(a.acodec,'')<>'' AND a.space_id IS NOT NULL
           AND a.status NOT IN ('duplicate','excluded','replaced') ORDER BY a.rec_start, a.id",
        &[json!(show_id)],
    )
}

/// Find every session's talk. One job for the show: recordings are measured once and
/// kept, so running it again after a change of settings or a late offload is quick.
pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let show_id = job.show_id;
    let (show, recs, sessions, holds) = {
        let c = ctx.db();
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
        let mut recs = Vec::new();
        for a in programme(&c, show_id)? {
            if let (Some(path), Some(start)) = (storage::readable(&c, &a)?, finish::start_of(&a)) {
                // a recording whose sound came in far too quiet to hear a talk in, or went dead for a stretch, is
                // listened to through the repaired sound, which has the camera's laid in
                let replaced = db::one(&c, "SELECT path, detail FROM outputs WHERE kind='soundfix' AND status='done' AND asset_id=?", &[a["id"].clone()])?
                    .filter(|o| camera_laid(&o["detail"])).map(|o| PathBuf::from(s(&o, "path"))).filter(|p| p.is_file());
                recs.push((a, path, start, replaced));
            }
        }
        let sessions = db::q(&c, "SELECT * FROM sessions WHERE show_id=? AND space_id IS NOT NULL AND IFNULL(date,'')<>'' ORDER BY date, start_time, id", &[json!(show_id)])?;
        let holds: Vec<PathBuf> = db::q(&c, "SELECT path FROM graphics WHERE show_id=? AND role='holding' ORDER BY id", &[json!(show_id)])?.iter().map(|g| PathBuf::from(s(g, "path"))).filter(|p| p.is_file()).collect();
        (show, recs, sessions, holds)
    };
    let st = finish::settings(&show);
    let opt = Opt::of(&st);
    let cache = ctx.data_dir.join("levels");
    let refs = holding_refs(&holds);
    // a mark of which holding slides and which box the looks were made with
    let mark = refs.iter().flatten().fold(refs.len() as u64, |h, v| h.wrapping_mul(1099511628211).wrapping_add(*v as u64));
    let mut measured: Vec<(i64, i64, String, Rec)> = Vec::new(); // space, id, date, levels
    for (k, (a, path, start, replaced)) in recs.iter().enumerate() {
        let (id, name) = (i(a, "id").unwrap_or(0), s(a, "file_name"));
        let base = (k as f64) / recs.len().max(1) as f64;
        let dur = f(a, "duration").unwrap_or(0.0).max(1.0);
        jobs::progress(ctx, job.id, 0.95 * base, &format!("listening to {name}"));
        let key = format!("{id}-{}", i(a, "size").unwrap_or(0));
        let (sound, sound_key) = match replaced {
            Some(p) => (p, format!("{key}-cam{}", std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))),
            None => (path, key.clone()),
        };
        let mut tick = |secs: usize| {
            jobs::progress(ctx, job.id, 0.95 * (base + (secs as f64 / dur).min(1.0) * 0.7 / recs.len() as f64), &format!("listening to {name}"));
            !ctx.cancelled(job.id)
        };
        let mut lv = cached(&cache.join(format!("{sound_key}.lv")), || dsp::levels(sound, &mut tick), |v: &f32| v.to_le_bytes(), f32::from_le_bytes)?;
        if ctx.cancelled(job.id) {
            return Err(anyhow!("stopped"));
        }
        // a holding slide on screen is not the talk, whatever the room sounds like
        let slides = finish::windows_of(&show, i(a, "width").unwrap_or(0), i(a, "height").unwrap_or(0)).into_iter().find(|w| w.content == "slides");
        if let (Some(w), false, "video") = (slides, refs.is_empty(), s(a, "kind").as_str()) {
            jobs::progress(ctx, job.id, 0.95 * (base + 0.7 / recs.len() as f64), &format!("looking for holding slides in {name}"));
            let file = cache.join(format!("{key}-{}x{}+{}+{}-{mark:x}.hold2", w.w, w.h, w.x, w.y));
            let held = cached(&file, || Ok(holding(path, &w, &refs, opt.hold_match)?.iter().map(|b| *b as u32).collect()), |v: &u32| v.to_le_bytes(), u32::from_le_bytes)?;
            for (k, h) in held.iter().enumerate() {
                if *h != 0 {
                    for v in lv.iter_mut().skip(k * HOLD_STEP).take(HOLD_STEP) {
                        *v = -200.0;
                    }
                }
            }
        }
        let sec = start.time().num_seconds_from_midnight() as i64;
        measured.push((i(a, "space_id").unwrap_or(0), id, start.date().format("%Y-%m-%d").to_string(), Rec { id, start: sec, lv }));
    }
    jobs::progress(ctx, job.id, 0.96, "finding each talk");
    let c = ctx.db();
    let mut found = 0;
    for se in &sessions {
        let (Some(s0), Some(s1)) = (sod(&s(se, "start_time")), sod(&s(se, "end_time"))) else { continue };
        if s1 <= s0 {
            continue;
        }
        let (space, date) = (i(se, "space_id").unwrap_or(0), s(se, "date"));
        let mine: Vec<&Rec> = measured.iter().filter(|m| m.0 == space && m.2 == date).map(|m| &m.3).collect();
        let own: Vec<Rec> = mine.iter().map(|r| Rec { id: r.id, start: r.start, lv: r.lv.clone() }).collect();
        let (lo, hi) = (s0 - opt.look_before, s1 + opt.look_after);
        let used: Vec<i64> = own.iter().filter(|r| r.start < hi && r.start + r.lv.len() as i64 > lo).map(|r| r.id).collect();
        let mut b = match bounds(&own, s0, s1, &opt) {
            Outcome::NoRecording => Value::Null,
            Outcome::NoBlock => json!({"note": "no clear block of sound in the scheduled slot", "recordings": used, "at": db::now()}),
            Outcome::Found(b) => {
                found += 1;
                json!({
                    "start": b.start, "end": b.end, "minutes": ((b.end - b.start) as f64 / 6.0).round() / 10.0,
                    "start_edge": if b.start_dead { "after dead sound" } else if b.start_clean { "clean" } else { "at recording edge" },
                    "end_edge": if b.end_dead { "at dead sound" } else if b.end_clean { "clean" } else { "at recording edge" },
                    "quiet_below_db": b.quiet_below, "vs_schedule": [b.start - s0, b.end - s1],
                    "recording_breaks": b.breaks, "recordings": used, "holding_slides": !refs.is_empty(), "at": db::now(),
                })
            }
        };
        // how it opens, at the start it will be given: the one found, or the one set by hand
        if b.is_object() {
            let mut now = se.clone();
            now["bounds"] = b.clone();
            if let Some((a, e, _, _)) = cut_of(&now) {
                b["opening"] = opening(&own, a, e, opt.quiet_db).map(|o| opening_json(a, &o)).unwrap_or(Value::Null);
            }
        }
        db::exec(&c, "UPDATE sessions SET bounds=? WHERE id=?", &[b, se["id"].clone()])?;
    }
    // the database is let go before anything else asks for it
    drop(c);
    jobs::progress(ctx, job.id, 1.0, &format!("{found} talks found"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt() -> Opt {
        Opt::of(&finish::defaults())
    }

    /// A recording's levels: quiet, with sound at `level` over each of `spans`.
    fn rec(id: i64, start: i64, len: usize, quiet: f32, spans: &[(usize, usize, f32)]) -> Rec {
        let mut lv = vec![quiet; len];
        for (a, b, level) in spans {
            lv[*a..*b].iter_mut().for_each(|v| *v = *level);
        }
        Rec { id, start, lv }
    }

    #[test]
    fn a_talk_is_found_around_its_slot() {
        let (s0, s1) = (10 * 3600, 10 * 3600 + 40 * 60);
        // recorder started 09:50; a two-minute soundcheck; the talk from 10:01:30 for 37
        // minutes with a 30 s pause in it; quiet; then the next talk begins at 10:48
        let r = rec(1, s0 - 600, 4200, -90.0, &[(100, 220, -30.0), (690, 1500, -32.0), (1530, 2910, -31.0), (3480, 4200, -30.0)]);
        let Outcome::Found(b) = bounds(&[r], s0, s1, &opt()) else { panic!("not found") };
        assert_eq!((b.start, b.end), (s0 + 90, s0 + 2310));
        assert!(b.start_clean && b.end_clean && b.breaks.is_empty());
        assert_eq!(b.quiet_below, -41.0);
        // a pause longer than the bridge ends the talk: the larger part in the slot is it
        let r = rec(1, s0 - 600, 4200, -90.0, &[(690, 1500, -32.0), (1560, 2910, -31.0)]);
        let Outcome::Found(b) = bounds(&[r], s0, s1, &opt()) else { panic!("not found") };
        assert_eq!((b.start, b.end), (s0 + 960, s0 + 2310));
    }

    #[test]
    fn an_open_room_mic_does_not_start_the_talk_early() {
        let (s0, s1) = (14 * 3600, 14 * 3600 + 30 * 60);
        // walk-in chatter at -50 from the start of the recording, the talk at -30, and a
        // quiet Q&A at -52 after it, then the room emptying at -70
        let r = rec(7, s0 - 300, 2700, -70.0, &[(0, 420, -50.0), (420, 1900, -30.0), (1900, 2200, -52.0)]);
        let Outcome::Found(b) = bounds(&[r], s0, s1, &opt()) else { panic!("not found") };
        assert_eq!(b.start, s0 + 120, "the chatter is dropped");
        assert_eq!(b.end, s0 + 1900, "the quiet questions are kept");
        assert!(b.start_clean && b.end_clean);
        // sound from the recording's first second: the talk may have begun before it
        let r = rec(7, s0 + 60, 1500, -70.0, &[(0, 1200, -30.0)]);
        let Outcome::Found(b) = bounds(&[r], s0, s1, &opt()) else { panic!("not found") };
        assert_eq!((b.start, b.start_clean, b.end_clean), (s0 + 60, false, true));
    }

    #[test]
    fn two_recordings_make_one_talk_and_nothing_makes_none() {
        let (s0, s1) = (9 * 3600, 9 * 3600 + 45 * 60);
        // the recorder was restarted 20 minutes in, two seconds lost
        let a = rec(1, s0 - 120, 1320, -80.0, &[(180, 1320, -28.0)]);
        let b2 = rec(2, s0 + 1202, 1700, -80.0, &[(0, 1500, -28.0)]);
        let Outcome::Found(b) = bounds(&[a, b2], s0, s1, &opt()) else { panic!("not found") };
        assert_eq!((b.start, b.end), (s0 + 60, s0 + 2702));
        assert_eq!(b.breaks, vec![s0 + 1199]);
        // a slot nothing was recorded in, and one with only a minute of noise in it
        assert_eq!(bounds(&[rec(1, s0 - 7200, 600, -80.0, &[(0, 600, -30.0)])], s0, s1, &opt()), Outcome::NoRecording);
        assert_eq!(bounds(&[rec(1, s0, 2700, -80.0, &[(300, 360, -30.0)])], s0, s1, &opt()), Outcome::NoBlock);
    }

    /// The programme's sound goes dead part-way through a talk, or is dead until part-way into one: the edge found
    /// there is not the talk's, and says so. A channel that is simply muted between sessions is not that.
    #[test]
    fn an_edge_against_dead_sound_is_said() {
        let (s0, s1) = (10 * 3600, 10 * 3600 + 40 * 60);
        // the sound dies 25 minutes in and the recorder runs on
        let mut r = rec(1, s0 - 600, 4200, -70.0, &[(660, 2100, -31.0)]);
        r.lv[2100..].iter_mut().for_each(|v| *v = -150.3);
        let Outcome::Found(b) = bounds(&[r], s0, s1, &opt()) else { panic!("not found") };
        assert_eq!((b.end, b.start_dead, b.end_dead, b.end_clean), (s0 + 1500, false, true, true));
        // dead until 16 minutes into the slot
        let mut r = rec(1, s0 - 600, 4200, -150.3, &[(1560, 3000, -31.0)]);
        r.lv[3000..].iter_mut().for_each(|v| *v = -70.0);
        let Outcome::Found(b) = bounds(&[r], s0, s1, &opt()) else { panic!("not found") };
        assert_eq!((b.start, b.start_dead, b.end_dead), (s0 + 960, true, false));
        // muted until the speaker begins, on time: nothing to say
        let r = rec(1, s0 - 600, 4200, -150.3, &[(630, 2950, -31.0)]);
        let Outcome::Found(b) = bounds(&[r], s0, s1, &opt()) else { panic!("not found") };
        assert_eq!((b.start, b.start_dead, b.end_dead), (s0 + 30, false, false));
    }

    /// A start that sits on a cough, or on the room before the speaker begins, is told from one on the first words.
    #[test]
    fn a_start_that_is_not_yet_the_talk_is_told() {
        let (s0, s1) = (10 * 3600, 10 * 3600 + 40 * 60);
        // the talk from 10:02 at its level, with a pause in it: it opens as it goes on
        let talk = rec(1, s0 - 600, 4200, -90.0, &[(720, 1500, -32.0), (1530, 2910, -31.0)]);
        let o = opening(&[talk], s0 + 120, s0 + 2310, -58.0).unwrap();
        assert_eq!((o.usual_db, o.first_db, o.steady_at), (-31.0, -32.0, Some(s0 + 120)));
        // a microphone check at the talk's level 40 s before the first words, then the room: the finder bridges the
        // pause and starts on the check
        let check = rec(1, s0 - 600, 4200, -90.0, &[(680, 683, -31.0), (683, 720, -52.0), (720, 2910, -31.0)]);
        let Outcome::Found(b) = bounds(&[rec(1, s0 - 600, 4200, -90.0, &[(680, 683, -31.0), (683, 720, -52.0), (720, 2910, -31.0)])], s0, s1, &opt()) else { panic!("not found") };
        assert_eq!(b.start, s0 + 80);
        let o = opening(&[check], b.start, b.end, -58.0).unwrap();
        assert_eq!((o.first_db, o.steady_at), (-52.0, Some(s0 + 120)));
        // kept with the bounds, it is only a warning for the start it was looked at for
        let kept = json!({"start": b.start, "end": b.end, "opening": opening_json(b.start, &o)});
        assert_eq!(kept["opening"]["late"], json!(40));
        assert_eq!(opens_quietly(&json!({"bounds": kept})), Some(Some(s0 + 120)));
        assert_eq!(opens_quietly(&json!({"bounds": kept, "cut_start": "10:02:00"})), None);
        // a start set by hand on faint sound two minutes before the first words gets the same look
        let faint = rec(1, s0 - 600, 4200, -90.0, &[(600, 720, -50.0), (720, 2910, -31.0)]);
        let o = opening(&[faint], s0, s0 + 2310, -58.0).unwrap();
        assert_eq!((o.first_db, o.steady_at.map(|t| t - s0)), (-50.0, Some(120)));
        // too little sound to say
        assert_eq!(opening(&[rec(1, s0, 2700, -80.0, &[(300, 330, -30.0)])], s0, s1, -58.0), None);
    }

    #[test]
    fn a_hand_set_edge_wins() {
        let found = json!({"start": 36090, "end": 38310, "start_edge": "clean", "end_edge": "at recording edge"});
        let se = json!({"bounds": found, "cut_start": "", "cut_end": null});
        assert_eq!(cut_of(&se), Some((36090, 38310, "clean".into(), "at recording edge".into())));
        let se = json!({"bounds": found, "cut_start": "10:02:15", "cut_end": ""});
        assert_eq!(cut_of(&se), Some((36135, 38310, "set by hand".into(), "at recording edge".into())));
        let se = json!({"bounds": null, "cut_start": "10:02:15", "cut_end": "10:40"});
        assert_eq!(cut_of(&se), Some((36135, 38400, "set by hand".into(), "set by hand".into())));
        assert_eq!(cut_of(&json!({"bounds": null, "cut_start": "10:02:15"})), None);
        assert_eq!((sod("09:05"), sod("9:05:30"), sod("x")), (Some(32700), Some(32730), None));
        assert_eq!(hms(36135), "10:02:15");
    }

    #[test]
    fn a_holding_slide_is_known_in_the_slide_box() {
        if crate::tool("ffmpeg").is_none() {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("wyvern-talks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ff = |args: &[&str]| assert!(crate::tool_cmd("ffmpeg").unwrap().args(["-v", "error", "-y"]).args(args).status().unwrap().success());
        // a holding slide: orange with a dark band. A programme recording, 640x360, whose
        // slide box (x 160..608, y 90..342) shows it for 8 s, then slides for 8 s
        let hold = dir.join("break.png");
        ff(&["-f", "lavfi", "-i", "color=c=0xE07020:s=640x360,drawbox=x=0:y=240:w=640:h=120:color=0x202040:t=fill", "-frames:v", "1", hold.to_str().unwrap()]);
        let rec = dir.join("pgm.mkv");
        ff(&["-f", "lavfi", "-i", "color=c=0x101010:s=640x360:r=25:d=16", "-i", hold.to_str().unwrap(), "-f", "lavfi", "-i", "testsrc2=s=448x252:r=25:d=16",
             "-filter_complex", "[1:v]scale=448:252[h];[0:v][2:v]overlay=160:90[a];[a][h]overlay=160:90:enable='lt(t,8)'", "-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p", rec.to_str().unwrap()]);
        let refs = holding_refs(&[hold]);
        assert_eq!(refs.len(), 1);
        let win = finish::Win { name: "slides".into(), content: "slides".into(), x: 170, y: 100, w: 428, h: 232, bbox: [0.0; 4] };
        let held = holding(&rec, &win, &refs, 25.0).unwrap();
        assert_eq!(held.len(), 8, "{held:?}");
        assert_eq!(held, vec![true, true, true, true, false, false, false, false]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

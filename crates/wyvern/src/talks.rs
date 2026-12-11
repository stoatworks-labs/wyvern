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
    Outcome::Found(Bounds { start: a as i64 + lo, end: b as i64 + 1 + lo, start_clean, end_clean, quiet_below: (thr * 10.0).round() / 10.0, breaks })
}

/// A picture as a small colour thumbnail, one per second of it when it moves.
/// `span`: only this stretch of it (from, length, in seconds).
fn thumbs(path: &Path, filters: &str, keys_only: bool, span: Option<(f64, f64)>) -> Result<Vec<Vec<f32>>> {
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
fn cached<T: Copy>(path: &Path, make: impl FnOnce() -> Result<Vec<T>>, to: fn(&T) -> [u8; 4], from: fn([u8; 4]) -> T) -> Result<Vec<T>> {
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

/// The programme recordings of a show that have a space, a time and sound.
fn programme(c: &rusqlite::Connection, show_id: i64) -> Result<Vec<Value>> {
    db::q(
        c,
        "SELECT a.* FROM assets a JOIN recording_types t ON t.id=a.type_id
         WHERE a.show_id=? AND t.content='programme' AND a.kind IN ('video','audio') AND IFNULL(a.acodec,'')<>'' AND a.space_id IS NOT NULL
           AND a.status NOT IN ('duplicate','excluded') ORDER BY a.rec_start, a.id",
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
                // a recording whose sound came in far too quiet to hear a talk in is listened to through the
                // camera's sound that was laid over it
                let replaced = db::one(&c, "SELECT path, detail FROM outputs WHERE kind='soundfix' AND status='done' AND asset_id=?", &[a["id"].clone()])?
                    .filter(|o| o["detail"]["sound_replaced"] == json!(true)).map(|o| PathBuf::from(s(&o, "path"))).filter(|p| p.is_file());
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
        let b = match bounds(&own, s0, s1, &opt) {
            Outcome::NoRecording => Value::Null,
            Outcome::NoBlock => json!({"note": "no clear block of sound in the scheduled slot", "recordings": used, "at": db::now()}),
            Outcome::Found(b) => {
                found += 1;
                json!({
                    "start": b.start, "end": b.end, "minutes": ((b.end - b.start) as f64 / 6.0).round() / 10.0,
                    "start_edge": if b.start_clean { "clean" } else { "at recording edge" },
                    "end_edge": if b.end_clean { "clean" } else { "at recording edge" },
                    "quiet_below_db": b.quiet_below, "vs_schedule": [b.start - s0, b.end - s1],
                    "recording_breaks": b.breaks, "recordings": used, "holding_slides": !refs.is_empty(), "at": db::now(),
                })
            }
        };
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

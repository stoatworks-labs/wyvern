//! Placing a camera or slide recording on the programme's clock by its sound.
//!
//! A camera's own clock says roughly when a clip started: often a few seconds out,
//! sometimes a whole hour. The room's sound is on both recordings, so a stretch of the
//! programme's sound is looked for in the camera's, and where it fits best says when the
//! clip really started, to a fraction of a frame.

use crate::db::{self, f, i, s};
use crate::jobs::{self, Job};
use crate::{dsp, finish, sort, storage, Ctx};
use anyhow::{anyhow, Result};
use chrono::{Duration, NaiveDateTime};
use serde_json::{json, Value};
use std::path::PathBuf;

/// Sample rate the sound is compared at.
pub const RATE: u32 = 4000;
/// Seconds of programme sound that are looked for.
const CHUNK: f64 = 300.0;
/// Seconds either side of where the camera's clock says, and when the clip has no
/// clock of its own and its start is only the file's date less its length.
const SEARCH: f64 = 120.0;
const WIDE: f64 = 900.0;
/// A match this far above the rest is trusted.
pub const CONFIDENT: f64 = 4.0;

pub struct Clip {
    pub id: i64,
    pub name: String,
    pub path: PathBuf,
    /// seconds on any clock the clips share
    pub start: f64,
    pub dur: f64,
    pub streams: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub start: f64,
    pub score: f64,
    /// which of the clip's audio streams matched, from 0
    pub stream: usize,
    /// which programme recording, by its place in the list given
    pub against: usize,
}

/// Where `cam` really starts, from the programme recordings that overlap it. `approx`:
/// its start is a guess, so look much wider. `tick` is told how far along the work is
/// and answers false to stop.
pub fn place(cam: &Clip, approx: bool, pgms: &[Clip], tick: &mut dyn FnMut(f64) -> bool) -> Result<Option<Placed>> {
    let search = if approx { WIDE } else { SEARCH };
    let mut best: Option<Placed> = None;
    // A camera clock can be a whole hour out (wrong time zone, summer time), so that is
    // tried as well unless the sound already agrees well with the clock as it stands.
    let shifts = [0.0, 3600.0, -3600.0];
    for (sn, shift) in shifts.iter().enumerate() {
        let start = cam.start + shift;
        for (pn, p) in pgms.iter().enumerate() {
            let (lo, hi) = (start.max(p.start), (start + cam.dur).min(p.start + p.dur));
            if hi - lo < 60.0 {
                continue;
            }
            let chunk = CHUNK.min(hi - lo - 20.0);
            let mid = (lo + hi) / 2.0 - chunk / 2.0;
            let needle = dsp::pcm(&p.path, 0, RATE, mid - p.start, chunk)?;
            if needle.is_empty() {
                continue;
            }
            let w0 = (mid - start - search).max(0.0);
            for ch in 0..cam.streams {
                if !tick((sn as f64 + (pn as f64 + ch as f64 / cam.streams as f64) / pgms.len() as f64) / shifts.len() as f64) {
                    return Err(anyhow!("stopped"));
                }
                let hay = dsp::pcm(&cam.path, ch, RATE, w0, chunk + 2.0 * search)?;
                if hay.len() <= needle.len() {
                    continue;
                }
                let Some((k, score)) = dsp::find(&hay, &needle, RATE) else { continue };
                // the programme's sound at `mid` on its clock is at w0 + k/RATE in the clip
                let found = Placed { start: mid - (w0 + k as f64 / RATE as f64), score, stream: ch, against: pn };
                if best.as_ref().map(|b| score > b.score).unwrap_or(true) {
                    best = Some(found);
                }
            }
        }
        if best.as_ref().map(|b| b.score >= 2.0 * CONFIDENT).unwrap_or(false) {
            break;
        }
    }
    Ok(best)
}

fn secs(t: NaiveDateTime) -> f64 {
    t.and_utc().timestamp_millis() as f64 / 1000.0
}

fn at(t: f64) -> NaiveDateTime {
    chrono::DateTime::from_timestamp_millis((t * 1000.0).round() as i64).map(|d| d.naive_utc()).unwrap_or_default()
}

fn clip_of(a: &Value, path: PathBuf, start: NaiveDateTime) -> Clip {
    let streams = a["probe"]["streams"].as_array().map(|x| x.iter().filter(|x| x["type"] == "audio").count()).unwrap_or(0);
    Clip { id: i(a, "id").unwrap_or(0), name: s(a, "file_name"), path, start: secs(start), dur: f(a, "duration").unwrap_or(0.0), streams }
}

/// The recordings of a show that are placed by their sound: everything with a picture
/// or sound that is not a programme recording, and is in the show.
pub fn candidates(c: &rusqlite::Connection, show_id: i64) -> Result<Vec<Value>> {
    db::q(
        c,
        "SELECT a.id, a.file_name, a.sync, a.show_id FROM assets a JOIN recording_types t ON t.id=a.type_id
         WHERE a.show_id=? AND t.content IN ('camera','slides') AND a.kind IN ('video','audio') AND a.status NOT IN ('duplicate','excluded','replaced')
           AND a.acodec IS NOT NULL ORDER BY a.rec_start, a.id",
        &[json!(show_id)],
    )
}

pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let (asset, path, pgms) = {
        let c = ctx.db();
        let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
        let path = storage::readable(&c, &a)?;
        // programme recordings of the same space (of any, when this one's is not known)
        let mut pgms = Vec::new();
        for p in db::q(
            &c,
            "SELECT a.* FROM assets a JOIN recording_types t ON t.id=a.type_id
             WHERE a.show_id=?1 AND t.content='programme' AND a.kind IN ('video','audio') AND a.status NOT IN ('duplicate','excluded','replaced')
               AND a.id!=?2 AND a.acodec IS NOT NULL AND (?3 IS NULL OR a.space_id IS NULL OR a.space_id=?3) ORDER BY a.rec_start",
            &[a["show_id"].clone(), json!(asset_id), a["space_id"].clone()],
        )? {
            if let (Some(path), Some(start)) = (storage::readable(&c, &p)?, finish::start_of(&p)) {
                pgms.push(clip_of(&p, path, start));
            }
        }
        (a, path, pgms)
    };
    let path = path.ok_or_else(|| anyhow!("no copy of this recording can be read from this machine"))?;
    let clock = finish::clock_start(&asset).ok_or_else(|| anyhow!("this recording has no time to start looking from"))?;
    let approx = !finish::has_clock(&asset);
    let cam = clip_of(&asset, path, clock);
    let mut sync = json!({"clock_start": clock.format(finish::TS).to_string(), "approx": approx, "at": db::now()});
    let found = if cam.streams == 0 {
        sync["note"] = json!("no sound in this recording to match");
        None
    } else if pgms.is_empty() {
        sync["note"] = json!("no programme recording of this space to match it with");
        None
    } else {
        let mut tick = |frac: f64| {
            jobs::progress(ctx, job.id, frac, "matching its sound against the programme");
            !ctx.cancelled(job.id)
        };
        let found = place(&cam, approx, &pgms, &mut tick)?;
        if found.is_none() {
            sync["note"] = json!("no programme recording overlaps it, even an hour either way");
        }
        found
    };
    let c = ctx.db();
    if let Some(p) = &found {
        let start = at(p.start);
        let confident = p.score >= CONFIDENT;
        for (k, v) in [
            ("start", json!(start.format(finish::TS).to_string())),
            ("score", json!((p.score * 10.0).round() / 10.0)),
            ("confident", json!(confident)),
            ("stream", json!(p.stream + 1)),
            ("against", json!({"id": pgms[p.against].id, "name": pgms[p.against].name})),
            ("clock_error", json!(((p.start - cam.start) * 1000.0).round() / 1000.0)),
        ] {
            sync[k] = v;
        }
        if confident {
            // the recording's times are now the programme's: it may belong to another session
            let whole = at(p.start.round());
            let end = whole + Duration::milliseconds((cam.dur * 1000.0) as i64);
            db::exec(&c, "UPDATE assets SET rec_start=?, rec_end=? WHERE id=?",
                     &[json!(whole.format("%Y-%m-%dT%H:%M:%S").to_string()), json!(end.format("%Y-%m-%dT%H:%M:%S").to_string()), json!(asset_id)])?;
        }
    }
    db::exec(&c, "UPDATE assets SET sync=? WHERE id=?", &[sync, json!(asset_id)])?;
    // everything worked out again around it: a time set by hand stays set
    sort::derive(&c, asset_id)?;
    for comp in db::q(&c, "SELECT id FROM assets WHERE companion_of=?", &[json!(asset_id)])? {
        sort::autosort(&c, i(&comp, "id").unwrap_or(0))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                ((s >> 8) as f32 / 8388608.0 - 1.0) * 0.4
            })
            .collect()
    }

    fn wav(path: &std::path::Path, tracks: &[&[f32]], rate: u32) {
        // one mono stream for each track, as a camera lays its channels down
        let mut cmd = crate::tool_cmd("ffmpeg").unwrap();
        cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
        let dir = path.parent().unwrap();
        for (n, t) in tracks.iter().enumerate() {
            let raw = dir.join(format!("{}-{n}.f32", path.file_stem().unwrap().to_string_lossy()));
            let mut fh = std::fs::File::create(&raw).unwrap();
            for v in t.iter() {
                fh.write_all(&v.to_le_bytes()).unwrap();
            }
            cmd.args(["-f", "f32le", "-ar", &rate.to_string(), "-ac", "1", "-i"]).arg(&raw);
        }
        for n in 0..tracks.len() {
            cmd.args(["-map", &format!("{n}:a")]);
        }
        assert!(cmd.args(["-c:a", "pcm_s16le"]).arg(path).status().unwrap().success());
    }

    /// A room recorded twice: the programme, and a camera that started 12.34 s later by
    /// the programme's clock while its own clock says 9 s earlier, with the room's sound
    /// on its second track only.
    #[test]
    fn a_camera_clip_is_placed_by_its_sound() {
        if crate::tool("ffmpeg").is_none() {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("wyvern-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rate = 8000u32;
        let room = noise(200 * rate as usize, 3);
        let from = (12.34 * rate as f64) as usize;
        let heard: Vec<f32> = room[from..from + 150 * rate as usize].iter().zip(noise(150 * rate as usize, 8)).map(|(a, b)| 0.5 * a + 0.5 * b).collect();
        let hiss = noise(150 * rate as usize, 21);
        wav(&dir.join("pgm.mkv"), &[&room], rate);
        wav(&dir.join("cam.mkv"), &[&hiss, &heard], rate);
        let pgm = Clip { id: 1, name: "pgm".into(), path: dir.join("pgm.mkv"), start: 36_000.0, dur: 200.0, streams: 1 };
        let cam = |start: f64| Clip { id: 2, name: "cam".into(), path: dir.join("cam.mkv"), start, dur: 150.0, streams: 2 };
        let p = place(&cam(36_003.34), false, std::slice::from_ref(&pgm), &mut |_| true).unwrap().unwrap();
        assert!((p.start - 36_012.34).abs() < 0.002, "{p:?}");
        assert!(p.score > 2.0 * CONFIDENT && p.stream == 1 && p.against == 0, "{p:?}");
        // the same clip from a camera whose clock is an hour ahead
        let p = place(&cam(39_603.34), false, std::slice::from_ref(&pgm), &mut |_| true).unwrap().unwrap();
        assert!((p.start - 36_012.34).abs() < 0.002 && p.score > 2.0 * CONFIDENT, "{p:?}");
        // nothing overlaps a clip from another day; a stop is a stop
        assert_eq!(place(&cam(136_000.0), false, std::slice::from_ref(&pgm), &mut |_| true).unwrap(), None);
        assert!(place(&cam(36_003.34), false, std::slice::from_ref(&pgm), &mut |_| false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

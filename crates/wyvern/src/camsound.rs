//! A programme recording's sound, taken from its camera where its own is no use.
//!
//! The camera in a room is usually fed from the same desk as the recorder, so where the
//! recorder's sound is missing the camera has a second copy of the same thing. Three
//! faults of the job this is modelled on, and one cure:
//!
//! - **Far too quiet.** The recorder was fed 20 dB or more under its usual level: the
//!   sound is there, but it sits in the noise and is chopped to silence between words,
//!   and turning it up does not give a usable track. It is told by measuring, not by
//!   ear and not from one long correlation: the recording's speech level against its
//!   camera's over the same minute and a half, compared with the same pair measured on
//!   the space's other recordings (the same day's where there are any: desk and camera
//!   gains change between days). The level is the middle one of five looks spread through
//!   the recording, leaving out any that fall on dead sound, so that one silent stretch is
//!   not taken for the whole; and with only one other recording to compare with, the
//!   margin is half as wide again, because two good recordings of one room were measured
//!   11 dB apart. When it is the fault, the camera's sound is laid over
//!   every stretch a camera clip covers, at the level the recorder usually gets from
//!   that desk, and the recording is marked *sound replaced*.
//! - **Dead.** Digital silence for three seconds or more while the camera has sound: a
//!   muted or failed feed. The camera's sound is laid in, set to the level of the
//!   programme sound either side of it.
//! - **A break.** The recorder stopped and started again within 40 seconds. The sound
//!   file runs on past its recording by the length of the break, with the camera's sound
//!   in it, so that the talk's sound is whole across the join.
//!
//! Every join fades over 20 ms. A camera clip is used only when it was placed by its
//! sound and the match is trusted: a clip placed by its clock could be a second out.
//! Where no camera covers a stretch, the recording's own sound stays as it is and that
//! is said.

use crate::db::{self, f, i, s};
use crate::soundfix::{Wav, SR};
use crate::{dsp, finish, storage};
use anyhow::Result;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// The rate levels are measured at: speech is all below 4 kHz.
const LEVEL_RATE: u32 = 8000;
/// Seconds either side of a hole that set the level of what fills it.
const AROUND: f64 = 30.0;
/// Camera sound under this has nothing in it: not worth laying in.
const NOTHING_DB: f64 = -75.0;
const FADE: usize = SR / 50;
/// Above this share of full scale a peak is eased over, so that none is cut off.
const KNEE: f64 = 0.8;

#[derive(Clone, Debug)]
pub struct Opt {
    pub on: bool,
    /// this far under the space's usual level against its camera is the fault
    pub too_low_db: f64,
    /// dead stretches shorter than this are left alone
    pub min_dead_s: f64,
    /// a longer break between two recordings is not bridged
    pub max_gap_s: f64,
}

impl Opt {
    pub fn of(settings: &Value) -> Opt {
        let d = &settings["camera_sound"];
        Opt { on: d["on"] != json!(false), too_low_db: f(d, "too_low_db").unwrap_or(12.0).max(3.0), min_dead_s: f(d, "min_dead_s").unwrap_or(3.0).max(0.5), max_gap_s: f(d, "max_gap_s").unwrap_or(40.0).max(0.0) }
    }
}

/// A camera clip placed by its sound: where it starts on the clock the recordings share.
#[derive(Clone, Debug)]
pub struct Cam {
    pub name: String,
    pub path: PathBuf,
    /// which of its audio streams matched, from 0
    pub stream: usize,
    pub start: f64,
    pub dur: f64,
}

/// A programme recording and the camera clips that cover it.
#[derive(Clone, Debug)]
pub struct Pgm {
    pub path: PathBuf,
    pub start: f64,
    pub dur: f64,
    pub day: String,
    pub cams: Vec<Cam>,
    /// its level against its camera's, when that was measured before
    pub known: Option<f64>,
    /// its sound was replaced: its level says nothing about the space's usual one
    pub replaced: bool,
}

pub struct Plan {
    pub opt: Opt,
    pub me: Pgm,
    /// the space's other programme recordings
    pub others: Vec<Pgm>,
    /// the break after this recording that a camera covers: its seconds, and which camera
    pub gap: Option<(f64, usize)>,
}

impl Plan {
    /// How far the sound file runs on past the recording.
    pub fn tail(&self) -> f64 {
        if self.opt.on { self.gap.map(|g| g.0).unwrap_or(0.0) } else { 0.0 }
    }

    /// Everything the database knows that the work needs, so that it can be let go.
    pub fn of(c: &rusqlite::Connection, asset: &Value, show: &Value) -> Result<Plan> {
        let opt = Opt::of(&finish::settings(show));
        let secs = |t: chrono::NaiveDateTime| t.and_utc().timestamp_millis() as f64 / 1000.0;
        let mut cams = Vec::new();
        let mut pgms: Vec<(i64, Pgm)> = Vec::new();
        if !asset["space_id"].is_null() {
            for a in db::q(
                c,
                "SELECT a.*, t.content AS content FROM assets a JOIN recording_types t ON t.id=a.type_id
                 WHERE a.show_id=? AND a.space_id=? AND t.content IN ('camera','programme') AND a.kind IN ('video','audio')
                   AND a.status NOT IN ('duplicate','excluded','replaced') AND a.acodec IS NOT NULL ORDER BY a.rec_start, a.id",
                &[asset["show_id"].clone(), asset["space_id"].clone()],
            )? {
                let (Some(start), Some(dur)) = (finish::start_of(&a), f(&a, "duration")) else { continue };
                let Some(path) = storage::readable(c, &a)? else { continue };
                if s(&a, "content") == "camera" {
                    if a["sync"]["confident"] == json!(true) {
                        cams.push(Cam { name: s(&a, "file_name"), path, stream: (i(&a["sync"], "stream").unwrap_or(1) - 1).max(0) as usize, start: secs(start), dur });
                    }
                } else {
                    let o = db::one(c, "SELECT detail FROM outputs WHERE kind='soundfix' AND asset_id=?", &[a["id"].clone()])?.map(|o| o["detail"].clone()).unwrap_or(Value::Null);
                    pgms.push((i(&a, "id").unwrap_or(0), Pgm { path, start: secs(start), dur, day: start.date().to_string(), cams: Vec::new(), known: f(&o["level"], "rec_vs_cam_db"), replaced: o["sound_replaced"] == json!(true) }));
                }
            }
        }
        for (_, p) in pgms.iter_mut() {
            p.cams = cams.iter().filter(|v| (p.start + p.dur).min(v.start + v.dur) - p.start.max(v.start) > 30.0).cloned().collect();
        }
        let id = i(asset, "id").unwrap_or(0);
        let me = match pgms.iter().position(|(k, _)| *k == id) {
            Some(k) => pgms.remove(k).1,
            None => Pgm { path: PathBuf::new(), start: 0.0, dur: f(asset, "duration").unwrap_or(0.0), day: String::new(), cams: Vec::new(), known: None, replaced: false },
        };
        // the recorder stopped and started again: the next recording of the space begins within the limit
        let end = me.start + me.dur;
        let gap = pgms.iter().map(|(_, p)| p.start - end).filter(|g| *g > 0.1 && *g <= opt.max_gap_s && !me.path.as_os_str().is_empty()).fold(None, |m: Option<f64>, g| Some(m.map_or(g, |m| m.min(g))))
            .filter(|_| !pgms.iter().any(|(_, p)| p.start < end + 0.1 && p.start + p.dur > end + 0.1))
            .and_then(|g| me.cams.iter().position(|v| v.start <= end - 1.0 && v.start + v.dur >= end + g).map(|k| (g, k)));
        Ok(Plan { opt, me, others: pgms.into_iter().map(|(_, p)| p).collect(), gap })
    }
}

fn rms_db(x: &[f32]) -> f64 {
    if x.is_empty() {
        return -140.0;
    }
    let p = x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len() as f64;
    (10.0 * (p + 1e-14).log10()).max(-140.0)
}

/// The level of the louder half of a sound's 0.4 s blocks, in dB under full scale: the
/// speech, not the pauses between it.
pub fn speech_db(x: &[f32], rate: usize) -> f64 {
    let blk = (rate * 2 / 5).max(1);
    let n = x.len() / blk;
    if n < 4 {
        return rms_db(x);
    }
    let mut d: Vec<f64> = (0..n).map(|k| rms_db(&x[k * blk..(k + 1) * blk])).collect();
    d.sort_by(|a, b| a.partial_cmp(b).unwrap());
    d[n / 2..].iter().sum::<f64>() / (n - n / 2) as f64
}

/// Under this a stretch of a recording is dead, not quiet.
const DEAD_DB: f64 = -80.0;

/// A recording's speech level less its camera's over the same stretches: (the difference,
/// the recording's level, the camera's), in dB. Five looks spread through what both
/// cover, and the middle one of those where the recording is not dead.
pub fn pair(p: &Pgm) -> Option<(f64, f64, f64)> {
    for cam in &p.cams {
        let (lo, hi) = (p.start.max(cam.start), (p.start + p.dur).min(cam.start + cam.dur));
        let span = hi - lo;
        if span < 40.0 {
            continue;
        }
        let win = (span * 0.5).min(90.0);
        let mut looks = Vec::new();
        for share in [0.4, 0.1, 0.7, 0.25, 0.9] {
            let t = lo + (span - win) * share;
            let (Ok(x), Ok(v)) = (dsp::pcm(&p.path, 0, LEVEL_RATE, t - p.start, win), dsp::pcm(&cam.path, cam.stream, LEVEL_RATE, t - cam.start, win)) else { continue };
            let need = LEVEL_RATE as usize * 15;
            if x.len() < need || v.len() < need {
                continue;
            }
            let (a, b) = (speech_db(&x, LEVEL_RATE as usize), speech_db(&v, LEVEL_RATE as usize));
            if a > DEAD_DB && b > NOTHING_DB {
                looks.push((a - b, a, b));
            }
            // a short stretch is one look, however it is cut
            if span - win < 30.0 {
                break;
            }
        }
        if looks.is_empty() {
            continue;
        }
        looks.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
        return Some(looks[looks.len() / 2]);
    }
    None
}

/// How far the space's programme recordings usually sit from their camera's sound: the
/// median over the others, the same day's where there are any, and how many that was.
/// None with nothing to go on.
pub fn usual(me: &Pgm, others: &[Pgm]) -> Option<(f64, usize)> {
    let mut all = Vec::new();
    let mut same = Vec::new();
    for o in others.iter().filter(|o| !o.replaced) {
        let Some(v) = o.known.or_else(|| pair(o).filter(|g| g.1 > -70.0).map(|g| g.0)) else { continue };
        all.push(v);
        if o.day == me.day {
            same.push(v);
        }
    }
    let mut v = if same.is_empty() { all } else { same };
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (!v.is_empty()).then(|| (if v.len() % 2 == 1 { v[v.len() / 2] } else { (v[v.len() / 2 - 1] + v[v.len() / 2]) / 2.0 }, v.len()))
}

/// Stretches of digital silence of `min_s` or more in the first `frames` of a sound file:
/// (first second, last).
fn dead_runs(wav: &mut Wav, frames: usize, min_s: f64) -> Result<Vec<(f64, f64)>> {
    let blk = SR / 10;
    let n = frames.min(wav.frames) / blk;
    let mut quiet = Vec::with_capacity(n);
    let step = 100;
    let mut k = 0;
    while k < n {
        let m = step.min(n - k);
        let x = wav.read(k * blk, m * blk)?;
        for b in x.chunks(blk * wav.ch) {
            quiet.push(b.iter().all(|v| v.unsigned_abs() <= 2));
        }
        k += m;
    }
    let mut out = Vec::new();
    let mut at = 0;
    while at < quiet.len() {
        if !quiet[at] {
            at += 1;
            continue;
        }
        let mut z = at;
        while z < quiet.len() && quiet[z] {
            z += 1;
        }
        if (z - at) as f64 / 10.0 >= min_s {
            // to the sample: the silence began somewhere in the block before, and ends somewhere in the one after
            let live = |c: &[i16]| c.iter().any(|v| v.unsigned_abs() > 2);
            let mut a = at * blk;
            if at > 0 {
                let x = wav.read((at - 1) * blk, blk)?;
                a = (at - 1) * blk + x.chunks(wav.ch).rposition(live).map(|p| p + 1).unwrap_or(0);
            }
            let mut e = frames.min(wav.frames);
            if z < quiet.len() {
                let x = wav.read(z * blk, blk)?;
                e = z * blk + x.chunks(wav.ch).position(live).unwrap_or(blk);
            }
            out.push((a as f64 / SR as f64, e as f64 / SR as f64));
        }
        at = z;
    }
    Ok(out)
}

/// One channel of a stretch of a sound file, as the level meter wants it.
fn mono(wav: &mut Wav, from: f64, to: f64) -> Result<Vec<f32>> {
    let (a, z) = ((from.max(0.0) * SR as f64) as usize, (to.max(0.0) * SR as f64) as usize);
    let x = wav.read(a, z.saturating_sub(a))?;
    Ok(x.chunks(wav.ch).map(|c| c.iter().map(|v| *v as f32).sum::<f32>() / (32768.0 * wav.ch as f32)).collect())
}

/// The gain that puts a camera's sound at the level of the programme sound either side
/// of a hole: measured over the same seconds of both. None when there is nothing live
/// beside the hole to measure.
fn beside(wav: &mut Wav, me: &Pgm, cam: &Cam, a: f64, z: f64, limit: f64) -> Option<f64> {
    let mut own = Vec::new();
    let mut theirs = Vec::new();
    for (lo, hi) in [((a - AROUND).max(0.0), a), (z, (z + AROUND).min(limit))] {
        // only where the camera was rolling too
        let (lo, hi) = (lo.max(cam.start - me.start), hi.min(cam.start + cam.dur - me.start));
        if hi - lo < 2.0 {
            continue;
        }
        let x = mono(wav, lo, hi).ok()?;
        let Ok(v) = dsp::pcm(&cam.path, cam.stream, SR as u32, me.start + lo - cam.start, hi - lo) else { continue };
        own.extend(x);
        theirs.extend(v);
    }
    let (p, q) = (speech_db(&own, SR), speech_db(&theirs, SR));
    (own.len() >= SR * 2 && p > -70.0 && q > NOTHING_DB).then_some(p - q)
}

/// Lay `seconds` of a camera's sound into a sound file from `at`, at `gain` dB, on every
/// channel, faded in and out. A peak the gain would push past full scale is eased under
/// it, not cut off. What went in: (seconds, its level in dB, samples that were eased).
fn lay(wav: &mut Wav, at: f64, seconds: f64, cam: &Cam, from: f64, gain: f64, tick: &mut dyn FnMut(f64) -> bool) -> Result<(f64, f64, usize)> {
    let first = (at * SR as f64).round() as usize;
    let n = ((seconds * SR as f64).round() as usize).min(wav.frames.saturating_sub(first));
    if n < 2 * FADE {
        return Ok((0.0, -140.0, 0));
    }
    let mut child = crate::tool_cmd("ffmpeg")?
        .args(["-hide_banner", "-nostdin", "-v", "error", "-ss", &format!("{:.4}", from.max(0.0)), "-t", &format!("{:.4}", n as f64 / SR as f64 + 0.5), "-i"])
        .arg(&cam.path)
        .args(["-map", &format!("0:a:{}", cam.stream), "-ac", "1", "-ar", &SR.to_string(), "-f", "f32le", "-"])
        .stdout(Stdio::piped())
        // what it has to say is not read: a pipe nobody empties stops the program that fills it
        .stderr(Stdio::null())
        .spawn()?;
    let mut out = child.stdout.take().unwrap();
    let k = 10f64.powf(gain / 20.0);
    let (mut done, mut clipped, mut power) = (0usize, 0usize, 0.0f64);
    let mut raw = vec![0u8; SR * 4];
    let res = (|| -> Result<()> {
        while done < n {
            let want = (n - done).min(SR) * 4;
            let mut got = 0;
            while got < want {
                match out.read(&mut raw[got..want])? {
                    0 => break,
                    m => got += m,
                }
            }
            let m = got / 4;
            if m == 0 {
                break;
            }
            let mut block = Vec::with_capacity(m * wav.ch);
            for (j, b) in raw[..m * 4].chunks_exact(4).enumerate() {
                let pos = done + j;
                let edge = pos.min(n - 1 - pos);
                let ramp = if edge < FADE { 0.5 - 0.5 * (std::f64::consts::PI * edge as f64 / FADE as f64).cos() } else { 1.0 };
                let mut v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 * k * ramp;
                if v.abs() > KNEE {
                    clipped += 1;
                    v = v.signum() * (KNEE + (1.0 - KNEE) * ((v.abs() - KNEE) / (1.0 - KNEE)).tanh());
                }
                power += v * v;
                let v = (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                for _ in 0..wav.ch {
                    block.push(v);
                }
            }
            wav.write(first + done, &block)?;
            done += m;
            if !tick(done as f64 / n as f64) {
                anyhow::bail!("stopped");
            }
        }
        Ok(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    res?;
    Ok((done as f64 / SR as f64, if done > 0 { (10.0 * (power / done as f64 + 1e-14).log10()).max(-140.0) } else { -140.0 }, clipped))
}

fn r1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Look at a recording's sound file (already decoded to `wav_path`, with room at its end
/// for `plan.tail()` seconds) and lay in the camera's sound wherever the plan's faults
/// are found. What was found and done, as the output's detail records it.
pub fn apply(plan: &Plan, wav_path: &Path, tick: &mut dyn FnMut(f64, &str) -> bool) -> Result<Value> {
    let me = &plan.me;
    let mut out = json!({"camera": [], "sound_replaced": false, "extra_tail_s": 0.0});
    if !plan.opt.on {
        return Ok(out);
    }
    if me.cams.is_empty() {
        out["camera_note"] = json!("No camera recording placed by its sound covers this one: its level could not be compared, and nothing could be filled from a camera.");
        return Ok(out);
    }
    tick(0.0, "measuring its level against its camera's");
    let here = pair(me);
    let compared = usual(me, &plan.others);
    let norm = compared.map(|u| u.0);
    // one recording to compare with is thin ground: the margin is half as wide again
    let margin = plan.opt.too_low_db * if compared.map(|u| u.1 < 2).unwrap_or(true) { 1.5 } else { 1.0 };
    out["level"] = json!({"rec_vs_cam_db": here.map(|h| r1(h.0)), "rec_db": here.map(|h| r1(h.1)), "cam_db": here.map(|h| r1(h.2)), "usual_db": norm.map(r1), "compared_with": compared.map(|u| u.1).unwrap_or(0), "margin_db": r1(margin)});
    let mut wav = Wav::open(wav_path)?;
    let rec_frames = ((me.dur * SR as f64).round() as usize).min(wav.frames);
    let mut laid: Vec<Value> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let too_quiet = matches!((here, norm), (Some(h), Some(u)) if h.0 < u - margin);
    if too_quiet {
        let gain = norm.unwrap_or(0.0);
        let (mut first, mut last) = (f64::MAX, 0.0f64);
        for (n, cam) in me.cams.iter().enumerate() {
            // from where the one before left off: two clips of one camera can overlap by a moment
            let (a, z) = (me.start.max(cam.start).max(me.start + last), (me.start + me.dur).min(cam.start + cam.dur));
            if z - a < 1.0 {
                continue;
            }
            let (parts, name) = (me.cams.len() as f64, cam.name.clone());
            let (secs, level, clipped) = lay(&mut wav, a - me.start, z - a, cam, a - cam.start, gain, &mut |fr| tick((n as f64 + fr) / parts, &format!("laying in the sound of {name}")))?;
            if secs > 0.0 {
                first = first.min(a - me.start);
                last = last.max(a - me.start + secs);
                laid.push(json!({"kind": "too quiet", "at": (a - me.start).max(0.0), "seconds": secs, "camera": cam.name, "gain_db": r1(gain), "level_dbfs": r1(level), "eased": clipped}));
            }
        }
        if !laid.is_empty() {
            out["sound_replaced"] = json!(true);
            if first > 1.0 {
                notes.push(format!("The first {first:.0} s have no camera sound: the recording's own quiet sound is left there."));
            }
            if me.dur - last > 1.0 {
                notes.push(format!("The last {:.0} s have no camera sound: the recording's own quiet sound is left there.", me.dur - last));
            }
        }
    } else {
        let dead = dead_runs(&mut wav, rec_frames, plan.opt.min_dead_s)?;
        for (n, (a, z)) in dead.iter().enumerate() {
            let Some(cam) = me.cams.iter().find(|v| v.start <= me.start + a && v.start + v.dur >= me.start + z) else {
                notes.push(format!("{:.0} s of dead sound from {} into the recording, and no camera recording covers it.", z - a, crate::talks::hms(a.round() as i64)));
                continue;
            };
            // a camera with nothing on it either has nothing to give
            let probe = dsp::pcm(&cam.path, cam.stream, LEVEL_RATE, me.start + a - cam.start, (z - a).min(60.0)).unwrap_or_default();
            if rms_db(&probe) < NOTHING_DB {
                continue;
            }
            let gain = beside(&mut wav, me, cam, *a, *z, me.dur).or(norm).unwrap_or(0.0);
            let (parts, name) = (dead.len() as f64, cam.name.clone());
            let (secs, level, clipped) = lay(&mut wav, *a, z - a, cam, me.start + a - cam.start, gain, &mut |fr| tick((n as f64 + fr) / parts, &format!("filling dead sound from {name}")))?;
            if secs > 0.0 {
                laid.push(json!({"kind": "dead", "at": (a * 1000.0).round() / 1000.0, "seconds": (secs * 1000.0).round() / 1000.0, "camera": cam.name, "gain_db": r1(gain), "level_dbfs": r1(level), "eased": clipped}));
            }
        }
    }
    // the recorder stopped and started again: the sound runs on across the break
    if let Some((gap, k)) = plan.gap.filter(|_| wav.frames > rec_frames) {
        let cam = &me.cams[k];
        let gain = if too_quiet { norm.unwrap_or(0.0) } else { beside(&mut wav, me, cam, me.dur, me.dur, me.dur).or(norm).unwrap_or(0.0) };
        let name = cam.name.clone();
        let (secs, level, clipped) = lay(&mut wav, me.dur, gap, cam, me.start + me.dur - cam.start, gain, &mut |fr| tick(fr, &format!("bridging a break in the recording from {name}")))?;
        if secs > 0.0 {
            out["extra_tail_s"] = json!((secs * 1000.0).round() / 1000.0);
            laid.push(json!({"kind": "break", "at": me.dur, "seconds": secs, "camera": cam.name, "gain_db": r1(gain), "level_dbfs": r1(level), "eased": clipped}));
        }
    }
    wav.flush()?;
    out["camera"] = json!(laid);
    if !notes.is_empty() {
        out["camera_note"] = json!(notes.join(" "));
    }
    Ok(out)
}

/// What a recording's camera sound came to, in words: for a board cell, a note, a page.
pub fn words(detail: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let laid = detail["camera"].as_array().cloned().unwrap_or_default();
    let lv = &detail["level"];
    if detail["sound_replaced"] == json!(true) {
        let secs: f64 = laid.iter().filter(|l| s(l, "kind") == "too quiet").filter_map(|l| f(l, "seconds")).sum();
        out.push(format!(
            "SOUND REPLACED: the programme recording's sound came in far too quiet ({:+.1} dB against its camera's, where this space is usually {:+.1} dB), so the camera's sound is laid over {} of it at the usual level.",
            f(lv, "rec_vs_cam_db").unwrap_or(0.0), f(lv, "usual_db").unwrap_or(0.0), crate::talks::hms(secs.round() as i64)
        ));
    }
    for l in laid.iter().filter(|l| s(l, "kind") != "too quiet") {
        let (at, secs) = (f(l, "at").unwrap_or(0.0), f(l, "seconds").unwrap_or(0.0));
        out.push(match s(l, "kind").as_str() {
            "break" => format!("The recorder stopped at the end of this recording and started again {secs:.1} s later: the sound runs on across the break from the camera ({}).", s(l, "camera")),
            _ => format!("{secs:.1} s of dead sound at {} into the recording is filled from the camera ({}).", crate::talks::hms(at.round() as i64), s(l, "camera")),
        });
    }
    if let Some(n) = detail["camera_note"].as_str() {
        out.push(n.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::soundfix;
    use std::io::Write;

    /// Something like a voice: noise below 1 kHz, in syllables with pauses between.
    fn voice(seconds: usize, seed: u32, rate: usize) -> Vec<f32> {
        let mut x = seed.wrapping_mul(2654435761).max(1);
        let mut y = 0.0f32;
        (0..seconds * rate)
            .map(|n| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                y += 0.25 * ((x as f32 / u32::MAX as f32) * 2.0 - 1.0 - y);
                let t = n as f32 / rate as f32;
                let syllable = ((t * 2.3 + seed as f32).sin() * (t * 0.37).cos()).abs();
                y * if syllable > 0.25 { 1.0 } else { 0.02 }
            })
            .collect()
    }

    fn write(path: &Path, x: &[f32], rate: usize) {
        let raw = path.with_extension("f32");
        let mut fh = std::fs::File::create(&raw).unwrap();
        for v in x {
            fh.write_all(&v.to_le_bytes()).unwrap();
        }
        drop(fh);
        assert!(crate::tool_cmd("ffmpeg").unwrap().args(["-hide_banner", "-loglevel", "error", "-y", "-f", "f32le", "-ar", &rate.to_string(), "-ac", "1", "-i"]).arg(&raw).args(["-c:a", "pcm_s16le"]).arg(path).status().unwrap().success());
        let _ = std::fs::remove_file(raw);
    }

    fn scaled(x: &[f32], k: f32) -> Vec<f32> {
        x.iter().map(|v| v * k).collect()
    }

    /// How alike two sounds are, from -1 to 1.
    fn alike(a: &[f32], b: &[f32]) -> f64 {
        let n = a.len().min(b.len());
        let dot: f64 = a[..n].iter().zip(&b[..n]).map(|(x, y)| *x as f64 * *y as f64).sum();
        let (p, q): (f64, f64) = (a[..n].iter().map(|x| (*x as f64).powi(2)).sum(), b[..n].iter().map(|x| (*x as f64).powi(2)).sum());
        dot / (p.sqrt() * q.sqrt() + 1e-12)
    }

    fn opt() -> Opt {
        Opt { on: true, too_low_db: 12.0, min_dead_s: 3.0, max_gap_s: 40.0 }
    }

    fn pgm(path: &Path, start: f64, dur: f64, cams: Vec<Cam>) -> Pgm {
        Pgm { path: path.to_path_buf(), start, dur, day: "2026-12-11".into(), cams, known: None, replaced: false }
    }

    fn fix(plan: &Plan, dir: &Path, name: &str) -> (PathBuf, Value) {
        let part = dir.join(name);
        soundfix::decode_and_conceal(&plan.me.path, &part, &soundfix::Opt::of(&json!({})), plan.tail(), &mut |_| true).unwrap();
        let got = apply(plan, &part, &mut |_, _| true).unwrap();
        (part, got)
    }

    #[test]
    fn sound_far_too_quiet_is_taken_from_the_camera() {
        if crate::tool("ffmpeg").is_none() {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        const R: usize = 8000;
        let dir = std::env::temp_dir().join(format!("wyvern-camsound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // a room on a good day: the recorder gets the desk 6 dB hotter than the camera does
        let (one, two) = (voice(120, 1, R), voice(120, 2, R));
        write(&dir.join("good.wav"), &scaled(&one, 0.5), R);
        write(&dir.join("good-cam.wav"), &scaled(&one[10 * R..110 * R], 0.25), R);
        // and a recording fed 26 dB under that, with the camera as it always is
        write(&dir.join("quiet.wav"), &scaled(&two, 0.5 * 0.05), R);
        write(&dir.join("quiet-cam.wav"), &scaled(&two[5 * R..115 * R], 0.25), R);
        let cam = |name: &str, start: f64, dur: f64| Cam { name: name.into(), path: dir.join(name), stream: 0, start, dur };
        let good = pgm(&dir.join("good.wav"), 1000.0, 120.0, vec![cam("good-cam.wav", 1010.0, 100.0)]);
        let quiet = pgm(&dir.join("quiet.wav"), 2000.0, 120.0, vec![cam("quiet-cam.wav", 2005.0, 110.0)]);
        // measured, the pair says what was built: +6 dB on the good one, 20 dB under on the other
        let (g, q) = (pair(&good).unwrap(), pair(&quiet).unwrap());
        assert!((g.0 - 6.0).abs() < 0.5 && (q.0 + 20.0).abs() < 0.5, "{g:?} {q:?}");

        let plan = Plan { opt: opt(), me: quiet.clone(), others: vec![good.clone()], gap: None };
        let (part, got) = fix(&plan, &dir, "quiet audiofix.wav");
        assert_eq!((got["sound_replaced"].clone(), got["camera"].as_array().unwrap().len(), got["camera"][0]["kind"].clone(), got["camera"][0]["camera"].clone()), (json!(true), 1, json!("too quiet"), json!("quiet-cam.wav")));
        assert_eq!((got["camera"][0]["at"].as_f64(), got["camera"][0]["seconds"].as_f64(), got["camera"][0]["eased"].as_i64()), (Some(5.0), Some(110.0), Some(0)));
        assert_eq!((got["level"]["compared_with"].as_i64(), got["level"]["margin_db"].as_f64()), (Some(1), Some(18.0)));
        assert!((got["level"]["usual_db"].as_f64().unwrap() - 6.0).abs() < 0.5 && (got["camera"][0]["gain_db"].as_f64().unwrap() - 6.0).abs() < 0.5, "{got}");
        assert!(got["camera_note"].as_str().unwrap().contains("The first 5 s have no camera sound") && got["camera_note"].as_str().unwrap().contains("The last 5 s"), "{got}");
        // what is in the file now: the same words, in time, at the level the recorder usually gets
        let now = dsp::pcm(&part, 0, R as u32, 20.0, 60.0).unwrap();
        let want = scaled(&two[20 * R..80 * R], 0.5);
        assert!(alike(&now, &want) > 0.98, "{}", alike(&now, &want));
        assert!((speech_db(&now, R) - speech_db(&want, R)).abs() < 0.5, "{} {}", speech_db(&now, R), speech_db(&want, R));
        // and outside what the camera covers the recording's own quiet sound is still there
        let head = dsp::pcm(&part, 0, R as u32, 0.0, 4.5).unwrap();
        assert!((speech_db(&head, R) - speech_db(&scaled(&two[..R * 9 / 2], 0.025), R)).abs() < 0.5);
        assert!(words(&got)[0].starts_with("SOUND REPLACED: the programme recording's sound came in far too quiet (-20."), "{:?}", words(&got));

        // a recording at its usual level is left alone, whatever the faulty one beside it measures: a
        // recording whose sound was replaced says nothing about the room
        let mut faulty = quiet.clone();
        faulty.replaced = true;
        let third = pgm(&dir.join("good.wav"), 5000.0, 120.0, vec![cam("good-cam.wav", 5010.0, 100.0)]);
        let plan = Plan { opt: opt(), me: good.clone(), others: vec![faulty, third], gap: None };
        let (_, got) = fix(&plan, &dir, "good audiofix.wav");
        assert_eq!((got["sound_replaced"].clone(), got["camera"].clone()), (json!(false), json!([])));
        // with two to compare with the margin is the one set; a recording 10 dB down is inside it, as two good
        // recordings of one room can be
        write(&dir.join("lower.wav"), &scaled(&one, 0.5 * 0.316), R);
        let lower = pgm(&dir.join("lower.wav"), 7000.0, 120.0, vec![cam("good-cam.wav", 7010.0, 100.0)]);
        let (_, got) = fix(&Plan { opt: opt(), me: lower, others: vec![good.clone(), pgm(&dir.join("good.wav"), 5000.0, 120.0, vec![cam("good-cam.wav", 5010.0, 100.0)])], gap: None }, &dir, "lower audiofix.wav");
        assert_eq!((got["sound_replaced"].clone(), got["level"]["compared_with"].as_i64(), got["level"]["margin_db"].as_f64()), (json!(false), Some(2), Some(12.0)));
        assert!((got["level"]["rec_vs_cam_db"].as_f64().unwrap() + 4.0).abs() < 0.5, "{got}");
        // with nothing to compare it with, nothing is decided
        assert_eq!(usual(&quiet, &[]), None);
        let (_, got) = fix(&Plan { opt: opt(), me: quiet, others: vec![], gap: None }, &dir, "alone audiofix.wav");
        assert_eq!((got["sound_replaced"].clone(), got["level"]["usual_db"].clone()), (json!(false), Value::Null));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// On real recordings, by hand: `WYVERN_CAMSOUND_REAL=<file.json> cargo test -- --ignored real_recordings --nocapture`.
    /// The file names a programme recording (`me`) and the space's others, each `{path, start, dur, cams: [{path,
    /// start, dur, stream}]}` in seconds on one clock, a folder to write the sound file into (`out`), and whether its
    /// sound should come out replaced (`replaced`). The recordings are only read.
    #[test]
    #[ignore]
    fn real_recordings() {
        let Ok(spec) = std::env::var("WYVERN_CAMSOUND_REAL") else { return };
        let spec: Value = serde_json::from_str(&std::fs::read_to_string(spec).unwrap()).unwrap();
        let of = |v: &Value| Pgm {
            path: PathBuf::from(s(v, "path")), start: f(v, "start").unwrap(), dur: f(v, "dur").unwrap(), day: s(v, "day"), known: None, replaced: false,
            cams: v["cams"].as_array().unwrap().iter().map(|c| Cam { name: Path::new(&s(c, "path")).file_name().unwrap().to_string_lossy().to_string(), path: PathBuf::from(s(c, "path")), stream: i(c, "stream").unwrap_or(0) as usize, start: f(c, "start").unwrap(), dur: f(c, "dur").unwrap() }).collect(),
        };
        let me = of(&spec["me"]);
        let others: Vec<Pgm> = spec["others"].as_array().unwrap().iter().map(of).collect();
        for o in &others {
            println!("{}: against its camera {:?}", o.path.display(), pair(o));
        }
        println!("{}: against its camera {:?}; the space's usual {:?}", me.path.display(), pair(&me), usual(&me, &others));
        let plan = Plan { opt: opt(), me, others, gap: None };
        let t = std::time::Instant::now();
        let (part, got) = fix(&plan, Path::new(&s(&spec, "out")), "real audiofix.wav");
        println!("{:.1} s: {got:#}", t.elapsed().as_secs_f64());
        for w in words(&got) {
            println!("{w}");
        }
        println!("written: {} ({} bytes)", part.display(), std::fs::metadata(&part).unwrap().len());
        assert_eq!(got["sound_replaced"], spec["replaced"]);
    }

    #[test]
    fn dead_sound_and_a_break_are_filled_from_the_camera() {
        if crate::tool("ffmpeg").is_none() {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        const R: usize = SR;
        let dir = std::env::temp_dir().join(format!("wyvern-camfill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // ninety seconds in a room. The camera has all of it; the recorder started ten seconds in, was
        // dead from its 20 s to its 26 s, and stopped after a minute, to start again eight seconds later.
        let room = voice(90, 7, R);
        let mut rec = scaled(&room[10 * R..70 * R], 0.5);
        for v in rec[20 * R..26 * R].iter_mut() {
            *v = 0.0;
        }
        write(&dir.join("pgm.wav"), &rec, R);
        write(&dir.join("cam.wav"), &scaled(&room, 0.2), R);
        let cam = Cam { name: "cam.wav".into(), path: dir.join("cam.wav"), stream: 0, start: 2990.0, dur: 90.0 };
        let plan = Plan { opt: opt(), me: pgm(&dir.join("pgm.wav"), 3000.0, 60.0, vec![cam]), others: vec![], gap: Some((8.0, 0)) };
        assert_eq!(plan.tail(), 8.0);
        let (part, got) = fix(&plan, &dir, "pgm audiofix.wav");
        let laid = got["camera"].as_array().unwrap();
        let got_at: Vec<(String, f64, f64)> = laid.iter().map(|l| (s(l, "kind"), l["at"].as_f64().unwrap(), l["seconds"].as_f64().unwrap())).collect();
        assert_eq!(got_at.iter().map(|g| g.0.as_str()).collect::<Vec<_>>(), vec!["dead", "break"]);
        // found to within a few samples of where it is
        assert!((got_at[0].1 - 20.0).abs() < 0.002 && (got_at[0].2 - 6.0).abs() < 0.004 && got_at[1].1 == 60.0 && got_at[1].2 == 8.0, "{got_at:?}");
        assert_eq!((got["sound_replaced"].clone(), got["extra_tail_s"].as_f64()), (json!(false), Some(8.0)));
        // each is set to the level of the programme sound beside it: the camera is 8 dB under the recorder
        assert!(laid.iter().all(|l| (l["gain_db"].as_f64().unwrap() - 7.96).abs() < 0.5), "{got}");
        // the file is its recording and the break; the hole and the break hold what was said in the room
        let all = dsp::pcm(&part, 0, R as u32, 0.0, 0.0).unwrap();
        assert_eq!(all.len(), 68 * R);
        let want = scaled(&room[10 * R..78 * R], 0.5);
        for (a, z) in [(0, 20), (20, 26), (26, 60), (60, 68)] {
            let (x, y) = (&all[a * R + R / 10..z * R - R / 10], &want[a * R + R / 10..z * R - R / 10]);
            assert!(alike(x, y) > 0.98, "{a}-{z}: {}", alike(x, y));
            assert!((speech_db(x, R) - speech_db(y, R)).abs() < 0.7, "{a}-{z}: {} against {}", speech_db(x, R), speech_db(y, R));
        }
        let said = words(&got);
        assert!(said[0].starts_with("6.0 s of dead sound at 00:00:20 into the recording is filled from the camera (cam.wav)") && said[1].contains("started again 8.0 s later"), "{said:?}");
        // switched off, nothing is touched and the file is only its recording
        let off = Plan { opt: Opt { on: false, ..opt() }, me: plan.me.clone(), others: vec![], gap: plan.gap };
        assert_eq!(off.tail(), 0.0);
        let (part, got) = fix(&off, &dir, "off audiofix.wav");
        assert_eq!((got["camera"].clone(), dsp::pcm(&part, 0, R as u32, 0.0, 0.0).unwrap().len()), (json!([]), 60 * R));
        // a recording that is dead from end to end is dead, not quiet: it is filled as dead sound, at the level
        // the space's other recording has against the same camera (there is nothing live beside it to go by),
        // and a look that lands on dead sound is not taken for the recording's level
        write(&dir.join("dead.wav"), &vec![0.0; 60 * R], R);
        let dead = pgm(&dir.join("dead.wav"), 3010.0, 60.0, plan.me.cams.clone());
        assert_eq!(pair(&dead), None);
        let mut live = plan.me.clone();
        live.known = pair(&live).map(|g| g.0);
        assert!((live.known.unwrap() - 7.96).abs() < 0.5, "{:?}", live.known);
        let (part, got) = fix(&Plan { opt: opt(), me: dead, others: vec![live], gap: None }, &dir, "dead audiofix.wav");
        let laid = got["camera"].as_array().unwrap();
        assert_eq!((got["sound_replaced"].clone(), laid.len(), s(&laid[0], "kind"), laid[0]["at"].as_f64(), laid[0]["seconds"].as_f64()), (json!(false), 1, "dead".to_string(), Some(0.0), Some(60.0)));
        assert!((laid[0]["gain_db"].as_f64().unwrap() - 7.96).abs() < 0.5, "{got}");
        let now = dsp::pcm(&part, 0, R as u32, 5.0, 50.0).unwrap();
        assert!(alike(&now, &want[5 * R + 10 * R..55 * R + 10 * R]) > 0.98);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

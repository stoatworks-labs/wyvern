//! Inspection: find capture faults in a recording without watching it.
//!
//! The picture checks are the Example Show capture scan, carried over: ffmpeg reduces every
//! frame to a 32x18 grid of block averages stacked on a 32x18 grid of frame-to-frame
//! difference, and the patterns below are looked for in that stream. Every frame is
//! examined; nothing is sampled. Audio checks run in one more pass over the first audio
//! track; the rest come from the container and the schedule. Each check can be turned
//! off, and its thresholds changed, per show.

use crate::db::{self, f, i, s};
use crate::jobs::{self, Job};
use crate::{probe, sort, storage, Ctx};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};
use std::io::{BufRead, Read};
use std::path::Path;
use std::process::Stdio;

pub struct Param {
    pub key: &'static str,
    pub label: &'static str,
    pub default: f64,
}

pub struct Check {
    pub id: &'static str,
    pub group: &'static str,
    pub name: &'static str,
    pub help: &'static str,
    pub on: bool,
    pub params: &'static [Param],
}

const fn p(key: &'static str, label: &'static str, default: f64) -> Param {
    Param { key, label, default }
}

pub const CHECKS: &[Check] = &[
    Check { id: "decode_errors", group: "File", name: "Decode errors", help: "The decoder reported damage while reading the picture.", on: true, params: &[] },
    Check { id: "timestamp_gap", group: "File", name: "Missing frames", help: "Frames missing from the file: the recorder dropped them.", on: true, params: &[] },
    Check { id: "variable_frame_rate", group: "File", name: "Variable frame rate", help: "The stream's average and nominal frame rates differ.", on: true, params: &[] },
    Check { id: "av_length", group: "File", name: "Audio and picture lengths differ", help: "One track stops before the other.", on: true, params: &[p("tolerance", "Allowed difference, seconds", 1.0)] },
    Check { id: "missing_audio", group: "File", name: "No audio track", help: "A video file with no audio in it.", on: true, params: &[] },
    Check { id: "short_clip", group: "File", name: "Very short clip", help: "Shorter than a real recording is likely to be: a false start or a test.", on: true, params: &[p("min_seconds", "Shortest real clip, seconds", 10.0)] },
    Check { id: "format_mismatch", group: "File", name: "Format differs from the rest", help: "Resolution, frame rate or codec is not what most recordings of this type in the show use.", on: true, params: &[] },
    Check { id: "black", group: "Picture", name: "Black frames", help: "Whole frame black.", on: true, params: &[] },
    Check { id: "flat_colour", group: "Picture", name: "Flat colour", help: "Whole frame one flat colour: blue or green \"no signal\".", on: true, params: &[] },
    Check { id: "region_dropout", group: "Picture", name: "Region dropout", help: "A rectangle (PiP or slide window) snaps to black.", on: true, params: &[p("min_blocks", "Smallest area, 576ths of the frame", 6.0)] },
    Check { id: "flicker", group: "Picture", name: "Flicker", help: "The picture, or part of it, jumps away and snaps back.", on: true, params: &[p("max_flicker", "Longest jump counted, seconds", 1.5)] },
    Check { id: "stutter", group: "Picture", name: "Stutter", help: "Isolated repeated frames in otherwise moving video.", on: true, params: &[] },
    Check { id: "freeze", group: "Picture", name: "Freeze", help: "The picture stops for a while in otherwise moving video.", on: true, params: &[p("max_freeze", "In programme, stills longer than this are content, seconds", 10.0)] },
    Check { id: "audio_dropout", group: "Audio", name: "Audio dropout", help: "A short burst of digital silence on its own.", on: true, params: &[p("silence_db", "Silence level, dB", -90.0), p("silence_min", "Shortest dropout, seconds", 0.02)] },
    Check { id: "audio_silence", group: "Audio", name: "Audio silence", help: "Longer or repeated digital silence: muted, gated or unplugged.", on: true, params: &[] },
    Check { id: "audio_clipping", group: "Audio", name: "Clipping", help: "Samples sitting at full scale.", on: true, params: &[p("peak_db", "Peak at or above, dBFS", -0.1), p("min_count", "Samples at peak", 50.0)] },
    Check { id: "dead_channel", group: "Audio", name: "Dead channel", help: "One channel silent while another carries sound.", on: true, params: &[p("dead_db", "Dead below, dB RMS", -80.0), p("live_db", "Live above, dB RMS", -60.0)] },
    Check { id: "loudness", group: "Audio", name: "Loudness out of range", help: "Integrated loudness of the whole file, EBU R128.", on: true, params: &[p("min_lufs", "Quietest allowed, LUFS", -35.0), p("max_lufs", "Loudest allowed, LUFS", -10.0)] },
    Check { id: "slot_coverage", group: "Schedule", name: "Does not cover its session", help: "The recording starts after, or ends before, the session it is filed under.", on: true, params: &[p("min_percent", "Least of the slot covered, %", 95.0)] },
    Check { id: "colour_range", group: "Colour", name: "Levels do not match the range", help: "A picture that sits below video black, or far above video white, though it is flagged video range; or one flagged full range that never leaves video range. Measured from frames sampled through the file.", on: true, params: &[p("deep_percent", "Picture well below black, %", 0.5)] },
    Check { id: "colour_tags", group: "Colour", name: "Colour flags look wrong", help: "Flags that contradict each other or the picture: an SD matrix on an HD picture, an HDR transfer without BT.2020 primaries or in 8 bits.", on: true, params: &[] },
    Check { id: "colour_mismatch", group: "Colour", name: "Colour differs from the rest", help: "Pixel format, range, matrix or colour space is not what most recordings of this type in the show use.", on: true, params: &[] },
    Check { id: "colour_log", group: "Colour", name: "Looks like log, not flagged", help: "A camera recording whose blacks are lifted and whose colour is thin, with nothing in the file to say it is log.", on: true, params: &[] },
    Check { id: "colour_depth", group: "Colour", name: "Fewer bits than the file has", help: "A 10-bit or deeper file whose picture only uses 8 bits' worth of values. Found when the recorder kept the picture exactly (uncompressed or lossless); a lossy codec smears the evidence.", on: true, params: &[] },
    Check { id: "colour_untagged", group: "Colour", name: "Colour not stated", help: "The file carries no colour flags at all. Common and usually harmless; players then guess from the picture size.", on: false, params: &[] },
];

const VIDEO_CHECKS: &[&str] = &["decode_errors", "black", "flat_colour", "region_dropout", "flicker", "stutter", "freeze"];
const AUDIO_CHECKS: &[&str] = &["audio_dropout", "audio_silence", "audio_clipping", "dead_channel", "loudness"];

/// How much of a video-range picture may sit well below black, from a show's settings.
pub fn colour_opts(checks: &Value) -> f64 {
    Cfg(checks.clone()).p("colour_range", "deep_percent")
}

fn fixed(v: &str) -> &'static str {
    match v {
        "high" => "high",
        "medium" => "medium",
        _ => "low",
    }
}

/// What a colour investigation found, as (check, confidence, note).
fn colour_findings(colour: &Value) -> Vec<(&'static str, &'static str, String)> {
    colour["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| CHECKS.iter().find(|c| c.id == s(f, "check")).map(|c| (c.id, fixed(&s(f, "conf")), s(f, "note"))))
        .collect()
}

/// Drop what checks the show has turned off found, so that a recording's colour notes
/// and its inspection events agree.
pub fn only_enabled(checks: &Value, colour: &mut Value) {
    let cfg = Cfg(checks.clone());
    if let Some(f) = colour["findings"].as_array_mut() {
        f.retain(|x| cfg.on(&s(x, "check")));
    }
}

/// After a colour investigation run on its own: replace the colour findings of a
/// recording that has been inspected, and settle its verdict again.
pub fn apply_colour(c: &rusqlite::Connection, asset_id: i64, checks: &Value, colour: &Value) -> Result<()> {
    let a = db::must(c, "SELECT verdict, inspect_summary, inspected_at FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
    if s(&a, "inspected_at").is_empty() || s(&a, "verdict") == "ERROR" {
        return Ok(());
    }
    let cfg = Cfg(checks.clone());
    db::exec(c, "DELETE FROM events WHERE asset_id=? AND check_id LIKE 'colour!_%' ESCAPE '!'", &[json!(asset_id)])?;
    for (check, conf, note) in colour_findings(colour) {
        if cfg.on(check) {
            db::exec(
                c,
                "INSERT INTO events (asset_id, check_id, start, end, confidence, detail) VALUES (?,?,0,0,?,?)",
                &[json!(asset_id), json!(check), json!(conf), json!({"file_level": true, "note": note})],
            )?;
        }
    }
    let rows = db::q(c, "SELECT check_id, confidence FROM events WHERE asset_id=?", &[json!(asset_id)])?;
    let verdict = if rows.iter().any(|r| s(r, "confidence") != "low") {
        "ISSUES"
    } else if !rows.is_empty() {
        "CHECK"
    } else {
        "CLEAN"
    };
    let mut counts = Map::new();
    for r in &rows {
        let k = s(r, "check_id");
        let n = counts.get(&k).and_then(|x| x.as_i64()).unwrap_or(0);
        counts.insert(k, json!(n + 1));
    }
    let mut summary = a["inspect_summary"].as_object().cloned().unwrap_or_default();
    summary.insert("counts".into(), Value::Object(counts));
    db::exec(c, "UPDATE assets SET verdict=?, inspect_summary=? WHERE id=?", &[json!(verdict), Value::Object(summary), json!(asset_id)])?;
    Ok(())
}

pub fn catalogue() -> Value {
    Value::Array(
        CHECKS
            .iter()
            .map(|c| {
                json!({"id": c.id, "group": c.group, "name": c.name, "help": c.help, "on": c.on,
                       "params": c.params.iter().map(|p| json!({"key": p.key, "label": p.label, "default": p.default})).collect::<Vec<_>>()})
            })
            .collect(),
    )
}

/// A show's check settings over the defaults.
struct Cfg(Value);

impl Cfg {
    fn on(&self, id: &str) -> bool {
        self.0[id]["enabled"].as_bool().unwrap_or_else(|| CHECKS.iter().find(|c| c.id == id).map(|c| c.on).unwrap_or(false))
    }
    fn p(&self, id: &str, key: &str) -> f64 {
        self.0[id][key].as_f64().unwrap_or_else(|| {
            CHECKS.iter().find(|c| c.id == id).and_then(|c| c.params.iter().find(|p| p.key == key)).map(|p| p.default).unwrap_or(0.0)
        })
    }
    fn any(&self, ids: &[&str]) -> bool {
        ids.iter().any(|i| self.on(i))
    }
}

const GW: usize = 32;
const GH: usize = 18;
const NB: usize = GW * GH;
const FRAME_BYTES: usize = GW * (GH * 2) * 3;

struct Ev {
    check: &'static str,
    start: f64,
    end: f64,
    f0: i64,
    frames: i64,
    conf: &'static str,
    d: Map<String, Value>,
}

fn ev(check: &'static str, start: f64, end: f64, conf: &'static str, d: Value) -> Ev {
    Ev { check, start, end, f0: -1, frames: 0, conf, d: d.as_object().cloned().unwrap_or_default() }
}

struct Raw {
    kind: &'static str,
    f0: usize,
    f1: usize,
    blocks: usize,
    bbox: [f64; 4],
    magnitude: f64,
    count: usize,
}

fn bbox(blocks: &[u16]) -> [f64; 4] {
    let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
    let xs = blocks.iter().map(|b| *b as usize % GW);
    let ys = blocks.iter().map(|b| *b as usize / GW);
    [
        r3(xs.clone().min().unwrap_or(0) as f64 / GW as f64),
        r3(ys.clone().min().unwrap_or(0) as f64 / GH as f64),
        r3((xs.max().unwrap_or(0) + 1) as f64 / GW as f64),
        r3((ys.max().unwrap_or(0) + 1) as f64 / GH as f64),
    ]
}

struct Scan {
    frames: usize,
    flat_runs: Vec<(usize, usize, &'static str, [u32; 3])>,
    static_runs: Vec<(usize, usize)>,
    raw: Vec<Raw>,
    stderr: String,
    /// read again in software after the hardware decoder failed on it
    software: bool,
}

/// A line ffmpeg writes when the hardware decoder, not the file, is at fault.
fn hardware_failure(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("hardware accelerator") || l.contains("hwaccel") || l.contains("videotoolbox")
}

/// The Mac's hardware decoder is several times faster than software, and refuses some
/// camera files it should read: it drops their frames and reports each one as an error.
/// That is no fault in the recording, so such a file is read again in software.
fn scan_video(ctx: &Ctx, job: i64, path: &Path, fps: f64, duration: f64, cfg: &Cfg) -> Result<Scan> {
    if cfg!(target_os = "macos") {
        if let Some(sc) = scan_pass(ctx, job, path, fps, duration, cfg, true)? {
            return Ok(sc);
        }
        jobs::progress(ctx, job, 0.0, "the hardware decoder failed on this file: reading it in software");
    }
    let mut sc = scan_pass(ctx, job, path, fps, duration, cfg, false)?.ok_or_else(|| anyhow!("the picture could not be read"))?;
    sc.software = cfg!(target_os = "macos");
    Ok(sc)
}

/// One pass over the picture. `hardware`: decode with the Mac's hardware decoder, and
/// give up with `None` as soon as it reports a failure of its own.
fn scan_pass(ctx: &Ctx, job: i64, path: &Path, fps: f64, duration: f64, cfg: &Cfg, hardware: bool) -> Result<Option<Scan>> {
    let maxflick = ((cfg.p("flicker", "max_flicker") * fps).round() as usize).max(2);
    let min_blocks = cfg.p("region_dropout", "min_blocks") as usize;
    let vf = format!(
        "[0:v:0]scale=640:360:flags=fast_bilinear,format=yuv420p,split[a][b];\
         [a]scale={GW}:{GH}:flags=area,format=yuv444p[g];\
         [b]tblend=all_mode=difference,\
         lutyuv=y='clip(val*8,0,255)':u='clip(val*8,0,255)':v='clip(val*8,0,255)',\
         scale={GW}:{GH}:flags=area,format=yuv444p[d];[g][d]vstack"
    );
    let mut cmd = crate::tool_cmd("ffmpeg")?;
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error"]);
    if hardware {
        cmd.args(["-hwaccel", "videotoolbox"]);
    }
    cmd.arg("-i").arg(path).args([
        "-an", "-sn", "-filter_complex", &vf, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv444p", "-",
    ]);
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut out = std::io::BufReader::with_capacity(1 << 20, child.stdout.take().unwrap());
    let errpipe = child.stderr.take().unwrap();
    let hw_failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = hw_failed.clone();
    let errthread = std::thread::spawn(move || {
        let mut r = std::io::BufReader::new(errpipe);
        let (mut t, mut raw) = (String::new(), Vec::new());
        loop {
            raw.clear();
            match r.read_until(b'\n', &mut raw) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let line = String::from_utf8_lossy(&raw);
            if hardware && hardware_failure(&line) {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            t.push_str(&line);
        }
        t
    });
    let gave_up = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
    };

    let mut flat_runs = Vec::new();
    let mut static_runs = Vec::new();
    let mut raw: Vec<Raw> = Vec::new();
    let mut flat: Option<(usize, &'static str, [u32; 3])> = None;
    let mut static_start: Option<usize> = None;
    // open flicker candidates: start frame, blocks, their levels before the jump, size of the jump
    let mut cands: Vec<(usize, Vec<u16>, Vec<u8>, f64)> = Vec::new();
    // open region dropouts: start frame, blocks, level before
    let mut regions: Vec<(usize, Vec<u16>, f64)> = Vec::new();
    let mut prev = [0u8; NB];
    let mut have_prev = false;
    let mut n = 1usize; // the difference filter emits nothing for frame 0
    let mut refm = 0.0f64; // typical frame-to-frame movement while the picture is live
    let est_total = ((duration * fps) as usize).max(1);
    let mut buf = vec![0u8; FRAME_BYTES];
    let mut last = std::time::Instant::now();

    while out.read_exact(&mut buf).is_ok() {
        if hw_failed.load(std::sync::atomic::Ordering::Relaxed) {
            gave_up(&mut child);
            let _ = errthread.join();
            return Ok(None);
        }
        let gy = &buf[0..NB];
        let dy = &buf[NB..2 * NB];
        let gu = &buf[2 * NB..3 * NB];
        let gv = &buf[4 * NB..5 * NB];
        let range = |v: &[u8]| (*v.iter().max().unwrap() as i32) - (*v.iter().min().unwrap() as i32);
        let sum = |v: &[u8]| v.iter().map(|x| *x as u32).sum::<u32>();
        let mx = *gy.iter().max().unwrap();

        // whole frame flat / black
        let kind = if mx < 40 && sum(gy) < 20 * NB as u32 {
            Some("black")
        } else if range(gy) <= 8 && range(gu) <= 6 && range(gv) <= 6 {
            Some(if mx < 40 { "black" } else { "flat_colour" })
        } else {
            None
        };
        match (kind, flat) {
            (Some(k), Some((_, fk, _))) if k == fk => {}
            (Some(k), old) => {
                if let Some((s0, fk, yuv)) = old {
                    flat_runs.push((s0, n - 1, fk, yuv));
                }
                flat = Some((n, k, [sum(gy) / NB as u32, sum(gu) / NB as u32, sum(gv) / NB as u32]));
            }
            (None, Some((s0, fk, yuv))) => {
                flat_runs.push((s0, n - 1, fk, yuv));
                flat = None;
            }
            (None, None) => {}
        }

        if have_prev {
            let mdy = *dy.iter().max().unwrap();
            let sdy = sum(dy) as f64;
            // same as the previous frame (exactly, or nearly so after compression)
            if sdy == 0.0 || (refm > 200.0 && sdy < 0.1 * refm) {
                static_start.get_or_insert(n);
            } else {
                refm = if refm == 0.0 { sdy } else { 0.98 * refm + 0.02 * sdy };
                if let Some(s0) = static_start.take() {
                    static_runs.push((s0, n - 1));
                }
            }
            // open flicker candidates: has the picture snapped back?
            if !cands.is_empty() {
                let mut keep = Vec::new();
                for c in cands.drain(..) {
                    let len = c.1.len() as f64;
                    let r = c.1.iter().zip(&c.2).map(|(i, b)| (gy[*i as usize] as f64 - *b as f64).abs()).sum::<f64>() / len;
                    if r <= (0.2 * c.3).max(3.0) {
                        let step = c.1.iter().map(|i| (gy[*i as usize] as f64 - prev[*i as usize] as f64).abs()).sum::<f64>() / len;
                        if step >= 0.5 * c.3 {
                            raw.push(Raw { kind: "flicker", f0: c.0, f1: n - 1, blocks: c.1.len(), bbox: bbox(&c.1), magnitude: (c.3 * 10.0).round() / 10.0, count: 1 });
                        }
                    } else if n - c.0 <= maxflick {
                        keep.push(c);
                    }
                }
                cands = keep;
            }
            // open region dropouts: still dark?
            if !regions.is_empty() {
                let mut keep = Vec::new();
                for r in regions.drain(..) {
                    let dark = r.1.iter().filter(|i| gy[**i as usize] < 30).count();
                    if (dark as f64) < 0.8 * r.1.len() as f64 {
                        raw.push(Raw { kind: "region_dropout", f0: r.0, f1: n - 1, blocks: r.1.len(), bbox: bbox(&r.1), magnitude: r.2, count: 1 });
                    } else {
                        keep.push(r);
                    }
                }
                regions = keep;
            }
            // abrupt change in this frame?
            if mdy >= 48 {
                let sblk: Vec<u16> = (0..NB).filter(|i| (gy[*i] as i32 - prev[*i] as i32).abs() >= 10).map(|i| i as u16).collect();
                if sblk.len() >= min_blocks.max(1) {
                    let len = sblk.len() as f64;
                    let e = sblk.iter().map(|i| (gy[*i as usize] as f64 - prev[*i as usize] as f64).abs()).sum::<f64>() / len;
                    let before = sblk.iter().map(|i| prev[*i as usize] as f64).sum::<f64>() / len;
                    let amax = sblk.iter().map(|i| gy[*i as usize]).max().unwrap();
                    let amin = sblk.iter().map(|i| gy[*i as usize]).min().unwrap();
                    if amax < 30 && amax - amin <= 6 && before >= 45.0 && (sblk.len() as f64) < 0.95 * NB as f64 && regions.len() < 4 {
                        regions.push((n, sblk.clone(), (before * 10.0).round() / 10.0));
                    }
                    let base: Vec<u8> = sblk.iter().map(|i| prev[*i as usize]).collect();
                    cands.push((n, sblk, base, e));
                    if cands.len() > 8 {
                        cands.remove(0);
                    }
                }
            }
        }
        prev.copy_from_slice(gy);
        have_prev = true;
        n += 1;
        if last.elapsed().as_secs() >= 2 {
            last = std::time::Instant::now();
            if ctx.cancelled(job) {
                let _ = child.kill();
                let _ = child.wait();
                bail!("cancelled");
            }
            jobs::progress(ctx, job, 0.75 * (n as f64 / est_total as f64).min(1.0), "checking the picture");
        }
    }
    let _ = child.wait();
    let stderr = errthread.join().unwrap_or_default().trim().to_string();
    if hw_failed.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(None);
    }
    if let Some((s0, fk, yuv)) = flat {
        flat_runs.push((s0, n - 1, fk, yuv));
    }
    if let Some(s0) = static_start {
        static_runs.push((s0, n - 1));
    }
    for r in regions {
        raw.push(Raw { kind: "region_dropout", f0: r.0, f1: n - 1, blocks: r.1.len(), bbox: bbox(&r.1), magnitude: r.2, count: 1 });
    }
    if n <= 1 {
        let tail: String = stderr.chars().rev().take(300).collect::<String>().chars().rev().collect();
        bail!("no frames decoded: {}", if tail.is_empty() { "unknown ffmpeg error".into() } else { tail });
    }
    Ok(Some(Scan { frames: n, flat_runs, static_runs, raw, stderr, software: false }))
}

/// Presentation time of every video frame, from the container (no decoding).
fn packet_times(path: &Path) -> Vec<f64> {
    let Ok(mut cmd) = crate::tool_cmd("ffprobe") else { return vec![] };
    let out = cmd
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time", "-of", "csv=p=0"])
        .arg(path)
        .output();
    let Ok(out) = out else { return vec![] };
    let mut v: Vec<f64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split(',').next().and_then(|x| x.trim().parse().ok()))
        .collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if s.is_empty() { 0.0 } else { s[s.len() / 2] }
}

#[allow(clippy::too_many_arguments)]
fn picture_events(ctx: &Ctx, job: i64, path: &Path, fps: f64, duration: f64, content: &str, cfg: &Cfg, events: &mut Vec<Ev>, notes: &mut Vec<String>, summary: &mut Map<String, Value>) -> Result<()> {
    let mut pts = packet_times(path);
    let sc = scan_video(ctx, job, path, fps, duration, cfg)?;
    let nframes = sc.frames;
    summary.insert("frames".into(), json!(nframes));
    if sc.software {
        notes.push("read with the software decoder: this Mac's hardware decoder could not decode the file".into());
    }
    if !sc.stderr.is_empty() {
        let lines = sc.stderr.lines().count();
        let tail: Vec<&str> = sc.stderr.lines().rev().take(4).collect();
        events.push(ev("decode_errors", 0.0, 0.0, if lines > 3 { "high" } else { "medium" },
                       json!({"file_level": true, "messages": lines, "note": tail.into_iter().rev().collect::<Vec<_>>().join(" | ")})));
    }
    if !pts.is_empty() && (pts.len() as i64 - nframes as i64).abs() > 2 {
        notes.push(format!("container lists {} frames, {} decoded; times use frame count", pts.len(), nframes));
        pts.clear();
    }
    let t0 = pts.first().copied().unwrap_or(0.0);
    let tm = |fr: usize| -> f64 {
        if pts.is_empty() { fr as f64 / fps } else { pts[fr.min(pts.len() - 1)] - t0 }
    };
    let mk = |check: &'static str, f0: usize, f1: usize, conf: &'static str, d: Value| Ev {
        check,
        start: r3(tm(f0)),
        end: r3(tm(f1) + 1.0 / fps),
        f0: f0 as i64,
        frames: (f1 - f0 + 1) as i64,
        conf,
        d: d.as_object().cloned().unwrap_or_default(),
    };
    fn covered(events: &[Ev], f0: usize, f1: usize, kinds: &[&str]) -> bool {
        events.iter().any(|o| kinds.contains(&o.check) && o.f0 >= 0 && o.f0 <= f1 as i64 && o.f0 + o.frames - 1 >= f0 as i64)
    }
    let last = nframes - 1;

    // whole-frame black / flat colour
    for (f0, f1, kind, yuv) in &sc.flat_runs {
        let edge = *f0 <= 1 || *f1 >= last;
        let mut d = json!({"bbox": [0, 0, 1, 1], "area": 1.0, "yuv": yuv});
        if edge {
            d["note"] = json!("at start/end of file");
        }
        events.push(mk(kind, *f0, *f1, if edge { "low" } else { "high" }, d));
    }
    // region dropouts
    for r in sc.raw.iter().filter(|r| r.kind == "region_dropout") {
        if covered(events, r.f0, r.f1, &["black", "flat_colour"]) {
            continue;
        }
        let secs = (r.f1 - r.f0 + 1) as f64 / fps;
        let mut d = json!({"bbox": r.bbox, "area": r3(r.blocks as f64 / NB as f64), "magnitude": r.magnitude});
        if secs > 10.0 {
            d["note"] = json!("long: may be a deliberately black slide or blackout");
        }
        events.push(mk("region_dropout", r.f0, r.f1, if secs <= 10.0 { "high" } else { "low" }, d));
    }
    // flickers, merged into bursts
    let mut fl: Vec<&Raw> = sc
        .raw
        .iter()
        .filter(|r| r.kind == "flicker" && !covered(events, r.f0, r.f1, &["black", "flat_colour", "region_dropout"]))
        .collect();
    fl.sort_by(|a, b| a.f0.cmp(&b.f0).then(b.blocks.cmp(&a.blocks)));
    let mut bursts: Vec<Raw> = Vec::new();
    for r in fl {
        match bursts.last_mut() {
            Some(b) if (r.f0 as f64) <= b.f1 as f64 + fps => {
                if r.f1 > b.f1 {
                    if r.f0 > b.f1 {
                        b.count += 1;
                    }
                    b.f1 = r.f1;
                }
                if r.blocks > b.blocks {
                    b.blocks = r.blocks;
                    b.bbox = r.bbox;
                }
                b.magnitude = b.magnitude.max(r.magnitude);
            }
            _ => bursts.push(Raw { kind: "flicker", f0: r.f0, f1: r.f1, blocks: r.blocks, bbox: r.bbox, magnitude: r.magnitude, count: 1 }),
        }
    }
    for b in &bursts {
        let area = b.blocks as f64 / NB as f64;
        let conf = if b.magnitude >= 25.0 && area >= 0.05 {
            "high"
        } else if b.magnitude >= if area >= 0.05 { 15.0 } else { 40.0 } {
            "medium"
        } else {
            "low"
        };
        events.push(mk("flicker", b.f0, b.f1, conf, json!({"bbox": b.bbox, "area": r3(area), "magnitude": b.magnitude, "count": b.count})));
    }

    // repeated frames / freezes
    let static_frames: usize = sc.static_runs.iter().map(|(a, b)| b - a + 1).sum();
    let frac = static_frames as f64 / nframes as f64;
    summary.insert("static_fraction".into(), json!(r3(frac)));
    let singles = sc.static_runs.iter().filter(|(a, b)| a == b).count();
    if content == "slides" {
        // slides are meant to sit still
    } else if (0.4..=0.6).contains(&frac) && singles as f64 > 0.9 * sc.static_runs.len().max(1) as f64 {
        notes.push(format!("every other frame repeats: looks like {}p material recorded at {}p", fps / 2.0, fps));
    } else {
        let live = fps.round() as usize; // a second of movement either side = isolated
        let mut clusters: Vec<Vec<(usize, usize)>> = Vec::new();
        for (a, b) in &sc.static_runs {
            match clusters.last_mut() {
                Some(c) if a - c.last().unwrap().1 <= live => c.push((*a, *b)),
                _ => clusters.push(vec![(*a, *b)]),
            }
        }
        let max_freeze = cfg.p("freeze", "max_freeze");
        let mut long_static = Vec::new();
        for c in &clusters {
            let (a, b) = (c[0].0, c.last().unwrap().1);
            if covered(events, a, b, &["black", "flat_colour", "flicker", "region_dropout"]) {
                continue;
            }
            let longest = c.iter().map(|(x, y)| y - x + 1).max().unwrap();
            let repeated: usize = c.iter().map(|(x, y)| y - x + 1).sum();
            if longest as f64 >= 0.5 * fps {
                let secs = longest as f64 / fps;
                if content == "camera" || secs <= max_freeze {
                    events.push(mk("freeze", a, b, if content == "camera" { "high" } else { "medium" }, json!({"bbox": [0, 0, 1, 1], "area": 1.0})));
                } else {
                    long_static.push(json!([(tm(a) * 10.0).round() / 10.0, (tm(b) * 10.0).round() / 10.0]));
                }
            } else if (b - a + 1) as f64 <= 30.0 * fps {
                let cam = content == "camera";
                let mut d = json!({"bbox": [0, 0, 1, 1], "area": 1.0, "repeated_frames": repeated});
                if !cam {
                    d["note"] = json!("a still composite can repeat legitimately at low bitrate");
                }
                events.push(mk("stutter", a, b, if repeated > 1 && cam { "medium" } else { "low" }, d));
            }
        }
        if !long_static.is_empty() {
            long_static.truncate(200);
            summary.insert("static_spans".into(), json!(long_static));
        }
    }

    // frames missing from the container
    if pts.len() > 10 {
        let diffs: Vec<f64> = pts.windows(2).map(|w| w[1] - w[0]).collect();
        let nominal = median(&diffs);
        for (k, d) in diffs.iter().enumerate() {
            if nominal > 0.0 && *d > 1.5 * nominal && k + 2 < diffs.len() {
                let mut e = ev("timestamp_gap", r3(pts[k] - t0 + nominal), r3(pts[k + 1] - t0), "high",
                               json!({"missing_frames": (d / nominal).round() as i64 - 1}));
                e.f0 = k as i64 + 1;
                events.push(e);
            }
        }
    }
    Ok(())
}

fn after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.find(key).map(|p| line[p + key.len()..].trim())
}

fn first_num(v: &str) -> Option<f64> {
    v.split_whitespace().next().and_then(|x| x.parse().ok())
}

fn audio_events(path: &Path, duration: f64, cfg: &Cfg, events: &mut Vec<Ev>, notes: &mut Vec<String>, summary: &mut Map<String, Value>) -> Result<()> {
    let af = format!(
        "silencedetect=noise={}dB:d={},astats=metadata=0,ebur128=framelog=verbose",
        cfg.p("audio_dropout", "silence_db"),
        cfg.p("audio_dropout", "silence_min")
    );
    let out = crate::tool_cmd("ffmpeg")?
        .args(["-hide_banner", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-vn", "-af", &af, "-f", "null", "-"])
        .output()?;
    let log = String::from_utf8_lossy(&out.stderr);
    let mut silences: Vec<(f64, Option<f64>)> = Vec::new();
    let mut start: Option<f64> = None;
    let mut chans: Vec<Map<String, Value>> = Vec::new();
    let mut in_overall = false;
    let mut lufs: Option<f64> = None;
    for line in log.lines() {
        if let Some(v) = after(line, "silence_start:") {
            start = first_num(v).map(|x| x.max(0.0));
        } else if let Some(v) = after(line, "silence_end:") {
            if let (Some(a), Some(b)) = (start.take(), first_num(v)) {
                silences.push((a, Some(b)));
            }
        } else if line.contains("Parsed_astats") {
            if after(line, "] Channel:").is_some() {
                chans.push(Map::new());
                in_overall = false;
            } else if line.contains("] Overall") {
                in_overall = true;
            } else if !in_overall {
                if let Some(c) = chans.last_mut() {
                    for (key, name) in [("Peak level dB:", "peak"), ("RMS level dB:", "rms"), ("Peak count:", "peak_count")] {
                        if let Some(v) = after(line, key) {
                            let x = if v.starts_with("-inf") { Some(-200.0) } else { first_num(v) };
                            if let Some(x) = x {
                                c.insert(name.into(), json!(x));
                            }
                        }
                    }
                }
            }
        } else if line.trim_start().starts_with("I:") && line.contains("LUFS") {
            lufs = first_num(line.trim_start().trim_start_matches("I:"));
        }
    }
    if let Some(a) = start {
        silences.push((a, None));
    }

    // Silences close together are one muted or gated stretch; a short one on its own is a dropout.
    let mut groups: Vec<(f64, f64, usize)> = Vec::new();
    for (a, b) in silences {
        let end = b.unwrap_or(duration);
        match groups.last_mut() {
            Some(g) if a - g.1 < 2.0 => {
                g.1 = end;
                g.2 += 1;
            }
            _ => groups.push((a, end, 1)),
        }
    }
    let mut drops = Vec::new();
    for (a, end, cnt) in groups {
        let edge = a < 0.05 || end > duration - 0.05;
        if cnt == 1 && end - a < 0.5 && !edge {
            drops.push(a);
            events.push(ev("audio_dropout", r3(a), r3(end), "high", json!({})));
        } else {
            events.push(ev("audio_silence", r3(a), r3(end), "low",
                           json!({"gaps": cnt, "note": format!("digital silence in {cnt} piece(s): muted, gated or unplugged")})));
        }
    }
    let lone: Vec<f64> = drops
        .iter()
        .enumerate()
        .filter(|(k, t)| (*k == 0 || **t - drops[k - 1] > 20.0) && (*k == drops.len() - 1 || drops[k + 1] - **t > 20.0))
        .map(|x| *x.1)
        .collect();
    let sp: Vec<f64> = lone.windows(2).map(|w| w[1] - w[0]).collect();
    if sp.len() >= 2 {
        let med = median(&sp);
        if sp.iter().filter(|x| (**x - med).abs() < 0.1 * med).count() as f64 >= 0.7 * sp.len() as f64 {
            summary.insert("audio_dropout_period".into(), json!((med * 10.0).round() / 10.0));
            notes.push(format!(
                "audio drops out briefly about every {} s ({} times): typical of the audio and video capture clocks drifting apart",
                med.round(), lone.len()
            ));
        }
    }

    // clipping and dead channels, per channel
    let rms: Vec<f64> = chans.iter().map(|c| c.get("rms").and_then(|x| x.as_f64()).unwrap_or(-200.0)).collect();
    let loudest = rms.iter().cloned().fold(-200.0, f64::max);
    for (n, c) in chans.iter().enumerate() {
        let peak = c.get("peak").and_then(|x| x.as_f64()).unwrap_or(-200.0);
        let count = c.get("peak_count").and_then(|x| x.as_f64()).unwrap_or(0.0);
        if peak >= cfg.p("audio_clipping", "peak_db") && count >= cfg.p("audio_clipping", "min_count") {
            events.push(ev("audio_clipping", 0.0, 0.0, if count >= 10.0 * cfg.p("audio_clipping", "min_count") { "high" } else { "medium" },
                           json!({"file_level": true, "channel": n + 1, "peak_db": peak, "samples_at_peak": count})));
        }
        if chans.len() > 1 && rms[n] < cfg.p("dead_channel", "dead_db") && loudest > cfg.p("dead_channel", "live_db") {
            events.push(ev("dead_channel", 0.0, 0.0, "high", json!({"file_level": true, "channel": n + 1, "note": if rms[n] <= -199.0 { "digital silence throughout".to_string() } else { format!("{} dB RMS", rms[n]) }})));
        }
    }
    summary.insert("audio_channels".into(), json!(chans));
    if let Some(l) = lufs {
        summary.insert("lufs".into(), json!(l));
        let (lo, hi) = (cfg.p("loudness", "min_lufs"), cfg.p("loudness", "max_lufs"));
        if l > -69.0 && (l < lo || l > hi) {
            events.push(ev("loudness", 0.0, 0.0, "medium",
                           json!({"file_level": true, "lufs": l, "note": if l < lo { "quieter than the allowed range" } else { "louder than the allowed range" }})));
        }
    }
    Ok(())
}

fn hms(t: f64) -> String {
    format!("{}-{:02}-{:06.3}", t as i64 / 3600, t as i64 / 60 % 60, t % 60.0)
}

/// before | during | after strip for a picture event.
fn snapshot(path: &Path, e: &Ev, fps: f64, duration: f64, dst: &Path) -> bool {
    let ts = [
        (e.start - 2.0 / fps).max(0.0),
        if e.frames > 0 { (e.start + e.end) / 2.0 } else { e.start },
        (e.end + 1.0 / fps).min((duration - 1.0 / fps).max(0.0)),
    ];
    let Ok(mut cmd) = crate::tool_cmd("ffmpeg") else { return false };
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]);
    for t in ts {
        cmd.args(["-ss", &format!("{t:.3}"), "-i"]).arg(path);
    }
    cmd.args([
        "-filter_complex",
        "[0:v]scale=480:-2[a];[1:v]scale=480:-2[b];[2:v]scale=480:-2[c];[a][b][c]hstack=3",
        "-frames:v", "1", "-q:v", "4",
    ])
    .arg(dst);
    cmd.output().map(|o| o.status.success()).unwrap_or(false)
}

pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let started = std::time::Instant::now();
    let (asset, cfg, content, session, peers, path) = {
        let c = ctx.db();
        let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[a["show_id"].clone()], "show")?;
        let content = match i(&a, "type_id") {
            Some(t) => db::one(&c, "SELECT content FROM recording_types WHERE id=?", &[json!(t)])?.map(|t| s(&t, "content")),
            None => None,
        }
        .unwrap_or_else(|| "programme".into());
        let session = match i(&a, "session_id") {
            Some(x) => db::one(&c, "SELECT * FROM sessions WHERE id=?", &[json!(x)])?,
            None => None,
        };
        // what recordings of the same type in this show mostly look like
        let peers = db::one(
            &c,
            "SELECT width, height, fps, vcodec, COUNT(*) n, (SELECT COUNT(*) FROM assets WHERE show_id=?1 AND type_id IS ?2 AND kind='video' AND status!='duplicate') total
             FROM assets WHERE show_id=?1 AND type_id IS ?2 AND kind='video' AND status!='duplicate' GROUP BY width, height, fps, vcodec ORDER BY n DESC LIMIT 1",
            &[a["show_id"].clone(), a["type_id"].clone()],
        )?;
        let path = storage::readable(&c, &a)?;
        (a, Cfg(show["checks"].clone()), content, session, peers, path)
    };
    let Some(path) = path else { bail!("no copy of this recording can be read from this machine") };

    let mut events: Vec<Ev> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut summary = Map::new();
    let mut error: Option<String> = None;
    let mut colour: Option<Value> = None;

    match probe::ffprobe(&path) {
        Err(e) => error = Some(format!("unreadable: {e}")),
        Ok(raw) => {
            let sm = probe::summarise(&raw, i(&asset, "mtime").unwrap_or(0), "auto");
            let duration = sm.duration.unwrap_or(0.0);
            let fps = sm.fps.unwrap_or(25.0);
            let has_video = sm.kind == "video";
            let streams = raw["streams"].as_array().cloned().unwrap_or_default();
            let vstream = streams.iter().find(|x| x["codec_type"] == "video");
            let astream = streams.iter().find(|x| x["codec_type"] == "audio");

            if has_video && cfg.any(VIDEO_CHECKS) || has_video && cfg.on("timestamp_gap") {
                if let Err(e) = picture_events(ctx, job.id, &path, fps, duration, &content, &cfg, &mut events, &mut notes, &mut summary) {
                    if e.to_string() == "cancelled" {
                        return Err(e);
                    }
                    error = Some(e.to_string());
                }
            }
            if astream.is_some() && cfg.any(AUDIO_CHECKS) && error.is_none() {
                jobs::progress(ctx, job.id, if has_video { 0.78 } else { 0.1 }, "checking the audio");
                audio_events(&path, duration, &cfg, &mut events, &mut notes, &mut summary)?;
            }

            // container and schedule
            let fl = |d: Value| -> Value { let mut d = d; d["file_level"] = json!(true); d };
            if has_video && error.is_none() {
                jobs::progress(ctx, job.id, 0.88, "measuring the colour");
                match crate::colourscan::investigate(ctx, &asset, &path, &content, cfg.p("colour_range", "deep_percent")) {
                    Ok(mut col) => {
                        only_enabled(&cfg.0, &mut col);
                        for (check, conf, note) in colour_findings(&col) {
                            events.push(ev(check, 0.0, 0.0, conf, fl(json!({"note": note}))));
                        }
                        colour = Some(col);
                    }
                    Err(e) => notes.push(format!("the colour could not be measured: {e}")),
                }
            }
            if has_video && astream.is_none() && content != "slides" {
                events.push(ev("missing_audio", 0.0, 0.0, "medium", fl(json!({}))));
            }
            if let Some(v) = vstream {
                let pr = |k: &str| {
                    let t = v[k].as_str().unwrap_or("0/1");
                    t.split_once('/').map(|(a, b)| a.parse::<f64>().unwrap_or(0.0) / b.parse::<f64>().unwrap_or(1.0).max(1e-9)).unwrap_or(0.0)
                };
                let (avg, nom) = (pr("avg_frame_rate"), pr("r_frame_rate"));
                if has_video && avg > 0.0 && nom > 0.0 && (avg - nom).abs() / nom > 0.01 {
                    events.push(ev("variable_frame_rate", 0.0, 0.0, "low", fl(json!({"average": r3(avg), "nominal": r3(nom)}))));
                }
                let dur = |x: &Value| x["duration"].as_str().and_then(|d| d.parse::<f64>().ok());
                if let (true, Some(vd), Some(ad)) = (has_video, dur(v), astream.and_then(dur)) {
                    if (vd - ad).abs() > cfg.p("av_length", "tolerance") {
                        events.push(ev("av_length", vd.min(ad), vd.max(ad), "medium",
                                       fl(json!({"video_seconds": r3(vd), "audio_seconds": r3(ad)}))));
                    }
                }
            }
            if duration < cfg.p("short_clip", "min_seconds") {
                events.push(ev("short_clip", 0.0, duration, "low", fl(json!({"seconds": r3(duration)}))));
            }
            if let (true, Some(pe)) = (has_video, peers.as_ref()) {
                let same = i(pe, "width") == sm.width && i(pe, "height") == sm.height
                    && (f(pe, "fps").unwrap_or(0.0) - fps).abs() < 0.01 && pe["vcodec"].as_str() == sm.vcodec.as_deref();
                // only meaningful once there is a clear majority to differ from
                if !same && i(pe, "n").unwrap_or(0) >= 3 && i(pe, "n").unwrap_or(0) * 2 > i(pe, "total").unwrap_or(0) {
                    events.push(ev("format_mismatch", 0.0, 0.0, "medium", fl(json!({
                        "this": format!("{}x{} {} @ {}", sm.width.unwrap_or(0), sm.height.unwrap_or(0), sm.vcodec.clone().unwrap_or_default(), fps),
                        "others": format!("{}x{} {} @ {}", i(pe, "width").unwrap_or(0), i(pe, "height").unwrap_or(0), s(pe, "vcodec"), f(pe, "fps").unwrap_or(0.0)),
                    }))));
                }
            }
            if let Some(sess) = &session {
                let rec = probe::parse_dt(&s(&asset, "rec_start")).zip(probe::parse_dt(&s(&asset, "rec_end")));
                if let (Some((ra, rb)), Some((sa, sb))) = (rec, sort::session_span(sess)) {
                    let ov = (rb.min(sb) - ra.max(sa)).num_seconds().max(0) as f64;
                    let pct = 100.0 * ov / (sb - sa).num_seconds().max(1) as f64;
                    if pct < cfg.p("slot_coverage", "min_percent") {
                        let mut why = Vec::new();
                        if ra > sa {
                            why.push(format!("starts {} s after the slot", (ra - sa).num_seconds()));
                        }
                        if rb < sb {
                            why.push(format!("ends {} s before the slot does", (sb - rb).num_seconds()));
                        }
                        events.push(ev("slot_coverage", 0.0, 0.0, "low",
                                       fl(json!({"percent": pct.round(), "note": format!("covers {}% of scheduled slot: {}", pct.round(), why.join(", "))}))));
                    }
                }
            }

            events.retain(|e| cfg.on(e.check));
            events.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());

            // snapshots
            let dir = ctx.data_dir.join("snapshots").join(asset_id.to_string());
            let _ = std::fs::remove_dir_all(&dir);
            if has_video {
                let _ = std::fs::create_dir_all(&dir);
                jobs::progress(ctx, job.id, 0.92, "taking snapshots");
                let mut made = 0;
                for (n, e) in events.iter_mut().enumerate() {
                    if made >= 16 || e.d.contains_key("file_level") || AUDIO_CHECKS.contains(&e.check) {
                        continue;
                    }
                    let name = format!("{:03}_{}_{}.jpg", n + 1, e.check, hms(e.start));
                    if snapshot(&path, e, fps, duration, &dir.join(&name)) {
                        e.d.insert("snapshot".into(), json!(format!("{asset_id}/{name}")));
                        made += 1;
                    }
                }
            }
        }
    }

    let verdict = if error.is_some() {
        "ERROR"
    } else if events.iter().any(|e| e.conf != "low") {
        "ISSUES"
    } else if !events.is_empty() {
        "CHECK"
    } else {
        "CLEAN"
    };
    let mut counts = Map::new();
    for e in &events {
        let n = counts.get(e.check).and_then(|x| x.as_i64()).unwrap_or(0);
        counts.insert(e.check.into(), json!(n + 1));
    }
    summary.insert("notes".into(), json!(notes));
    summary.insert("counts".into(), Value::Object(counts));
    summary.insert("seconds".into(), json!((started.elapsed().as_secs_f64() * 10.0).round() / 10.0));
    summary.insert("read_from".into(), json!(path.to_string_lossy()));
    if let Some(e) = &error {
        summary.insert("error".into(), json!(e));
    }

    let c = ctx.db();
    db::exec(&c, "DELETE FROM events WHERE asset_id=?", &[json!(asset_id)])?;
    for e in events {
        let mut d = e.d;
        let snap = d.remove("snapshot");
        if e.f0 >= 0 {
            d.insert("start_frame".into(), json!(e.f0));
            d.insert("frames".into(), json!(e.frames));
        }
        db::exec(
            &c,
            "INSERT INTO events (asset_id, check_id, start, end, confidence, detail, snapshot) VALUES (?,?,?,?,?,?,?)",
            &[json!(asset_id), json!(e.check), json!(e.start), json!(e.end), json!(e.conf), Value::Object(d), snap.unwrap_or(Value::Null)],
        )?;
    }
    db::exec(
        &c,
        "UPDATE assets SET verdict=?, inspect_summary=?, inspected_at=? WHERE id=?",
        &[json!(verdict), Value::Object(summary), json!(db::now()), json!(asset_id)],
    )?;
    if let Some(col) = colour {
        db::exec(&c, "UPDATE assets SET colour=? WHERE id=?", &[col, json!(asset_id)])?;
    }
    Ok(())
}

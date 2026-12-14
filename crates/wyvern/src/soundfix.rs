//! Sound made from a recording's own, beside it and never over it: short dropouts
//! filled in, and a levelled voice track.
//!
//! A dropout here is a few hundredths of a second of digital silence in the middle of
//! sound: a capture device and a recorder whose clocks drift apart drop a block every
//! few minutes. It is filled by carrying the waveform on from both sides of the hole
//! (one pitch period, repeated) and cross-fading the two, as a phone hides a lost
//! packet. Nothing moves in time.

use crate::db::{self, f, i, s};
use crate::jobs::{self, Job};
use crate::{finish, scheme, storage, Ctx};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const SR: usize = 48_000;

/// What counts as a dropout.
#[derive(Clone, Debug)]
pub struct Opt {
    pub min_ms: f64,
    pub max_ms: f64,
    /// length of the fault that recurs, in ms; 0 to find it from the recording
    pub fault_ms: f64,
    /// sample values up to this are silence (of 32768)
    pub floor: i32,
    /// peak needed either side of a hole that stands alone
    pub signal: i32,
}

impl Opt {
    pub fn of(settings: &Value) -> Opt {
        let d = &settings["dropouts"];
        Opt {
            min_ms: f(d, "min_ms").unwrap_or(15.0),
            max_ms: f(d, "max_ms").unwrap_or(90.0),
            fault_ms: f(d, "fault_ms").unwrap_or(0.0),
            floor: i(d, "floor").unwrap_or(3) as i32,
            signal: i(d, "signal").unwrap_or(20) as i32,
        }
    }
}

/// A stretch of digital silence at least 10 ms long: samples `a..b`, and the peaks in
/// the fifth of a second before and after it (only measured for stretches short enough
/// to be a dropout).
#[derive(Clone, Debug, Default)]
pub struct Sil {
    pub a: usize,
    pub b: usize,
    pub pre: i32,
    pub post: i32,
}

/// A 16-bit WAV on disk, read and patched in place a piece at a time.
pub(crate) struct Wav {
    file: File,
    off: u64,
    pub(crate) frames: usize,
    pub(crate) ch: usize,
}

impl Wav {
    pub(crate) fn flush(&mut self) -> Result<()> {
        Ok(self.file.flush()?)
    }

    pub(crate) fn open(path: &Path) -> Result<Wav> {
        let mut file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        let size = file.metadata()?.len();
        let mut head = [0u8; 12];
        file.read_exact(&mut head)?;
        if !(&head[..4] == b"RIFF" || &head[..4] == b"RF64") || &head[8..12] != b"WAVE" {
            bail!("{} is not a WAV file", path.display());
        }
        let mut ch = 2usize;
        loop {
            let mut hdr = [0u8; 8];
            if file.read_exact(&mut hdr).is_err() {
                bail!("{} has no sound in it", path.display());
            }
            let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
            match &hdr[..4] {
                b"fmt " => {
                    let mut fmt = vec![0u8; len as usize];
                    file.read_exact(&mut fmt)?;
                    ch = u16::from_le_bytes([fmt[2], fmt[3]]) as usize;
                    if len & 1 == 1 {
                        file.seek(SeekFrom::Current(1))?;
                    }
                }
                b"data" => {
                    let off = file.stream_position()?;
                    let real = size - off;
                    let bytes = if len == 0 || len == 0xFFFF_FFFF { real } else { len.min(real) };
                    return Ok(Wav { file, off, frames: (bytes / (2 * ch as u64)) as usize, ch: ch.max(1) });
                }
                _ => {
                    file.seek(SeekFrom::Current((len + (len & 1)) as i64))?;
                }
            }
        }
    }

    /// `n` frames from frame `at`, interleaved.
    pub(crate) fn read(&mut self, at: usize, n: usize) -> Result<Vec<i16>> {
        let n = n.min(self.frames.saturating_sub(at));
        let mut raw = vec![0u8; n * self.ch * 2];
        self.file.seek(SeekFrom::Start(self.off + (at * self.ch * 2) as u64))?;
        self.file.read_exact(&mut raw)?;
        Ok(raw.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect())
    }

    pub(crate) fn write(&mut self, at: usize, x: &[i16]) -> Result<()> {
        let raw: Vec<u8> = x.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.file.seek(SeekFrom::Start(self.off + (at * self.ch * 2) as u64))?;
        self.file.write_all(&raw)?;
        Ok(())
    }

    fn peak(&mut self, at: usize, n: usize) -> Result<i32> {
        Ok(self.read(at, n)?.iter().map(|v| (*v as i32).abs()).max().unwrap_or(0))
    }
}

/// Every stretch of digital silence of 10 ms or more, with the peaks around those that
/// are short enough to be a dropout.
fn silences(wav: &mut Wav, opt: &Opt, tick: &mut dyn FnMut(f64) -> bool) -> Result<Vec<Sil>> {
    let (n, ch) = (wav.frames, wav.ch);
    let mut out: Vec<Sil> = Vec::new();
    let mut open: Option<usize> = None;
    let mut at = 0usize;
    while at < n {
        let x = wav.read(at, SR * 10)?;
        for (k, fr) in x.chunks_exact(ch).enumerate() {
            let quiet = fr.iter().all(|v| (*v as i32).abs() <= opt.floor);
            match (quiet, open) {
                (true, None) => open = Some(at + k),
                (false, Some(a)) => {
                    if at + k - a >= SR / 100 {
                        out.push(Sil { a, b: at + k, ..Default::default() });
                    }
                    open = None;
                }
                _ => {}
            }
        }
        at += x.len() / ch;
        if !tick(0.8 * at as f64 / n as f64) {
            bail!("stopped");
        }
        if x.is_empty() {
            break;
        }
    }
    if let Some(a) = open {
        if n - a >= SR / 100 {
            out.push(Sil { a, b: n, ..Default::default() });
        }
    }
    let (lo, hi) = ((opt.min_ms / 1000.0 * SR as f64) as usize, (opt.max_ms / 1000.0 * SR as f64) as usize);
    let look = SR / 5;
    for sl in out.iter_mut() {
        if (lo..=hi).contains(&(sl.b - sl.a)) && sl.a >= SR && sl.b + SR <= n {
            sl.pre = wav.peak(sl.a - look, look)?;
            sl.post = wav.peak(sl.b, look)?;
        }
    }
    Ok(out)
}

/// Which silences are dropouts.
pub struct Picked {
    pub holes: Vec<(usize, usize)>,
    /// the length of the fault that recurs, where one was found, in ms
    pub fault_ms: Option<f64>,
    /// and how often, in seconds
    pub period: Option<f64>,
}

/// The longest evenly spaced run among `t` (seconds, ascending): its members and the
/// spacing. A step may be missed (up to three periods between two members) and each
/// may be `tol` of a period early or late.
fn rhythm(t: &[f64], tol: f64) -> (Vec<usize>, f64) {
    let (mut best, mut best_period): (Vec<usize>, f64) = (Vec::new(), 0.0);
    for a in 0..t.len() {
        for b in a + 1..t.len() {
            let period = t[b] - t[a];
            if period < 120.0 {
                continue;
            }
            if period > 900.0 {
                break;
            }
            let (mut chain, mut last) = (vec![a, b], t[b]);
            for k in b + 1..t.len() {
                let steps = ((t[k] - last) / period).round();
                if steps > 3.0 {
                    break;
                }
                if steps >= 1.0 && (t[k] - last - steps * period).abs() <= tol * period {
                    chain.push(k);
                    last = t[k];
                }
            }
            if chain.len() > best.len() {
                best = chain;
                best_period = period;
            }
        }
    }
    (best, best_period)
}

/// Choose the dropouts among a recording's silences (`n` samples long). A hole that
/// stands alone in sound is one. So is a hole of the fault's own length that falls on
/// the steady rhythm the fault recurs at: where the sound is gated and full of natural
/// digital silence, length and rhythm are what tell a dropout from a pause.
///
/// The fault's length is the one given, or the one the holes that stand alone share.
/// With neither to go by, a length is only taken for the fault's when holes of it keep
/// a tight rhythm through most of the recording: better to leave a dropout than to
/// fill a speaker's pauses.
pub fn pick(sil: &[Sil], n: usize, opt: &Opt) -> Picked {
    let (lo, hi) = ((opt.min_ms / 1000.0 * SR as f64) as usize, (opt.max_ms / 1000.0 * SR as f64) as usize);
    let near = 2 * SR;
    let ms = |s: &Sil| (s.b - s.a) as f64 / SR as f64 * 1000.0;
    let cand: Vec<usize> = (0..sil.len()).filter(|k| (lo..=hi).contains(&(sil[*k].b - sil[*k].a)) && sil[*k].a >= SR && sil[*k].b + SR <= n).collect();
    let mut lone = Vec::new();
    for k in &cand {
        let x = &sil[*k];
        let crowded = (*k > 0 && x.a.saturating_sub(sil[*k - 1].b) < near) || (*k + 1 < sil.len() && sil[*k + 1].a.saturating_sub(x.b) < near);
        if x.pre >= opt.signal && x.post >= opt.signal && !crowded {
            lone.push((x.a, x.b));
        }
    }
    // holes of one length, with sound of any kind either side
    let of_length = |fm: f64, within: f64| -> Vec<(usize, usize)> {
        cand.iter().map(|k| &sil[*k]).filter(|x| (ms(x) - fm).abs() <= within && x.pre > opt.floor && x.post > opt.floor).map(|x| (x.a, x.b)).collect()
    };
    let times = |h: &[(usize, usize)]| -> Vec<f64> { h.iter().map(|(a, _)| *a as f64 / SR as f64).collect() };
    let mut found: Option<(f64, Vec<(usize, usize)>, f64)> = None;
    let known = if opt.fault_ms > 0.0 {
        Some(opt.fault_ms)
    } else {
        // what the holes that stand alone agree on
        let mut l: Vec<f64> = lone.iter().map(|(a, b)| (b - a) as f64 / SR as f64 * 1000.0).collect();
        l.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mid = l.get(l.len() / 2).copied().unwrap_or(0.0);
        let agree = l.iter().filter(|x| (**x - mid).abs() <= 1.0).count();
        (agree >= 2 && 2 * agree >= l.len()).then_some((mid * 10.0).round() / 10.0)
    };
    if let Some(fm) = known {
        let ex = of_length(fm, 1.0);
        let (chain, period) = rhythm(&times(&ex), 0.15);
        if chain.len() >= 3 {
            found = Some((fm, chain.iter().map(|k| ex[*k]).collect(), period));
        }
    } else {
        // Nothing says what the fault's length is. Holes are taken for the fault only on
        // strong evidence: eight or more of one length, to a third of a millisecond,
        // nearly all of that length there are, in tight step through the recording.
        let mut centres: Vec<i64> = cand.iter().map(|k| (ms(&sil[*k]) * 4.0).round() as i64).collect();
        centres.sort();
        centres.dedup();
        for c4 in centres {
            let fm = c4 as f64 / 4.0;
            let ex = of_length(fm, 0.3);
            if ex.len() < 8 {
                continue;
            }
            let (chain, period) = rhythm(&times(&ex), 0.03);
            let expected = n as f64 / SR as f64 / period.max(1.0);
            let strong = chain.len() >= 8 && chain.len() as f64 >= 0.7 * expected && chain.len() as f64 >= 0.7 * ex.len() as f64;
            if strong && found.as_ref().map(|f| chain.len() > f.1.len()).unwrap_or(true) {
                found = Some((fm, chain.iter().map(|k| ex[*k]).collect(), period));
            }
        }
    }
    let mut holes = lone;
    if let Some((_, chain, _)) = &found {
        holes.extend(chain.iter().copied());
    }
    holes.sort();
    holes.dedup();
    // the fault's length as it was measured: the middle one of the holes in step
    let measured = found.as_ref().map(|f| {
        let mut l: Vec<usize> = f.1.iter().map(|(a, b)| b - a).collect();
        l.sort();
        (l[l.len() / 2] as f64 / SR as f64 * 10000.0).round() / 10.0
    });
    Picked { holes, fault_ms: measured.or(known), period: found.as_ref().map(|f| (f.2 * 10.0).round() / 10.0) }
}

/// Fill `ch[a..b]` from the sound either side. `ch` needs 1,440 samples of sound before
/// `a` and after `b`.
pub fn conceal(ch: &[f64], a: usize, b: usize) -> Vec<f64> {
    let len = b - a;
    const N: usize = 480; // 10 ms to match on
    let best = |tmpl: &[f64], window: &dyn Fn(usize) -> usize| -> usize {
        let tt: f64 = tmpl.iter().map(|v| v * v).sum();
        let (mut top, mut at) = (f64::MIN, 120);
        // 2.5 to 20 ms: pitch periods from 50 to 400 Hz
        for lag in 120..=960usize {
            let w = &ch[window(lag)..window(lag) + N];
            let num: f64 = w.iter().zip(tmpl).map(|(x, y)| x * y).sum();
            let den = (w.iter().map(|v| v * v).sum::<f64>() * tt).sqrt() + 1e-9;
            if num / den > top {
                top = num / den;
                at = lag;
            }
        }
        at
    };
    // forward: carry on the last pitch period before the hole
    let k = best(&ch[a - N..a], &|lag| a - N - lag);
    let fwd: Vec<f64> = (0..len).map(|n| ch[a - k + n % k]).collect();
    // backward: the first pitch period after the hole, ending in phase at `b`
    let k = best(&ch[b..b + N], &|lag| b + lag);
    let bwd: Vec<f64> = (0..len).map(|n| ch[b + (n as i64 - len as i64).rem_euclid(k as i64) as usize]).collect();
    (0..len)
        .map(|n| {
            let w = 0.5 - 0.5 * (std::f64::consts::PI * n as f64 / (len.max(2) - 1) as f64).cos();
            fwd[n] * (1.0 - w) + bwd[n] * w
        })
        .collect()
}

/// Write `dst`: the first audio track of `src` as a 48 kHz WAV, the same length and
/// start, with each dropout filled in. When there is nothing to fill no file is left.
#[cfg(test)]
pub fn repair(src: &Path, dst: &Path, opt: &Opt, tick: &mut dyn FnMut(f64) -> bool) -> Result<(Vec<Value>, Picked)> {
    let res = decode_and_conceal(src, dst, opt, 0.0, tick);
    match &res {
        Ok((log, _)) if !log.is_empty() => {}
        _ => {
            let _ = std::fs::remove_file(dst);
        }
    }
    res
}

/// The same, and the file is left whether or not anything was filled, with `tail`
/// seconds of silence after the recording's own sound for what is laid in there
/// afterwards. A file that could not be made whole is not left.
pub fn decode_and_conceal(src: &Path, dst: &Path, opt: &Opt, tail: f64, tick: &mut dyn FnMut(f64) -> bool) -> Result<(Vec<Value>, Picked)> {
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut cmd = crate::tool_cmd("ffmpeg")?;
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-i"]).arg(src).args(["-map", "0:a:0", "-vn"]);
    if tail > 0.0 {
        cmd.args(["-af", &format!("apad=pad_dur={tail:.4}")]);
    }
    let out = cmd.args(["-c:a", "pcm_s16le", "-ar", &SR.to_string(), "-map_metadata", "-1"]).arg(dst).output()?;
    if !out.status.success() {
        let _ = std::fs::remove_file(dst);
        bail!("{}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("the sound could not be read"));
    }
    let res = (|| -> Result<(Vec<Value>, Picked)> {
        let mut wav = Wav::open(dst)?;
        let sil = silences(&mut wav, opt, tick)?;
        let picked = pick(&sil, wav.frames, opt);
        let pad = SR / 500; // 2 ms either side
        const ROOM: usize = 2000;
        let mut log = Vec::new();
        for (n, (a, b)) in picked.holes.iter().enumerate() {
            let (a2, b2) = (a - pad, b + pad);
            let len = b2 - a2;
            let seg = wav.read(a2 - ROOM, len + 2 * ROOM)?;
            if seg.len() < (len + 2 * ROOM) * wav.ch {
                continue;
            }
            let mut patch = vec![0i16; len * wav.ch];
            for c in 0..wav.ch {
                let one: Vec<f64> = seg.iter().skip(c).step_by(wav.ch).map(|v| *v as f64).collect();
                for (k, v) in conceal(&one, ROOM, ROOM + len).iter().enumerate() {
                    patch[k * wav.ch + c] = v.round().clamp(-32768.0, 32767.0) as i16;
                }
            }
            wav.write(a2, &patch)?;
            log.push(json!({"at": (*a as f64 / SR as f64 * 1000.0).round() / 1000.0, "ms": ((b - a) as f64 / SR as f64 * 10000.0).round() / 10.0}));
            if !tick(0.8 + 0.2 * (n + 1) as f64 / picked.holes.len() as f64) {
                bail!("stopped");
            }
        }
        wav.file.flush()?;
        Ok((log, picked))
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(dst);
    }
    res
}

/// Where a recording's derived sound goes: the show's sound folder, then its own name
/// with `suffix`.
fn sound_path(c: &rusqlite::Connection, asset: &Value, show: &Value, suffix: &str) -> Result<PathBuf> {
    let root = storage::work_root(c, show)?.ok_or_else(|| anyhow!("no storage location of this show is mounted on this machine to write to"))?;
    let tok = scheme::made_from(c, asset, show)?;
    let folder = scheme::render(&s(&finish::settings(show), "sound_folder"), &tok);
    Ok(root.join(folder).join(format!("{} {suffix}.wav", tok.get("stem").cloned().unwrap_or_default())))
}

/// Where a sound file is written until it is whole: beside its place, out of sight.
fn part_of(dst: &Path) -> PathBuf {
    dst.with_file_name(format!(".{}.part.wav", dst.file_stem().unwrap_or_default().to_string_lossy()))
}

pub fn run_fix(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let (asset, show, src, dst, plan) = {
        let c = ctx.db();
        let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[a["show_id"].clone()], "show")?;
        let src = storage::readable(&c, &a)?.ok_or_else(|| anyhow!("no copy of this recording can be read from this machine"))?;
        let dst = sound_path(&c, &a, &show, "audiofix")?;
        // only a programme recording has a camera to fall back on
        let programme = db::one(&c, "SELECT content FROM recording_types WHERE id=?", &[a["type_id"].clone()])?.map(|t| s(&t, "content") == "programme").unwrap_or(false);
        let plan = if programme { Some(crate::camsound::Plan::of(&c, &a, &show)?) } else { None };
        (a, show, src, dst, plan)
    };
    let opt = Opt::of(&finish::settings(&show));
    let mut tick = |frac: f64| {
        jobs::progress(ctx, job.id, frac, "looking for dropouts in its sound");
        !ctx.cancelled(job.id)
    };
    // made beside its place and put there when it is whole: a repair made before is not written over (if
    // this one is not the same, that one is kept as "... OLD.wav"), and is never lost to a run that fails
    let part = part_of(&dst);
    let tail = plan.as_ref().map(|p| p.tail()).unwrap_or(0.0);
    let res = decode_and_conceal(&src, &part, &opt, tail, &mut tick).and_then(|(log, picked)| {
        // then what its camera can give: sound that came in far too quiet, dead stretches, a break
        let cam = match &plan {
            Some(p) => crate::camsound::apply(p, &part, &mut |frac, what| {
                jobs::progress(ctx, job.id, frac, what);
                !ctx.cancelled(job.id)
            })?,
            None => json!({}),
        };
        let made = !log.is_empty() || cam["camera"].as_array().map(|l| !l.is_empty()).unwrap_or(false);
        let how = if made { Some(crate::keep::replace(&part, &dst)?) } else { None };
        let put = how.as_ref().and_then(|h| h.said(&dst.file_name().unwrap_or_default().to_string_lossy()));
        // whether the repaired sound is other than it was before this run
        let changed = how.map(|h| h != crate::keep::Put::Same).unwrap_or(false);
        Ok((log, picked, put, cam, made, changed))
    });
    if !matches!(res, Ok((_, _, _, _, true, _))) {
        // nothing to keep of it: its own half-made file
        let _ = std::fs::remove_file(&part);
    }
    let c = ctx.db();
    let show_id = i(&asset, "show_id").unwrap_or(0);
    match res {
        Ok((log, picked, put, cam, done, changed)) => {
            let mut detail = json!({"patched": log, "fault_ms": picked.fault_ms, "period": picked.period, "kept": put});
            for (k, v) in cam.as_object().into_iter().flatten() {
                detail[k] = v.clone();
            }
            finish::put_output(&c, show_id, Some(asset_id), None, "soundfix", "", done.then(|| dst.to_string_lossy().to_string()), if done { "done" } else { "none" }, None, detail)?;
            // a voice track made from the sound as it was is not this sound's: it is made again (and the one
            // before kept, as everything made again is)
            if changed && db::one(&c, "SELECT id FROM outputs WHERE kind='voice' AND asset_id=? AND status='done'", &[json!(asset_id)])?.is_some() {
                jobs::enqueue(&c, "voice", show_id, Some(asset_id), None, None, &format!("voice track of {} again: its repaired sound has changed", s(&asset, "file_name")))?;
            }
            Ok(())
        }
        Err(e) => {
            if !ctx.cancelled(job.id) {
                finish::put_output(&c, show_id, Some(asset_id), None, "soundfix", "", None, "failed", Some(&e.to_string()), json!({}))?;
            }
            Err(e)
        }
    }
}

/// The filter that makes one channel of a file's first sound stream: the first two
/// channels at half strength each, so that the same voice on both comes out as loud as
/// it is on either. It goes ahead of everything else in a chain: a chain is measured as
/// it is fed, and an output option would only fold the channels together after it.
fn mono(path: &Path) -> Result<String> {
    let out = crate::tool_cmd("ffprobe")?.args(["-v", "error", "-select_streams", "a:0", "-show_entries", "stream=channels", "-of", "csv=p=0"]).arg(path).output()?;
    let n: u32 = String::from_utf8_lossy(&out.stdout).trim().trim_end_matches(',').parse().map_err(|_| anyhow!("{} has no sound", path.display()))?;
    Ok(if n >= 2 { "pan=mono|c0=0.5*c0+0.5*c1".into() } else { "pan=mono|c0=c0".into() })
}

/// Integrated loudness, peak and loudness range that ffmpeg's meter printed.
fn meter(stderr: &str) -> (Option<f64>, Option<f64>, Option<f64>) {
    let last = |key: &str, unit: &str| -> Option<f64> {
        stderr.lines().rev().find_map(|l| {
            let l = l.trim();
            let rest = l.strip_prefix(key)?.trim();
            rest.strip_suffix(unit)?.trim().parse::<f64>().ok()
        })
    };
    (last("I:", "LUFS"), last("Peak:", "dBFS"), last("LRA:", "LU"))
}

fn measure(path: &Path) -> Result<(Option<f64>, Option<f64>, Option<f64>)> {
    let out = crate::tool_cmd("ffmpeg")?
        .args(["-hide_banner", "-nostdin", "-nostats", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-vn", "-af", &format!("{},ebur128=peak=true", mono(path)?), "-f", "null", "-"])
        .output()?;
    Ok(meter(&String::from_utf8_lossy(&out.stderr)))
}

/// Make a voice track: one channel, brought to a working level, put through the steps of
/// `chain`, then brought to the chain's loudness under its ceiling.
pub fn voice(src: &Path, dst: &Path, ch: &crate::chains::Chain, tick: &mut dyn FnMut(f64, &str) -> bool) -> Result<Value> {
    let (target, limit) = (ch.target, ch.ceiling);
    if !tick(0.0, "measuring its loudness") {
        bail!("stopped");
    }
    let (lufs, peak, _) = measure(src)?;
    let Some(lufs) = lufs.filter(|l| *l >= -65.0) else {
        return Ok(json!({"lufs_in": lufs, "note": "silent: no voice track made", "chain": ch.describe()}));
    };
    // bring it to a level the steps are tuned for
    let gain = (-23.0 - lufs).clamp(0.0, 40.0);
    let mut chain = vec![mono(src)?, format!("volume={gain:.1}dB")];
    chain.extend(ch.filters());
    chain.push("ebur128=peak=true".into());
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = dst.with_extension("part.wav");
    if !tick(0.25, "cleaning and evening it out") {
        bail!("stopped");
    }
    let run = |args: &[&str], input: &Path, output: &Path| -> Result<String> {
        let out = crate::tool_cmd("ffmpeg")?.args(["-hide_banner", "-nostdin", "-nostats", "-y", "-i"]).arg(input).args(args).arg(output).output()?;
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        if !out.status.success() {
            bail!("{}", err.lines().last().unwrap_or("ffmpeg failed"));
        }
        Ok(err)
    };
    let err = run(&["-map", "0:a:0", "-vn", "-af", &chain.join(","), "-ar", "48000", "-c:a", "pcm_f32le", "-map_metadata", "-1"], src, &tmp)?;
    let (mid, _, _) = meter(&err);
    let mid = mid.ok_or_else(|| anyhow!("the levelled sound could not be measured"))?;
    if !tick(0.7, "setting its level") {
        let _ = std::fs::remove_file(&tmp);
        bail!("stopped");
    }
    // The limiter takes the tops off, which lowers the loudness a little: aim again once.
    // It works at four times the sample rate, so that the peaks between samples are
    // held under the ceiling too.
    // A peak between samples can still come out a little over the ceiling once it is back at 48 kHz: the limiter is
    // then set that much lower, and it is made again.
    let mut trim = target - mid;
    let mut lim = limit;
    let mut got = (None, None, None);
    for _ in 0..4 {
        let last = format!("volume={trim:.2}dB,aresample=192000,alimiter=limit={lim:.2}dB:level=disabled:attack=5:release=50,aresample=48000,ebur128=peak=true");
        let res = run(&["-af", &last, "-ar", "48000", "-c:a", "pcm_s24le"], &tmp, dst);
        match res {
            Ok(err) => got = meter(&err),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
        let loud = got.0.filter(|l| (l - target).abs() > 0.3);
        let over = got.1.filter(|p| *p > limit + 0.05);
        if loud.is_none() && over.is_none() {
            break;
        }
        if let Some(l) = loud {
            trim += target - l;
        }
        if let Some(p) = over {
            lim -= p - limit + 0.05;
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Ok(json!({"lufs_in": lufs, "peak_in": peak, "gain_db": (gain * 10.0).round() / 10.0, "lufs_out": got.0, "peak_out": got.1, "lra_out": got.2, "target": target, "chain": ch.describe()}))
}

pub fn run_voice(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let (asset, chain, src, repaired, dst) = {
        let c = ctx.db();
        let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[a["show_id"].clone()], "show")?;
        // the repaired sound where there is some, otherwise the recording's own
        let fixed = finish::output_file(&c, "soundfix", Some(asset_id), None, "")?;
        let src = match &fixed {
            Some(p) => p.clone(),
            None => storage::readable(&c, &a)?.ok_or_else(|| anyhow!("no copy of this recording can be read from this machine"))?,
        };
        let dst = sound_path(&c, &a, &show, "voice")?;
        let chain = crate::chains::for_space(&c, &show, i(&a, "space_id"))?;
        (a, chain, src, fixed.is_some(), dst)
    };
    let mut tick = |frac: f64, msg: &str| {
        jobs::progress(ctx, job.id, frac, msg);
        !ctx.cancelled(job.id)
    };
    let part = part_of(&dst);
    let res = voice(&src, &part, &chain, &mut tick).and_then(|mut d| {
        if d["lufs_out"].is_number() {
            d["kept"] = json!(crate::keep::replace(&part, &dst)?.said(&dst.file_name().unwrap_or_default().to_string_lossy()));
        } else {
            let _ = std::fs::remove_file(&part);
        }
        Ok(d)
    });
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    let c = ctx.db();
    let show_id = i(&asset, "show_id").unwrap_or(0);
    match res {
        Ok(mut d) => {
            d["from"] = json!(if repaired { "the repaired sound" } else { "the recording's own sound" });
            let made = d["lufs_out"].is_number();
            finish::put_output(&c, show_id, Some(asset_id), None, "voice", "", made.then(|| dst.to_string_lossy().to_string()), if made { "done" } else { "none" }, None, d)?;
            Ok(())
        }
        Err(e) => {
            if !ctx.cancelled(job.id) {
                finish::put_output(&c, show_id, Some(asset_id), None, "voice", "", None, "failed", Some(&e.to_string()), json!({}))?;
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt() -> Opt {
        Opt { min_ms: 40.0, max_ms: 90.0, fault_ms: 0.0, floor: 3, signal: 20 }
    }

    fn sil(at: f64, ms: f64, pre: i32, post: i32) -> Sil {
        let a = (at * SR as f64) as usize;
        Sil { a, b: a + (ms / 1000.0 * SR as f64).round() as usize, pre, post }
    }

    #[test]
    fn dropouts_are_told_from_pauses() {
        let n = 3600 * SR;
        // a hole alone in sound; a pause between words with another close by; a mute
        let s = vec![sil(100.0, 60.0, 900, 700), sil(200.0, 55.0, 800, 900), sil(200.8, 300.0, 0, 0), sil(900.0, 4000.0, 0, 0), sil(1500.0, 80.0, 10, 400)];
        let p = pick(&s, n, &opt());
        assert_eq!(p.holes, vec![(s[0].a, s[0].b)]);
        assert_eq!((p.fault_ms, p.period), (None, None));
        // gated sound, full of pauses of every length, with a 70.5 ms fault about every
        // 300 s among them: quiet either side of each, so that only its length and its
        // rhythm give it away
        let faults: Vec<f64> = (0..12).map(|k| 140.3 + 300.0 * k as f64 + (k % 3) as f64 * 2.0).collect();
        let mut g: Vec<Sil> = faults.iter().enumerate().map(|(k, t)| sil(*t, 70.5, 4 + k as i32, 500)).collect();
        let mut seed = 11u32;
        for k in 0..2000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let t = 1.5 + k as f64 * 1.7;
            if faults.iter().all(|f| (f - t).abs() > 1.0) {
                g.push(sil(t, 20.0 + (seed >> 8) as f64 % 4000.0 / 10.0, 5, 6));
            }
        }
        g.sort_by_key(|x| x.a);
        let p = pick(&g, n, &opt());
        assert_eq!(p.holes.len(), 12, "{:?}", p.holes);
        assert!(p.holes.iter().all(|(a, b)| b - a == 3384));
        assert_eq!(p.fault_ms, Some(70.5));
        assert!((p.period.unwrap() - 300.0).abs() < 9.0);
        // a few holes of that length are not a rhythm, and nothing is touched
        let few: Vec<Sil> = g.iter().filter(|x| x.b - x.a != 3384 || x.a < 800 * SR).cloned().collect();
        assert!(pick(&few, n, &opt()).holes.is_empty());
        // told the fault's length, three in step are enough (here no pause has its length)
        let few: Vec<Sil> = few.into_iter().filter(|x| x.b - x.a == 3384 || (x.b - x.a).abs_diff(3384) > 96).collect();
        let p = pick(&few, n, &Opt { fault_ms: 70.5, ..opt() });
        assert_eq!(p.holes.len(), 3);
        assert!(p.holes.iter().all(|(a, b)| b - a == 3384));
        // two holes alone in sound say what the fault's length is, and the rest follow
        let mut m = few.clone();
        m.push(sil(3000.2, 70.5, 300, 300));
        m.push(sil(3300.9, 70.5, 300, 300));
        m.retain(|x| x.b - x.a == 3384 || (x.a as f64 / SR as f64 - 3000.0).abs() > 6.0 && (x.a as f64 / SR as f64 - 3300.0).abs() > 6.0);
        m.sort_by_key(|x| x.a);
        let p = pick(&m, n, &opt());
        assert_eq!((p.holes.len(), p.fault_ms), (5, Some(70.5)));
    }

    #[test]
    fn a_hole_in_a_voice_is_filled() {
        // a 140 Hz voice-like tone with overtones, and 72 ms of it missing
        let tone = |n: usize| -> f64 { let t = n as f64 / SR as f64; 6000.0 * (2.0 * std::f64::consts::PI * 140.0 * t).sin() + 2500.0 * (2.0 * std::f64::consts::PI * 280.0 * t + 0.4).sin() + 900.0 * (2.0 * std::f64::consts::PI * 420.0 * t + 1.1).sin() };
        let mut x: Vec<f64> = (0..8000).map(tone).collect();
        let (a, b) = (2000usize, 2000 + 3456);
        for v in x[a..b].iter_mut() {
            *v = 0.0;
        }
        let fill = conceal(&x, a, b);
        assert_eq!(fill.len(), b - a);
        let err = fill.iter().enumerate().map(|(k, v)| (v - tone(a + k)).abs()).fold(0.0, f64::max);
        assert!(err < 250.0, "worst error {err} of a 9,000 peak");
    }

    fn write_wav(path: &Path, x: &[i16], ch: u16) {
        let mut out = Vec::new();
        let data = (x.len() * 2) as u32;
        out.extend(b"RIFF");
        out.extend((36 + data).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(ch.to_le_bytes());
        out.extend((SR as u32).to_le_bytes());
        out.extend((SR as u32 * 2 * ch as u32).to_le_bytes());
        out.extend((2 * ch).to_le_bytes());
        out.extend(16u16.to_le_bytes());
        out.extend(b"data");
        out.extend(data.to_le_bytes());
        out.extend(x.iter().flat_map(|v| v.to_le_bytes()));
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn a_recording_is_repaired_beside_itself() {
        if crate::tool("ffmpeg").is_none() {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("wyvern-soundfix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 14 s of stereo tone: a 60 ms hole at 5 s, and a second of muted sound from 9 s
        let mut x = Vec::new();
        for n in 0..14 * SR {
            let t = n as f64 / SR as f64;
            let v = (7000.0 * (2.0 * std::f64::consts::PI * 180.0 * t).sin()) as i16;
            let hole = (5 * SR..5 * SR + 2880).contains(&n) || (9 * SR..10 * SR).contains(&n);
            x.extend([if hole { 0 } else { v }, if hole { 1 } else { v / 2 }]);
        }
        let (src, dst) = (dir.join("room.wav"), dir.join("out/room audiofix.wav"));
        write_wav(&src, &x, 2);
        let (log, _) = repair(&src, &dst, &opt(), &mut |_| true).unwrap();
        assert_eq!(log, vec![json!({"at": 5.0, "ms": 60.0})]);
        let mut wav = Wav::open(&dst).unwrap();
        assert_eq!((wav.frames, wav.ch), (14 * SR, 2));
        // the hole is sound again, on both channels, and nothing else has changed
        let got = wav.read(0, 14 * SR).unwrap();
        let mid = 5 * SR + 1440;
        assert!(got[mid * 2 - 400..mid * 2 + 400].iter().step_by(2).map(|v| v.abs()).max().unwrap() > 5000);
        assert!(got[mid * 2 - 399..mid * 2 + 401].iter().step_by(2).map(|v| v.abs()).max().unwrap() > 2500);
        let changed = got.iter().zip(&x).enumerate().filter(|(_, (a, b))| a != b).map(|(k, _)| k / 2).collect::<Vec<_>>();
        assert!(*changed.first().unwrap() >= 5 * SR - 96 && *changed.last().unwrap() < 5 * SR + 2880 + 96);
        assert!(got[9 * SR * 2 + 200..10 * SR * 2 - 200].iter().all(|v| v.abs() <= 1), "a mute is left alone");
        // a recording with nothing to fill leaves no file
        let clean: Vec<i16> = (0..4 * SR).map(|n| (5000.0 * (n as f64 / 40.0).sin()) as i16).collect();
        write_wav(&src, &clean, 1);
        let (log, _) = repair(&src, &dst, &opt(), &mut |_| true).unwrap();
        assert!(log.is_empty() && !dst.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_quiet_room_becomes_a_voice_track() {
        if crate::tool("ffmpeg").is_none() {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("wyvern-voice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 40 s recorded far too quietly: bursts of a loud talker, then a quiet one, over hiss
        let mut seed = 5u32;
        let mut x = Vec::new();
        for n in 0..40 * SR {
            let t = n as f64 / SR as f64;
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let hiss = ((seed >> 16) as f64 / 65536.0 - 0.5) * 8.0;
            let speaking = (t * 1.3).fract() < 0.7;
            let level = if t < 20.0 { 260.0 } else { 60.0 };
            let voice = if speaking { level * ((2.0 * std::f64::consts::PI * 150.0 * t).sin() + 0.5 * (2.0 * std::f64::consts::PI * 450.0 * t).sin() + 0.3 * (2.0 * std::f64::consts::PI * 1200.0 * t).sin()) } else { 0.0 };
            x.push((voice + hiss) as i16);
        }
        let (src, dst) = (dir.join("room.wav"), dir.join("out/room voice.wav"));
        write_wav(&src, &x, 1);
        let st = crate::chains::for_space(&crate::db::open_memory().unwrap(), &json!({}), None).unwrap();
        let d = voice(&src, &dst, &st, &mut |_, _| true).unwrap();
        assert!(dst.is_file() && !dst.with_extension("part.wav").exists());
        let (lufs_in, lufs_out, peak) = (d["lufs_in"].as_f64().unwrap(), d["lufs_out"].as_f64().unwrap(), d["peak_out"].as_f64().unwrap());
        assert!(lufs_in < -40.0, "{d}");
        assert!((lufs_out + 17.0).abs() < 1.0, "{d}");
        assert!(peak <= -1.45, "the ceiling is held: {d}");
        // the same length as the recording, to the sample
        let wav_len = std::fs::metadata(&dst).unwrap().len();
        assert!((wav_len as i64 - (40 * SR * 3) as i64).abs() < 4096, "{wav_len}");
        // the same sound on two channels is as loud as it is on one, and no louder
        let two: Vec<i16> = x.iter().flat_map(|v| [*v, *v]).collect();
        write_wav(&src, &two, 2);
        let (stereo, _, _) = measure(&src).unwrap();
        assert!((stereo.unwrap() - lufs_in).abs() < 0.2, "{stereo:?} against {lufs_in}");
        // silence gets no voice track
        write_wav(&src, &vec![0i16; 5 * SR], 1);
        let d = voice(&src, &dst.with_file_name("none.wav"), &st, &mut |_, _| true).unwrap();
        assert!(d["lufs_out"].is_null() && !dst.with_file_name("none.wav").exists(), "{d}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

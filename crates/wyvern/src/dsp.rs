//! Sound as numbers: decoding through ffmpeg, and the few pieces of signal processing
//! the finishing stages need. Nothing here comes from a library: the transform is a
//! plain radix-2 one, which is all that matching two recordings asks for.

use anyhow::{anyhow, Result};
use std::path::Path;

/// One audio stream of a file as mono samples at `rate`, from `start` seconds for
/// `seconds` (to the end when that is not positive).
pub fn pcm(path: &Path, stream: usize, rate: u32, start: f64, seconds: f64) -> Result<Vec<f32>> {
    let mut cmd = crate::tool_cmd("ffmpeg")?;
    cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-ss", &format!("{:.3}", start.max(0.0))]);
    if seconds > 0.0 {
        cmd.args(["-t", &format!("{seconds:.3}")]);
    }
    cmd.arg("-i").arg(path).args(["-map", &format!("0:a:{stream}"), "-ac", "1", "-ar", &rate.to_string(), "-f", "f32le", "-"]);
    let out = cmd.output()?;
    if out.stdout.is_empty() && !out.status.success() {
        return Err(anyhow!("{}: {}", path.display(), String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("no sound could be read")));
    }
    Ok(out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
}

/// A transform of one size: its table of turns is worked out once.
pub struct Fft {
    n: usize,
    cos: Vec<f32>,
    sin: Vec<f32>,
}

impl Fft {
    /// `n` must be a power of two.
    pub fn new(n: usize) -> Fft {
        assert!(n.is_power_of_two() && n >= 2);
        let (mut cos, mut sin) = (Vec::with_capacity(n / 2), Vec::with_capacity(n / 2));
        for k in 0..n / 2 {
            let a = -2.0 * std::f64::consts::PI * k as f64 / n as f64;
            cos.push(a.cos() as f32);
            sin.push(a.sin() as f32);
        }
        Fft { n, cos, sin }
    }

    /// In place, forward. The inverse is the same thing on the conjugate, which
    /// `correlate` does for itself.
    pub fn run(&self, re: &mut [f32], im: &mut [f32]) {
        let n = self.n;
        assert!(re.len() == n && im.len() == n);
        // bit reversal
        let mut j = 0usize;
        for i in 1..n {
            let mut bit = n >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut half = 1;
        while half < n {
            let step = n / (2 * half);
            for start in (0..n).step_by(2 * half) {
                for k in 0..half {
                    let (c, s) = (self.cos[k * step], self.sin[k * step]);
                    let (a, b) = (start + k, start + k + half);
                    let (tr, ti) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
            }
            half *= 2;
        }
    }
}

fn centred(x: &[f32], n: usize) -> Vec<f32> {
    let mean = (x.iter().map(|v| *v as f64).sum::<f64>() / x.len().max(1) as f64) as f32;
    let mut out = vec![0.0f32; n];
    for (o, v) in out.iter_mut().zip(x) {
        *o = *v - mean;
    }
    out
}

/// How well `needle` matches `hay` at each place it fits: entry `k` is the sum of
/// `hay[k + i] * needle[i]`, both with their means taken off.
pub fn correlate(hay: &[f32], needle: &[f32]) -> Vec<f32> {
    if needle.is_empty() || hay.len() < needle.len() {
        return Vec::new();
    }
    let n = (hay.len() + needle.len()).next_power_of_two();
    let fft = Fft::new(n);
    let (mut hr, mut hi) = (centred(hay, n), vec![0.0f32; n]);
    fft.run(&mut hr, &mut hi);
    let (mut nr, mut ni) = (centred(needle, n), vec![0.0f32; n]);
    fft.run(&mut nr, &mut ni);
    // hay x conj(needle), conjugated again so that a forward transform inverts it
    for k in 0..n {
        let (a, b, c, d) = (hr[k], hi[k], nr[k], ni[k]);
        hr[k] = a * c + b * d;
        hi[k] = -(b * c - a * d);
    }
    drop((nr, ni));
    fft.run(&mut hr, &mut hi);
    let keep = hay.len() - needle.len() + 1;
    hr.truncate(keep);
    let scale = 1.0 / n as f32;
    for v in hr.iter_mut() {
        *v *= scale;
    }
    hr
}

/// Where `needle` sits in `hay`: the offset in samples, and how far that match stands
/// above the rest (the best value over the level all but a thousandth of the other
/// places stay under, a tenth of a second around the best left out). Over 4 is a match
/// to trust; chance gives about 1.
pub fn find(hay: &[f32], needle: &[f32], rate: u32) -> Option<(usize, f64)> {
    let c = correlate(hay, needle);
    if c.len() < 10 {
        return None;
    }
    let (mut k, mut best) = (0usize, f32::MIN);
    for (i, v) in c.iter().enumerate() {
        if *v > best {
            best = *v;
            k = i;
        }
    }
    let guard = (rate / 10) as usize;
    let mut rest: Vec<f32> = c[..k.saturating_sub(guard)].iter().chain(c[(k + guard).min(c.len())..].iter()).map(|v| v.abs()).collect();
    if rest.is_empty() {
        return Some((k, 0.0));
    }
    let at = ((rest.len() - 1) as f64 * 0.999).round() as usize;
    let (_, p, _) = rest.select_nth_unstable_by(at, |a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some((k, best as f64 / (*p as f64 + 1e-12)))
}

/// How loud one second of 16-bit samples is, in dB below full scale. Digital silence
/// comes out at -150.
pub fn second_db(x: &[i16]) -> f32 {
    let ms = x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len().max(1) as f64;
    (20.0 * (ms.sqrt() + 1e-3).log10() - 90.3) as f32
}

/// The loudness of each whole second of a file's first audio stream, folded to one
/// channel. The sound is read as it comes, so a long recording costs no memory.
pub fn levels(path: &Path, tick: &mut dyn FnMut(usize) -> bool) -> Result<Vec<f32>> {
    use std::io::Read;
    const RATE: usize = 8000;
    let mut child = crate::tool_cmd("ffmpeg")?
        .args(["-hide_banner", "-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-ac", "1", "-ar", &RATE.to_string(), "-f", "s16le", "-"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let mut out = child.stdout.take().ok_or_else(|| anyhow!("no output from ffmpeg"))?;
    let (mut buf, mut have, mut lv) = (vec![0u8; RATE * 2], 0usize, Vec::new());
    loop {
        let n = out.read(&mut buf[have..])?;
        if n == 0 {
            break;
        }
        have += n;
        if have == buf.len() {
            let x: Vec<i16> = buf.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            lv.push(second_db(&x));
            have = 0;
            if lv.len() % 60 == 0 && !tick(lv.len()) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(anyhow!("stopped"));
            }
        }
    }
    let _ = child.wait();
    if lv.is_empty() {
        return Err(anyhow!("{} has no sound that could be read", path.display()));
    }
    Ok(lv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                (s >> 8) as f32 / 8388608.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn the_transform_finds_a_tone() {
        let n = 1024;
        let fft = Fft::new(n);
        let mut re: Vec<f32> = (0..n).map(|i| (2.0 * std::f32::consts::PI * 37.0 * i as f32 / n as f32).cos()).collect();
        let mut im = vec![0.0f32; n];
        fft.run(&mut re, &mut im);
        let mag: Vec<f32> = re.iter().zip(&im).map(|(a, b)| (a * a + b * b).sqrt()).collect();
        assert!((mag[37] - 512.0).abs() < 0.5 && (mag[n - 37] - 512.0).abs() < 0.5);
        assert!(mag.iter().enumerate().all(|(k, m)| k == 37 || k == n - 37 || *m < 0.05));
    }

    #[test]
    fn correlation_is_the_sum_it_says_it_is() {
        let (hay, needle) = (noise(300, 1), noise(40, 2));
        let c = correlate(&hay, &needle);
        assert_eq!(c.len(), 261);
        let (mh, mn) = (hay.iter().sum::<f32>() / 300.0, needle.iter().sum::<f32>() / 40.0);
        for k in [0usize, 17, 260] {
            // over the whole needle, with the hay's mean taken off where it lies under it
            let direct: f32 = (0..40).map(|i| (hay[k + i] - mh) * (needle[i] - mn)).sum();
            assert!((c[k] - direct).abs() < 1e-3, "{k}: {} against {direct}", c[k]);
        }
    }

    #[test]
    fn a_recording_is_found_inside_another() {
        // a room's sound heard by a second recorder: quieter, with its own noise on top
        let rate = 4000u32;
        let room = noise(60 * rate as usize, 7);
        let needle: Vec<f32> = room[81_234..81_234 + 20 * rate as usize].to_vec();
        let own = noise(room.len(), 99);
        let hay: Vec<f32> = room.iter().zip(&own).map(|(a, b)| 0.3 * a + 0.6 * b + 0.1).collect();
        let (k, score) = find(&hay, &needle, rate).unwrap();
        assert_eq!(k, 81_234);
        assert!(score > 20.0, "{score}");
        // sound that is not in there does not match
        let (_, score) = find(&own, &needle, rate).unwrap();
        assert!(score < 2.5, "{score}");
        assert!(find(&needle, &room, rate).is_none());
    }

    #[test]
    fn seconds_are_measured_in_db() {
        assert!((second_db(&[16384i16; 8000]) + 6.02).abs() < 0.02);
        assert!((second_db(&[33i16; 8000]) + 59.9).abs() < 0.1);
        assert!(second_db(&[0i16; 8000]) < -149.0);
    }
}

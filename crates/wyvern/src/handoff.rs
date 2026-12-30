//! What is handed on: the editor's folder for a session, one copy of every recording
//! filed by session, and the status sheet.
//!
//! The editor's folder holds a session's recordings (as clones, which take no room
//! until they are changed or leave the disk), its repaired sound, voice track and
//! artwork, patch clips for the black flashes in its slide box, and its timeline in
//! the forms editing programs read, with notes on what was found and what was done.

use crate::db::{self, f, i, s};
use crate::jobs::{self, Job};
use crate::timeline::{self, Clip, Media, Timeline, Track};
use crate::{board, finish, scheme, storage, talks, Ctx};
use anyhow::{anyhow, bail, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Put a copy of `src` at `dst`: a clone where the disk can make one, else a copy.
/// A file of the same size already there is left; one of another size is set aside
/// under a name that says so (`name OLD.ext`), never removed.
pub fn place(src: &Path, dst: &Path) -> Result<&'static str> {
    let size = std::fs::metadata(src)?.len();
    if std::fs::metadata(dst).map(|m| m.is_file() && m.len() == size).unwrap_or(false) {
        return Ok("there already");
    }
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d)?;
    }
    crate::keep::aside(dst)?;
    let flag = if cfg!(target_os = "macos") { "-c" } else { "--reflink=auto" };
    if crate::cmd("cp").arg(flag).arg(src).arg(dst).status().map(|st| st.success()).unwrap_or(false) && dst.is_file() {
        return Ok("placed");
    }
    std::fs::copy(src, dst)?;
    Ok("copied")
}

/// Whether two files of one size hold the same thing, told from pieces taken along
/// their length: enough to tell a sound file made again from the one before it.
fn same_in_places(a: &Path, b: &Path, size: u64) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else { return false };
    const PIECE: u64 = 64 * 1024;
    let n = 24u64;
    for k in 0..n {
        let at = if size <= PIECE * n { k * PIECE } else { (size - PIECE) / (n - 1) * k };
        if at >= size {
            break;
        }
        let len = PIECE.min(size - at) as usize;
        let (mut ba, mut bb) = (vec![0u8; len], vec![0u8; len]);
        if fa.seek(SeekFrom::Start(at)).is_err() || fb.seek(SeekFrom::Start(at)).is_err() || fa.read_exact(&mut ba).is_err() || fb.read_exact(&mut bb).is_err() || ba != bb {
            return false;
        }
    }
    true
}

/// Put a copy of `src` in an editor's folder as `dst`, and never over a file that is
/// there under that name and is not the same: Resolve, and any editing program that
/// has a file open, goes on reading the copy it first took in whatever is done to the
/// file behind it. A file that has been made again since goes in beside the one before
/// it as `name r2`, `name r3`..., and the timelines point at the newest. Gives back
/// where the file to use is, and which making of it that is (1: the first).
pub fn place_new(src: &Path, dst: &Path) -> Result<(PathBuf, u32)> {
    let sm = std::fs::metadata(src)?;
    let when = |m: &std::fs::Metadata| filetime::FileTime::from_last_modification_time(m).unix_seconds();
    let stem = dst.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let ext = dst.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let rev = |n: u32| if n < 2 { dst.to_path_buf() } else { dst.with_file_name(format!("{stem} r{n}{ext}")) };
    let last = (1..100u32).rev().find(|n| rev(*n).is_file()).unwrap_or(0);
    if last == 0 {
        place(src, dst)?;
        return Ok((dst.to_path_buf(), 1));
    }
    let there = rev(last);
    // the same: the same size, and either put there after the source was last written, or the same wherever it is looked at
    let same = std::fs::metadata(&there).map(|m| m.len() == sm.len() && (when(&m) + 1 >= when(&sm) || same_in_places(src, &there, sm.len()))).unwrap_or(false);
    if same {
        return Ok((there, last));
    }
    let next = rev(last + 1);
    place(src, &next)?;
    Ok((next, last + 1))
}

/// A folder name every system will take: cut to length first, and its end tidied after
/// (a name cut at "Jr." or at a space would not open on Windows).
pub(crate) fn safe(v: &str) -> String {
    let t: String = v.chars().map(|ch| if "/\\:*?\"<>|".contains(ch) || ch.is_control() { '-' } else { ch }).collect();
    let cut: String = t.split_whitespace().collect::<Vec<_>>().join(" ").trim_matches('.').trim().chars().take(90).collect();
    scheme::segment(&cut)
}

/// What a patch clip is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hold {
    /// black frames in the slide box, each replaced by the last good frame before it
    Flash,
    /// the box goes black and stays black to the end of the recording: the box as it is in the patch's first
    /// frame, a second before the black, held to the end
    End,
    /// the recorder stopped and started again: the last whole frame before the break, held across it
    Gap,
}

/// A clip to lay over the programme: a burst of black flashes in a slide box patched, the
/// slide held to the end of a recording, or a frame held across a break.
#[derive(Clone, Debug)]
pub struct Patch {
    pub kind: Hold,
    /// seconds of it on the timeline (a hold across a break is made a second longer than it is laid)
    pub len: f64,
    pub src: PathBuf,
    pub fps: f64,
    /// the slide box, in the recording's own pixels: x, y, w, h
    pub win: (i64, i64, i64, i64),
    /// the first frame of the patch in the file, and how many it has
    pub first: i64,
    pub frames: i64,
    /// the black frames, counted from the patch's first: (first, last)
    pub black: Vec<(i64, i64)>,
    pub name: String,
    /// seconds from the start of the timeline
    pub at: f64,
}

/// Black flashes in a slide box that were looked at and not patched, or patched by hand
/// against what was found.
#[derive(Default, Debug, PartialEq)]
pub struct Left {
    /// flashes left as they are, and the frames in them
    pub flashes: usize,
    pub frames: i64,
    /// flashes patched because the session says so, though each sits between two different pictures
    pub patched_turns: usize,
}

/// What the notes say of them. `mode`, `why`: what the session is set to by hand.
pub fn left_words(left: &Left, mode: &str, why: &str) -> Option<String> {
    let because = if why.trim().is_empty() { String::new() } else { format!(" ({})", why.trim().trim_end_matches('.')) };
    if left.flashes > 0 {
        let n = format!("{} black flash(es) in the slide box ({} frame(s) in all)", left.flashes, left.frames);
        return Some(if mode == "leave" {
            format!("{n} are left as they are: this session is set by hand to leave them, as the deck's own{because}.")
        } else {
            format!("{n} fall where the picture changes to another one: a deck that turns its page through black, or a laptop changing what it shows. A dropout in the capture comes back to the same slide, so these are taken for the talk's own and left as they are. Nobody has looked at them: if one is a fault, set the session to \"patch them all\" on the Talks page.")
        });
    }
    (left.patched_turns > 0).then(|| format!("{} of the black flashes patched fall where the picture changes to another one, which a dropout in the capture does not do: they are patched because this session is set by hand to patch them all{because}.", left.patched_turns))
}

/// What a session's folder is made from: its timeline part by part, and what is done
/// about the black flashes in its slides.
fn stamp(tl: &Timeline, todo: &[Patch], mode: &str) -> Value {
    let mut m = timeline::made_from(tl);
    m["flashes"] = json!(timeline::short(&format!("{mode} {:?}", todo.iter().map(|p| (&p.name, p.first, p.frames, &p.black)).collect::<Vec<_>>())));
    m
}

/// The same as things stand now, to compare with what something was made from.
pub fn made_from(c: &Connection, show: &Value, session: &Value) -> Result<Value> {
    let tl = timeline::for_session(c, show, session)?;
    let todo = if finish::section(show, "handoff")["patches"] == json!(false) { Vec::new() } else { patches(c, show, &tl, &s(session, "slide_blacks"))?.0 };
    Ok(stamp(&tl, &todo, &s(session, "slide_blacks")))
}

/// Frames kept either side of a burst, so that a patch starts and ends on good picture.
const PAD: i64 = 12;

/// The slide box of a recording went black at frame `a` and was still black at `end`
/// seconds. If that is the end of the recording, and the black starts inside the clip
/// (`offset`, `len`: the seconds of the recording the timeline uses) with a second of
/// picture before it, the patch that hides it: (its first frame, how many). It starts a
/// second before the black, because the last frames before a laptop is unplugged are
/// already breaking up, and runs to the end of the clip.
fn end_hold(fps: f64, dur: f64, offset: f64, len: f64, a: i64, end: f64, max_s: f64) -> Option<(i64, i64)> {
    let sec = fps.round() as i64;
    let first = a - sec;
    let last = ((offset + len).min(dur) * fps).floor() as i64;
    if end < dur - 0.2 || end - a as f64 / fps > max_s || first < 0 || (first as f64 / fps) < offset || a >= last {
        return None;
    }
    Some((first, last - first))
}

/// The breaks in a row of clips that a held frame bridges: for each, which clip ends at
/// it and how long it is. A clip is (where it is on the timeline, its length, where it
/// starts in its file, the file's length); the clip before a break must run to the end
/// of its file, or what follows it is a cut, not a break in the recording.
fn breaks(clips: &[(f64, f64, f64, f64)], max_s: f64) -> Vec<(usize, f64)> {
    clips.windows(2).enumerate().filter_map(|(k, w)| {
        let gap = w[1].0 - (w[0].0 + w[0].1);
        (gap > 0.1 && gap <= max_s && w[0].2 + w[0].1 >= w[0].3 - 0.1).then_some((k, gap))
    }).collect()
}

/// The patches a session's programme needs: one for each burst of flashes that
/// inspection found in the slide box, one where the box goes black to the end of a
/// recording, and one for each break between two recordings. A burst whose every flash
/// sits between two different pictures is the talk's own and is left, unless the session
/// is set by hand (`mode`) to "patch"; set to "leave", no flash is patched.
fn patches(c: &Connection, show: &Value, tl: &Timeline, mode: &str) -> Result<(Vec<Patch>, Left)> {
    let mut out = Vec::new();
    let mut left = Left::default();
    let Some(track) = tl.tracks.iter().find(|t| t.name == "Programme") else { return Ok((out, left)) };
    let opt = finish::section(show, "handoff");
    let stem_of = |name: &str| Path::new(name).file_stem().unwrap_or_default().to_string_lossy().to_string();
    for clip in &track.clips {
        let m = &tl.media[clip.media];
        let Some(aid) = m.asset_id else { continue };
        let Some(win) = finish::windows_at(show, m.w, m.h, Some(0.0)).into_iter().find(|w| w.content == "slides") else { continue };
        let fps = if m.fps > 0.0 { m.fps } else { tl.fps };
        for e in db::q(c, "SELECT start, end, detail FROM events WHERE asset_id=? AND check_id='window_black' ORDER BY start", &[json!(aid)])? {
            let d = &e["detail"];
            if s(d, "window") != win.name {
                continue;
            }
            if d["long"] == json!(true) {
                // black for longer than a flash is left alone (a slide can be black on purpose), unless it lasts
                // to the end of the recording: the laptop was unplugged before the recorder stopped
                let a = i(d, "start_frame").unwrap_or_else(|| (f(&e, "start").unwrap_or(0.0) * fps).round() as i64);
                if let Some((first, frames)) = end_hold(fps, m.dur, clip.offset, clip.len, a, f(&e, "end").unwrap_or(0.0), f(&opt, "end_hold_s").unwrap_or(120.0)) {
                    let day = tl.start + clip.at + a as f64 / fps - clip.offset;
                    out.push(Patch { kind: Hold::End, len: frames as f64 / fps, src: m.path.clone(), fps, win: (win.x, win.y, win.w, win.h), first, frames, black: Vec::new(),
                                     name: format!("{} slide hold {}.mp4", stem_of(&m.name), talks::hms(day.floor() as i64).replace(':', "")), at: clip.at + first as f64 / fps - clip.offset });
                }
                continue;
            }
            let flashes: Vec<(i64, i64)> = d["flashes"].as_array().into_iter().flatten().filter_map(|x| Some((x[0].as_i64()?, x[1].as_i64()?))).collect();
            let (Some(a), Some(b)) = (flashes.iter().map(|x| x.0).min(), flashes.iter().map(|x| x.0 + x.1).max()) else { continue };
            let (first, last) = ((a - PAD).max(0), b + PAD);
            let (ts, te) = (first as f64 / fps, last as f64 / fps);
            if ts < clip.offset || te > clip.offset + clip.len {
                continue;
            }
            let turn = d["turn"] == json!(true);
            if mode == "leave" || (turn && mode != "patch") {
                left.flashes += flashes.len();
                left.frames += flashes.iter().map(|x| x.1).sum::<i64>();
                continue;
            }
            if turn {
                left.patched_turns += flashes.len();
            }
            // named for the second its first black frame falls in
            let day = tl.start + clip.at + a as f64 / fps - clip.offset;
            out.push(Patch {
                kind: Hold::Flash,
                len: (last - first) as f64 / fps,
                src: m.path.clone(),
                fps,
                win: (win.x, win.y, win.w, win.h),
                first,
                frames: last - first,
                black: flashes.iter().map(|x| (x.0 - first, x.0 + x.1 - 1 - first)).collect(),
                name: format!("{} slidefix {}.mp4", stem_of(&m.name), talks::hms(day.floor() as i64).replace(':', "")),
                at: clip.at + ts - clip.offset,
            });
        }
    }
    // the recorder stopped and started again inside the session: the picture is held across the break
    let rows: Vec<(f64, f64, f64, f64)> = track.clips.iter().map(|k| (k.at, k.len, k.offset, tl.media[k.media].dur)).collect();
    for (k, gap) in breaks(&rows, f(&opt, "gap_hold_s").unwrap_or(40.0)) {
        let clip = &track.clips[k];
        let m = &tl.media[clip.media];
        if !m.video {
            continue;
        }
        let fps = if m.fps > 0.0 { m.fps } else { tl.fps };
        let at = clip.at + clip.len;
        out.push(Patch { kind: Hold::Gap, len: gap, src: m.path.clone(), fps, win: (0, 0, 0, 0), first: ((m.dur * fps).round() as i64 - 2).max(0), frames: ((gap + 1.0) * fps).ceil() as i64, black: Vec::new(),
                         name: format!("{} gap hold {}.mp4", stem_of(&m.name), talks::hms((tl.start + at).floor() as i64).replace(':', "")), at });
    }
    out.sort_by(|a, b| a.at.partial_cmp(&b.at).unwrap_or(std::cmp::Ordering::Equal));
    Ok((out, left))
}

/// The ffmpeg arguments that make a patch. For flashes: the recording's own frames, with
/// the slide box of each black one replaced by the last good frame before it. For black
/// to the end of the recording: the recording's own frames with the slide box of the
/// first one held in all of them. For a break: one whole frame, held.
pub fn patch_args(p: &Patch, out: &Path) -> Vec<String> {
    let (x, y, w, h) = p.win;
    let black = p.black.iter().map(|(a, b)| format!("between(n,{a},{b})")).collect::<Vec<_>>().join("+");
    let fps = format!("{:.3}", p.fps);
    let graph = match p.kind {
        Hold::Flash => format!("[0:v]split[whole][box];[box]crop={w}:{h}:{x}:{y},select='not({black})',fps={fps}:start_time=0[held];[whole][held]overlay={x}:{y}:eof_action=repeat[v]"),
        Hold::End => format!("[0:v]split[whole][box];[box]format=yuv444p,crop={w}:{h}:{x}:{y},trim=end_frame=1,tpad=stop=-1:stop_mode=clone[held];[whole][held]overlay={x}:{y}:shortest=1[v]"),
        Hold::Gap => "[0:v]trim=end_frame=1,tpad=stop=-1:stop_mode=clone[v]".to_string(),
    };
    let mut a: Vec<String> = ["-hide_banner", "-nostdin", "-v", "error", "-y", "-ss"].iter().map(|x| x.to_string()).collect();
    a.push(format!("{:.4}", (p.first as f64 / p.fps - 0.001).max(0.0)));
    a.push("-i".into());
    a.push(p.src.to_string_lossy().to_string());
    for x in ["-an", "-filter_complex", &graph, "-map", "[v]", "-frames:v", &p.frames.to_string(), "-r", &fps, "-c:v", "libx264", "-preset", "medium", "-crf", "16", "-pix_fmt", "yuv420p",
              "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv", "-movflags", "+faststart"] {
        a.push(x.to_string());
    }
    a.push(out.to_string_lossy().to_string());
    a
}

/// How many frames of picture a file holds, by its own count.
fn frames_of(path: &Path) -> Option<i64> {
    let probe = crate::probe::ffprobe(path).ok()?;
    probe["streams"].as_array()?.iter().find(|x| s(x, "codec_type") == "video").and_then(|v| s(v, "nb_frames").parse().ok())
}

/// Make a patch clip, unless the one that is there is the one wanted (the same name and
/// the same number of frames). One of the same name that is not is set aside, not written
/// over, and that is said.
fn make_patch(p: &Patch, out: &Path) -> Result<Option<String>> {
    if out.is_file() && frames_of(out) == Some(p.frames) {
        return Ok(None);
    }
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = out.with_extension("part.mp4");
    // a hold across a break is the frame before the last, by the file's own count of its frames: the very
    // last can be torn, and a length times a rate can point past the end
    let counted;
    let p = match frames_of(&p.src).filter(|n| p.kind == Hold::Gap && *n >= 2) {
        Some(n) => {
            counted = Patch { kind: p.kind, len: p.len, src: p.src.clone(), fps: p.fps, win: p.win, first: n - 2, frames: p.frames, black: Vec::new(), name: p.name.clone(), at: p.at };
            &counted
        }
        None => p,
    };
    let res = crate::tool_cmd("ffmpeg")?.args(patch_args(p, &tmp)).output()?;
    if !res.status.success() || !tmp.is_file() || std::fs::metadata(&tmp).map(|m| m.len() == 0).unwrap_or(true) {
        let _ = std::fs::remove_file(&tmp);
        bail!("ffmpeg: {}", String::from_utf8_lossy(&res.stderr).lines().last().unwrap_or("no patch came out").trim());
    }
    Ok(crate::keep::replace(&tmp, out)?.said(&p.name))
}

/// What the editor should know about a session, in words.
pub fn notes(tl: &Timeline, session: &Value, space: &str, cut: Option<(i64, i64, String, String)>, handle: f64, extra: &[String], unseen: &[String]) -> String {
    let mut l: Vec<String> = Vec::new();
    let title = s(session, "title");
    l.push(title.clone());
    l.push("=".repeat(title.chars().count().clamp(8, 90)));
    for v in [s(session, "speakers"), format!("{}  {}  scheduled {}-{}", s(session, "date"), space, s(session, "start_time").chars().take(5).collect::<String>(), s(session, "end_time").chars().take(5).collect::<String>())] {
        if !v.trim().is_empty() {
            l.push(v);
        }
    }
    l.push(String::new());
    match &cut {
        Some((a, b, how_a, how_b)) => {
            let how = |h: &str| match h {
                "set by hand" => "set by hand".to_string(),
                "at recording edge" => "at the very edge of a recording: check that nothing is missing".to_string(),
                "after dead sound" => "where the recording's sound comes alive, well into the slot: the talk may have begun in the dead part before it".to_string(),
                "at dead sound" => "where the recording's sound goes dead, well before the slot ends: the talk may run on in the dead part after it".to_string(),
                _ => "found in the sound".to_string(),
            };
            l.push(format!("The talk runs from {} ({}) to {} ({}).", talks::hms(*a), how(how_a), talks::hms(*b), how(how_b)));
            match talks::opens_quietly(session) {
                Some(Some(t)) => l.push(format!("  The start may be early: its first seconds are well under the talk's usual level, which is reached at about {}. Listen from the start before trusting the mark.", talks::hms(t))),
                Some(None) => l.push("  The start is well under the talk's usual level, and no whole minute after it reaches that level: listen before trusting the mark.".into()),
                None => {}
            }
            if !s(session, "cut_note").is_empty() {
                l.push(format!("  {}", s(session, "cut_note")));
            }
        }
        None => l.push("The talk has NOT been found in the sound: the timeline covers the scheduled slot.".into()),
    }
    l.push(format!("The timeline starts at {} (its timecode is the time of day) and runs {}, with {handle:.0} s kept either side of the talk.", timeline::timecode(tl.fr(tl.start), tl.fps), talks::hms(tl.seconds.round() as i64)));
    l.push(String::new());
    l.push("TRACKS".into());
    l.push("------".into());
    let (mut v, mut a) = (0, if tl.tracks.iter().any(|t| t.video && t.sound) { 1 } else { 0 });
    for t in &tl.tracks {
        let label = if t.video {
            v += 1;
            format!("V{v}{}", if t.sound { " + A1" } else { "" })
        } else {
            a += 1;
            format!("A{a}")
        };
        l.push(format!("  {label:<8} {}{}", t.name, if t.enabled { "" } else { "  (in place, switched off: switch it on to use it)" }));
        let day = |at: f64| talks::hms((tl.start + at).round() as i64);
        if t.clips.len() > 8 {
            let secs: f64 = t.clips.iter().map(|c| c.len).sum();
            l.push(format!("             {} clips between {} and {}, {} in all: its cut list names each", t.clips.len(), day(t.clips[0].at), day(t.clips.last().map(|c| c.at + c.len).unwrap_or(0.0)), talks::hms(secs.round() as i64)));
            continue;
        }
        // the programme is the one track that should have no holes: each is said where it falls
        let whole = t.video && t.sound;
        let mut at = 0.0;
        for c in &t.clips {
            if whole && c.at > at + 0.5 {
                l.push(format!("             NOTHING RECORDED from {} to {}", day(at), day(c.at)));
            }
            at = c.at + c.len;
            let m = &tl.media[c.media];
            if m.still {
                l.push(format!("             {}", m.name));
            } else {
                l.push(format!("             {}  from {} to {} in the file  ->  {} to {}", m.name, talks::hms(c.offset.round() as i64), talks::hms((c.offset + c.len).round() as i64), day(c.at), day(c.at + c.len)));
            }
        }
        if whole && tl.seconds > at + 0.5 {
            l.push(format!("             NOTHING RECORDED from {} to {}", day(at), day(tl.seconds)));
        }
    }
    l.push(String::new());
    l.push("MARKERS: WHAT WAS FOUND, AND WHAT WAS DONE".into());
    l.push("------------------------------------------".into());
    let found: Vec<&timeline::Marker> = tl.markers.iter().filter(|m| m.colour != "Green").collect();
    if found.is_empty() {
        l.push("  Nothing was found in this session.".into());
    }
    // many of one thing are counted, with the first few times
    let mut kinds: Vec<&str> = Vec::new();
    for m in &found {
        if !kinds.contains(&m.name.as_str()) {
            kinds.push(&m.name);
        }
    }
    // where a thing falls says as much as what it is: before the first word or after the last it is not in the talk
    let place = |m: &timeline::Marker| {
        if cut.is_none() {
            ""
        } else if m.at + m.len < handle {
            "  [before the talk starts]"
        } else if m.at > tl.seconds - handle {
            "  [after the talk ends]"
        } else {
            ""
        }
    };
    for k in kinds {
        let of: Vec<&&timeline::Marker> = found.iter().filter(|m| m.name == k).collect();
        // a kind of finding nobody has looked at on this job is a place to look, and is marked
        let new = if unseen.iter().any(|u| u == k) { " *" } else { "" };
        if of.len() > 6 {
            let outside = of.iter().filter(|m| !place(m).is_empty()).count();
            l.push(format!("  {k}{new}: {} times, first at {}{}", of.len(), of.iter().take(6).map(|m| talks::hms((tl.start + m.at).round() as i64)).collect::<Vec<_>>().join(", "),
                           if outside > 0 { format!(" ({outside} of them before the talk starts or after it ends)") } else { String::new() }));
        } else {
            for m in of {
                l.push(format!("  {}  {k}{new}: {}{}", talks::hms((tl.start + m.at).round() as i64), m.note, place(m)));
            }
        }
    }
    if found.iter().any(|m| !place(m).is_empty()) {
        l.push(format!("  What falls before the talk starts or after it ends is in the {handle:.0} s kept either side of it: the room being set or cleared, not the talk."));
    }
    if found.iter().any(|m| unseen.iter().any(|u| *u == m.name)) {
        l.push(String::new());
        l.push("  * Found by a detector. Nobody has yet looked at one of this kind on this job: a place to look, not a fault.".into());
        l.push("    (A deck that builds its page in, the room's own screen in a camera shot and a speaker's arm have each been reported as one.)".into());
    }
    if !extra.is_empty() {
        l.push(String::new());
        l.push("NOTES".into());
        l.push("-----".into());
        for e in extra {
            l.push(format!("  {e}"));
        }
    }
    l.push(String::new());
    l.push("FILES".into());
    l.push("-----".into());
    l.push(format!("  {}.fcpxml               Final Cut Pro (DaVinci Resolve reads it too: File > Import > Timeline)", tl.name));
    l.push(format!("  {} (Premiere).xml       Premiere Pro (File > Import)", tl.name));
    l.push(format!("  {} - <track>.edl        one cut list a track, at the time of day", tl.name));
    l.push(format!("  {}.timeline.json        the same, as data: what the Resolve link reads", tl.name));
    l.push(String::new());
    l.join("\r\n")
}

/// Where a session's folder goes.
fn folder_of(c: &Connection, show: &Value, session: &Value, name: &str) -> Result<PathBuf> {
    let root = storage::work_root(c, show)?.ok_or_else(|| anyhow!("no storage location of this show is mounted on this machine to write to"))?;
    let tok = scheme::tokens(c, &json!({"show_id": show["id"], "session_id": session["id"], "space_id": session["space_id"], "file_name": "", "rel_path": ""}), show)?;
    Ok(root.join(scheme::render(&s(&finish::section(show, "handoff"), "folder"), &tok)).join(safe(name)))
}

/// Make a session's folder. The job's reference is the row of `outputs` it fills.
pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let out_id = job.ref_id.ok_or_else(|| anyhow!("nothing to make"))?;
    let set = |status: &str, path: Option<&str>, err: Option<&str>, detail: Option<Value>| {
        let c = ctx.db();
        let _ = db::exec(&c, "UPDATE outputs SET status=?, path=?, error=?, at=? WHERE id=?", &[json!(status), json!(path), json!(err), json!(db::now()), json!(out_id)]);
        if let Some(d) = detail {
            let _ = db::exec(&c, "UPDATE outputs SET detail=? WHERE id=?", &[d, json!(out_id)]);
        }
    };
    let res = (|| -> Result<(PathBuf, Value)> {
        // everything the database knows, then the database is let go
        let (show, session, mut tl, dir, (todo, left), made, built, space, event, before, changed, sound_said, looks, grades) = {
            let c = ctx.db();
            let row = db::must(&c, "SELECT * FROM outputs WHERE id=?", &[json!(out_id)], "output")?;
            let session = db::must(&c, "SELECT * FROM sessions WHERE id=?", &[row["session_id"].clone()], "session")?;
            let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
            let tl = timeline::for_session(&c, &show, &session)?;
            let dir = folder_of(&c, &show, &session, &tl.name)?;
            let todo = if finish::section(&show, "handoff")["patches"] == json!(false) { (Vec::new(), Left::default()) } else { patches(&c, &show, &tl, &s(&session, "slide_blacks"))? };
            let made = stamp(&tl, &todo.0, &s(&session, "slide_blacks"));
            let built: Vec<PathBuf> = db::q(&c, "SELECT path FROM outputs WHERE kind='render' AND session_id=? AND status='done'", &[session["id"].clone()])?.iter().map(|o| PathBuf::from(s(o, "path"))).filter(|p| p.is_file()).collect();
            let space = db::one(&c, "SELECT name FROM spaces WHERE id=?", &[session["space_id"].clone()])?.map(|sp| s(&sp, "name")).unwrap_or_default();
            let (before, changed) = (s(&row["detail"], "before"), crate::changes::words(&c, &session));
            // recordings that could not be told apart; what was done to a recording's sound from its camera's
            let mut sound_said = timeline::run_together(&c, job.show_id, &session)?;
            for m in tl.media.iter().filter(|m| m.folder == "1 PROGRAMME") {
                if let Some(o) = db::one(&c, "SELECT detail FROM outputs WHERE kind='soundfix' AND status='done' AND asset_id IS ?", &[json!(m.asset_id)])? {
                    sound_said.extend(crate::camsound::words(&o["detail"]).into_iter().map(|w| format!("{}: {w}", m.name)));
                }
            }
            // a log camera clip whose camera showed another look: the maker's LUT for it, where the library has it
            let mut looks: Vec<(String, String, String, Option<(PathBuf, String)>)> = Vec::new();
            for m in tl.media.iter().filter(|m| m.folder == "2 CAMERA") {
                let Some(a) = db::one(&c, "SELECT * FROM assets WHERE id IS ?", &[json!(m.asset_id)])? else { continue };
                if let Some((sp, monitor)) = crate::look::of(&a) {
                    let lut = crate::look::in_library(&c, &crate::convert::luts_dir(ctx), &sp, &monitor)?.map(|(file, name, _)| (crate::convert::luts_dir(ctx).join(file), format!("{name}.cube")));
                    looks.push((m.name.clone(), sp, monitor, lut));
                }
            }
            // each camera clip's grade, to go beside it for programs that cannot take one from the timeline
            let mut grades: Vec<(usize, crate::grade::Grade)> = Vec::new();
            for (k, m) in tl.media.iter().enumerate().filter(|(_, m)| m.folder == "2 CAMERA") {
                let Some(a) = db::one(&c, "SELECT * FROM assets WHERE id IS ?", &[json!(m.asset_id)])? else { continue };
                if let Some(g) = crate::grade::for_asset(&c, &crate::convert::luts_dir(ctx), &show, &a)? {
                    grades.push((k, g));
                }
            }
            (show.clone(), session, tl, dir, todo, made, built, space, s(&show, "name"), before, changed, sound_said, looks, grades)
        };
        set("running", None, None, None);
        if tl.tracks.iter().all(|t| t.clips.is_empty()) {
            bail!("there is no recording for this session");
        }
        // marked while it is made, so that a copy out passes it over until it is whole; and it is not
        // made again while a copy is inside it
        let _making = crate::push::making(&dir, &mut |m| {
            jobs::progress(ctx, job.id, 0.0, m);
            !ctx.cancelled(job.id)
        })?;
        let opt = finish::section(&show, "handoff");
        let mut extra: Vec<String> = Vec::new();
        let mut files: Vec<String> = Vec::new();
        if let Some(said) = &changed {
            extra.push(said.clone());
        }
        extra.extend(sound_said);
        // this folder is the session's own again (a change put back): word left in it that pointed elsewhere no
        // longer holds. It is set aside, not removed.
        let _ = crate::keep::aside(&dir.join(crate::changes::READ_ME));
        // made before under another name: that folder is left as it is, with word of what happened and where to look
        let old = PathBuf::from(&before);
        if !before.is_empty() && old != dir && old.is_dir() {
            match crate::changes::read_me(&old, &dir, changed.as_deref()) {
                Ok(()) => extra.push(format!("This session's folder was made before as \"{}\". That folder is still there, with a READ ME that points here; nothing in it was removed.", old.file_name().unwrap_or_default().to_string_lossy())),
                Err(e) => extra.push(format!("This session's folder was made before as \"{}\", and a READ ME could not be written there ({e}).", old.file_name().unwrap_or_default().to_string_lossy())),
            }
        }
        // artwork filed to this session before it changed on the day is the other speaker's
        extra.extend(crate::graphics::strays(&ctx.db(), job.show_id, &session)?.into_iter().map(|w| format!("Artwork: {w}.")));
        jobs::progress(ctx, job.id, 0.05, &format!("{}: patch clips", tl.name));
        extra.extend(left_words(&left, &s(&session, "slide_blacks"), &s(&session, "slide_blacks_why")));
        // patch clips, on a track of their own over the programme
        let mut patch_track = Track { name: "Slide patches".into(), video: true, sound: false, enabled: true, clips: Vec::new() };
        for (n, p) in todo.iter().enumerate() {
            if ctx.cancelled(job.id) {
                bail!("cancelled");
            }
            let out = dir.join("6 SLIDE PATCHES").join(&p.name);
            let when = talks::hms((tl.start + p.at).round() as i64);
            match make_patch(p, &out) {
                Ok(kept) => {
                    tl.media.push(Media { path: out, name: p.name.clone(), dur: p.frames as f64 / p.fps, fps: p.fps, w: tl.w, h: tl.h, channels: 0, video: true, still: false, tc: 0.0, folder: "6 SLIDE PATCHES", asset_id: None });
                    patch_track.clips.push(Clip { media: tl.media.len() - 1, offset: 0.0, len: p.len, at: p.at });
                    extra.extend(kept);
                    match p.kind {
                        Hold::Flash => {}
                        Hold::End => extra.push(format!(
                            "From {} the slide box is black to the end of the recording: the laptop was unplugged before the recorder stopped, or the talk ended on a black slide. \"{}\" holds the slide as it was one second before the black (the last frames before it are often torn), to the end. Switch that clip off if the black was meant.",
                            talks::hms((tl.start + p.at + 1.0).round() as i64), p.name)),
                        Hold::Gap => extra.push(format!(
                            "The recorder stopped at {when} and started again {:.1} s later. \"{}\" holds the last whole frame across the break (the clip is a second longer than the break, as a handle). {}",
                            p.len, p.name,
                            if tl.tracks.iter().find(|t| t.name == "Repaired sound").map(|t| t.clips.iter().any(|k| k.at < p.at + 0.05 && k.at + k.len > p.at + 0.05)).unwrap_or(false) { "The sound across it is the camera's, on the repaired sound track." } else { "There is no sound across it." })),
                    }
                }
                Err(e) => extra.push(match p.kind {
                    Hold::Flash => format!("A patch for the black flashes at {when} could not be made: {e}"),
                    Hold::End => format!("A clip to hold the slide from {when} to the end of the recording could not be made: {e}"),
                    Hold::Gap => format!("A clip to hold the picture across the break at {when} could not be made: {e}"),
                }),
            }
            jobs::progress(ctx, job.id, 0.05 + 0.6 * (n + 1) as f64 / todo.len() as f64, &format!("{}: patch clips", tl.name));
        }
        // patches from an earlier run that are no longer wanted would only mislead: set aside, not thrown away
        // (a project that used one can be pointed at it again)
        if let Ok(rd) = std::fs::read_dir(dir.join("6 SLIDE PATCHES")) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if e.path().is_file() && [" slidefix ", " slide hold ", " gap hold "].iter().any(|k| name.contains(k)) && !crate::keep::is_old(&name) && name.ends_with(".mp4") && !todo.iter().any(|p| p.name == name) {
                    let aside = dir.join("6 SLIDE PATCHES").join("no longer used");
                    if std::fs::create_dir_all(&aside).is_ok() && std::fs::rename(e.path(), aside.join(&name)).is_ok() {
                        extra.push(format!("The patch clip {name} is no longer wanted and is in \"6 SLIDE PATCHES/no longer used\"."));
                    }
                }
            }
        }
        let flashes = todo.iter().filter(|p| p.kind == Hold::Flash && patch_track.clips.iter().any(|k| tl.media[k.media].name == p.name)).count();
        if !patch_track.clips.is_empty() && flashes == 0 {
            let at = tl.tracks.iter().position(|t| t.name == "Programme").map(|k| k + 1).unwrap_or(0);
            tl.tracks.insert(at, std::mem::replace(&mut patch_track, Track { name: "Slide patches".into(), video: true, sound: false, enabled: true, clips: Vec::new() }));
        }
        if !patch_track.clips.is_empty() {
            extra.push(format!("{flashes} patch clip(s) hide the black flashes in the slide box: each is the programme's own frames with the box held on its last good frame. They are on their own track over the programme, at the same frames."));
            // black in the slides after the last word is the laptop being unplugged, not the feed losing lock
            let keep = f(&finish::settings(&show)["talks"], "handle").unwrap_or(5.0);
            let after = todo.iter().filter(|p| p.kind == Hold::Flash && talks::cut_of(&session).is_some() && p.at >= tl.seconds - keep).count();
            if after > 0 {
                extra.push(format!("{after} of them fall(s) after the talk's last words, in the {keep:.0} s kept after it: there the slides going black is most likely the laptop being unplugged, not a fault in the recording."));
            }
            // straight over the programme, under everything else
            let at = tl.tracks.iter().position(|t| t.name == "Programme").map(|k| k + 1).unwrap_or(0);
            tl.tracks.insert(at, patch_track);
        }
        // the session's files, in its folder
        if s(&opt, "media") != "none" {
            let n = tl.media.len();
            for k in 0..n {
                if ctx.cancelled(job.id) {
                    bail!("cancelled");
                }
                let m = &tl.media[k];
                if m.folder == "6 SLIDE PATCHES" {
                    continue;
                }
                let dst = dir.join(m.folder).join(&m.name);
                match place_new(&m.path, &dst) {
                    Ok((at, making)) => {
                        if making > 1 {
                            extra.push(format!("{} has been made again since this folder was first made. The one to use is \"{}\", and the timelines point at it. What was made before is still here under its own name: a project that has it open goes on reading it.",
                                               m.name, at.file_name().unwrap_or_default().to_string_lossy()));
                        }
                        tl.media[k].path = at;
                    }
                    Err(e) => extra.push(format!("{} could not be put in the folder ({e}): the timelines point at it where it is.", m.name)),
                }
                jobs::progress(ctx, job.id, 0.65 + 0.3 * (k + 1) as f64 / n as f64, &format!("{}: files", tl.name));
            }
            for b in &built {
                if let Some(name) = b.file_name() {
                    let _ = place(b, &dir.join("7 FINISHED").join(name));
                }
            }
            for (_, _, _, lut) in &looks {
                if let Some((file, name)) = lut {
                    let _ = place(file, &dir.join("2 CAMERA").join(safe(name)));
                }
            }
        } else {
            extra.push("The recordings are not in this folder: the timelines point at them where they are.".into());
        }
        if !tl.tracks.iter().any(|t| t.name == "Camera" || t.name.starts_with("Camera - ")) {
            extra.push("There is no camera recording for this session.".into());
        }
        // a clip with a grade of its own is told of by the grade, below
        let graded = |name: &str| grades.iter().any(|(k, g)| tl.media[*k].name == name && !g.is_nothing());
        for (clip, sp, monitor, lut) in looks.iter().filter(|l| !graded(&l.0)) {
            let beside = lut.as_ref().filter(|_| s(&opt, "media") != "none").map(|(_, name)| safe(name));
            extra.push(crate::look::words(clip, sp, monitor, beside.as_deref()));
        }
        // the camera grades: a .cdl and the LUT beside each graded clip, and the grade in words. Nothing is rendered.
        let sidecars = s(&opt, "media") != "none" && finish::section(&show, "grade")["sidecars"] != json!(false);
        for (k, g) in &grades {
            extra.extend(g.said.iter().cloned());
            if g.is_nothing() {
                continue;
            }
            let m = &tl.media[*k];
            let mut beside = false;
            if sidecars {
                let stem = m.path.file_stem().unwrap_or_default().to_string_lossy().to_string();
                let cdl = format!("2 CAMERA/{stem}.cdl");
                match crate::keep::write(&dir.join(&cdl), g.cdl(&stem).as_bytes()) {
                    Ok(_) => {
                        files.push(cdl);
                        beside = true;
                    }
                    Err(e) => extra.push(format!("The grade of {} could not be written beside it: {e}", m.name)),
                }
                if let Some((file, name)) = &g.lut {
                    if let Err(e) = place(file, &dir.join("2 CAMERA").join(safe(name))) {
                        extra.push(format!("The LUT {name} could not be put beside {}: {e}", m.name));
                    }
                }
            }
            let mut said = g.words(&m.name, beside);
            if looks.iter().any(|l| l.0 == m.name) {
                said.push_str(" The clip is log: read it at full (data) levels, as Resolve does by itself; read at video levels its blacks come out lower and its whites higher.");
            }
            extra.push(said);
        }
        // the timeline, in each form
        // a timeline or a note that comes out differently from the one already here does not write over it
        let mut superseded: Vec<String> = Vec::new();
        // true when the file is new or not the same as before
        let mut write = |name: String, text: String| -> Result<bool> {
            let put = crate::keep::write(&dir.join(&name), text.as_bytes())?;
            if let crate::keep::Put::Replaced(old) = &put {
                superseded.push(format!("{name} (the one before is “{}”)", old.file_name().unwrap_or_default().to_string_lossy()));
            }
            files.push(name);
            Ok(!matches!(put, crate::keep::Put::Same))
        };
        // and to Final Cut, where the show sends there: the session's timeline as a project
        // of its own, when it has changed (a version as Premiere's panel counts them) or
        // Final Cut has not had it yet
        let sid = i(&session, "id").unwrap_or(0);
        let changed = write(format!("{}.fcpxml", tl.name), tl.fcpxml(&event))?;
        if changed || !crate::finalcut::has_timeline(&ctx.db(), sid)? {
            if let Err(e) = crate::finalcut::queue_timeline(&ctx.db(), &ctx.data_dir, &show, sid, &tl) {
                extra.push(format!("The timeline could not be sent to Final Cut Pro: {e}"));
            }
        }
        write(format!("{} (Premiere).xml", tl.name), tl.xmeml())?;
        for t in &tl.tracks {
            write(format!("{} - {}.edl", tl.name, t.name.to_lowercase()), tl.edl(t))?;
        }
        write(format!("{}.timeline.json", tl.name), serde_json::to_string_pretty(&tl.to_json())?)?;
        let handle = f(&finish::settings(&show)["talks"], "handle").unwrap_or(5.0);
        // kinds of finding of which nobody has yet looked at one, on this job
        let seen = finish::section(&show, "handoff")["seen"].clone();
        let unseen: Vec<String> = crate::inspect::CHECKS.iter().filter(|k| !seen.as_array().into_iter().flatten().any(|v| v.as_str() == Some(k.id))).map(|k| k.name.to_string()).collect();
        write(format!("NOTES - {}.txt", tl.name), notes(&tl, &session, &space, talks::cut_of(&session), handle, &extra, &unseen))?;
        if !superseded.is_empty() {
            extra.push(format!("Made again, and not the same as before; the ones before are kept beside them: {}.", superseded.join("; ")));
        }
        // the whole timeline, kept by Wyvern: sent to Final Cut if that is turned on later
        if let Err(e) = crate::finalcut::keep_timeline(&ctx.data_dir, out_id, &tl) {
            eprintln!("handoff: the timeline for {} could not be kept for Final Cut: {e}", tl.name);
        }
        let detail = json!({"files": files, "notes": extra, "timeline": format!("{}.timeline.json", tl.name), "tracks": tl.tracks.iter().map(|t| json!({"name": t.name, "clips": t.clips.len()})).collect::<Vec<_>>(),
                            "patches": tl.tracks.iter().find(|t| t.name == "Slide patches").map(|t| t.clips.len()).unwrap_or(0), "markers": tl.markers.len(), "made_from": made});
        Ok((dir, detail))
    })();
    match res {
        Ok((dir, detail)) => {
            set("done", Some(&dir.to_string_lossy()), None, Some(detail));
            // a folder that is ready goes to the drives at once, if that is asked for
            let c = ctx.db();
            if let Ok(show) = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show") {
                let _ = crate::push::queue_ready(&c, &show, "handoff");
            }
            Ok(())
        }
        Err(e) => {
            set(if e.to_string() == "cancelled" { "cancelled" } else { "failed" }, None, Some(&e.to_string()), None);
            Err(e)
        }
    }
}

/// Queue a session's folder to be made.
pub fn queue(c: &Connection, show_id: i64, session: &Value) -> Result<i64> {
    if let Some(o) = db::one(c, "SELECT o.id FROM outputs o JOIN jobs j ON j.kind='handoff' AND j.ref_id=o.id AND j.status IN ('queued','running') WHERE o.kind='handoff' AND o.session_id IS ?", &[session["id"].clone()])? {
        return Ok(i(&o, "id").unwrap_or(0));
    }
    // where its folder was made before, if it was: the session may go by another name now
    let before = db::one(c, "SELECT path, detail FROM outputs WHERE kind='handoff' AND session_id IS ?", &[session["id"].clone()])?
        .map(|o| Some(s(&o, "path")).filter(|p| !p.is_empty()).unwrap_or_else(|| s(&o["detail"], "before")))
        .unwrap_or_default();
    let out = finish::put_output(c, show_id, None, i(session, "id"), "handoff", "", None, "queued", None, json!({"before": before}))?;
    jobs::enqueue(c, "handoff", show_id, None, None, Some(out), &format!("hand-off folder for {}", s(session, "title")))
}

// ---------------------------------------------------------------- the status sheet

fn col(n: usize) -> String {
    let mut n = n;
    let mut out = String::new();
    loop {
        out.insert(0, (b'A' + (n % 26) as u8) as char);
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    out
}

fn esc(v: &str) -> String {
    v.chars().filter(|ch| !ch.is_control() || *ch == '\n').collect::<String>().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// One page of the sheet: rows of (text, style).
fn sheet_xml(rows: &[Vec<(String, u32)>], widths: &[f64]) -> String {
    let cols: String = widths.iter().enumerate().map(|(k, w)| format!("<col min=\"{0}\" max=\"{0}\" width=\"{w}\" customWidth=\"1\"/>", k + 1)).collect();
    let mut body = String::new();
    for (r, row) in rows.iter().enumerate() {
        body.push_str(&format!("<row r=\"{}\">", r + 1));
        for (k, (text, style)) in row.iter().enumerate() {
            body.push_str(&format!("<c r=\"{}{}\" s=\"{style}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>", col(k), r + 1, esc(text)));
        }
        body.push_str("</row>");
    }
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetViews><sheetView workbookViewId=\"0\"><pane ySplit=\"1\" topLeftCell=\"A2\" activePane=\"bottomLeft\" state=\"frozen\"/></sheetView></sheetViews><cols>{cols}</cols><sheetData>{body}</sheetData></worksheet>")
}

/// The Deliverables table as a spreadsheet: an overview, and a page a space.
pub fn status_sheet(c: &Connection, show_id: i64) -> Result<Vec<u8>> {
    let table = board::build(c, show_id)?;
    let spaces = db::q(c, "SELECT id, name FROM spaces WHERE show_id=? ORDER BY sort_order, id", &[json!(show_id)]).or_else(|_| db::q(c, "SELECT id, name FROM spaces WHERE show_id=? ORDER BY id", &[json!(show_id)]))?;
    let cols: Vec<(String, String)> = table["columns"].as_array().into_iter().flatten().map(|x| (s(x, "key"), s(x, "label"))).collect();
    let rows: Vec<&Value> = table["sessions"].as_array().into_iter().flatten().collect();
    // styles: 0 plain, 1 heading, 2 green, 3 amber, 4 red, 5 grey
    let style = |state: &str| match state {
        "good" => 2,
        "warn" => 3,
        "bad" => 4,
        _ => 5,
    };
    let word = |state: &str| match state {
        "good" => "Green",
        "warn" => "Amber",
        "bad" => "Red",
        _ => "",
    };
    let space_name = |id: &Value| spaces.iter().find(|sp| &sp["id"] == id).map(|sp| s(sp, "name")).unwrap_or_default();
    let mut pages: Vec<(String, String)> = Vec::new();
    // the overview: a line a space and day
    let mut over = vec![vec![("Space".to_string(), 1), ("Day".to_string(), 1), ("Sessions".to_string(), 1), ("Green".to_string(), 1), ("Amber".to_string(), 1), ("Red".to_string(), 1), ("Nothing yet".to_string(), 1)]];
    let mut keys: Vec<(String, String)> = rows.iter().map(|r| (space_name(&r["space_id"]), s(r, "date"))).collect();
    keys.sort();
    keys.dedup();
    for (sp, day) in &keys {
        let of: Vec<&&Value> = rows.iter().filter(|r| &space_name(&r["space_id"]) == sp && &s(r, "date") == day).collect();
        let n = |st: &str| of.iter().filter(|r| s(r, "state") == st).count();
        over.push(vec![(sp.clone(), 0), (day.clone(), 0), (of.len().to_string(), 0), (n("good").to_string(), if n("good") > 0 { 2 } else { 0 }), (n("warn").to_string(), if n("warn") > 0 { 3 } else { 0 }), (n("bad").to_string(), if n("bad") > 0 { 4 } else { 0 }), (n("none").to_string(), 0)]);
    }
    pages.push(("Overview".into(), sheet_xml(&over, &[24.0, 14.0, 10.0, 10.0, 10.0, 10.0, 12.0])));
    let mut names: Vec<String> = keys.iter().map(|k| k.0.clone()).collect();
    names.dedup();
    for sp in names {
        let mut page = vec![{
            let mut head = vec![("".to_string(), 1), ("Date".to_string(), 1), ("Slot".to_string(), 1), ("Session".to_string(), 1), ("Speakers".to_string(), 1), ("Talk".to_string(), 1)];
            head.extend(cols.iter().map(|(_, label)| (label.clone(), 1)));
            head
        }];
        for r in rows.iter().filter(|r| space_name(&r["space_id"]) == sp) {
            let mut row = vec![(word(&s(r, "state")).to_string(), style(&s(r, "state"))), (s(r, "date"), 0), (format!("{}-{}", s(r, "start_time").chars().take(5).collect::<String>(), s(r, "end_time").chars().take(5).collect::<String>()), 0),
                               (s(r, "title"), 0), (s(r, "speakers"), 0), (if r["talk_found"] == json!(true) { format!("{}-{}", s(r, "from"), s(r, "to")) } else { "not found".into() }, 0)];
            for (key, _) in &cols {
                let cell = &r["cells"][key.as_str()];
                row.push((s(cell, "text"), style(&s(cell, "state"))));
            }
            page.push(row);
        }
        let mut widths = vec![8.0, 11.0, 12.0, 44.0, 26.0, 18.0];
        widths.extend(cols.iter().map(|_| 24.0));
        // a page's name: no more than 31 characters, and none of these
        let mut name: String = sp.chars().filter(|ch| !"[]:*?/\\".contains(*ch)).take(31).collect();
        if name.is_empty() || pages.iter().any(|p| p.0 == name) {
            name = format!("Space {}", pages.len());
        }
        pages.push((name, sheet_xml(&page, &widths)));
    }
    let fill = |rgb: &str| format!("<fill><patternFill patternType=\"solid\"><fgColor rgb=\"{rgb}\"/><bgColor indexed=\"64\"/></patternFill></fill>");
    let styles = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><fonts count=\"2\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font><font><b/><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts><fills count=\"6\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill>{}{}{}{}</fills><borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs><cellXfs count=\"6\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyAlignment=\"1\"><alignment vertical=\"top\" wrapText=\"1\"/></xf><xf numFmtId=\"0\" fontId=\"1\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyFont=\"1\"/>{}{}{}{}</cellXfs></styleSheet>",
        fill("FFC6EFCE"), fill("FFFFEB9C"), fill("FFFFC7CE"), fill("FFEDEDED"),
        "<xf numFmtId=\"0\" fontId=\"0\" fillId=\"2\" borderId=\"0\" xfId=\"0\" applyFill=\"1\" applyAlignment=\"1\"><alignment vertical=\"top\" wrapText=\"1\"/></xf>",
        "<xf numFmtId=\"0\" fontId=\"0\" fillId=\"3\" borderId=\"0\" xfId=\"0\" applyFill=\"1\" applyAlignment=\"1\"><alignment vertical=\"top\" wrapText=\"1\"/></xf>",
        "<xf numFmtId=\"0\" fontId=\"0\" fillId=\"4\" borderId=\"0\" xfId=\"0\" applyFill=\"1\" applyAlignment=\"1\"><alignment vertical=\"top\" wrapText=\"1\"/></xf>",
        "<xf numFmtId=\"0\" fontId=\"0\" fillId=\"5\" borderId=\"0\" xfId=\"0\" applyFill=\"1\" applyAlignment=\"1\"><alignment vertical=\"top\" wrapText=\"1\"/></xf>"
    );
    let sheets: String = pages.iter().enumerate().map(|(k, p)| format!("<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>", esc(&p.0).replace('"', "&quot;"), k + 1, k + 1)).collect();
    let rels: String = pages.iter().enumerate().map(|(k, _)| format!("<Relationship Id=\"rId{0}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{0}.xml\"/>", k + 1)).collect();
    let types: String = pages.iter().enumerate().map(|(k, _)| format!("<Override PartName=\"/xl/worksheets/sheet{}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>", k + 1)).collect();
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut put = |name: &str, text: String| -> Result<()> {
        z.start_file(name, o)?;
        z.write_all(text.as_bytes())?;
        Ok(())
    };
    put("[Content_Types].xml", format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>{types}</Types>"))?;
    put("_rels/.rels", "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>".into())?;
    put("xl/workbook.xml", format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>{sheets}</sheets></workbook>"))?;
    put("xl/_rels/workbook.xml.rels", format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{rels}<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/></Relationships>", pages.len() + 1))?;
    put("xl/styles.xml", styles)?;
    for (k, p) in pages.iter().enumerate() {
        put(&format!("xl/worksheets/sheet{}.xml", k + 1), p.1.clone())?;
    }
    Ok(z.finish()?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_made_again_gets_a_new_name() {
        let dir = std::env::temp_dir().join(format!("wyvern-placenew-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("made")).unwrap();
        let (src, dst) = (dir.join("made/RoomA voice.wav"), dir.join("folder/3 VOICE/RoomA voice.wav"));
        let old = filetime::FileTime::from_unix_time(1_700_000_000, 0);
        std::fs::write(&src, vec![1u8; 300_000]).unwrap();
        filetime::set_file_mtime(&src, old).unwrap();
        assert_eq!(place_new(&src, &dst).unwrap(), (dst.clone(), 1));
        // nothing changed: the same file, however often it is asked for
        assert_eq!(place_new(&src, &dst).unwrap(), (dst.clone(), 1));
        // made again, the same length: it goes in beside the first, which is not touched
        std::fs::write(&src, vec![2u8; 300_000]).unwrap();
        let r2 = dir.join("folder/3 VOICE/RoomA voice r2.wav");
        assert_eq!(place_new(&src, &dst).unwrap(), (r2.clone(), 2));
        assert_eq!((std::fs::read(&dst).unwrap()[0], std::fs::read(&r2).unwrap()[0]), (1, 2));
        assert_eq!(place_new(&src, &dst).unwrap(), (r2.clone(), 2));
        // the source is newer than the copy but holds the same thing (a disk copied without its times): no new making
        filetime::set_file_mtime(&r2, old).unwrap();
        assert_eq!(place_new(&src, &dst).unwrap(), (r2.clone(), 2));
        // and once more, a different length this time
        std::fs::write(&src, vec![3u8; 200_000]).unwrap();
        assert_eq!(place_new(&src, &dst).unwrap(), (dir.join("folder/3 VOICE/RoomA voice r3.wav"), 3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn columns_are_lettered() {
        assert_eq!((col(0), col(25), col(26), col(27), col(701), col(702)), ("A".into(), "Z".into(), "AA".into(), "AB".into(), "ZZ".into(), "AAA".into()));
        assert_eq!(safe("  10:20 What / is \"this\"?  "), "10-20 What - is -this--");
        // nothing at the end that Windows cannot open, however the name came to end there
        assert_eq!((safe("11.15 Gradle, slowly - Walter Pemberton Jr."), safe("Jr. ."), safe(&format!("{} Jr. and more", "x".repeat(86)))), ("11.15 Gradle, slowly - Walter Pemberton Jr".to_string(), "Jr".to_string(), format!("{} Jr", "x".repeat(86))));
    }

    #[test]
    fn a_black_flash_in_the_slide_box_is_patched() {
        if crate::tool("ffmpeg").is_none() {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("wyvern-patch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("pgm.mp4");
        // grey, a camera box that changes every frame, and a white slide box at 200,90
        // that is black for frames 50-52 and 56-57
        let made = crate::tool_cmd("ffmpeg").unwrap().args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=0x606060:s=640x360:r=25:d=6", "-f", "lavfi", "-i", "testsrc2=s=120x90:r=25:d=6", "-f", "lavfi", "-i", "color=c=white:s=300x160:r=25:d=6", "-f", "lavfi", "-i", "color=c=black:s=300x160:r=25:d=6",
            "-filter_complex", "[0:v][1:v]overlay=40:120[a];[a][3:v]overlay=200:90[b];[b][2:v]overlay=200:90:enable='not(between(n,50,52)+between(n,56,57))'", "-c:v", "libx264", "-crf", "12", "-g", "25", "-pix_fmt", "yuv420p"]).arg(&src).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        let p = Patch { kind: Hold::Flash, len: 1.28, src: src.clone(), fps: 25.0, win: (200, 90, 300, 160), first: 50 - PAD, frames: (58 + PAD) - (50 - PAD), black: vec![(PAD, PAD + 2), (PAD + 6, PAD + 7)], name: "pgm slidefix.mp4".into(), at: 0.0 };
        let out = dir.join("patch.mp4");
        make_patch(&p, &out).unwrap();
        let probe = crate::probe::ffprobe(&out).unwrap();
        let v = probe["streams"].as_array().unwrap().iter().find(|x| s(x, "codec_type") == "video").unwrap();
        assert_eq!((v["width"].as_i64(), v["height"].as_i64(), s(v, "nb_frames")), (Some(640), Some(360), "32".to_string()));
        // every frame of the patch: the slide box is white, and the camera box is the recording's own
        let px = |file: &Path, n: i64, x: i64, y: i64| -> Vec<u8> {
            crate::tool_cmd("ffmpeg").unwrap().args(["-v", "error", "-i"]).arg(file).args(["-vf", &format!("select='eq(n,{n})',crop=8:8:{x}:{y},scale=1:1:flags=area"), "-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]).output().unwrap().stdout
        };
        for n in 0..32 {
            let slide = px(&out, n, 340, 160);
            assert!(slide.iter().all(|v| *v > 225), "frame {n} of the patch: {slide:?}");
        }
        // the recording itself is black there, and the patch's camera box follows the recording
        assert!(px(&src, 51, 340, 160).iter().all(|v| *v < 30));
        for n in [0, 13, 20, 31] {
            let (a, b) = (px(&out, n, 90, 160), px(&src, n + 50 - PAD, 90, 160));
            assert!(a.iter().zip(&b).all(|(x, y)| (*x as i32 - *y as i32).abs() <= 14), "camera box at {n}: {a:?} against {b:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn which_black_is_held_and_which_break_is_bridged() {
        // a recording of 100 s at 25 a second, all of it on the timeline; the slide box goes black at frame 2000
        assert_eq!(end_hold(25.0, 100.0, 0.0, 100.0, 2000, 100.0, 120.0), Some((1975, 525)));
        // the timeline only uses the recording up to its 90th second: the hold stops there
        assert_eq!(end_hold(25.0, 100.0, 10.0, 80.0, 2000, 100.0, 120.0), Some((1975, 275)));
        // not to the end of the recording (a black slide, and then more slides); black for longer than is believed;
        // no second of picture before it; black from before the clip starts; black only after the clip ends
        assert_eq!(end_hold(25.0, 100.0, 0.0, 100.0, 2000, 95.0, 120.0), None);
        assert_eq!(end_hold(25.0, 100.0, 0.0, 100.0, 250, 100.0, 60.0), None);
        assert_eq!(end_hold(25.0, 100.0, 0.0, 100.0, 10, 100.0, 120.0), None);
        assert_eq!(end_hold(25.0, 100.0, 80.0, 20.0, 2000, 100.0, 120.0), None);
        assert_eq!(end_hold(25.0, 100.0, 0.0, 70.0, 2000, 100.0, 120.0), None);
        // three recordings in a row: an 8 s break after the first, which ran to its end; then a cut 30 s before
        // the end of the second (not a break in the recording); and a break too long to bridge
        let rows = [(0.0, 60.0, 40.0, 100.0), (68.0, 50.0, 0.0, 80.0), (120.0, 30.0, 0.0, 30.0), (200.0, 10.0, 0.0, 10.0)];
        assert_eq!(breaks(&rows, 40.0), vec![(0, 8.0)]);
        assert_eq!(breaks(&rows, 60.0), vec![(0, 8.0), (2, 50.0)]);
    }

    #[test]
    fn the_slide_is_held_to_the_end_and_a_frame_across_a_break() {
        if crate::tool("ffmpeg").is_none() {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("wyvern-hold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("pgm.mp4");
        // grey, a camera box that changes every frame, and a white slide box at 200,90 that tears (half of it
        // goes dark) from frame 96 and is black from frame 100 to the end, frame 149
        let made = crate::tool_cmd("ffmpeg").unwrap().args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=0x606060:s=640x360:r=25:d=6", "-f", "lavfi", "-i", "testsrc2=s=120x90:r=25:d=6", "-f", "lavfi", "-i", "color=c=white:s=300x160:r=25:d=6",
            "-f", "lavfi", "-i", "color=c=black:s=300x160:r=25:d=6", "-f", "lavfi", "-i", "color=c=0x303030:s=300x80:r=25:d=6",
            "-filter_complex", "[0:v][1:v]overlay=40:120[a];[a][3:v]overlay=200:90[b];[b][2:v]overlay=200:90:enable='lt(n,100)'[c];[c][4:v]overlay=200:170:enable='between(n,96,99)'", "-c:v", "libx264", "-crf", "12", "-g", "25", "-pix_fmt", "yuv420p"]).arg(&src).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        let px = |file: &Path, n: i64, x: i64, y: i64| -> Vec<u8> {
            crate::tool_cmd("ffmpeg").unwrap().args(["-v", "error", "-i"]).arg(file).args(["-vf", &format!("select='eq(n,{n})',crop=8:8:{x}:{y},scale=1:1:flags=area"), "-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]).output().unwrap().stdout
        };
        // black from frame 100: the patch starts a second before, on a clean slide, and runs to the end
        let (first, frames) = end_hold(25.0, 6.0, 0.0, 6.0, 100, 6.0, 120.0).unwrap();
        assert_eq!((first, frames), (75, 75));
        let p = Patch { kind: Hold::End, len: 3.0, src: src.clone(), fps: 25.0, win: (200, 90, 300, 160), first, frames, black: Vec::new(), name: "pgm slide hold.mp4".into(), at: 3.0 };
        let out = dir.join("hold.mp4");
        assert_eq!(make_patch(&p, &out).unwrap(), None);
        assert_eq!(frames_of(&out), Some(75));
        // every frame of it: the whole slide box is the clean slide (the torn frames and the black never show),
        // and the camera box is the recording's own, still moving
        for n in [0, 20, 22, 24, 25, 40, 74] {
            for (x, y) in [(340, 120), (340, 220)] {
                let slide = px(&out, n, x, y);
                assert!(slide.iter().all(|v| *v > 225), "frame {n} of the hold at {x},{y}: {slide:?}");
            }
            let (a, b) = (px(&out, n, 90, 160), px(&src, n + 75, 90, 160));
            assert!(a.iter().zip(&b).all(|(x, y)| (*x as i32 - *y as i32).abs() <= 14), "camera box at {n}: {a:?} against {b:?}");
        }
        assert!(px(&src, 98, 340, 220).iter().all(|v| *v < 80) && px(&src, 120, 340, 120).iter().all(|v| *v < 30));
        // made again, the one that is there is the one wanted: nothing is made, nothing set aside
        let before = std::fs::metadata(&out).unwrap().modified().unwrap();
        assert_eq!((make_patch(&p, &out).unwrap(), std::fs::metadata(&out).unwrap().modified().unwrap() == before), (None, true));

        // a break of two seconds after this recording: its next-to-last frame, held for three
        let g = Patch { kind: Hold::Gap, len: 2.0, src: src.clone(), fps: 25.0, win: (0, 0, 0, 0), first: 400, frames: 75, black: Vec::new(), name: "pgm gap hold.mp4".into(), at: 6.0 };
        let gap = dir.join("gap.mp4");
        assert_eq!(make_patch(&g, &gap).unwrap(), None);
        let probe = crate::probe::ffprobe(&gap).unwrap();
        let v = probe["streams"].as_array().unwrap().iter().find(|x| s(x, "codec_type") == "video").unwrap();
        assert_eq!((v["width"].as_i64(), v["height"].as_i64(), s(v, "nb_frames")), (Some(640), Some(360), "75".to_string()));
        let whole = |file: &Path, n: i64| -> Vec<u8> {
            crate::tool_cmd("ffmpeg").unwrap().args(["-v", "error", "-i"]).arg(file).args(["-vf", &format!("select='eq(n,{n})',scale=64:36:flags=area"), "-frames:v", "1", "-pix_fmt", "gray", "-f", "rawvideo", "-"]).output().unwrap().stdout
        };
        let held = whole(&gap, 0);
        assert_eq!(held.len(), 64 * 36);
        // of the recording's last frames it is the one before the last that it is most like
        let unlike = |n: i64| whole(&src, n).iter().zip(&held).map(|(x, y)| (*x as i64 - *y as i64).abs()).sum::<i64>();
        let scores: Vec<(i64, i64)> = (145..150).map(|n| (unlike(n), n)).collect();
        assert_eq!(scores.iter().min().unwrap().1, 148, "{scores:?}");
        for n in [1, 37, 74] {
            let now = whole(&gap, n);
            assert!(now.iter().zip(&held).all(|(x, y)| (*x as i32 - *y as i32).abs() <= 3), "frame {n} of the hold moved");
        }
        // the break turns out longer: the clip of that name is made again, and the one before is kept
        let longer = Patch { frames: 100, len: 3.0, ..g };
        assert_eq!(make_patch(&longer, &gap).unwrap().as_deref(), Some("pgm gap hold.mp4 was made again and is not the same as before: the one before is kept as “gap OLD.mp4”."));
        assert_eq!((frames_of(&gap), frames_of(&dir.join("gap OLD.mp4"))), (Some(100), Some(75)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// On real recordings, by hand: `WYVERN_HOLD_REAL=<file.json> cargo test -- --ignored real_holds --nocapture`.
    /// The file lists patches to make, each `{kind: "end" | "gap", src, fps, win: [x, y, w, h], first, frames, out}`.
    /// The recordings are only read.
    #[test]
    #[ignore]
    fn real_holds() {
        let Ok(spec) = std::env::var("WYVERN_HOLD_REAL") else { return };
        let spec: Value = serde_json::from_str(&std::fs::read_to_string(spec).unwrap()).unwrap();
        for v in spec.as_array().unwrap() {
            let win = (v["win"][0].as_i64().unwrap(), v["win"][1].as_i64().unwrap(), v["win"][2].as_i64().unwrap(), v["win"][3].as_i64().unwrap());
            let (fps, frames) = (f(v, "fps").unwrap(), i(v, "frames").unwrap());
            let p = Patch { kind: if s(v, "kind") == "gap" { Hold::Gap } else { Hold::End }, len: frames as f64 / fps, src: PathBuf::from(s(v, "src")), fps, win, first: i(v, "first").unwrap(), frames, black: Vec::new(),
                            name: Path::new(&s(v, "out")).file_name().unwrap().to_string_lossy().to_string(), at: 0.0 };
            let t = std::time::Instant::now();
            let said = make_patch(&p, Path::new(&s(v, "out"))).unwrap();
            println!("{} in {:.1} s: {:?} frames, {} bytes {said:?}", s(v, "out"), t.elapsed().as_secs_f64(), frames_of(Path::new(&s(v, "out"))), std::fs::metadata(s(v, "out")).unwrap().len());
            assert_eq!(frames_of(Path::new(&s(v, "out"))), Some(frames));
        }
    }

    /// Black in the slide box with another slide after it than before it is the deck's own page turn and is left;
    /// with the same slide either side it is a dropout and is patched. A session set by hand goes its own way.
    #[test]
    fn a_page_turn_is_left_and_a_dropout_patched() {
        let dir = std::env::temp_dir().join(format!("wyvern-turns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = db::open(&dir.join("t.db")).unwrap();
        c.execute("INSERT INTO shows (id, name, folder_name) VALUES (1, 'S', 's')", []).unwrap();
        c.execute("INSERT INTO assets (id, show_id, source_path, rel_path, file_name, size, mtime, created_at) VALUES (7, 1, '', '', 'RoomBC_.mp4', 1, 1, '')", []).unwrap();
        let show = json!({"id": 1, "finish": {"frame": [1920, 1080], "windows": [{"name": "slides", "content": "slides", "x": 480, "y": 370, "w": 1140, "h": 650}]}});
        let mut tl = crate::timeline::tests::sample();
        tl.media[0].asset_id = Some(7);
        // the first clip of the programme uses the recording from 3200 s to 3600 s: three bursts inside it
        let ev = |start: f64, d: Value| {
            c.execute("INSERT INTO events (asset_id, check_id, start, end, confidence, detail) VALUES (7, 'window_black', ?, ?, 'high', ?)", rusqlite::params![start, start + 0.2, d.to_string()]).unwrap();
        };
        ev(3300.0, json!({"window": "slides", "flashes": [[82500, 2], [82510, 1]], "across": [0.0, 0.1]}));
        ev(3400.0, json!({"window": "slides", "flashes": [[85000, 1]], "across": [7.2], "turn": true}));
        ev(3500.0, json!({"window": "slides", "flashes": [[87500, 2], [87530, 1]], "across": [11.0, 5.5], "turn": true}));
        // found before a flash was looked across: patched, as it always was
        ev(3550.0, json!({"window": "slides", "flashes": [[88750, 1]]}));
        let of = |mode: &str| {
            let (p, left) = patches(&c, &show, &tl, mode).unwrap();
            (p.iter().filter(|x| x.kind == Hold::Flash).map(|x| x.first + PAD).collect::<Vec<_>>(), left)
        };
        assert_eq!(of(""), (vec![82500, 88750], Left { flashes: 3, frames: 4, patched_turns: 0 }));
        assert_eq!(of("patch"), (vec![82500, 85000, 87500, 88750], Left { flashes: 0, frames: 0, patched_turns: 3 }));
        assert_eq!(of("leave"), (vec![], Left { flashes: 6, frames: 8, patched_turns: 0 }));
        let said = left_words(&of("").1, "", "").unwrap();
        assert!(said.starts_with("3 black flash(es) in the slide box (4 frame(s) in all) fall where the picture changes to another one") && said.contains("Nobody has looked at them"), "{said}");
        let said = left_words(&of("leave").1, "leave", "looked at on frames: a dark deck showing a black page as it turns.").unwrap();
        assert_eq!(said, "6 black flash(es) in the slide box (8 frame(s) in all) are left as they are: this session is set by hand to leave them, as the deck's own (looked at on frames: a dark deck showing a black page as it turns).");
        assert!(left_words(&of("patch").1, "patch", "").unwrap().starts_with("3 of the black flashes patched fall where the picture changes"));
        assert_eq!(left_words(&Left::default(), "", ""), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn notes_say_what_is_where() {
        let tl = crate::timeline::tests::sample();
        let se = json!({"title": "Protecting the Gateway", "speakers": "Gil Tarrant", "date": "2026-12-10", "start_time": "10:20", "end_time": "11:00", "cut_note": ""});
        let n = notes(&tl, &se, "Room BC", Some((37220, 37810, "clean".into(), "at recording edge".into())), 5.0, &["There is no slide recording for this session.".into()], &[]);
        assert!(n.contains("The talk runs from 10:20:20 (found in the sound) to 10:30:10 (at the very edge of a recording: check that nothing is missing)."), "{n}");
        assert!(n.contains("The timeline starts at 10:20:15:00"));
        assert!(n.contains("V1 + A1  Programme"));
        assert!(n.contains("RoomBC_.mp4  from 00:53:20 to 01:00:00 in the file  ->  10:20:15 to 10:26:55"));
        assert!(n.contains("NOTHING RECORDED from 10:26:55 to 10:26:57"));
        assert!(n.contains("V2       Camera  (in place, switched off"));
        assert!(n.contains("A2       Voice"));
        assert!(n.contains("10:22:15  A box of the programme drops to black: 0.12 s, in the slides box"));
        assert!(n.contains("There is no slide recording for this session."));
        // nothing falls outside the talk and every kind has been looked at: neither is spoken of
        assert!(!n.contains("[after the talk ends]") && !n.contains("Found by a detector"), "{n}");
        // the slides go black two seconds before the timeline ends, after the last word; and nobody has yet looked
        // at a box dropping to black on this job
        let mut tl = tl;
        tl.markers.push(timeline::Marker { at: tl.seconds - 2.0, len: 0.2, name: "A box of the programme drops to black".into(), note: "0.20 s, in the slides box".into(), colour: "Red" });
        let n = notes(&tl, &se, "Room BC", Some((37220, 37810, "clean".into(), "clean".into())), 5.0, &[], &["A box of the programme drops to black".to_string()]);
        assert!(n.contains("10:22:15  A box of the programme drops to black *: 0.12 s, in the slides box\r\n"), "{n}");
        assert!(n.contains("A box of the programme drops to black *: 0.20 s, in the slides box  [after the talk ends]"), "{n}");
        assert!(n.contains("is in the 5 s kept either side of it: the room being set or cleared, not the talk."), "{n}");
        assert!(n.contains("* Found by a detector. Nobody has yet looked at one of this kind on this job: a place to look, not a fault."), "{n}");
        // the talk was not found: there is no before or after to speak of
        let n = notes(&tl, &se, "Room BC", None, 5.0, &[], &[]);
        assert!(!n.contains("[after the talk ends]"), "{n}");
    }
}

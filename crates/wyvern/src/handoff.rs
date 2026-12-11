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
use std::process::Command;

/// Put a copy of `src` at `dst`: a clone where the disk can make one, else a copy.
/// A file of the same size already there is left.
pub fn place(src: &Path, dst: &Path) -> Result<&'static str> {
    let size = std::fs::metadata(src)?.len();
    if std::fs::metadata(dst).map(|m| m.is_file() && m.len() == size).unwrap_or(false) {
        return Ok("there already");
    }
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d)?;
    }
    let _ = std::fs::remove_file(dst);
    let flag = if cfg!(target_os = "macos") { "-c" } else { "--reflink=auto" };
    if Command::new("cp").arg(flag).arg(src).arg(dst).status().map(|st| st.success()).unwrap_or(false) && dst.is_file() {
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
fn safe(v: &str) -> String {
    let t: String = v.chars().map(|ch| if "/\\:*?\"<>|".contains(ch) || ch.is_control() { '-' } else { ch }).collect();
    let cut: String = t.split_whitespace().collect::<Vec<_>>().join(" ").trim_matches('.').trim().chars().take(90).collect();
    scheme::segment(&cut)
}

/// A burst of black flashes in a slide box, to be patched.
#[derive(Clone, Debug)]
pub struct Patch {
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

/// Frames kept either side of a burst, so that a patch starts and ends on good picture.
const PAD: i64 = 12;

/// The patches a session's programme needs: one for each burst of flashes that
/// inspection found in the slide box.
fn patches(c: &Connection, show: &Value, tl: &Timeline) -> Result<Vec<Patch>> {
    let mut out = Vec::new();
    let Some(track) = tl.tracks.iter().find(|t| t.name == "Programme") else { return Ok(out) };
    for clip in &track.clips {
        let m = &tl.media[clip.media];
        let Some(aid) = m.asset_id else { continue };
        let Some(win) = finish::windows_at(show, m.w, m.h, Some(0.0)).into_iter().find(|w| w.content == "slides") else { continue };
        let fps = if m.fps > 0.0 { m.fps } else { tl.fps };
        for e in db::q(c, "SELECT start, end, detail FROM events WHERE asset_id=? AND check_id='window_black' ORDER BY start", &[json!(aid)])? {
            let d = &e["detail"];
            if s(d, "window") != win.name || d["long"] == json!(true) {
                continue;
            }
            let flashes: Vec<(i64, i64)> = d["flashes"].as_array().into_iter().flatten().filter_map(|x| Some((x[0].as_i64()?, x[1].as_i64()?))).collect();
            let (Some(a), Some(b)) = (flashes.iter().map(|x| x.0).min(), flashes.iter().map(|x| x.0 + x.1).max()) else { continue };
            let (first, last) = ((a - PAD).max(0), b + PAD);
            let (ts, te) = (first as f64 / fps, last as f64 / fps);
            if ts < clip.offset || te > clip.offset + clip.len {
                continue;
            }
            // named for the second its first black frame falls in
            let day = tl.start + clip.at + a as f64 / fps - clip.offset;
            out.push(Patch {
                src: m.path.clone(),
                fps,
                win: (win.x, win.y, win.w, win.h),
                first,
                frames: last - first,
                black: flashes.iter().map(|x| (x.0 - first, x.0 + x.1 - 1 - first)).collect(),
                name: format!("{} slidefix {}.mp4", Path::new(&m.name).file_stem().unwrap_or_default().to_string_lossy(), talks::hms(day.floor() as i64).replace(':', "")),
                at: clip.at + ts - clip.offset,
            });
        }
    }
    Ok(out)
}

/// The ffmpeg arguments that make a patch: the recording's own frames, with the slide
/// box of each black one replaced by the last good frame before it.
pub fn patch_args(p: &Patch, out: &Path) -> Vec<String> {
    let (x, y, w, h) = p.win;
    let black = p.black.iter().map(|(a, b)| format!("between(n,{a},{b})")).collect::<Vec<_>>().join("+");
    let fps = format!("{:.3}", p.fps);
    let graph = format!("[0:v]split[whole][box];[box]crop={w}:{h}:{x}:{y},select='not({black})',fps={fps}:start_time=0[held];[whole][held]overlay={x}:{y}:eof_action=repeat[v]");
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

fn make_patch(p: &Patch, out: &Path) -> Result<()> {
    if out.is_file() {
        return Ok(());
    }
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = out.with_extension("part.mp4");
    let res = crate::tool_cmd("ffmpeg")?.args(patch_args(p, &tmp)).output()?;
    if !res.status.success() || !tmp.is_file() {
        let _ = std::fs::remove_file(&tmp);
        bail!("ffmpeg: {}", String::from_utf8_lossy(&res.stderr).lines().last().unwrap_or("no patch came out").trim());
    }
    std::fs::rename(&tmp, out)?;
    Ok(())
}

/// What the editor should know about a session, in words.
pub fn notes(tl: &Timeline, session: &Value, space: &str, cut: Option<(i64, i64, String, String)>, handle: f64, extra: &[String]) -> String {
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
                _ => "found in the sound".to_string(),
            };
            l.push(format!("The talk runs from {} ({}) to {} ({}).", talks::hms(*a), how(how_a), talks::hms(*b), how(how_b)));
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
    for k in kinds {
        let of: Vec<&&timeline::Marker> = found.iter().filter(|m| m.name == k).collect();
        if of.len() > 6 {
            l.push(format!("  {k}: {} times, first at {}", of.len(), of.iter().take(6).map(|m| talks::hms((tl.start + m.at).round() as i64)).collect::<Vec<_>>().join(", ")));
        } else {
            for m in of {
                l.push(format!("  {}  {k}: {}", talks::hms((tl.start + m.at).round() as i64), m.note));
            }
        }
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
        let (show, session, mut tl, dir, todo, built, space, event, before, changed) = {
            let c = ctx.db();
            let row = db::must(&c, "SELECT * FROM outputs WHERE id=?", &[json!(out_id)], "output")?;
            let session = db::must(&c, "SELECT * FROM sessions WHERE id=?", &[row["session_id"].clone()], "session")?;
            let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
            let tl = timeline::for_session(&c, &show, &session)?;
            let dir = folder_of(&c, &show, &session, &tl.name)?;
            let todo = if finish::section(&show, "handoff")["patches"] == json!(false) { Vec::new() } else { patches(&c, &show, &tl)? };
            let built: Vec<PathBuf> = db::q(&c, "SELECT path FROM outputs WHERE kind='render' AND session_id=? AND status='done'", &[session["id"].clone()])?.iter().map(|o| PathBuf::from(s(o, "path"))).filter(|p| p.is_file()).collect();
            let space = db::one(&c, "SELECT name FROM spaces WHERE id=?", &[session["space_id"].clone()])?.map(|sp| s(&sp, "name")).unwrap_or_default();
            let (before, changed) = (s(&row["detail"], "before"), crate::changes::words(&c, &session));
            (show.clone(), session, tl, dir, todo, built, space, s(&show, "name"), before, changed)
        };
        set("running", None, None, None);
        if tl.tracks.iter().all(|t| t.clips.is_empty()) {
            bail!("there is no recording for this session");
        }
        std::fs::create_dir_all(&dir)?;
        let opt = finish::section(&show, "handoff");
        let mut extra: Vec<String> = Vec::new();
        let mut files: Vec<String> = Vec::new();
        if let Some(said) = &changed {
            extra.push(said.clone());
        }
        // this folder is the session's own again (a change put back): word left in it that pointed elsewhere no longer holds
        let _ = std::fs::remove_file(dir.join(crate::changes::READ_ME));
        // made before under another name: that folder is left as it is, with word of what happened and where to look
        let old = PathBuf::from(&before);
        if !before.is_empty() && old != dir && old.is_dir() {
            match crate::changes::read_me(&old, &dir, changed.as_deref()) {
                Ok(()) => extra.push(format!("This session's folder was made before as \"{}\". That folder is still there, with a READ ME that points here; nothing in it was removed.", old.file_name().unwrap_or_default().to_string_lossy())),
                Err(e) => extra.push(format!("This session's folder was made before as \"{}\", and a READ ME could not be written there ({e}).", old.file_name().unwrap_or_default().to_string_lossy())),
            }
        }
        jobs::progress(ctx, job.id, 0.05, &format!("{}: patch clips", tl.name));
        // patch clips, on a track of their own over the programme
        let mut patch_track = Track { name: "Slide patches".into(), video: true, sound: false, enabled: true, clips: Vec::new() };
        for (n, p) in todo.iter().enumerate() {
            if ctx.cancelled(job.id) {
                bail!("cancelled");
            }
            let out = dir.join("6 SLIDE PATCHES").join(&p.name);
            match make_patch(p, &out) {
                Ok(()) => {
                    tl.media.push(Media { path: out, name: p.name.clone(), dur: p.frames as f64 / p.fps, fps: p.fps, w: tl.w, h: tl.h, channels: 0, video: true, still: false, tc: 0.0, folder: "6 SLIDE PATCHES", asset_id: None });
                    patch_track.clips.push(Clip { media: tl.media.len() - 1, offset: 0.0, len: p.frames as f64 / p.fps, at: p.at });
                }
                Err(e) => extra.push(format!("A patch for the black flashes at {} could not be made: {e}", talks::hms((tl.start + p.at).round() as i64))),
            }
            jobs::progress(ctx, job.id, 0.05 + 0.6 * (n + 1) as f64 / todo.len() as f64, &format!("{}: patch clips", tl.name));
        }
        // patches from an earlier run that are no longer wanted would only mislead: set aside, not thrown away
        // (a project that used one can be pointed at it again)
        if let Ok(rd) = std::fs::read_dir(dir.join("6 SLIDE PATCHES")) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if e.path().is_file() && name.contains(" slidefix ") && name.ends_with(".mp4") && !todo.iter().any(|p| p.name == name) {
                    let aside = dir.join("6 SLIDE PATCHES").join("no longer used");
                    if std::fs::create_dir_all(&aside).is_ok() && std::fs::rename(e.path(), aside.join(&name)).is_ok() {
                        extra.push(format!("The patch clip {name} is no longer wanted and is in \"6 SLIDE PATCHES/no longer used\"."));
                    }
                }
            }
        }
        if !patch_track.clips.is_empty() {
            extra.push(format!("{} patch clip(s) hide the black flashes in the slide box: each is the programme's own frames with the box held on its last good frame. They are on their own track over the programme, at the same frames.", patch_track.clips.len()));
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
        } else {
            extra.push("The recordings are not in this folder: the timelines point at them where they are.".into());
        }
        if !tl.tracks.iter().any(|t| t.name == "Camera") {
            extra.push("There is no camera recording for this session.".into());
        }
        // the timeline, in each form
        let mut write = |name: String, text: String| -> Result<()> {
            std::fs::write(dir.join(&name), text)?;
            files.push(name);
            Ok(())
        };
        write(format!("{}.fcpxml", tl.name), tl.fcpxml(&event))?;
        write(format!("{} (Premiere).xml", tl.name), tl.xmeml())?;
        for t in &tl.tracks {
            write(format!("{} - {}.edl", tl.name, t.name.to_lowercase()), tl.edl(t))?;
        }
        write(format!("{}.timeline.json", tl.name), serde_json::to_string_pretty(&tl.to_json())?)?;
        let handle = f(&finish::settings(&show)["talks"], "handle").unwrap_or(5.0);
        write(format!("NOTES - {}.txt", tl.name), notes(&tl, &session, &space, talks::cut_of(&session), handle, &extra))?;
        let detail = json!({"files": files, "notes": extra, "timeline": format!("{}.timeline.json", tl.name), "tracks": tl.tracks.iter().map(|t| json!({"name": t.name, "clips": t.clips.len()})).collect::<Vec<_>>(),
                            "patches": tl.tracks.iter().find(|t| t.name == "Slide patches").map(|t| t.clips.len()).unwrap_or(0), "markers": tl.markers.len()});
        Ok((dir, detail))
    })();
    match res {
        Ok((dir, detail)) => {
            set("done", Some(&dir.to_string_lossy()), None, Some(detail));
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

// ---------------------------------------------------------------- one copy of everything

/// Build, or bring up to date, one copy of every recording filed by the session it
/// mostly covers: `<Day n>/<space>/<HH.MM session - speakers>/<programme|camera|...>/`.
/// A recording outside every session goes to "not in a session". Days marked final are
/// left exactly as they are.
pub fn backup(ctx: &Ctx, job: &Job) -> Result<()> {
    let (show, root, wanted) = {
        let c = ctx.db();
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
        let opt = finish::section(&show, "backup");
        let root = storage::work_root(&c, &show)?.ok_or_else(|| anyhow!("no storage location of this show is mounted on this machine to write to"))?.join(s(&opt, "folder"));
        let dates = db::show_dates(&show);
        let recs = board::recordings(&c, job.show_id)?;
        let sessions = db::q(&c, "SELECT * FROM sessions WHERE show_id=? AND space_id IS NOT NULL AND cancelled=0 ORDER BY date, start_time, id", &[json!(job.show_id)])?;
        let spaces = db::q(&c, "SELECT id, name FROM spaces WHERE show_id=?", &[json!(job.show_id)])?;
        let mut wanted: Vec<(i64, PathBuf, String, String, Option<String>)> = Vec::new(); // recording, where it is, the day, where it goes under the day, what changed about its session
        for r in &recs {
            let Some(src) = storage::readable(&c, &r.asset)? else { continue };
            let day = dates.iter().position(|d| *d == r.date).map(|k| format!("Day {}", k + 1)).unwrap_or_else(|| r.date.clone());
            let space = spaces.iter().find(|sp| sp["id"] == r.asset["space_id"]).map(|sp| s(sp, "name")).unwrap_or_default();
            // the session it shares most time with
            let mut best: Option<(f64, &Value)> = None;
            for se in sessions.iter().filter(|se| se["space_id"] == r.asset["space_id"] && s(se, "date") == r.date) {
                if let Some((a, b, _)) = board::window(se) {
                    let shared = (r.start + r.dur).min(b) - r.start.max(a);
                    if shared > 0.0 && best.map(|x| shared > x.0).unwrap_or(true) {
                        best = Some((shared, se));
                    }
                }
            }
            let folder = match best {
                Some((_, se)) => safe(&format!("{} {} - {}", s(se, "start_time").chars().take(5).collect::<String>().replace(':', "."), s(se, "title"), s(se, "speakers"))),
                None => "not in a session".to_string(),
            };
            let said = best.and_then(|(_, se)| crate::changes::words(&c, se));
            wanted.push((i(&r.asset, "id").unwrap_or(0), src, day, format!("{}/{}/{}/{}", safe(&space), scheme::segment(folder.trim_end_matches(" -")), r.content, s(&r.asset, "file_name")), said));
        }
        (show, root, wanted)
    };
    let finals: Vec<String> = finish::section(&show, "backup")["final_days"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(String::from)).collect();
    std::fs::create_dir_all(&root)?;
    let book = root.join("backup.json");
    let mut held: serde_json::Map<String, Value> = std::fs::read(&book).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let (mut added, mut moved, mut kept, mut left) = (0, 0, 0, 0);
    let total = wanted.len().max(1);
    // the session folders recordings were moved out of: what went, where to, and why
    let mut went: std::collections::BTreeMap<String, (Vec<String>, Option<String>)> = Default::default();
    for (n, (id, src, day, rel, said)) in wanted.iter().enumerate() {
        if ctx.cancelled(job.id) {
            bail!("cancelled");
        }
        jobs::progress(ctx, job.id, n as f64 / total as f64, &format!("{day}: {}", rel.rsplit('/').next().unwrap_or("")));
        if finals.contains(day) {
            left += 1;
            continue;
        }
        let want = format!("{day}/{rel}");
        let dst = root.join(&want);
        let was = held.get(&id.to_string()).and_then(|v| v.as_str()).map(String::from);
        match was {
            Some(w) if w == want && dst.is_file() => kept += 1,
            // its session changed: it moves inside the backup, and is not copied twice
            Some(w) if root.join(&w).is_file() && !finals.iter().any(|d| w.starts_with(&format!("{d}/"))) => {
                if let Some(d) = dst.parent() {
                    std::fs::create_dir_all(d)?;
                }
                std::fs::rename(root.join(&w), &dst)?;
                moved += 1;
                let folder = |p: &str| p.split('/').take(3).collect::<Vec<_>>().join("/");
                if folder(&w) != folder(&want) {
                    let e = went.entry(folder(&w)).or_insert_with(|| (Vec::new(), said.clone()));
                    e.0.push(format!("{}  ->  {want}", w.split('/').skip(3).collect::<Vec<_>>().join("/")));
                }
            }
            _ => {
                place(src, &dst)?;
                added += 1;
            }
        }
        held.insert(id.to_string(), json!(want));
    }
    std::fs::write(&book, serde_json::to_vec_pretty(&Value::Object(held.clone()))?)?;
    // a folder made under a session's old name is left where it is, with word of where its recordings went
    for (folder, (lines, said)) in &went {
        if root.join(folder).is_dir() {
            let _ = crate::changes::moved_out(&root.join(folder), lines, said.as_deref());
        }
    }
    // what each day holds, written beside it
    let mut days: Vec<String> = held.values().filter_map(|v| v.as_str()).filter_map(|v| v.split('/').next().map(String::from)).collect();
    days.sort();
    days.dedup();
    for day in &days {
        if finals.contains(day) && root.join(day).join("CONTENTS.txt").is_file() {
            continue;
        }
        let mut lines: Vec<String> = held.values().filter_map(|v| v.as_str()).filter(|v| v.starts_with(&format!("{day}/"))).map(|v| {
            let size = std::fs::metadata(root.join(v)).map(|m| m.len()).unwrap_or(0);
            format!("{:>10.1} MB  {}", size as f64 / 1e6, &v[day.len() + 1..])
        }).collect();
        lines.sort_by(|a, b| a[15..].cmp(&b[15..]));
        let mut fh = std::fs::File::create(root.join(day).join("CONTENTS.txt"))?;
        write!(fh, "{} - {day}\r\nOne copy of every recording, under the session it mostly covers.\r\n{} files, written {}\r\n\r\n{}\r\n", s(&show, "name"), lines.len(), db::now(), lines.join("\r\n"))?;
    }
    let c = ctx.db();
    finish::put_output(&c, job.show_id, None, None, "backup", "", Some(root.to_string_lossy().to_string()), "done", None, json!({"files": held.len(), "added": added, "moved": moved, "unchanged": kept, "left_in_final_days": left, "days": days, "final_days": finals}))?;
    drop(c);
    jobs::progress(ctx, job.id, 1.0, &format!("{added} added, {moved} moved, {kept} as they were"));
    Ok(())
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
        let p = Patch { src: src.clone(), fps: 25.0, win: (200, 90, 300, 160), first: 50 - PAD, frames: (58 + PAD) - (50 - PAD), black: vec![(PAD, PAD + 2), (PAD + 6, PAD + 7)], name: "pgm slidefix.mp4".into(), at: 0.0 };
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
    fn notes_say_what_is_where() {
        let tl = crate::timeline::tests::sample();
        let se = json!({"title": "Protecting the Gateway", "speakers": "Gil Tarrant", "date": "2026-12-10", "start_time": "10:20", "end_time": "11:00", "cut_note": ""});
        let n = notes(&tl, &se, "Room BC", Some((37220, 37810, "clean".into(), "at recording edge".into())), 5.0, &["There is no slide recording for this session.".into()]);
        assert!(n.contains("The talk runs from 10:20:20 (found in the sound) to 10:30:10 (at the very edge of a recording: check that nothing is missing)."), "{n}");
        assert!(n.contains("The timeline starts at 10:20:15:00"));
        assert!(n.contains("V1 + A1  Programme"));
        assert!(n.contains("RoomBC_.mp4  from 00:53:20 to 01:00:00 in the file  ->  10:20:15 to 10:26:55"));
        assert!(n.contains("NOTHING RECORDED from 10:26:55 to 10:26:57"));
        assert!(n.contains("V2       Camera  (in place, switched off"));
        assert!(n.contains("A2       Voice"));
        assert!(n.contains("10:22:15  A box of the programme drops to black: 0.12 s, in the slides box"));
        assert!(n.contains("There is no slide recording for this session."));
    }
}

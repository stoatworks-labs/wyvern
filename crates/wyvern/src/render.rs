//! Finished sessions built from their parts.
//!
//! A layout says what a finished picture is made of, bottom to top: a colour, a
//! background, the camera in one box and the slides in another, artwork over them, a
//! header, a footer. For one session the builder finds each part on the day's clock (the
//! camera and slide recordings where their sound placed them, the programme, the
//! session's own artwork), cuts them to the talk, and has ffmpeg put them together, with
//! a title card ahead and the session's sound under it. One command, written out in
//! full: the same parts give the same file.

use crate::db::{self, f, i, s};
use crate::jobs::{self, Job};
use crate::{convert, finish, graphics, scheme, storage, talks, transcode, Ctx};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;

pub fn default_options() -> Value {
    json!({
        // the sound: voice (the voice track where there is one, else the repaired
        // sound, else the recording's own), repaired, or programme
        "audio": "voice",
        // seconds of title card ahead of the session (0: none), and of fade at each end
        "card_seconds": 5,
        "fade": 0.5,
        // seconds kept either side of the talk; empty: the show's own setting
        "handle": null,
        "args": "-c:v libx264 -preset medium -crf 18 -pix_fmt yuv420p -c:a aac -b:a 192k -movflags +faststart",
        "ext": "mp4",
        "folder": "06_EXPORTS/{layout}/Day{daynum}_{date}/{space}",
        "name": "{start}_{space_code}_{speakers}_{title}",
    })
}

pub fn options(layout: &Value) -> Value {
    let mut o = default_options();
    if let (Some(o), Some(own)) = (o.as_object_mut(), layout["options"].as_object()) {
        for (k, v) in own {
            if !v.is_null() && v != &json!("") {
                o.insert(k.clone(), v.clone());
            }
        }
    }
    o
}

/// The layers a new layout starts with: the show's boxes filled from its recordings,
/// under its artwork.
pub fn starting_layers(show: &Value) -> Value {
    let st = finish::settings(show);
    let mut layers = vec![json!({"kind": "colour", "colour": "#000000"}), json!({"kind": "art", "role": "background"})];
    for w in st["windows"].as_array().into_iter().flatten() {
        let slides = s(w, "content") == "slides";
        layers.push(json!({"kind": s(w, "content"), "from": "auto", "box": [w["x"], w["y"], w["w"], w["h"]], "fit": if slides { "contain" } else { "cover" }, "mend": slides}));
    }
    for role in ["overlay", "header", "footer"] {
        layers.push(json!({"kind": "art", "role": role}));
    }
    json!(layers)
}

/// A recording on the day's clock: when it starts (seconds of the day) and how long it is.
#[derive(Clone)]
pub struct Source {
    pub asset: Value,
    pub path: PathBuf,
    pub start: f64,
    pub dur: f64,
}

/// A stretch of a strip of time: part of a recording, or nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Clip { src: usize, offset: f64, len: f64 },
    Gap(f64),
}

/// Lay recordings (start, length) over the time from `t0` to `t1`: which part of which
/// covers what, with the gaps between them. A later recording takes over from an
/// earlier one that is still running.
pub fn cover(srcs: &[(f64, f64)], t0: f64, t1: f64) -> Vec<Piece> {
    let mut order: Vec<usize> = (0..srcs.len()).collect();
    order.sort_by(|a, b| srcs[*a].0.partial_cmp(&srcs[*b].0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = Vec::new();
    let mut at = t0;
    // less than a frame of nothing is not worth a cut
    const SLIVER: f64 = 0.02;
    for (n, k) in order.iter().enumerate() {
        let (start, dur) = srcs[*k];
        let next = order.get(n + 1).map(|j| srcs[*j].0).unwrap_or(f64::MAX);
        let end = (start + dur).min(t1).min(next.max(start));
        let from = start.max(at);
        if end - from <= SLIVER {
            continue;
        }
        if from - at > SLIVER {
            out.push(Piece::Gap(from - at));
        }
        let from = if from - at > SLIVER { from } else { at.max(start) };
        out.push(Piece::Clip { src: *k, offset: from - start, len: end - from });
        at = end;
    }
    if t1 - at > SLIVER {
        out.push(Piece::Gap(t1 - at));
    }
    out
}

/// One part of a layer's strip, ready for ffmpeg.
#[derive(Clone, Debug)]
pub enum Part {
    Clip {
        path: PathBuf,
        offset: f64,
        len: f64,
        /// filters between the decoder and the fitting to the box, each ending in a comma
        pre: String,
        /// frames to leave out (seconds from the start of this part), held over by the
        /// frame before
        skip: Vec<(f64, f64)>,
    },
    Gap(f64),
}

#[derive(Clone, Debug)]
pub enum Visual {
    Colour(String),
    Art { path: PathBuf, moving: bool, x: i64, y: i64, w: i64, h: i64, fit: String },
    Strip { parts: Vec<Part>, x: i64, y: i64, w: i64, h: i64, fit: String, place: Option<(f64, f64, f64)> },
}

/// A strip of sound: (file, channels) and where in it.
#[derive(Clone, Debug)]
pub enum Sound {
    Clip { path: PathBuf, channels: i64, offset: f64, len: f64 },
    Gap(f64),
}

/// A finished picture, with everything found.
#[derive(Clone, Debug)]
pub struct Spec {
    pub w: i64,
    pub h: i64,
    pub fps: f64,
    pub seconds: f64,
    pub layers: Vec<Visual>,
    pub card: Option<(PathBuf, f64)>,
    pub fade: f64,
    pub sound: Vec<Sound>,
    /// one frame and no sound: a look at the layout
    pub still: bool,
}

fn fit_filters(fit: &str, w: i64, h: i64, alpha: bool) -> String {
    match fit {
        "stretch" => format!("scale={w}:{h}:flags=lanczos"),
        "contain" => format!("scale={w}:{h}:force_original_aspect_ratio=decrease:flags=lanczos,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color={}", if alpha { "black@0" } else { "black" }),
        _ => format!("scale={w}:{h}:force_original_aspect_ratio=increase:flags=lanczos,crop={w}:{h}"),
    }
}

fn num(v: f64) -> String {
    let t = format!("{v:.3}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The ffmpeg arguments that make `spec`, up to the output's own (codec, file): inputs,
/// the filter graph, and what to map.
pub fn compose(spec: &Spec) -> Vec<String> {
    let (w, h, fps, total) = (spec.w, spec.h, num(spec.fps), spec.seconds);
    let mut args: Vec<String> = Vec::new();
    let mut chains: Vec<String> = Vec::new();
    let mut inputs = 0usize;
    let mut labels = 0usize;
    let mut label = |p: &str| {
        labels += 1;
        format!("{p}{labels}")
    };
    let mut input = |args: &mut Vec<String>, pre: &[String], path: &Path| -> usize {
        args.extend(pre.iter().cloned());
        args.push("-i".into());
        args.push(path.to_string_lossy().to_string());
        inputs += 1;
        inputs - 1
    };
    // art is drawn for a screen: say which matrix it goes to, or ffmpeg picks the old one
    const TO_709: &str = "out_color_matrix=bt709:out_range=tv";
    let mut base = label("b");
    chains.push(format!("color=c=black:s={w}x{h}:r={fps}:d={},format=yuv444p[{base}]", num(total)));
    for layer in &spec.layers {
        let (over, x, y) = match layer {
            Visual::Colour(c) => {
                let o = label("c");
                chains.push(format!("color=c={}:s={w}x{h}:r={fps}:d={},format=gbrp,scale={TO_709},format=yuv444p[{o}]", c.replace('#', "0x"), num(total)));
                (o, 0, 0)
            }
            Visual::Art { path, moving, x, y, w: bw, h: bh, fit } => {
                let pre: Vec<String> = if *moving { vec!["-stream_loop".into(), "-1".into(), "-t".into(), num(total)] } else { vec!["-loop".into(), "1".into(), "-framerate".into(), fps.clone(), "-t".into(), num(total)] };
                let k = input(&mut args, &pre, path);
                let o = label("a");
                chains.push(format!("[{k}:v:0]fps={fps},format=rgba,{},scale={TO_709},format=yuva444p,setsar=1[{o}]", fit_filters(fit, *bw, *bh, true)));
                (o, *x, *y)
            }
            Visual::Strip { parts, x, y, w: bw, h: bh, fit, place } => {
                let mut segs = Vec::new();
                for p in parts {
                    let o = label("s");
                    match p {
                        Part::Gap(len) => chains.push(format!("color=c=black:s={bw}x{bh}:r={fps}:d={},format=yuv444p,setsar=1[{o}]", num(*len))),
                        Part::Clip { path, offset, len, pre, skip } => {
                            let k = input(&mut args, &["-ss".into(), num(*offset), "-t".into(), num(*len + 0.5)], path);
                            let hold = if skip.is_empty() {
                                String::new()
                            } else {
                                format!("select='not({})',", skip.iter().map(|(a, b)| format!("between(t,{},{})", num(*a), num(*b))).collect::<Vec<_>>().join("+"))
                            };
                            let fitted = match place {
                                // the picture scaled by a set amount with its corner at a set place: what of it falls in the box
                                Some((sc, px, py)) => format!("scale=w=trunc(iw*{sc}/2)*2:h=trunc(ih*{sc}/2)*2:flags=lanczos,pad=iw+{bw}*2:ih+{bh}*2:{bw}:{bh}:color=black,crop={bw}:{bh}:{}:{}", (*x as f64 - px).round() as i64 + bw, (*y as f64 - py).round() as i64 + bh),
                                None => fit_filters(fit, *bw, *bh, false),
                            };
                            // from its first instant, so that a frame left out at the very start is held over too
                            chains.push(format!("[{k}:v:0]{hold}fps={fps}:start_time=0,{pre}{fitted},format=yuv444p,setsar=1,trim=duration={},setpts=PTS-STARTPTS[{o}]", num(*len)));
                        }
                    }
                    segs.push(o);
                }
                let o = if segs.len() == 1 {
                    segs.remove(0)
                } else {
                    let o = label("l");
                    chains.push(format!("{}concat=n={}:v=1:a=0[{o}]", segs.iter().map(|x| format!("[{x}]")).collect::<String>(), segs.len()));
                    o
                };
                (o, *x, *y)
            }
        };
        let next = label("b");
        chains.push(format!("[{base}][{over}]overlay=x={x}:y={y}:format=yuv444:eof_action=pass[{next}]"));
        base = next;
    }
    let fade = spec.fade.min(total / 4.0).max(0.0);
    let ends = |len: f64| if fade > 0.0 && !spec.still { format!(",fade=t=in:st=0:d={}:color=black,fade=t=out:st={}:d={}:color=black", num(fade), num((len - fade).max(0.0)), num(fade)) } else { String::new() };
    let card = spec.card.as_ref().filter(|c| c.1 > 0.0 && !spec.still);
    let picture = label("v");
    match card {
        Some((path, secs)) => {
            let k = input(&mut args, &["-loop".into(), "1".into(), "-framerate".into(), fps.clone(), "-t".into(), num(*secs)], path);
            let (c, m) = (label("k"), label("m"));
            chains.push(format!("[{k}:v:0]fps={fps},format=rgba,{},scale={TO_709},format=yuv444p,setsar=1,trim=duration={}{}[{c}]", fit_filters("contain", w, h, false), num(*secs), ends(*secs)));
            chains.push(format!("[{base}]trim=duration={},setpts=PTS-STARTPTS{}[{m}]", num(total), ends(total)));
            chains.push(format!("[{c}][{m}]concat=n=2:v=1:a=0[{picture}]"));
        }
        None => chains.push(format!("[{base}]trim=duration={},setpts=PTS-STARTPTS{}[{picture}]", num(total), ends(total))),
    }
    let mut maps = vec!["-map".to_string(), format!("[{picture}]")];
    if !spec.still {
        let mut segs = Vec::new();
        if let Some((_, secs)) = card {
            let o = label("q");
            chains.push(format!("anullsrc=r=48000:cl=stereo:d={}[{o}]", num(*secs)));
            segs.push(o);
        }
        let mut talk = Vec::new();
        for p in &spec.sound {
            let o = label("n");
            match p {
                Sound::Gap(len) => chains.push(format!("anullsrc=r=48000:cl=stereo:d={}[{o}]", num(*len))),
                Sound::Clip { path, channels, offset, len } => {
                    let k = input(&mut args, &["-ss".into(), num(*offset), "-t".into(), num(*len + 0.5)], path);
                    // one channel goes to both sides 3 dB down, so that it is as loud as it was
                    let pan = if *channels >= 2 { "pan=stereo|c0=c0|c1=c1" } else { "pan=stereo|c0=0.7071*c0|c1=0.7071*c0" };
                    chains.push(format!("[{k}:a:0]aresample=48000,{pan},atrim=duration={},asetpts=PTS-STARTPTS[{o}]", num(*len)));
                }
            }
            talk.push(o);
        }
        if talk.is_empty() {
            let o = label("n");
            chains.push(format!("anullsrc=r=48000:cl=stereo:d={}[{o}]", num(total)));
            talk.push(o);
        }
        let joined = label("t");
        chains.push(format!("{}concat=n={}:v=0:a=1,atrim=duration={}{}[{joined}]", talk.iter().map(|x| format!("[{x}]")).collect::<String>(), talk.len(), num(total),
                            if fade > 0.0 { format!(",afade=t=in:st=0:d={},afade=t=out:st={}:d={}", num(fade), num((total - fade).max(0.0)), num(fade)) } else { String::new() }));
        segs.push(joined);
        let sound = if segs.len() == 1 {
            segs.remove(0)
        } else {
            let o = label("o");
            chains.push(format!("{}concat=n={}:v=0:a=1[{o}]", segs.iter().map(|x| format!("[{x}]")).collect::<String>(), segs.len()));
            o
        };
        maps.extend(["-map".to_string(), format!("[{sound}]")]);
    }
    args.push("-filter_complex".into());
    args.push(chains.join(";"));
    args.extend(maps);
    args
}

/// Recordings of one kind of content in a space on a day, on that day's clock.
fn sources(c: &rusqlite::Connection, show_id: i64, space_id: i64, date: &str, content: &str) -> Result<Vec<Source>> {
    let Ok(day) = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d") else { return Ok(Vec::new()) };
    let midnight = day.and_hms_opt(0, 0, 0).unwrap();
    let mut out = Vec::new();
    for a in db::q(
        c,
        "SELECT a.* FROM assets a JOIN recording_types t ON t.id=a.type_id
         WHERE a.show_id=? AND a.space_id=? AND t.content=? AND a.kind IN ('video','audio') AND a.status NOT IN ('duplicate','excluded','replaced') ORDER BY a.rec_start, a.id",
        &[json!(show_id), json!(space_id), json!(content)],
    )? {
        let (Some(path), Some(start)) = (storage::readable(c, &a)?, finish::start_of(&a)) else { continue };
        let secs = (start - midnight).num_milliseconds() as f64 / 1000.0;
        let dur = f(&a, "duration").unwrap_or(0.0);
        if dur > 0.0 && secs > -3600.0 && secs < 30.0 * 3600.0 {
            out.push(Source { asset: a, path, start: secs, dur });
        }
    }
    Ok(out)
}

/// The black flashes found in one box of a programme recording that are to be mended:
/// (first second, last). Those that sit between two different pictures are the talk's own
/// and are not, unless the session is set by hand (`mode`) to "patch"; set to "leave",
/// none is.
fn flashes(c: &rusqlite::Connection, asset: &Value, window: &str, mode: &str) -> Result<Vec<(f64, f64)>> {
    let fps = f(asset, "fps").unwrap_or(25.0).max(1.0);
    let mut out = Vec::new();
    if mode == "leave" {
        return Ok(out);
    }
    for e in db::q(c, "SELECT detail FROM events WHERE asset_id=? AND check_id='window_black'", &[asset["id"].clone()])? {
        let d = &e["detail"];
        if s(d, "window") != window || d["long"] == json!(true) || (d["turn"] == json!(true) && mode != "patch") {
            continue;
        }
        for fl in d["flashes"].as_array().into_iter().flatten() {
            if let (Some(first), Some(n)) = (fl[0].as_f64(), fl[1].as_f64()) {
                out.push((first / fps, (first + n) / fps));
            }
        }
    }
    Ok(out)
}

/// What was found for a session, in words, with the picture it makes.
pub struct Plan {
    pub spec: Spec,
    pub cwd: Option<PathBuf>,
    pub notes: Vec<String>,
    pub parts: Vec<Value>,
    pub t0: f64,
}

/// Which input's recordings a layer takes, of those a session has: the one it names; else
/// the first of the map that covers most of the talk, or the one that covers most of it.
fn pick_lane(called: &[String], covers: &[f64], asked: &str, len: f64) -> Option<usize> {
    if !asked.is_empty() {
        return called.iter().position(|l| l.to_lowercase() == asked.to_lowercase());
    }
    covers.iter().position(|c| *c >= 0.5 * len).or_else(|| (0..covers.len()).rev().max_by(|a, b| covers[*a].total_cmp(&covers[*b])))
}

fn box_of(layer: &Value, scale: (f64, f64)) -> Option<(i64, i64, i64, i64)> {
    let b = layer["box"].as_array()?;
    let g = |k: usize| b.get(k).and_then(|v| v.as_f64());
    let (x, y, w, h) = (g(0)? * scale.0, g(1)? * scale.1, g(2)? * scale.0, g(3)? * scale.1);
    (w >= 2.0 && h >= 2.0).then(|| (x.round() as i64, y.round() as i64, w.round() as i64, h.round() as i64))
}

/// Find everything a layout needs for a session. `window`: only this stretch of it
/// (seconds from its start, and how many), for a look at one frame.
pub fn plan(ctx: &Ctx, show: &Value, session: &Value, layout: &Value, window: Option<(f64, f64)>) -> Result<Plan> {
    let opt = options(layout);
    let st = finish::settings(show);
    let show_id = i(show, "id").unwrap_or(0);
    let (space_id, date) = (i(session, "space_id").ok_or_else(|| anyhow!("the session has no space"))?, s(session, "date"));
    let mut notes = Vec::new();
    let (a, b) = match talks::cut_of(session) {
        Some((a, b, _, _)) => (a as f64, b as f64),
        None => {
            let (Some(a), Some(b)) = (talks::sod(&s(session, "start_time")), talks::sod(&s(session, "end_time"))) else { bail!("the session has no start and end") };
            notes.push("the talk has not been found in the sound: this is the scheduled slot".to_string());
            (a as f64, b as f64)
        }
    };
    let handle = f(&opt, "handle").unwrap_or_else(|| f(&st["talks"], "handle").unwrap_or(5.0)).max(0.0);
    let (mut t0, mut t1) = (a - handle, b + handle);
    if let Some((from, len)) = window {
        t0 = (t0 + from).min(t1 - len);
        t1 = t0 + len;
    }
    if t1 - t0 < 0.05 {
        bail!("the session has no length");
    }
    let (w, h) = (i(layout, "width").unwrap_or(1920).max(16), i(layout, "height").unwrap_or(1080).max(16));
    let fps = f(layout, "fps").unwrap_or(25.0).max(1.0);
    // boxes are written in the pixels of the layout itself
    let one = (1.0, 1.0);
    let c = ctx.db();
    let programme = sources(&c, show_id, space_id, &date, "programme")?;
    let hm = |t: f64| talks::hms(t.round() as i64);
    let mut layers = Vec::new();
    let mut parts = Vec::new();
    // colour chains to work out once the database is let go: recording, layer, part, settings
    let mut plans: Vec<(Value, PathBuf, usize, usize, Value)> = Vec::new();
    let mut cwd = None;
    for (n, layer) in layout["layers"].as_array().into_iter().flatten().enumerate() {
        let kind = s(layer, "kind");
        match kind.as_str() {
            "colour" => layers.push(Visual::Colour(Some(s(layer, "colour")).filter(|v| v.starts_with('#') && v.len() == 7 && v[1..].chars().all(|c| c.is_ascii_hexdigit())).unwrap_or_else(|| "#000000".into()))),
            "art" => {
                let role = s(layer, "role");
                let Some(g) = graphics::for_session(&c, show_id, session, &role)? else {
                    if !matches!(role.as_str(), "background" | "header" | "footer") {
                        notes.push(format!("no {role} artwork for this session: left out"));
                    }
                    continue;
                };
                let (gw, gh) = (i(&g, "width").unwrap_or(w).max(1), i(&g, "height").unwrap_or(h).max(1));
                // a header or footer keeps its shape, as wide as the picture, at its edge
                let strip_h = ((gh as f64) * (w as f64) / (gw as f64)).round() as i64;
                let (x, y, bw, bh) = box_of(layer, one).unwrap_or(match role.as_str() {
                    "header" => (0, 0, w, strip_h.min(h)),
                    "footer" => (0, h - strip_h.min(h), w, strip_h.min(h)),
                    _ => (0, 0, w, h),
                });
                let fit = Some(s(layer, "fit")).filter(|v| !v.is_empty()).unwrap_or_else(|| if role == "background" { "cover".into() } else { "stretch".into() });
                parts.push(json!({"layer": n, "kind": "art", "role": role, "from": s(&g, "name")}));
                layers.push(Visual::Art { path: PathBuf::from(s(&g, "path")), moving: g["duration"].is_number(), x, y, w: bw, h: bh, fit });
            }
            "camera" | "slides" | "programme" => {
                let Some((x, y, bw, bh)) = box_of(layer, one).or((kind == "programme").then_some((0, 0, w, h))) else {
                    notes.push(format!("the {kind} layer has no box: left out"));
                    continue;
                };
                let mut lanes = if kind == "programme" { Vec::new() } else { crate::inputs::lanes(&c, sources(&c, show_id, space_id, &date, &kind)?, |x| &x.asset)? };
                let laid = |x: &[Source]| cover(&x.iter().map(|x| (x.start, x.dur)).collect::<Vec<_>>(), t0, t1);
                let covers = |x: &[Source]| -> f64 { laid(x).iter().map(|p| if let Piece::Clip { len, .. } = p { *len } else { 0.0 }).sum() };
                let called: Vec<String> = lanes.iter().map(|(x, _)| x.as_ref().map(crate::inputs::label).unwrap_or_default()).collect();
                let took: Vec<f64> = lanes.iter().map(|(_, x)| covers(x)).collect();
                let asked = s(layer, "input").trim().to_string();
                let mut say = |n: String| if !notes.contains(&n) { notes.push(n) };
                let mut chosen = pick_lane(&called, &took, &asked, t1 - t0);
                if !asked.is_empty() && chosen.is_none_or(|k| took[k] <= 0.0) {
                    // a layout is for every theatre, and not every one has a Lectern. Asked for its own recording
                    // only, the box stays empty; otherwise the theatre's own first choice fills it.
                    let other = pick_lane(&called, &took, "", t1 - t0).filter(|k| took[*k] > 0.0 && s(layer, "from") != "iso");
                    say(match other {
                        Some(k) => format!("no recording of the input {asked} for this session: {} used instead", if called[k].is_empty() { "the one in no input map" } else { &called[k] }),
                        None => format!("no recording of the input {asked} for this session"),
                    });
                    chosen = other;
                }
                let from_input = chosen.map(|k| called[k].clone()).unwrap_or_default();
                if asked.is_empty() && took.iter().filter(|x| **x > 0.0).count() > 1 {
                    let others: Vec<&str> = called.iter().enumerate().filter(|(k, _)| Some(*k) != chosen && took[*k] > 0.0).map(|(_, l)| if l.is_empty() { "one in no input map" } else { l.as_str() }).collect();
                    say(format!("the {kind} is {}; also recorded: {}. The layer can say which to take", if from_input.is_empty() { "the one in no input map" } else { &from_input }, others.join(", ")));
                }
                let isos = chosen.map(|k| lanes.swap_remove(k).1).unwrap_or_default();
                if from_input.is_empty() && crate::inputs::together(&isos.iter().map(|x| (x.start, x.dur)).collect::<Vec<_>>(), t0, t1) {
                    say(format!("several {kind} recordings ran at the same time and are in no input map: the one that started last is used"));
                }
                let (iso_pieces, covered) = (laid(&isos), covers(&isos));
                let from = match (kind.as_str(), s(layer, "from").as_str()) {
                    ("programme", _) | (_, "programme") => "programme",
                    (_, "iso") => "iso",
                    // the recording made for it where there is one for most of the talk
                    _ => if covered >= 0.5 * (t1 - t0) { "iso" } else { "programme" },
                };
                let (srcs, pieces) = if from == "iso" { (isos, iso_pieces) } else { (programme.clone(), cover(&programme.iter().map(|x| (x.start, x.dur)).collect::<Vec<_>>(), t0, t1)) };
                let mut out = Vec::new();
                let mut at = t0;
                let mut used: Vec<String> = Vec::new();
                for p in &pieces {
                    match p {
                        Piece::Gap(len) => {
                            if *len > 1.0 {
                                notes.push(format!("nothing for the {kind} box from {} to {}: black", hm(at), hm(at + len)));
                            }
                            out.push(Part::Gap(*len));
                            at += len;
                        }
                        Piece::Clip { src, offset, len } => {
                            let sc = &srcs[*src];
                            let mut pre = String::new();
                            let mut skip = Vec::new();
                            if from == "programme" && kind != "programme" {
                                // the box of the programme picture that shows it, whole
                                let (aw, ah) = (i(&sc.asset, "width").unwrap_or(0), i(&sc.asset, "height").unwrap_or(0));
                                let Some(win) = finish::windows_at(show, aw, ah, Some(0.0)).into_iter().find(|x| x.content == kind) else {
                                    bail!("the show has no {kind} box set (Finishing → Set-up), so the {kind} cannot be taken from the programme");
                                };
                                pre = format!("crop={}:{}:{}:{},", win.w, win.h, win.x, win.y);
                                if layer["mend"] == json!(true) {
                                    let half = 0.5 / f(&sc.asset, "fps").unwrap_or(25.0).max(1.0);
                                    skip = flashes(&c, &sc.asset, &win.name, &s(session, "slide_blacks"))?.into_iter().filter(|(a, b)| *b > *offset && *a < offset + len).map(|(a, b)| (a - offset - half, b - offset - half)).collect();
                                }
                            }
                            if convert::wanted(&layer["colour"]) {
                                plans.push((sc.asset.clone(), sc.path.clone(), layers.len(), out.len(), layer["colour"].clone()));
                            }
                            if !used.contains(&s(&sc.asset, "file_name")) {
                                used.push(s(&sc.asset, "file_name"));
                            }
                            out.push(Part::Clip { path: sc.path.clone(), offset: *offset, len: *len, pre, skip });
                            at += len;
                        }
                    }
                }
                let place = layer["place"].as_object().and_then(|p| Some((p.get("scale")?.as_f64()?, p.get("x")?.as_f64()?, p.get("y")?.as_f64()?))).filter(|p| p.0 > 0.0);
                let mended: usize = out.iter().map(|p| if let Part::Clip { skip, .. } = p { skip.len() } else { 0 }).sum();
                parts.push(json!({"layer": n, "kind": kind, "from": if from == "iso" { "its own recording" } else if kind == "programme" { "the programme" } else { "its box of the programme" }, "input": if from == "iso" { from_input.as_str() } else { "" }, "files": used, "black_flashes_held": mended}));
                layers.push(Visual::Strip { parts: out, x, y, w: bw, h: bh, fit: Some(s(layer, "fit")).filter(|v| !v.is_empty()).unwrap_or_else(|| "cover".into()), place });
            }
            other => notes.push(format!("a layer of an unknown kind ({other}): left out")),
        }
    }
    // the sound: the programme's, in the form asked for
    let want = s(&opt, "audio");
    let mut sound = Vec::new();
    let mut heard: Vec<String> = Vec::new();
    let with_sound: Vec<&Source> = programme.iter().filter(|p| !s(&p.asset, "acodec").is_empty()).collect();
    for p in cover(&with_sound.iter().map(|x| (x.start, x.dur)).collect::<Vec<_>>(), t0, t1) {
        match p {
            Piece::Gap(len) => sound.push(Sound::Gap(len)),
            Piece::Clip { src, offset, len } => {
                let a = &with_sound[src].asset;
                let id = i(a, "id");
                let voice = if want == "voice" { finish::output_file(&c, "voice", id, None, "")? } else { None };
                let fixed = if want != "programme" { finish::output_file(&c, "soundfix", id, None, "")? } else { None };
                let (path, channels, what) = match (voice, fixed) {
                    (Some(v), _) => (v, 1, "the voice track"),
                    (None, Some(x)) => (x, i(a, "channels").unwrap_or(2), "the repaired sound"),
                    (None, None) => (with_sound[src].path.clone(), i(a, "channels").unwrap_or(2), "the recording's own sound"),
                };
                if !heard.contains(&what.to_string()) {
                    heard.push(what.to_string());
                }
                sound.push(Sound::Clip { path, channels, offset, len });
            }
        }
    }
    if heard.is_empty() {
        notes.push("no programme sound for this session: silent".to_string());
    }
    let card_secs = f(&opt, "card_seconds").unwrap_or(0.0);
    let card = if card_secs > 0.0 {
        match graphics::for_session(&c, show_id, session, "card")? {
            Some(g) => Some((PathBuf::from(s(&g, "path")), card_secs)),
            None => {
                notes.push("no title card for this session: it starts on the talk".to_string());
                None
            }
        }
    } else {
        None
    };
    drop(c);
    // colour transforms, now that the database is free
    for (asset, path, li, pi, spec) in plans {
        if let Some(p) = convert::plan(ctx, &asset, &path, &spec)? {
            if let Some(Visual::Strip { parts, .. }) = layers.get_mut(li) {
                if let Some(Part::Clip { pre, .. }) = parts.get_mut(pi) {
                    *pre = format!("{pre}{},", p.vf);
                }
            }
            cwd = cwd.or(p.cwd);
            if !notes.contains(&p.note) {
                notes.push(p.note);
            }
        }
    }
    Ok(Plan {
        spec: Spec { w, h, fps, seconds: t1 - t0, layers, card, fade: f(&opt, "fade").unwrap_or(0.0).max(0.0), sound, still: window.is_some() },
        cwd,
        notes,
        parts: {
            parts.push(json!({"kind": "sound", "from": heard}));
            parts
        },
        t0,
    })
}

/// The part of what a finished file is made from that is the layout's own.
pub fn layout_part(layout: &Value) -> String {
    crate::timeline::short(&format!("{} {} {} {} {}", options(layout), layout["layers"], layout["width"], layout["height"], layout["fps"]))
}

/// Where a session's finished file goes.
fn out_path(c: &rusqlite::Connection, show: &Value, session: &Value, layout: &Value) -> Result<PathBuf> {
    let root = storage::work_root(c, show)?.ok_or_else(|| anyhow!("no storage location of this show is mounted on this machine to write to"))?;
    let opt = options(layout);
    let mut tok = scheme::tokens(c, &json!({"show_id": show["id"], "session_id": session["id"], "space_id": session["space_id"], "file_name": "", "rel_path": ""}), show)?;
    tok.insert("layout".into(), scheme::slug(&s(layout, "name")));
    let folder = scheme::render(&s(&opt, "folder"), &tok);
    let mut name = scheme::render(&s(&opt, "name"), &tok).replace('/', "-");
    while name.contains("__") {
        name = name.replace("__", "_");
    }
    let name = name.trim_matches('_').to_string();
    let name = if name.is_empty() { format!("session-{}", i(session, "id").unwrap_or(0)) } else { name };
    Ok(root.join(folder).join(format!("{name}.{}", s(&opt, "ext").trim_start_matches('.'))))
}

/// One frame of a layout for a session, `at` seconds into it, as a JPEG.
pub fn preview(ctx: &Ctx, layout_id: i64, session_id: i64, at: f64) -> Result<Vec<u8>> {
    let (show, session, layout) = {
        let c = ctx.db();
        let layout = db::must(&c, "SELECT * FROM layouts WHERE id=?", &[json!(layout_id)], "layout")?;
        let session = db::must(&c, "SELECT * FROM sessions WHERE id=?", &[json!(session_id)], "session")?;
        (db::must(&c, "SELECT * FROM shows WHERE id=?", &[layout["show_id"].clone()], "show")?, session, layout)
    };
    let p = plan(ctx, &show, &session, &layout, Some((at.max(0.0), 0.2)))?;
    let mut cmd = crate::tool_cmd("ffmpeg")?;
    if let Some(d) = &p.cwd {
        cmd.current_dir(d);
    }
    let out = cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error"]).args(compose(&p.spec)).args(["-frames:v", "1", "-q:v", "3", "-f", "image2pipe", "-c:v", "mjpeg", "-"]).output()?;
    if out.stdout.is_empty() {
        bail!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("no picture came out").trim());
    }
    Ok(out.stdout)
}

/// Build a session to a layout. The job's reference is the row of `outputs` it fills.
pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let out_id = job.ref_id.ok_or_else(|| anyhow!("nothing to build"))?;
    let set = |status: &str, path: Option<&str>, err: Option<&str>, detail: Option<Value>| {
        let c = ctx.db();
        let _ = db::exec(&c, "UPDATE outputs SET status=?, path=?, error=?, at=? WHERE id=?", &[json!(status), json!(path), json!(err), json!(db::now()), json!(out_id)]);
        if let Some(d) = detail {
            let _ = db::exec(&c, "UPDATE outputs SET detail=? WHERE id=?", &[d, json!(out_id)]);
        }
    };
    let res = (|| -> Result<(PathBuf, Value)> {
        let (show, session, layout, out) = {
            let c = ctx.db();
            let row = db::must(&c, "SELECT * FROM outputs WHERE id=?", &[json!(out_id)], "output")?;
            let layout = db::must(&c, "SELECT * FROM layouts WHERE id=?", &[row["detail"]["layout_id"].clone()], "layout")?;
            let session = db::must(&c, "SELECT * FROM sessions WHERE id=?", &[row["session_id"].clone()], "session")?;
            let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
            let out = out_path(&c, &show, &session, &layout)?;
            (show, session, layout, out)
        };
        set("running", None, None, None);
        // what it is made from, as things stand before it is made: kept with it, so that a later change shows
        let made = crate::handoff::made_from(&ctx.db(), &show, &session).ok().map(|mut m| {
            m["layout"] = json!(layout_part(&layout));
            m
        });
        let p = plan(ctx, &show, &session, &layout, None)?;
        let opt = options(&layout);
        let total = p.spec.seconds + p.spec.card.as_ref().map(|c| c.1).unwrap_or(0.0);
        std::fs::create_dir_all(out.parent().unwrap())?;
        let tmp = out.with_file_name(format!(".{}.part.{}", out.file_stem().unwrap_or_default().to_string_lossy(), s(&opt, "ext").trim_start_matches('.')));
        let mut cmd = crate::tool_cmd("ffmpeg")?;
        if let Some(d) = &p.cwd {
            cmd.current_dir(d);
        }
        let mut child = cmd
            .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"])
            .args(compose(&p.spec))
            .args(transcode::split_args(&s(&opt, "args")))
            .args(["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv", "-map_metadata", "-1", "-progress", "pipe:1", "-nostats"])
            .arg(&tmp)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut errpipe = child.stderr.take().unwrap();
        let errthread = std::thread::spawn(move || {
            let mut t = String::new();
            let _ = errpipe.read_to_string(&mut t);
            t
        });
        let label = format!("{} → {}", s(&session, "title"), s(&layout, "name"));
        for line in BufReader::new(child.stdout.take().unwrap()).lines().map_while(|l| l.ok()) {
            if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok()) {
                jobs::progress(ctx, job.id, us / 1e6 / total.max(0.001), &label);
            }
            if ctx.cancelled(job.id) {
                let _ = child.kill();
            }
        }
        let status = child.wait()?;
        let err = errthread.join().unwrap_or_default();
        if ctx.cancelled(job.id) {
            let _ = std::fs::remove_file(&tmp);
            bail!("cancelled");
        }
        if !status.success() {
            let _ = std::fs::remove_file(&tmp);
            bail!("ffmpeg: {}", err.lines().last().unwrap_or("failed").trim());
        }
        // a file built before is not written over: if this one is not the same, that one is kept beside it
        let mut notes = p.notes.clone();
        notes.extend(crate::keep::replace(&tmp, &out)?.said(&out.file_name().unwrap_or_default().to_string_lossy()));
        let detail = json!({"layout_id": layout["id"], "seconds": (total * 100.0).round() / 100.0, "from": talks::hms(p.t0.round() as i64), "parts": p.parts, "notes": notes,
                            "size": std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0), "made_from": made});
        Ok((out, detail))
    })();
    match res {
        Ok((out, detail)) => {
            set("done", Some(&out.to_string_lossy()), None, Some(detail));
            Ok(())
        }
        Err(e) => {
            set(if e.to_string() == "cancelled" { "cancelled" } else { "failed" }, None, Some(&e.to_string()), None);
            Err(e)
        }
    }
}

/// Queue a session to be built to a layout: the row of `outputs` it will fill, and the job.
pub fn queue(c: &rusqlite::Connection, show_id: i64, session: &Value, layout: &Value) -> Result<i64> {
    let label = s(layout, "name");
    // one that is already waiting or under way is left to finish
    if let Some(o) = db::one(c, "SELECT o.id FROM outputs o JOIN jobs j ON j.kind='render' AND j.ref_id=o.id AND j.status IN ('queued','running') WHERE o.kind='render' AND o.session_id IS ? AND o.label=?", &[session["id"].clone(), json!(label)])? {
        return Ok(i(&o, "id").unwrap_or(0));
    }
    let out = finish::put_output(c, show_id, None, i(session, "id"), "render", &label, None, "queued", None, json!({"layout_id": layout["id"]}))?;
    jobs::enqueue(c, "render", show_id, None, None, Some(out), &format!("build {} as {label}", s(session, "title")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layer_takes_the_input_it_names_or_the_first_that_covers_the_talk() {
        let called = ["Wide".to_string(), "Lectern".to_string(), String::new()];
        let pick = |covers: &[f64], asked: &str| pick_lane(&called[..covers.len()], covers, asked, 100.0);
        assert_eq!((pick(&[100.0, 100.0, 100.0], ""), pick(&[100.0, 100.0, 100.0], "lectern"), pick(&[20.0, 90.0], "")), (Some(0), Some(1), Some(1)));
        // none covers half: the one that covers most, and the first of equals
        assert_eq!((pick(&[10.0, 30.0], ""), pick(&[30.0, 30.0], ""), pick(&[], ""), pick(&[100.0], "Roving")), (Some(1), Some(0), None, None));
    }

    #[test]
    fn recordings_are_laid_over_a_stretch_of_time() {
        use Piece::*;
        let near = |a: &[Piece], b: &[Piece]| {
            a.len() == b.len()
                && a.iter().zip(b).all(|p| match p {
                    (Gap(x), Gap(y)) => (x - y).abs() < 1e-6,
                    (Clip { src: s1, offset: o1, len: l1 }, Clip { src: s2, offset: o2, len: l2 }) => s1 == s2 && (o1 - o2).abs() < 1e-6 && (l1 - l2).abs() < 1e-6,
                    _ => false,
                })
        };
        // one recording that covers it all
        assert!(near(&cover(&[(100.0, 1000.0)], 200.0, 500.0), &[Clip { src: 0, offset: 100.0, len: 300.0 }]));
        // started late, and stopped early
        assert!(near(&cover(&[(250.0, 100.0)], 200.0, 500.0), &[Gap(50.0), Clip { src: 0, offset: 0.0, len: 100.0 }, Gap(150.0)]));
        // the recorder was restarted: two files, two seconds lost between them
        assert!(near(&cover(&[(352.0, 500.0), (0.0, 350.0)], 200.0, 500.0), &[Clip { src: 1, offset: 200.0, len: 150.0 }, Gap(2.0), Clip { src: 0, offset: 0.0, len: 148.0 }]));
        // a second recording that begins while the first still runs takes over
        assert!(near(&cover(&[(0.0, 400.0), (300.0, 400.0)], 200.0, 500.0), &[Clip { src: 0, offset: 200.0, len: 100.0 }, Clip { src: 1, offset: 0.0, len: 200.0 }]));
        // nothing at all, and a recording from another part of the day
        assert!(near(&cover(&[], 200.0, 500.0), &[Gap(300.0)]));
        assert!(near(&cover(&[(900.0, 100.0)], 200.0, 500.0), &[Gap(300.0)]));
    }

    /// The colour of a pixel of the frame `at` seconds into a file.
    fn pixel(file: &Path, at: f64, x: i64, y: i64) -> [u8; 3] {
        let out = crate::tool_cmd("ffmpeg").unwrap().args(["-v", "error", "-ss", &num(at), "-i"]).arg(file).args(["-frames:v", "1", "-vf", &format!("crop=4:4:{x}:{y},scale=1:1:flags=area"), "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]).output().unwrap();
        [out.stdout[0], out.stdout[1], out.stdout[2]]
    }

    fn close(a: [u8; 3], b: [u8; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() <= 26)
    }

    #[test]
    fn a_session_is_built_from_its_parts() {
        if crate::tool("ffmpeg").is_none() {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("wyvern-render-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ff = |args: &[&str]| {
            let o = crate::tool_cmd("ffmpeg").unwrap().args(["-v", "error", "-y"]).args(args).output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        let p = |n: &str| dir.join(n);
        let st = |n: &str| p(n).to_string_lossy().to_string();
        // a camera (red, then blue after 4 s), 12 s; slides (green), 5 s, then a second file (yellow)
        ff(&["-f", "lavfi", "-i", "color=c=0xC00000:s=320x180:r=50:d=4", "-f", "lavfi", "-i", "color=c=0x0000C0:s=320x180:r=50:d=8", "-filter_complex", "[0:v][1:v]concat=n=2:v=1:a=0", "-c:v", "libx264", "-pix_fmt", "yuv420p", &st("cam.mp4")]);
        ff(&["-f", "lavfi", "-i", "color=c=0x00A000:s=640x360:r=25:d=5", "-c:v", "libx264", "-pix_fmt", "yuv420p", &st("slides1.mp4")]);
        ff(&["-f", "lavfi", "-i", "color=c=0xC0C000:s=640x360:r=25:d=6", "-c:v", "libx264", "-pix_fmt", "yuv420p", &st("slides2.mp4")]);
        // a programme recording: grey, with a white slide box at 200,90 300x160 that is
        // black for three frames at 2 s; a tone for its sound
        ff(&["-f", "lavfi", "-i", "color=c=0x606060:s=640x360:r=25:d=12", "-f", "lavfi", "-i", "color=c=white:s=300x160:r=25:d=12", "-f", "lavfi", "-i", "sine=f=440:r=48000:d=12",
             "-filter_complex", "[0:v][1:v]overlay=200:90:enable='not(between(n,50,52))'", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-ac", "2", &st("pgm.mp4")]);
        // artwork: an overlay that is magenta but for two see-through boxes, a white card, a cyan footer strip
        ff(&["-f", "lavfi", "-i", "color=c=0xC000C0:s=640x360,format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='255*(1-between(X,40,199)*between(Y,100,259))*(1-between(X,240,599)*between(Y,60,259))'", "-frames:v", "1", &st("overlay.png")]);
        ff(&["-f", "lavfi", "-i", "color=c=white:s=640x360", "-frames:v", "1", &st("card.png")]);
        ff(&["-f", "lavfi", "-i", "color=c=0x00C0C0:s=640x40", "-frames:v", "1", &st("footer.png")]);
        let clip = |n: &str, offset: f64, len: f64, pre: &str, skip: Vec<(f64, f64)>| Part::Clip { path: p(n), offset, len, pre: pre.into(), skip };
        let spec = Spec {
            w: 640,
            h: 360,
            fps: 25.0,
            seconds: 10.0,
            layers: vec![
                Visual::Colour("#101010".into()),
                // the camera from 1 s into its file; the slides: 4 s of one file, a second of nothing, 5 s of the next
                Visual::Strip { parts: vec![clip("cam.mp4", 1.0, 10.0, "", vec![])], x: 40, y: 100, w: 160, h: 160, fit: "cover".into(), place: None },
                Visual::Strip { parts: vec![clip("slides1.mp4", 1.0, 4.0, "", vec![]), Part::Gap(1.0), clip("slides2.mp4", 0.0, 5.0, "", vec![])], x: 240, y: 60, w: 360, h: 200, fit: "contain".into(), place: None },
                Visual::Art { path: p("overlay.png"), moving: false, x: 0, y: 0, w: 640, h: 360, fit: "stretch".into() },
                Visual::Art { path: p("footer.png"), moving: false, x: 0, y: 320, w: 640, h: 40, fit: "stretch".into() },
            ],
            card: Some((p("card.png"), 2.0)),
            fade: 0.4,
            sound: vec![Sound::Clip { path: p("pgm.mp4"), channels: 2, offset: 1.0, len: 6.0 }, Sound::Gap(4.0)],
            still: false,
        };
        let out = p("out.mp4");
        let mut args = vec!["-hide_banner".to_string(), "-nostdin".into(), "-loglevel".into(), "error".into(), "-y".into()];
        args.extend(compose(&spec));
        args.extend(transcode::split_args("-c:v libx264 -preset veryfast -crf 14 -pix_fmt yuv420p -c:a aac"));
        args.push(out.to_string_lossy().to_string());
        let o = crate::tool_cmd("ffmpeg").unwrap().args(&args).output().unwrap();
        assert!(o.status.success(), "{}\n{}", String::from_utf8_lossy(&o.stderr), args.join(" "));
        let probe = crate::probe::ffprobe(&out).unwrap();
        let dur: f64 = probe["format"]["duration"].as_str().unwrap().parse().unwrap();
        assert!((dur - 12.0).abs() < 0.15, "{dur}");
        let streams: Vec<String> = probe["streams"].as_array().unwrap().iter().map(|x| s(x, "codec_type")).collect();
        assert_eq!(streams, vec!["video", "audio"]);
        // the card, then the talk: camera red then blue (its file's fifth second is the talk's fourth)
        assert!(close(pixel(&out, 1.0, 320, 180), [255, 255, 255]), "card {:?}", pixel(&out, 1.0, 320, 180));
        assert!(close(pixel(&out, 3.5, 100, 180), [192, 0, 0]), "camera {:?}", pixel(&out, 3.5, 100, 180));
        assert!(close(pixel(&out, 7.0, 100, 180), [0, 0, 192]), "camera later {:?}", pixel(&out, 7.0, 100, 180));
        // the slides: green, a second of nothing, then yellow; the overlay around them; the footer over it
        assert!(close(pixel(&out, 3.5, 400, 160), [0, 160, 0]), "slides {:?}", pixel(&out, 3.5, 400, 160));
        assert!(close(pixel(&out, 6.5, 400, 160), [0, 0, 0]), "gap {:?}", pixel(&out, 6.5, 400, 160));
        assert!(close(pixel(&out, 9.0, 400, 160), [192, 192, 0]), "slides later {:?}", pixel(&out, 9.0, 400, 160));
        assert!(close(pixel(&out, 5.0, 10, 20), [192, 0, 192]), "overlay {:?}", pixel(&out, 5.0, 10, 20));
        assert!(close(pixel(&out, 5.0, 320, 340), [0, 192, 192]), "footer {:?}", pixel(&out, 5.0, 320, 340));
        // faded to black at the very end
        assert!(close(pixel(&out, 11.95, 10, 20), [0, 0, 0]), "end {:?}", pixel(&out, 11.95, 10, 20));

        // the slides taken from their box of the programme, its black flash held over
        let boxed = |skip: Vec<(f64, f64)>| Spec {
            layers: vec![Visual::Strip { parts: vec![clip("pgm.mp4", 1.0, 3.0, "crop=300:160:200:90,", skip)], x: 0, y: 0, w: 640, h: 360, fit: "cover".into(), place: None }],
            card: None,
            fade: 0.0,
            seconds: 3.0,
            sound: vec![],
            ..spec.clone()
        };
        let frame = |spec: &Spec, n: usize| -> [u8; 3] {
            let out = p(&format!("box{n}.mp4"));
            let mut a = vec!["-v".to_string(), "error".into(), "-y".into()];
            a.extend(compose(spec));
            a.extend(transcode::split_args("-c:v libx264 -preset veryfast -crf 14 -pix_fmt yuv420p -c:a aac"));
            a.push(out.to_string_lossy().to_string());
            let o = crate::tool_cmd("ffmpeg").unwrap().args(&a).output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            // programme frame 51 is 1.04 s into this piece
            pixel(&out, 1.04, 320, 180)
        };
        assert!(close(frame(&boxed(vec![]), 1), [96, 96, 96]), "the flash (the grey behind the box) is there to begin with");
        assert!(close(frame(&boxed(vec![(2.0 - 1.0 - 0.02, 2.12 - 1.0 - 0.02)]), 2), [255, 255, 255]), "and is held over");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Post-event reports: every recording, every piece of content, or both, with pictures
//! of each, where it is filed, and what is known about it.
//!
//! A report is one self-contained HTML file (its pictures are inside it), laid out for
//! A4 landscape, with the same thing as a PDF where a Chromium browser is installed to
//! print it, and as a CSV of its rows. What goes in it and the order it is grouped in
//! (day, space, session, type, in any order) are chosen when it is made, and kept with
//! it so that it can be made again.

use crate::db::{self, f, i, s};
use crate::jobs::{self, Job};
use crate::{decks, finish, pptx, probe, scheme, sort, storage, Ctx};
use anyhow::{anyhow, bail, Result};
use chrono::{Duration, NaiveDate, NaiveDateTime};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const LEVELS: &[(&str, &str)] = &[("day", "day"), ("space", "space"), ("session", "session"), ("type", "type")];
pub const KINDS: &[(&str, &str)] = &[("recordings", "Recordings"), ("content", "Content"), ("mixed", "Recordings and content")];

/// What a report is to hold and how it is ordered.
#[derive(Clone, Debug)]
pub struct Opts {
    pub title: String,
    pub kind: String,
    pub levels: Vec<String>,
    pub days: Vec<String>,
    pub spaces: Vec<i64>,
    pub frames: usize,
    /// sessions with nothing to show for them are listed, saying so
    pub empty_sessions: bool,
    pub findings: bool,
    pub checksums: bool,
    /// finished files built from the recordings
    pub finished: bool,
    /// the show's artwork
    pub graphics: bool,
    /// recordings left out of the show
    pub left_out: bool,
    pub pdf: bool,
}

pub fn opts(v: &Value) -> Result<Opts> {
    let kind = Some(s(v, "kind")).filter(|k| !k.is_empty()).unwrap_or_else(|| "recordings".into());
    if !KINDS.iter().any(|k| k.0 == kind) {
        bail!("{kind} is not a kind of report");
    }
    let mut levels: Vec<String> = Vec::new();
    for l in v["levels"].as_array().cloned().unwrap_or_else(|| vec![json!("day"), json!("space"), json!("session")]) {
        let l = l.as_str().unwrap_or("").to_string();
        if l.is_empty() || levels.contains(&l) {
            continue;
        }
        if !LEVELS.iter().any(|x| x.0 == l) {
            bail!("a report cannot be ordered by {l}");
        }
        levels.push(l);
    }
    let flag = |k: &str, d: bool| v.get(k).map(|x| x.as_bool().unwrap_or(x.as_i64().unwrap_or(0) != 0)).unwrap_or(d);
    let words: Vec<&str> = levels.iter().map(|l| l.as_str()).collect();
    let name = KINDS.iter().find(|k| k.0 == kind).map(|k| k.1).unwrap_or("Report");
    let title = Some(s(v, "title").trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| if words.is_empty() { name.to_string() } else { format!("{name} by {}", words.join(", ")) });
    Ok(Opts {
        title,
        levels,
        days: v["days"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
        spaces: v["spaces"].as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default(),
        frames: (v["frames"].as_i64().unwrap_or(3).clamp(1, 6)) as usize,
        empty_sessions: flag("empty_sessions", true),
        findings: flag("findings", true),
        checksums: flag("checksums", true),
        finished: flag("finished", kind != "content"),
        graphics: flag("graphics", false),
        left_out: flag("left_out", false),
        pdf: flag("pdf", true),
        kind,
    })
}

pub fn opts_json(o: &Opts) -> Value {
    json!({"title": o.title, "kind": o.kind, "levels": o.levels, "days": o.days, "spaces": o.spaces, "frames": o.frames, "empty_sessions": o.empty_sessions,
           "findings": o.findings, "checksums": o.checksums, "finished": o.finished, "graphics": o.graphics, "left_out": o.left_out, "pdf": o.pdf})
}

/// Where an item's pictures come from.
pub enum Pic {
    None,
    Video { key: String, file: PathBuf, dur: f64, clock: Option<NaiveDateTime> },
    Sound { key: String, file: PathBuf },
    Deck { key: String, file: PathBuf, format: String, pdf: Option<PathBuf>, pages: i64 },
    Image { key: String, file: PathBuf },
}

pub struct Thumb {
    pub label: String,
    pub mime: &'static str,
    pub data: Vec<u8>,
    /// as wide as all the pictures of an item together (the shape of a sound file)
    pub wide: bool,
}

/// One thing in a report: a recording, a deck, a piece of artwork, a finished file, or
/// a line saying that a session has nothing.
pub struct Item {
    /// recording, deck, media, graphic, finished, line
    pub what: &'static str,
    pub chip: String,
    pub day: String,
    pub space_id: Option<i64>,
    pub session_id: Option<i64>,
    pub type_key: String,
    pub type_order: i64,
    pub when: String,
    pub name: String,
    pub path: String,
    pub facts: Vec<(String, String)>,
    /// (good, warn, bad, info or none; words)
    pub flags: Vec<(&'static str, String)>,
    pub seconds: f64,
    pub bytes: i64,
    pub pic: Pic,
    pub thumbs: Vec<Thumb>,
}

pub struct Report {
    pub show: Value,
    pub opts: Opts,
    pub items: Vec<Item>,
    pub spaces: HashMap<i64, Value>,
    pub sessions: HashMap<i64, Value>,
    pub dates: Vec<String>,
}

pub struct Group {
    pub level: String,
    pub title: String,
    pub sub: String,
    pub items: Vec<usize>,
    pub groups: Vec<Group>,
}

// ---------------------------------------------------------------- words

pub fn hms(sec: f64) -> String {
    let t = sec.max(0.0).round() as i64;
    format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

pub fn size(n: i64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut u) = (n.max(0) as f64, 0);
    while v >= 1024.0 && u < 4 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{} B", n.max(0)) } else if v < 10.0 { format!("{v:.2} {}", units[u]) } else if v < 100.0 { format!("{v:.1} {}", units[u]) } else { format!("{v:.0} {}", units[u]) }
}

fn day_words(date: &str) -> String {
    NaiveDate::parse_from_str(date, "%Y-%m-%d").map(|d| d.format("%A %-d %B %Y").to_string()).unwrap_or_else(|_| date.to_string())
}

fn hhmm(v: &str) -> String {
    v.chars().take(5).collect()
}

fn esc(v: &str) -> String {
    v.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for ch in data.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if ch.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if ch.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn session_words(se: &Value) -> String {
    let slot = [hhmm(&s(se, "start_time")), hhmm(&s(se, "end_time"))].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("\u{2013}");
    [slot, s(se, "title")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("  ")
}

// ---------------------------------------------------------------- what goes in

/// Everything a report is to hold, without its pictures.
pub fn collect(c: &Connection, show_id: i64, o: &Opts) -> Result<Report> {
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let root = storage::work_root(c, &show)?;
    let rel = |p: &str| -> String {
        match &root {
            Some(r) => Path::new(p).strip_prefix(r).map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|_| p.to_string()),
            None => p.to_string(),
        }
    };
    let by_id = |rows: Vec<Value>| -> HashMap<i64, Value> { rows.into_iter().filter_map(|r| i(&r, "id").map(|id| (id, r))).collect() };
    let spaces = by_id(db::q(c, "SELECT * FROM spaces WHERE show_id=?", &[json!(show_id)])?);
    let sessions = by_id(db::q(c, "SELECT * FROM sessions WHERE show_id=?", &[json!(show_id)])?);
    let in_scope = |day: &str, space: Option<i64>| (o.days.is_empty() || o.days.iter().any(|d| d == day)) && (o.spaces.is_empty() || space.map(|sp| o.spaces.contains(&sp)).unwrap_or(false));
    let with_session = |levels: &[String]| levels.iter().any(|l| l == "session");
    let (recs, content) = (o.kind != "content", o.kind != "recordings");
    let mut items: Vec<Item> = Vec::new();

    if recs {
        let standard = match i(&show, "standard_id") {
            Some(id) => db::one(c, "SELECT * FROM storage_standards WHERE id=?", &[json!(id)])?,
            None => None,
        }
        .unwrap_or(json!({"copies": 1, "verify": "checksum"}));
        let want = i(&standard, "copies").unwrap_or(1);
        let mut copies: HashMap<i64, Vec<(String, String)>> = HashMap::new();
        for cp in db::q(c, "SELECT c.asset_id, c.status, l.name FROM asset_copies c JOIN assets a ON a.id=c.asset_id LEFT JOIN storage_locations l ON l.id=c.location_id WHERE a.show_id=? ORDER BY c.step", &[json!(show_id)])? {
            copies.entry(i(&cp, "asset_id").unwrap_or(0)).or_default().push((s(&cp, "status"), s(&cp, "name")));
        }
        let mut sidecars: HashMap<i64, i64> = HashMap::new();
        for r in db::q(c, "SELECT companion_of, COUNT(*) n FROM assets WHERE show_id=? AND companion_of IS NOT NULL AND status NOT IN ('duplicate','excluded','replaced') GROUP BY companion_of", &[json!(show_id)])? {
            sidecars.insert(i(&r, "companion_of").unwrap_or(0), i(&r, "n").unwrap_or(0));
        }
        let checks: HashMap<String, String> = crate::inspect::catalogue().as_array().cloned().unwrap_or_default().iter().map(|x| (s(x, "id"), s(x, "name"))).collect();
        let hide = if o.left_out { "('duplicate','replaced')" } else { "('duplicate','excluded','replaced')" };
        for a in db::q(
            c,
            &format!(
                "SELECT a.*, t.code type_code, t.name type_name, t.sort_order type_order, ol.label offload_label FROM assets a
                 LEFT JOIN recording_types t ON t.id=a.type_id LEFT JOIN offloads ol ON ol.id=a.offload_id
                 WHERE a.show_id=? AND a.kind IN ('video','audio') AND a.status NOT IN {hide} ORDER BY a.rec_start IS NULL, a.rec_start, a.file_name"
            ),
            &[json!(show_id)],
        )? {
            let id = i(&a, "id").unwrap_or(0);
            let session = i(&a, "session_id").and_then(|x| sessions.get(&x));
            let start = probe::parse_dt(&s(&a, "rec_start"));
            let day = start.map(|t| t.format("%Y-%m-%d").to_string()).or(session.map(|x| s(x, "date"))).unwrap_or_default();
            if !in_scope(&day, i(&a, "space_id")) {
                continue;
            }
            let dur = f(&a, "duration").unwrap_or(0.0);
            let p = &a["probe"];
            let streams = p["streams"].as_array().cloned().unwrap_or_default();
            let video = streams.iter().find(|x| x["type"] == "video");
            let sounds: Vec<&Value> = streams.iter().filter(|x| x["type"] == "audio").collect();
            let mut facts: Vec<(String, String)> = Vec::new();
            let mut fact = |k: &str, v: String| {
                if !v.trim().is_empty() {
                    facts.push((k.to_string(), v));
                }
            };
            if let Some(t) = start {
                fact("Recorded", format!("{} \u{2192} {}", t.format("%a %-d %b %Y  %H:%M:%S"), s(&a, "rec_end").chars().skip(11).collect::<String>()));
            }
            fact("Length", if dur > 0.0 { hms(dur) } else { String::new() });
            fact("Start timecode", s(&a, "timecode"));
            if s(&a, "kind") == "video" {
                let fps = f(&a, "fps").map(|x| format!("{} fps", if x.fract() == 0.0 { format!("{}", x as i64) } else { format!("{x:.2}") })).unwrap_or_default();
                let order = video.map(|v| s(v, "field_order")).filter(|x| !x.is_empty() && x != "progressive" && x != "unknown").map(|x| format!("interlaced ({x})")).unwrap_or_default();
                fact("Picture", [format!("{}\u{00d7}{}", i(&a, "width").unwrap_or(0), i(&a, "height").unwrap_or(0)), fps, [s(&a, "vcodec"), video.map(|v| s(v, "profile")).unwrap_or_default()].join(" ").trim().to_string(),
                                 video.map(|v| s(v, "pix_fmt")).unwrap_or_default(), order].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" \u{00b7} "));
            }
            if !s(&a, "acodec").is_empty() {
                let rate = sounds.first().map(|x| s(x, "sample_rate")).filter(|x| !x.is_empty()).map(|x| format!("{x} Hz")).unwrap_or_default();
                let more = if sounds.len() > 1 { plural(sounds.len(), "stream", "streams") } else { String::new() };
                fact("Sound", [s(&a, "acodec"), i(&a, "channels").map(|n| format!("{n} ch")).unwrap_or_default(), rate, more].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" \u{00b7} "));
            }
            let rate = p["bit_rate"].as_str().and_then(|x| x.parse::<f64>().ok()).or(p["bit_rate"].as_f64()).map(|b| format!("{:.1} Mb/s", b / 1e6)).unwrap_or_default();
            fact("File", [s(p, "format"), rate, size(i(&a, "size").unwrap_or(0))].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" \u{00b7} "));
            let colour = if !s(&a, "colour_space").is_empty() { format!("{} (set by hand)", s(&a, "colour_space")) } else { s(&a["colour"], "label") };
            fact("Colour", colour);
            let cam = &a["colour"]["camera"];
            fact("Camera", [s(cam, "make"), s(cam, "model")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" "));
            fact("Type", [s(&a, "type_name"), s(&a, "type_code")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(", "));
            if !o.levels.iter().any(|l| l == "space") {
                fact("Space", i(&a, "space_id").and_then(|x| spaces.get(&x)).map(|x| s(x, "name")).unwrap_or_default());
            }
            if !with_session(&o.levels) {
                fact("Session", session.map(|x| [session_words(x), s(x, "speakers")].iter().filter(|v| !v.is_empty()).cloned().collect::<Vec<_>>().join(" \u{2014} ")).unwrap_or_default());
            }
            if copies.get(&id).map(|m| m.iter().any(|x| x.0 == "verified" || x.0 == "copied")).unwrap_or(false) {
                fact("From", [s(&a, "offload_label"), s(&a, "rel_path")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(": "));
            }
            if let Some(n) = sidecars.get(&id) {
                fact("With it", plural(*n as usize, "sidecar file", "sidecar files"));
            }
            let mine = copies.get(&id).cloned().unwrap_or_default();
            let good: Vec<&(String, String)> = mine.iter().filter(|x| x.0 == "verified" || (x.0 == "copied" && s(&standard, "verify") == "none")).collect();
            let held: Vec<&(String, String)> = mine.iter().filter(|x| x.0 == "verified" || x.0 == "copied").collect();
            fact("Copies", if held.is_empty() { String::new() } else { format!("{} of {want} ({})", held.len(), held.iter().map(|x| format!("{}{}", x.1, if x.0 == "verified" { ", verified" } else { "" })).collect::<Vec<_>>().join("; ")) });
            if o.checksums && !s(&a, "hash").is_empty() {
                fact("Checksum", format!("{} {}", s(&a, "hash_algo"), s(&a, "hash")));
            }
            if a["sync"]["confident"] == json!(true) {
                fact("Placed by its sound", format!("its own clock was {:+.1} s out, against {}", f(&a["sync"], "clock_error").unwrap_or(0.0), s(&a["sync"]["against"], "name")));
            }
            let by_hand: Vec<&str> = sort::fixed_of(&a).keys().filter_map(|k| match k.as_str() { "space_id" => Some("space"), "type_id" => Some("type"), "session_id" => Some("session"), "rec_start" => Some("time"), _ => None }).collect();
            fact("Set by hand", by_hand.join(", "));
            if o.findings {
                let mut found: Vec<String> = a["inspect_summary"]["counts"].as_object().map(|m| m.iter().filter(|(_, n)| n.as_i64().unwrap_or(0) > 0).map(|(k, n)| format!("{} \u{00d7} {}", n, checks.get(k).cloned().unwrap_or_else(|| k.replace('_', " ")))).collect()).unwrap_or_default();
                found.sort();
                fact("Found", found.join("; "));
                let colour_notes: Vec<String> = a["colour"]["findings"].as_array().map(|x| x.iter().map(|n| s(n, "note")).filter(|n| !n.is_empty()).collect()).unwrap_or_default();
                fact("Colour findings", colour_notes.join(" "));
            }
            fact("Note", s(&a, "note"));
            let mut flags: Vec<(&'static str, String)> = Vec::new();
            match s(&a, "verdict").as_str() {
                "CLEAN" => flags.push(("good", "checks clean".into())),
                "CHECK" => flags.push(("warn", "to check".into())),
                "ISSUES" => flags.push(("bad", "issues found".into())),
                "ERROR" => flags.push(("bad", "unreadable".into())),
                _ => flags.push(("none", "not inspected".into())),
            }
            if s(&a, "status") == "excluded" {
                flags.push(("none", "left out of the show".into()));
            } else if good.len() as i64 >= want {
                flags.push(("good", format!("safe {}/{want}", good.len())));
            } else if held.is_empty() {
                flags.push(("bad", "on its source only".into()));
            } else {
                flags.push(("warn", format!("{} of {want} copies", good.len())));
            }
            if session.is_none() {
                flags.push(("info", "not in a session".into()));
            }
            let file = storage::readable(c, &a)?;
            let key = format!("a{id}-{}-{}", i(&a, "size").unwrap_or(0), i(&a, "mtime").unwrap_or(0));
            let pic = match (file, s(&a, "kind").as_str()) {
                (Some(file), "video") => Pic::Video { key, file, dur, clock: start },
                (Some(file), _) => Pic::Sound { key, file },
                (None, _) => Pic::None,
            };
            // where it is filed; one still only on its source, where it is on that
            let path = if held.is_empty() { [s(&a, "offload_label"), s(&a, "rel_path")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(": ") } else { s(&a, "dest_rel") };
            items.push(Item {
                what: "recording",
                chip: Some(s(&a, "type_code")).filter(|x| !x.is_empty()).unwrap_or_else(|| "RECORDING".into()),
                day,
                space_id: i(&a, "space_id"),
                session_id: i(&a, "session_id"),
                type_key: Some(s(&a, "type_name")).filter(|x| !x.is_empty()).unwrap_or_else(|| "Recordings of no type".into()),
                type_order: i(&a, "type_order").unwrap_or(900),
                when: s(&a, "rec_start"),
                name: s(&a, "file_name"),
                path,
                facts,
                flags,
                seconds: dur,
                bytes: i(&a, "size").unwrap_or(0),
                pic,
                thumbs: Vec::new(),
            });
        }
        if o.finished {
            for out in db::q(c, "SELECT * FROM outputs WHERE show_id=? AND kind='render' AND status='done' ORDER BY id", &[json!(show_id)])? {
                let Some(se) = i(&out, "session_id").and_then(|x| sessions.get(&x)) else { continue };
                if !in_scope(&s(se, "date"), i(se, "space_id")) {
                    continue;
                }
                let file = PathBuf::from(s(&out, "path"));
                let bytes = std::fs::metadata(&file).map(|m| m.len() as i64).unwrap_or(0);
                let dur = f(&out["detail"], "seconds").unwrap_or(0.0);
                let mut facts = vec![("Layout".to_string(), s(&out, "label")), ("Length".to_string(), hms(dur)), ("File".to_string(), size(bytes)), ("Made".to_string(), s(&out, "at").replace('T', " "))];
                if !with_session(&o.levels) {
                    facts.push(("Session".into(), session_words(se)));
                }
                let there = file.is_file();
                items.push(Item {
                    what: "finished",
                    chip: "FINISHED".into(),
                    day: s(se, "date"),
                    space_id: i(se, "space_id"),
                    session_id: i(se, "id"),
                    type_key: "Finished files".into(),
                    type_order: 950,
                    when: format!("{}T{}~", s(se, "date"), s(se, "start_time")),
                    name: file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                    path: rel(&s(&out, "path")),
                    facts,
                    flags: if there { vec![] } else { vec![("bad", "the file has gone".into())] },
                    seconds: dur,
                    bytes,
                    pic: if there { Pic::Video { key: format!("o{}-{bytes}", i(&out, "id").unwrap_or(0)), file, dur, clock: None } } else { Pic::None },
                    thumbs: Vec::new(),
                });
            }
        }
    }

    if content {
        let checks: HashMap<String, String> = crate::deckcheck::catalogue().as_array().cloned().unwrap_or_default().iter().map(|x| (s(x, "id"), s(x, "name"))).collect();
        for d in db::q(c, "SELECT * FROM decks WHERE show_id=? ORDER BY id", &[json!(show_id)])? {
            let session = i(&d, "session_id").and_then(|x| sessions.get(&x));
            let space = session.and_then(|x| i(x, "space_id")).or(i(&d, "space_id"));
            let day = session.map(|x| s(x, "date")).unwrap_or_default();
            if !in_scope(&day, space) {
                continue;
            }
            let cur = decks::current_version(c, &d)?;
            let count = db::must(c, "SELECT COUNT(*) n FROM deck_versions WHERE deck_id=?", &[d["id"].clone()], "count")?["n"].as_i64().unwrap_or(0);
            let media = s(&d, "kind") == "media";
            let v = cur.clone().unwrap_or(Value::Null);
            let m = &v["meta"];
            let mut facts: Vec<(String, String)> = Vec::new();
            let mut fact = |k: &str, val: String| {
                if !val.trim().is_empty() {
                    facts.push((k.to_string(), val));
                }
            };
            fact("File", [s(&v, "file_name"), size(i(&v, "size").unwrap_or(0))].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" \u{00b7} "));
            let slides = m["slides"].as_i64();
            let hidden = m["hidden"].as_array().map(|a| a.len()).unwrap_or(0);
            fact("Slides", [slides.map(|n| format!("{n}{}", if hidden > 0 { format!(" ({hidden} hidden)") } else { String::new() })).unwrap_or_default(), s(m, "aspect"), s(&v, "format")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" \u{00b7} "));
            fact("Version", if cur.is_some() { format!("{} of {count}, received {} ({})", i(&v, "version").unwrap_or(1), s(&v, "created_at").replace('T', " "), s(&v, "origin")) } else { String::new() });
            let state = if d["delivered_version_id"] == v["id"] && cur.is_some() { format!("delivered {}", s(&d, "delivered_at").replace('T', " ")) } else if i(&d, "approved_version_id").is_some() { "approved, not delivered".to_string() } else { "received, not approved".to_string() };
            fact("Status", state.clone());
            fact("Delivered to", s(&d, "delivered_path"));
            fact("Made with", [s(m, "app"), s(m, "app_version")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" "));
            let fonts: Vec<String> = m["fonts"].as_array().map(|a| a.iter().map(|x| s(x, "name")).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
            fact("Fonts", if fonts.is_empty() { String::new() } else { format!("{}{}", fonts.iter().take(8).cloned().collect::<Vec<_>>().join(", "), if fonts.len() > 8 { format!(" and {} more", fonts.len() - 8) } else { String::new() }) });
            let inside: Vec<&Value> = m["media"].as_array().map(|a| a.iter().filter(|x| matches!(s(x, "kind").as_str(), "video" | "audio")).collect()).unwrap_or_default();
            fact("Video and sound inside", if inside.is_empty() { String::new() } else { format!("{}, {}", plural(inside.len(), "file", "files"), size(inside.iter().map(|x| i(x, "size").unwrap_or(0)).sum())) });
            let web = m["web"].as_array().map(|a| a.len()).unwrap_or(0);
            fact("Online video", if web > 0 { plural(web, "link", "links") } else { String::new() });
            fact("Speaker notes", m["notes"].as_object().map(|n| n.len()).filter(|n| *n > 0).map(|n| plural(n, "slide", "slides")).unwrap_or_default());
            let outs = match i(&v, "id") {
                Some(vid) => db::q(c, "SELECT kind, path FROM deck_outputs WHERE version_id=? AND status='done' ORDER BY kind", &[json!(vid)])?,
                None => vec![],
            };
            let mut made: Vec<String> = outs.iter().map(|x| match s(x, "kind").as_str() { "optimised" => "optimised copy".to_string(), "pdf" => "PDF".to_string(), "notes" => "speaker notes".to_string(), "web" => "online video downloaded".to_string(), k => k.to_string() }).collect();
            made.dedup();
            fact("Made from it", made.join(", "));
            if o.checksums && !s(&v, "hash").is_empty() {
                fact("Checksum", format!("xxh64 {}", s(&v, "hash")));
            }
            if o.findings {
                if let Some(vid) = i(&v, "id") {
                    let found: Vec<String> = db::q(c, "SELECT check_id, COUNT(*) n FROM deck_findings WHERE version_id=? GROUP BY check_id ORDER BY check_id", &[json!(vid)])?
                        .iter().map(|x| format!("{} \u{00d7} {}", i(x, "n").unwrap_or(0), checks.get(&s(x, "check_id")).cloned().unwrap_or_else(|| s(x, "check_id").replace('_', " ")))).collect();
                    fact("Found", found.join("; "));
                }
            }
            if !o.levels.iter().any(|l| l == "space") {
                fact("Space", space.and_then(|x| spaces.get(&x)).map(|x| s(x, "name")).unwrap_or_default());
            }
            if !with_session(&o.levels) {
                fact("Session", session.map(|x| [session_words(x), s(x, "speakers")].iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join(" \u{2014} ")).unwrap_or_default());
            }
            fact("From", s(&v, "source_path"));
            fact("Note", s(&d, "notes"));
            let mut flags: Vec<(&'static str, String)> = Vec::new();
            match s(&v, "verdict").as_str() {
                "CLEAN" => flags.push(("good", "checks clean".into())),
                "CHECK" => flags.push(("warn", "to check".into())),
                "ISSUES" => flags.push(("bad", "issues found".into())),
                "ERROR" => flags.push(("bad", "unreadable".into())),
                _ if cur.is_some() => flags.push(("none", "not inspected".into())),
                _ => {}
            }
            if cur.is_none() {
                flags.push(("bad", "no stored version".into()));
            } else {
                flags.push(if state.starts_with("delivered") { ("good", "delivered".to_string()) } else if state.starts_with("approved") { ("info", "approved".to_string()) } else { ("warn", "not approved".to_string()) });
            }
            if session.is_none() {
                flags.push(("info", "not matched to a session".into()));
            }
            let file = decks::version_file(&v);
            let key = format!("v{}-{}", i(&v, "id").unwrap_or(0), s(&v, "hash"));
            let pdf = if s(&v, "format") == "pdf" { file.clone() } else { outs.iter().find(|x| s(x, "kind") == "pdf").map(|x| PathBuf::from(s(x, "path"))).filter(|p| p.is_file()) };
            let fmt = s(&v, "format");
            let pic = match file {
                Some(file) if fmt == "media" && probe::kind_of(&s(&v, "file_name")) == "audio" => Pic::Sound { key, file },
                Some(file) if fmt == "media" => {
                    let dur = probe::ffprobe(&file).ok().and_then(|raw| raw["format"]["duration"].as_str().and_then(|x| x.parse::<f64>().ok())).unwrap_or(0.0);
                    Pic::Video { key, file, dur, clock: None }
                }
                Some(file) => Pic::Deck { key, file, format: fmt, pdf, pages: slides.unwrap_or(0) },
                None => Pic::None,
            };
            items.push(Item {
                what: if media { "media" } else { "deck" },
                chip: if media { "MEDIA".into() } else { "DECK".into() },
                day: day.clone(),
                space_id: space,
                session_id: i(&d, "session_id"),
                type_key: if media { "Media to play".into() } else { "Presentations".into() },
                type_order: if media { 1010 } else { 1000 },
                when: session.map(|x| format!("{}T{}", s(x, "date"), s(x, "start_time"))).unwrap_or_default(),
                name: s(&d, "name"),
                path: s(&v, "stored_rel"),
                facts,
                flags,
                seconds: 0.0,
                bytes: i(&v, "size").unwrap_or(0),
                pic,
                thumbs: Vec::new(),
            });
        }
        if o.graphics {
            for g in db::q(c, "SELECT * FROM graphics WHERE show_id=? ORDER BY role, name, id", &[json!(show_id)])? {
                let session = i(&g, "session_id").and_then(|x| sessions.get(&x));
                let space = session.and_then(|x| i(x, "space_id")).or(i(&g, "space_id"));
                let day = session.map(|x| s(x, "date")).unwrap_or_default();
                if !in_scope(&day, space) {
                    continue;
                }
                let file = PathBuf::from(s(&g, "path"));
                let bytes = std::fs::metadata(&file).map(|m| m.len() as i64).unwrap_or(0);
                let role = s(&g, "role");
                let mut facts = vec![("Used as".to_string(), role.replace('_', " ")), ("Picture".to_string(), format!("{}\u{00d7}{}", i(&g, "width").unwrap_or(0), i(&g, "height").unwrap_or(0))), ("File".to_string(), size(bytes))];
                if let Some(d) = f(&g, "duration").filter(|d| *d > 0.0) {
                    facts.push(("Length".into(), hms(d)));
                }
                if !with_session(&o.levels) {
                    if let Some(se) = session {
                        facts.push(("Session".into(), session_words(se)));
                    }
                }
                if !s(&g, "note").is_empty() {
                    facts.push(("Note".into(), s(&g, "note")));
                }
                if g["superseded_by"].is_i64() {
                    facts.push(("Superseded".into(), format!("a later piece took its place{}; this one is kept", Some(s(&g, "superseded_at")).filter(|t| t.len() >= 10).map(|t| format!(" on {}", &t[..10])).unwrap_or_default())));
                }
                let there = file.is_file();
                items.push(Item {
                    what: "graphic",
                    chip: role.replace('_', " ").to_uppercase(),
                    day,
                    space_id: space,
                    session_id: i(&g, "session_id"),
                    type_key: "Artwork".into(),
                    type_order: 1020,
                    when: session.map(|x| format!("{}T{}~", s(x, "date"), s(x, "start_time"))).unwrap_or_default(),
                    name: s(&g, "name"),
                    path: rel(&s(&g, "path")),
                    facts,
                    flags: if there { vec![] } else { vec![("bad", "the file has gone".into())] },
                    seconds: 0.0,
                    bytes,
                    pic: if there { Pic::Image { key: format!("g{}-{bytes}", i(&g, "id").unwrap_or(0)), file } } else { Pic::None },
                    thumbs: Vec::new(),
                });
            }
        }
    }

    // sessions with nothing to show for them say so
    if o.empty_sessions {
        let mut order: Vec<&Value> = sessions.values().collect();
        order.sort_by_key(|x| (s(x, "date"), s(x, "start_time"), i(x, "id")));
        let mut lines = Vec::new();
        for se in order {
            let (sid, day, space) = (i(se, "id"), s(se, "date"), i(se, "space_id"));
            if !in_scope(&day, space) {
                continue;
            }
            let mut say = |state: &'static str, text: String| {
                lines.push(Item {
                    what: "line", chip: String::new(), day: day.clone(), space_id: space, session_id: sid, type_key: "Sessions with nothing".into(), type_order: 2000,
                    when: String::new(), name: text, path: String::new(), facts: vec![], flags: vec![(state, String::new())], seconds: 0.0, bytes: 0, pic: Pic::None, thumbs: vec![],
                });
            };
            // a session that was cancelled, or that the client asked not to have recorded, is owed nothing: it is
            // listed as what it is, with why
            if let Some(why) = crate::changes::off(se) {
                if !items.iter().any(|x| x.session_id == sid) {
                    say("info", crate::changes::words(c, se).unwrap_or_else(|| format!("This session: {why}.")));
                }
                continue;
            }
            if recs && i(se, "record").unwrap_or(1) != 0 && !items.iter().any(|x| x.what == "recording" && x.session_id == sid) {
                // a recording filed under another session may still run through this one
                let span = sort::session_span(se);
                let through = db::q(c, "SELECT file_name, rec_start, rec_end, session_id FROM assets WHERE show_id=? AND space_id IS ? AND kind IN ('video','audio') AND status NOT IN ('duplicate','excluded','replaced')", &[json!(show_id), json!(space)])?
                    .into_iter()
                    .find(|a| match (span, probe::parse_dt(&s(a, "rec_start")), probe::parse_dt(&s(a, "rec_end"))) {
                        (Some((sa, sb)), Some(ra), Some(rb)) => (rb.min(sb) - ra.max(sa)).num_seconds() >= 60,
                        _ => false,
                    });
                match through {
                    Some(a) => say("info", format!("Recorded in {}, which is listed under {}.", s(&a, "file_name"), i(&a, "session_id").and_then(|x| sessions.get(&x)).map(session_words).unwrap_or_else(|| "no session".into()))),
                    None => say("warn", "Nothing was recorded.".into()),
                }
            }
            if content && i(se, "deck_expected").unwrap_or(1) != 0 && !items.iter().any(|x| x.what == "deck" && x.session_id == sid) {
                say("warn", "No deck was received.".into());
            }
        }
        items.extend(lines);
    }
    Ok(Report { dates: db::show_dates(&show), show, opts: o.clone(), items, spaces, sessions })
}

// ---------------------------------------------------------------- the order it is in

fn key_of(r: &Report, level: &str, it: &Item) -> (String, String) {
    match level {
        "day" => (if it.day.is_empty() { "9999".into() } else { it.day.clone() }, it.day.clone()),
        "space" => match it.space_id.and_then(|x| r.spaces.get(&x)) {
            Some(sp) => (format!("{:06}{}", i(sp, "sort_order").unwrap_or(0) + 1000, s(sp, "name").to_lowercase()), it.space_id.unwrap_or(0).to_string()),
            None => ("~".into(), String::new()),
        },
        "session" => match it.session_id.and_then(|x| r.sessions.get(&x)) {
            Some(se) => (format!("{}T{}#{:08}", s(se, "date"), s(se, "start_time"), i(se, "id").unwrap_or(0)), it.session_id.unwrap_or(0).to_string()),
            None => ("~".into(), String::new()),
        },
        _ => (format!("{:05}{}", it.type_order, it.type_key), it.type_key.clone()),
    }
}

fn title_of(r: &Report, level: &str, key: &str) -> (String, String) {
    let id = key.parse::<i64>().ok();
    match level {
        "day" if key.is_empty() => ("No date".into(), String::new()),
        "day" => (match r.dates.iter().position(|d| d == key) { Some(n) => format!("Day {} \u{00b7} {}", n + 1, day_words(key)), None => day_words(key) }, String::new()),
        "space" => (id.and_then(|x| r.spaces.get(&x)).map(|x| s(x, "name")).unwrap_or_else(|| "No space".into()), String::new()),
        "session" => match id.and_then(|x| r.sessions.get(&x)) {
            Some(se) => (session_words(se), s(se, "speakers")),
            None => ("Not in a session".into(), String::new()),
        },
        _ => (key.to_string(), String::new()),
    }
}

fn split(r: &Report, levels: &[String], mut idx: Vec<usize>) -> (Vec<usize>, Vec<Group>) {
    let Some(level) = levels.first() else {
        // lines first, then by time, then by name
        idx.sort_by(|a, b| {
            let (x, y) = (&r.items[*a], &r.items[*b]);
            (x.what != "line", &x.when, x.type_order, &x.name).cmp(&(y.what != "line", &y.when, y.type_order, &y.name))
        });
        return (idx, Vec::new());
    };
    let mut buckets: Vec<(String, String, Vec<usize>)> = Vec::new();
    for n in idx {
        let (order, key) = key_of(r, level, &r.items[n]);
        match buckets.iter_mut().find(|b| b.1 == key) {
            Some(b) => b.2.push(n),
            None => buckets.push((order, key, vec![n])),
        }
    }
    buckets.sort_by(|a, b| a.0.cmp(&b.0));
    let groups = buckets
        .into_iter()
        .map(|(_, key, members)| {
            let (title, sub) = title_of(r, level, &key);
            let (items, groups) = split(r, &levels[1..], members);
            Group { level: level.clone(), title, sub, items, groups }
        })
        .collect();
    (Vec::new(), groups)
}

/// The report's items in the order and under the headings its levels give. With no
/// levels there is one group without a heading.
pub fn tree(r: &Report) -> Vec<Group> {
    let all: Vec<usize> = (0..r.items.len()).collect();
    let (items, groups) = split(r, &r.opts.levels, all);
    if r.opts.levels.is_empty() {
        vec![Group { level: String::new(), title: String::new(), sub: String::new(), items, groups: Vec::new() }]
    } else {
        groups
    }
}

#[derive(Default, Clone)]
pub struct Stats {
    pub recordings: usize,
    pub decks: usize,
    pub media: usize,
    pub graphics: usize,
    pub finished: usize,
    pub seconds: f64,
    pub bytes: i64,
    pub lines: usize,
}

fn add(st: &mut Stats, it: &Item) {
    match it.what {
        "recording" => st.recordings += 1,
        "deck" => st.decks += 1,
        "media" => st.media += 1,
        "graphic" => st.graphics += 1,
        "finished" => st.finished += 1,
        _ => st.lines += 1,
    }
    if it.what == "recording" {
        st.seconds += it.seconds;
    }
    st.bytes += it.bytes;
}

pub fn stats(r: &Report, g: &Group) -> Stats {
    let mut st = Stats::default();
    for n in &g.items {
        add(&mut st, &r.items[*n]);
    }
    for sub in &g.groups {
        let x = stats(r, sub);
        st.recordings += x.recordings;
        st.decks += x.decks;
        st.media += x.media;
        st.graphics += x.graphics;
        st.finished += x.finished;
        st.seconds += x.seconds;
        st.bytes += x.bytes;
        st.lines += x.lines;
    }
    st
}

pub fn stat_words(st: &Stats) -> String {
    let mut out = Vec::new();
    for (n, one, many) in [(st.recordings, "recording", "recordings"), (st.decks, "deck", "decks"), (st.media, "media file", "media files"), (st.graphics, "piece of artwork", "pieces of artwork"), (st.finished, "finished file", "finished files")] {
        if n > 0 {
            out.push(plural(n, one, many));
        }
    }
    if st.seconds > 0.0 {
        out.push(hms(st.seconds));
    }
    if st.bytes > 0 {
        out.push(size(st.bytes));
    }
    out.join(" \u{00b7} ")
}

/// The headings and counts of a report, without the things themselves: what the page
/// shows before one is made.
pub fn outline(r: &Report) -> Value {
    fn walk(r: &Report, g: &Group) -> Value {
        let st = stats(r, g);
        json!({"level": g.level, "title": g.title, "sub": g.sub, "words": stat_words(&st), "nothing": st.lines, "groups": g.groups.iter().map(|x| walk(r, x)).collect::<Vec<_>>()})
    }
    let groups = tree(r);
    let mut all = Stats::default();
    for it in &r.items {
        add(&mut all, it);
    }
    let warn = r.items.iter().filter(|x| x.what == "line" && x.flags.first().map(|f| f.0) == Some("warn")).count();
    json!({"title": r.opts.title, "words": stat_words(&all), "items": r.items.iter().filter(|x| x.what != "line").count(), "nothing": warn, "groups": groups.iter().map(|g| walk(r, g)).collect::<Vec<_>>()})
}

// ---------------------------------------------------------------- pictures

/// Run a tool, giving up after `limit` seconds or when the job is stopped.
fn run_limited(ctx: &Ctx, job: i64, cmd: &mut Command, limit: u64) -> bool {
    let Ok(mut child) = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false };
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) if started.elapsed().as_secs() >= limit || ctx.cancelled(job) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(40)),
            Err(_) => return false,
        }
    }
}

/// How far through a recording each of `n` pictures is taken.
pub fn fractions(n: usize) -> Vec<f64> {
    match n {
        0 | 1 => vec![0.5],
        n => (0..n).map(|k| 0.1 + 0.8 * k as f64 / (n - 1) as f64).collect(),
    }
}

const WIDTH: i64 = 480;

fn ffmpeg_to_jpeg(ctx: &Ctx, job: i64, before: &[String], input: &Path, filter: &str, out: &Path) -> bool {
    let Ok(mut cmd) = crate::tool_cmd("ffmpeg") else { return false };
    cmd.args(["-v", "error"]).args(before).arg("-i").arg(input).args(["-frames:v", "1", "-an", "-vf", filter, "-pix_fmt", "yuvj420p", "-q:v", "5", "-y"]).arg(out);
    run_limited(ctx, job, &mut cmd, 120) && out.is_file()
}

fn read_thumb(path: &Path, label: String, wide: bool) -> Option<Thumb> {
    let data = std::fs::read(path).ok().filter(|d| !d.is_empty())?;
    let mime = if path.extension().map(|e| e == "png").unwrap_or(false) { "image/png" } else { "image/jpeg" };
    Some(Thumb { label, mime, data, wide })
}

/// The pictures of one item, made once and kept under the data folder.
pub fn pictures(ctx: &Ctx, job: i64, pic: &Pic, n: usize) -> Vec<Thumb> {
    let dir = ctx.data_dir.join("thumbs");
    let _ = std::fs::create_dir_all(&dir);
    let scale = format!("scale={WIDTH}:-2:flags=bicubic,setsar=1");
    match pic {
        Pic::None => Vec::new(),
        Pic::Video { key, file, dur, clock } => {
            let at: Vec<f64> = if *dur > 0.0 { fractions(n).iter().map(|x| x * dur).collect() } else { vec![0.0] };
            let total = at.len();
            at.iter()
                .enumerate()
                .filter_map(|(k, t)| {
                    let out = dir.join(format!("{key}-{}of{total}.jpg", k + 1));
                    if !out.is_file() && !ffmpeg_to_jpeg(ctx, job, &["-ss".to_string(), format!("{t:.3}")], file, &scale, &out) {
                        return None;
                    }
                    let label = match clock {
                        Some(c) => (*c + Duration::milliseconds((t * 1000.0) as i64)).format("%H:%M:%S").to_string(),
                        None => hms(*t),
                    };
                    read_thumb(&out, label, false)
                })
                .collect()
        }
        Pic::Sound { key, file } => {
            let out = dir.join(format!("{key}-wave.png"));
            if !out.is_file() {
                let Ok(mut cmd) = crate::tool_cmd("ffmpeg") else { return Vec::new() };
                cmd.args(["-v", "error", "-i"]).arg(file).args(["-filter_complex", "[0:a:0]aformat=channel_layouts=mono,showwavespic=s=1200x150:colors=0x2f6fb3[v]", "-map", "[v]", "-frames:v", "1", "-y"]).arg(&out);
                if !run_limited(ctx, job, &mut cmd, 300) {
                    return Vec::new();
                }
            }
            read_thumb(&out, "its sound, start to end".into(), true).into_iter().collect()
        }
        Pic::Image { key, file } => {
            let out = dir.join(format!("{key}.jpg"));
            if !out.is_file() {
                // on grey, so that artwork with a hole in it shows its shape
                let Ok(mut cmd) = crate::tool_cmd("ffmpeg") else { return Vec::new() };
                cmd.args(["-v", "error", "-f", "lavfi", "-i", "color=0x8a8f98:s=480x270", "-i"]).arg(file)
                    .args(["-filter_complex", "[1:v]scale=480:270:force_original_aspect_ratio=decrease[fg];[0:v][fg]overlay=(W-w)/2:(H-h)/2:format=auto", "-frames:v", "1", "-pix_fmt", "yuvj420p", "-q:v", "5", "-y"]).arg(&out);
                if !run_limited(ctx, job, &mut cmd, 60) {
                    return Vec::new();
                }
            }
            read_thumb(&out, String::new(), false).into_iter().collect()
        }
        Pic::Deck { key, file, format, pdf, pages } => {
            // a PDF of it shows any page; else the picture the deck carries of itself; else what this computer's own preview makes of it
            if let (Some(pdf), Some(tool)) = (pdf, crate::tool("pdftoppm")) {
                let count = if *pages > 0 { *pages } else { pdf_pages(pdf).unwrap_or(1) };
                let mut want: Vec<i64> = fractions(n).iter().map(|x| if n == 1 { 1 } else { (((x - 0.1) / 0.8) * (count - 1) as f64).round() as i64 + 1 }).collect();
                want.dedup();
                let word = if format == "pdf" { "page" } else { "slide" };
                let got: Vec<Thumb> = want
                    .iter()
                    .filter_map(|p| {
                        let stem = dir.join(format!("{key}-p{p}"));
                        let out = stem.with_extension("jpg");
                        if !out.is_file() {
                            let mut cmd = Command::new(&tool);
                            cmd.args(["-jpeg", "-singlefile", "-scale-to-x", &WIDTH.to_string(), "-scale-to-y", "-1", "-f", &p.to_string(), "-l", &p.to_string()]).arg(pdf).arg(&stem);
                            if !run_limited(ctx, job, &mut cmd, 60) {
                                return None;
                            }
                        }
                        read_thumb(&out, format!("{word} {p} of {count}"), false)
                    })
                    .collect();
                if !got.is_empty() {
                    return got;
                }
            }
            let out = dir.join(format!("{key}-first.jpg"));
            if out.is_file() {
                return read_thumb(&out, "first slide".into(), false).into_iter().collect();
            }
            let raw = dir.join(format!("{key}-raw"));
            let inside = match format.as_str() {
                "pptx" => vec!["docProps/thumbnail.jpeg", "docProps/thumbnail.jpg", "docProps/thumbnail.png"],
                "keynote" => vec!["preview.jpg", "QuickLook/Thumbnail.jpg"],
                "odp" => vec!["Thumbnails/thumbnail.png"],
                _ => vec![],
            };
            let mut have = false;
            let gave_up = dir.join(format!("{key}-nopicture"));
            if gave_up.is_file() {
                return Vec::new();
            }
            if let Ok(mut z) = pptx::open(file) {
                let names = pptx::names(&z);
                if let Some(part) = inside.iter().find(|p| names.iter().any(|n| n == *p)) {
                    have = pptx::extract(&mut z, part, &raw).is_ok();
                }
            }
            if !have && cfg!(target_os = "macos") && Path::new("/usr/bin/qlmanage").is_file() {
                let tmp = dir.join(format!("{key}-ql"));
                let _ = std::fs::create_dir_all(&tmp);
                let mut cmd = Command::new("/usr/bin/qlmanage");
                cmd.args(["-t", "-s", "960", "-o"]).arg(&tmp).arg(file);
                if run_limited(ctx, job, &mut cmd, 20) {
                    if let Some(png) = std::fs::read_dir(&tmp).ok().and_then(|rd| rd.flatten().map(|e| e.path()).find(|p| p.extension().map(|e| e == "png").unwrap_or(false))) {
                        have = std::fs::rename(&png, &raw).is_ok() || std::fs::copy(&png, &raw).is_ok();
                    }
                }
                let _ = std::fs::remove_dir_all(&tmp);
            }
            let done = have && ffmpeg_to_jpeg(ctx, job, &[], &raw, &scale, &out);
            let _ = std::fs::remove_file(&raw);
            if !done && !ctx.cancelled(job) {
                let _ = std::fs::write(&gave_up, b"");
            }
            if done { read_thumb(&out, "first slide".into(), false).into_iter().collect() } else { Vec::new() }
        }
    }
}

fn pdf_pages(pdf: &Path) -> Option<i64> {
    let out = crate::tool_cmd("pdfinfo").ok()?.arg(pdf).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| l.strip_prefix("Pages:").and_then(|n| n.trim().parse().ok()))
}

// ---------------------------------------------------------------- the page

const CSS: &str = r#"
:root { --ink:#16181d; --dim:#5a616d; --line:#d7dbe2; --band:#eef1f5; --accent:#1f4e8c; --good:#1d7a46; --warn:#9a5700; --bad:#b3261e; }
* { box-sizing: border-box; }
html { font: 9.5pt/1.35 -apple-system, "Segoe UI", "Helvetica Neue", Helvetica, Arial, sans-serif; color: var(--ink); -webkit-print-color-adjust: exact; print-color-adjust: exact; }
body { margin: 0 auto; max-width: 281mm; padding: 9mm; background: #fff; }
@media print { body { max-width: none; padding: 0; } }
.cover { margin-bottom: 6mm; }
.kind { letter-spacing: .14em; font-size: 8pt; color: var(--accent); font-weight: 700; text-transform: uppercase; }
h1 { font-size: 22pt; line-height: 1.15; margin: 1.5mm 0 1mm; }
.title { font-size: 12pt; font-weight: 600; }
.meta { color: var(--dim); margin-top: 1mm; }
table { border-collapse: collapse; width: 100%; margin: 3mm 0 5mm; font-size: 8.5pt; }
th { text-align: left; font-weight: 600; color: var(--dim); border-bottom: 1px solid var(--ink); padding: 1mm 2mm; }
td { border-bottom: 1px solid var(--line); padding: 1mm 2mm; vertical-align: top; }
td.n, th.n { text-align: right; font-variant-numeric: tabular-nums; white-space: nowrap; }
tr.total td { font-weight: 650; border-bottom: 0; border-top: 1px solid var(--ink); }
td.in1 { padding-left: 7mm; color: var(--dim); }
.cover h6 { font-size: 9.5pt; margin: 4mm 0 0; }
h2, h3, h4, h5 { break-after: avoid; display: flex; justify-content: space-between; align-items: baseline; gap: 4mm; }
h2 { font-size: 13.5pt; margin: 0 0 2mm; padding: 2mm 3mm; background: var(--ink); color: #fff; }
h3 { font-size: 11.5pt; margin: 4mm 0 1.5mm; padding: 1.2mm 3mm; background: var(--band); border-left: 3px solid var(--accent); }
h4 { font-size: 10pt; margin: 3.5mm 0 0; padding-bottom: .8mm; border-bottom: 1px solid var(--ink); }
h5 { font-size: 9pt; margin: 3mm 0 0; color: var(--accent); text-transform: uppercase; letter-spacing: .06em; }
.who { font-weight: 400; color: var(--dim); }
h2 .who { color: #cfd5de; }
.count { font-weight: 400; font-size: 8pt; opacity: .85; white-space: nowrap; }
section.top { break-before: page; }
section.top + section.top { margin-top: 8mm; }
.item { display: grid; grid-template-columns: var(--tw) 1fr; gap: 4mm; padding: 2.5mm 0; border-bottom: 1px solid var(--line); break-inside: avoid; }
.thumbs { display: grid; grid-template-columns: repeat(var(--n), 1fr); gap: 1.5mm; align-content: start; }
.thumbs figure { margin: 0; }
.thumbs figure.wide { grid-column: 1 / -1; }
.thumbs img { width: 100%; display: block; background: #15171b; border: 1px solid var(--line); }
.thumbs figure.wide img { background: #fff; height: 17mm; }
.thumbs figcaption { font: 7pt ui-monospace, Menlo, Consolas, monospace; color: var(--dim); margin-top: .5mm; }
.nopic { grid-column: 1 / -1; border: 1px dashed var(--line); color: var(--dim); display: flex; align-items: center; justify-content: center; min-height: 16mm; font-size: 8pt; }
.name { font-weight: 650; font-size: 10.5pt; word-break: break-word; }
.chip { display: inline-block; font-size: 7pt; font-weight: 700; letter-spacing: .06em; padding: .3mm 1.6mm; border: 1px solid var(--ink); border-radius: 1mm; margin-right: 1.5mm; vertical-align: 1px; white-space: nowrap; }
.path { font: 7.5pt ui-monospace, Menlo, Consolas, monospace; color: var(--dim); word-break: break-all; margin: .6mm 0 1.2mm; }
.flag { display: inline-block; font-size: 7.5pt; padding: .1mm 1.8mm; border-radius: 3mm; margin: 0 1mm 1mm 0; border: 1px solid; }
.good { color: var(--good); } .warn { color: var(--warn); } .bad { color: var(--bad); } .info { color: var(--accent); } .none { color: var(--dim); }
dl { display: grid; grid-template-columns: max-content 1fr max-content 1fr; gap: .3mm 3mm; margin: 0; font-size: 8pt; }
dt { color: var(--dim); } dd { margin: 0; word-break: break-word; }
dt.w { grid-column: 1; } dd.w { grid-column: 2 / -1; }
.thumbs figure.solo { grid-column: span 2; }
.tiles { display: grid; grid-template-columns: repeat(4, 1fr); gap: 3mm 3mm; padding: 2.5mm 0; border-bottom: 1px solid var(--line); }
.tile { margin: 0; break-inside: avoid; min-width: 0; }
.tile img, .tile .nopic { width: 100%; aspect-ratio: 16 / 9; object-fit: contain; display: block; border: 1px solid var(--line); background: #8a8f98; }
.tile .nopic { background: none; min-height: 0; }
.tile .name { font-size: 8pt; margin-top: 1mm; }
.tile .path { font-size: 6.5pt; margin: .3mm 0; }
.tile .facts { font-size: 7pt; color: var(--dim); }
.line { padding: 1.2mm 3mm; margin: 1.5mm 0; font-size: 8.5pt; border-left: 3px solid var(--line); background: #f7f8fa; break-inside: avoid; color: var(--ink); }
.line.warn { border-color: var(--warn); } .line.bad { border-color: var(--bad); } .line.info { color: var(--dim); }
"#;

fn item_html(it: &Item, n: usize, out: &mut String) {
    if it.what == "line" {
        out.push_str(&format!("<div class=\"line {}\">{}</div>\n", it.flags.first().map(|f| f.0).unwrap_or("info"), esc(&it.name)));
        return;
    }
    out.push_str("<article class=\"item\"><div class=\"thumbs\">");
    if it.thumbs.is_empty() {
        out.push_str(&format!("<div class=\"nopic\">{}</div>", if matches!(it.pic, Pic::None) { "no copy of it could be read for a picture" } else { "no picture could be made of it" }));
    }
    let solo = it.thumbs.len() == 1 && n >= 3;
    for t in it.thumbs.iter().take(n.max(1)) {
        out.push_str(&format!("<figure{}><img alt=\"\" src=\"data:{};base64,{}\">{}</figure>", if t.wide { " class=\"wide\"" } else if solo { " class=\"solo\"" } else { "" }, t.mime, b64(&t.data),
                              if t.label.is_empty() { String::new() } else { format!("<figcaption>{}</figcaption>", esc(&t.label)) }));
    }
    out.push_str("</div><div class=\"body\"><div class=\"name\">");
    if !it.chip.is_empty() {
        out.push_str(&format!("<span class=\"chip\">{}</span>", esc(&it.chip)));
    }
    out.push_str(&esc(&it.name));
    out.push_str("</div>");
    if !it.path.is_empty() {
        out.push_str(&format!("<div class=\"path\">{}</div>", esc(&it.path)));
    }
    if !it.flags.is_empty() {
        out.push_str("<div class=\"flags\">");
        for (state, text) in &it.flags {
            out.push_str(&format!("<span class=\"flag {state}\">{}</span>", esc(text)));
        }
        out.push_str("</div>");
    }
    // short facts sit two to a line; a long one has a line to itself
    let long = match n { 0..=2 => 44, 3 => 30, _ => 0 };
    out.push_str("<dl>");
    for (k, v) in &it.facts {
        let wide = v.chars().count() > long || matches!(k.as_str(), "From" | "Found" | "Note" | "Checksum" | "Colour findings");
        let c = if wide { " class=\"w\"" } else { "" };
        out.push_str(&format!("<dt{c}>{}</dt><dd{c}>{}</dd>", esc(k), esc(v)));
    }
    out.push_str("</dl></div></article>\n");
}

/// A piece of artwork as one tile of a sheet.
fn tile_html(it: &Item, out: &mut String) {
    out.push_str("<figure class=\"tile\">");
    match it.thumbs.first() {
        Some(t) => out.push_str(&format!("<img alt=\"\" src=\"data:{};base64,{}\">", t.mime, b64(&t.data))),
        None => out.push_str("<div class=\"nopic\">no picture</div>"),
    }
    out.push_str(&format!("<figcaption><div class=\"name\"><span class=\"chip\">{}</span>{}</div><div class=\"path\">{}</div><div class=\"facts\">{}{}</div></figcaption></figure>",
                          esc(&it.chip), esc(&it.name), esc(&it.path),
                          esc(&it.facts.iter().filter(|f| f.0 != "Used as" && f.0 != "Note").map(|f| if f.0 == "Session" || f.0 == "Length" { format!("{}: {}", f.0.to_lowercase(), f.1) } else { f.1.clone() }).collect::<Vec<_>>().join(" \u{00b7} ")),
                          it.flags.iter().map(|f| format!(" <span class=\"{}\">{}</span>", f.0, esc(&f.1))).collect::<String>()));
}

fn group_html(r: &Report, g: &Group, depth: usize, out: &mut String) {
    let tag = ["h2", "h3", "h4", "h5"][depth.min(3)];
    if depth == 0 {
        out.push_str("<section class=\"top\">");
    }
    if !g.title.is_empty() {
        let st = stats(r, g);
        out.push_str(&format!("<{tag}><span>{}{}</span><span class=\"count\">{}</span></{tag}>\n", esc(&g.title), if g.sub.is_empty() { String::new() } else { format!(" <span class=\"who\">{}</span>", esc(&g.sub)) }, esc(&stat_words(&st))));
    }
    // artwork that follows artwork sits in one sheet of tiles
    let mut sheet = false;
    for n in &g.items {
        let it = &r.items[*n];
        if (it.what == "graphic") != sheet {
            sheet = !sheet;
            out.push_str(if sheet { "<div class=\"tiles\">" } else { "</div>\n" });
        }
        if sheet {
            tile_html(it, out);
        } else {
            item_html(it, r.opts.frames, out);
        }
    }
    if sheet {
        out.push_str("</div>\n");
    }
    for sub in &g.groups {
        group_html(r, sub, depth + 1, out);
    }
    if depth == 0 {
        out.push_str("</section>\n");
    }
}

fn scope_words(r: &Report) -> String {
    let o = &r.opts;
    let order = if o.levels.is_empty() { "In one list, by time.".to_string() } else { format!("Ordered by {}.", o.levels.join(", then ")) };
    let days = if o.days.is_empty() { "Every day.".to_string() } else { format!("{}.", o.days.iter().map(|d| day_words(d)).collect::<Vec<_>>().join("; ")) };
    let spaces = if o.spaces.is_empty() { "Every space.".to_string() } else { format!("{}.", o.spaces.iter().filter_map(|x| r.spaces.get(x)).map(|x| s(x, "name")).collect::<Vec<_>>().join(", ")) };
    [order, days, spaces].join(" ")
}

/// The whole report as one page.
pub fn html(r: &Report, groups: &[Group], made: &str) -> String {
    let o = &r.opts;
    let kind = KINDS.iter().find(|k| k.0 == o.kind).map(|k| k.1).unwrap_or("Report");
    let show = s(&r.show, "name");
    let tw = match o.frames { 1 => "22%", 2 => "40%", 3 => "55%", 4 => "60%", _ => "64%" };
    let foot = format!("{show} \u{2014} {}", o.title).replace('\\', "\\\\").replace('"', "\\\"");
    let mut out = String::new();
    out.push_str("<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    out.push_str(&format!("<title>{} \u{2014} {}</title>\n<style>{CSS}", esc(&show), esc(&o.title)));
    out.push_str(&format!(
        ".item {{ --tw: {tw}; }} .thumbs {{ --n: {}; }}\n@page {{ size: A4 landscape; margin: 11mm 10mm 14mm; @bottom-left {{ content: \"{foot}\"; font: 7pt -apple-system, Helvetica, Arial, sans-serif; color: #5a616d; }} @bottom-right {{ content: \"Page \" counter(page) \" of \" counter(pages); font: 7pt -apple-system, Helvetica, Arial, sans-serif; color: #5a616d; }} }}\n</style></head><body>\n",
        o.frames
    ));
    // the cover: what this is, what is in it, and what to look at
    let dates = match (r.dates.first(), r.dates.last()) {
        (Some(a), Some(b)) if a != b => format!("{} to {}", day_words(a), day_words(b)),
        (Some(a), _) => day_words(a),
        _ => String::new(),
    };
    out.push_str(&format!("<header class=\"cover\"><div class=\"kind\">{} report</div><h1>{}</h1><div class=\"title\">{}</div>", esc(kind), esc(&show), esc(&o.title)));
    out.push_str(&format!("<div class=\"meta\">{}</div><div class=\"meta\">{} Made {} by Wyvern {}.</div>", esc(&[s(&r.show, "venue"), dates].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" \u{00b7} ")), esc(&scope_words(r)), esc(made), env!("CARGO_PKG_VERSION")));
    let mut all = Stats::default();
    for it in &r.items {
        add(&mut all, it);
    }
    let cols: Vec<(&str, fn(&Stats) -> String)> = vec![
        ("Recordings", |x| if x.recordings > 0 { x.recordings.to_string() } else { String::new() }),
        ("Length", |x| if x.seconds > 0.0 { hms(x.seconds) } else { String::new() }),
        ("Decks", |x| if x.decks > 0 { x.decks.to_string() } else { String::new() }),
        ("Media", |x| if x.media > 0 { x.media.to_string() } else { String::new() }),
        ("Artwork", |x| if x.graphics > 0 { x.graphics.to_string() } else { String::new() }),
        ("Finished", |x| if x.finished > 0 { x.finished.to_string() } else { String::new() }),
        ("Size", |x| if x.bytes > 0 { size(x.bytes) } else { String::new() }),
    ];
    let cols: Vec<&(&str, fn(&Stats) -> String)> = cols.iter().filter(|c| !c.1(&all).is_empty()).collect();
    out.push_str("<table><thead><tr><th>In this report</th>");
    for c in &cols {
        out.push_str(&format!("<th class=\"n\">{}</th>", c.0));
    }
    out.push_str("</tr></thead><tbody>");
    for g in groups.iter().filter(|g| !g.title.is_empty()) {
        let st = stats(r, g);
        out.push_str(&format!("<tr><td>{}</td>{}</tr>", esc(&g.title), cols.iter().map(|c| format!("<td class=\"n\">{}</td>", c.1(&st))).collect::<String>()));
        if groups.len() <= 8 {
            for sub in &g.groups {
                if sub.level == "session" {
                    continue;
                }
                let st = stats(r, sub);
                out.push_str(&format!("<tr><td class=\"in1\">{}</td>{}</tr>", esc(&sub.title), cols.iter().map(|c| format!("<td class=\"n\">{}</td>", c.1(&st))).collect::<String>()));
            }
        }
    }
    out.push_str(&format!("<tr class=\"total\"><td>All of it</td>{}</tr></tbody></table>", cols.iter().map(|c| format!("<td class=\"n\">{}</td>", c.1(&all))).collect::<String>()));
    // what wants looking at: sessions with nothing, and anything that failed a check or is not safe
    let mut look: Vec<(String, String, String, String, &str)> = Vec::new();
    for it in &r.items {
        let se = it.session_id.and_then(|x| r.sessions.get(&x));
        let when = se.map(|x| format!("{} {}", s(x, "date"), hhmm(&s(x, "start_time")))).unwrap_or_else(|| it.when.replace('T', " ").chars().take(16).collect());
        let space = it.space_id.and_then(|x| r.spaces.get(&x)).map(|x| s(x, "name")).unwrap_or_default();
        if it.what == "line" {
            if it.flags.first().map(|f| f.0) == Some("warn") {
                look.push((when, space, se.map(|x| s(x, "title")).unwrap_or_default(), it.name.clone(), "warn"));
            }
        } else {
            let bad: Vec<String> = it.flags.iter().filter(|f| f.0 == "bad").map(|f| f.1.clone()).collect();
            if !bad.is_empty() {
                look.push((when, space, it.name.clone(), bad.join(", "), "bad"));
            }
        }
    }
    look.sort();
    if !look.is_empty() {
        out.push_str(&format!("<h6>To look at ({})</h6><table><thead><tr><th>When</th><th>Space</th><th>Session or file</th><th>What</th></tr></thead><tbody>", look.len()));
        for (when, space, what, text, state) in &look {
            out.push_str(&format!("<tr><td class=\"n\" style=\"text-align:left\">{}</td><td>{}</td><td>{}</td><td class=\"{state}\">{}</td></tr>", esc(when), esc(space), esc(what), esc(text)));
        }
        out.push_str("</tbody></table>");
    }
    out.push_str("</header>\n");
    for g in groups {
        group_html(r, g, 0, &mut out);
    }
    out.push_str("</body></html>\n");
    out
}

/// The same rows as a table: one line a thing, a column for everything known of any.
pub fn csv(r: &Report, groups: &[Group]) -> Result<Vec<u8>> {
    fn flat(g: &Group, out: &mut Vec<usize>) {
        out.extend(&g.items);
        for sub in &g.groups {
            flat(sub, out);
        }
    }
    let mut order = Vec::new();
    for g in groups {
        flat(g, &mut order);
    }
    let mut labels: Vec<String> = Vec::new();
    for n in &order {
        for (k, _) in &r.items[*n].facts {
            if !labels.contains(k) {
                labels.push(k.clone());
            }
        }
    }
    let mut w = ::csv::Writer::from_writer(Vec::new());
    let mut head: Vec<String> = ["Kind", "Type", "Day", "Space", "Session start", "Session", "Speakers", "Name", "Path", "State"].iter().map(|x| x.to_string()).collect();
    // no two columns of one name: a fact named as a fixed column is that thing in full
    let fixed = head.clone();
    head.extend(labels.iter().map(|l| if fixed.contains(l) { format!("{l} in full") } else { l.clone() }));
    w.write_record(&head)?;
    for n in order {
        let it = &r.items[n];
        let se = it.session_id.and_then(|x| r.sessions.get(&x));
        let mut row = vec![
            if it.what == "line" { "nothing".to_string() } else { it.what.to_string() }, it.chip.clone(), it.day.clone(),
            it.space_id.and_then(|x| r.spaces.get(&x)).map(|x| s(x, "name")).unwrap_or_default(),
            se.map(|x| hhmm(&s(x, "start_time"))).unwrap_or_default(), se.map(|x| s(x, "title")).unwrap_or_default(), se.map(|x| s(x, "speakers")).unwrap_or_default(),
            it.name.clone(), it.path.clone(), it.flags.iter().map(|f| f.1.clone()).filter(|x| !x.is_empty()).collect::<Vec<_>>().join("; "),
        ];
        for l in &labels {
            row.push(it.facts.iter().find(|(k, _)| k == l).map(|x| x.1.clone()).unwrap_or_default());
        }
        w.write_record(&row)?;
    }
    w.into_inner().map_err(|e| anyhow!("{e}"))
}

// ---------------------------------------------------------------- the PDF

/// A Chromium browser on this computer to print the page with: the one named, or the
/// first found.
pub fn browser(named: &str) -> Option<PathBuf> {
    if !named.trim().is_empty() {
        let p = PathBuf::from(named.trim());
        return p.is_file().then_some(p);
    }
    let mut places: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        for app in ["Google Chrome.app/Contents/MacOS/Google Chrome", "Chromium.app/Contents/MacOS/Chromium", "Microsoft Edge.app/Contents/MacOS/Microsoft Edge", "Brave Browser.app/Contents/MacOS/Brave Browser"] {
            places.push(Path::new("/Applications").join(app));
            if let Some(h) = dirs::home_dir() {
                places.push(h.join("Applications").join(app));
            }
        }
    } else if cfg!(windows) {
        for base in ["C:\\Program Files", "C:\\Program Files (x86)"] {
            places.push(Path::new(base).join("Google\\Chrome\\Application\\chrome.exe"));
            places.push(Path::new(base).join("Microsoft\\Edge\\Application\\msedge.exe"));
        }
    } else {
        for name in ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "microsoft-edge", "brave-browser"] {
            places.extend(crate::tool(name));
        }
    }
    places.into_iter().find(|p| p.is_file())
}

/// Print the page to a PDF with a browser that has no window and a profile of its own.
pub fn print_pdf(ctx: &Ctx, job: i64, with: &Path, page: &Path, pdf: &Path) -> Result<()> {
    let profile = ctx.data_dir.join("browser-profile");
    std::fs::create_dir_all(&profile)?;
    let _ = crate::keep::aside(pdf);
    let mut cmd = Command::new(with);
    cmd.args(["--headless", "--disable-gpu", "--no-first-run", "--no-default-browser-check", "--disable-extensions", "--no-pdf-header-footer"])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(format!("--print-to-pdf={}", pdf.display()))
        .arg(crate::timeline::file_url(page, ""));
    let ok = run_limited(ctx, job, &mut cmd, 600);
    if !pdf.is_file() || std::fs::metadata(pdf).map(|m| m.len() == 0).unwrap_or(true) {
        bail!("{} did not print the page{}", with.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), if ok { "" } else { " (it stopped, or took more than ten minutes)" });
    }
    Ok(())
}

// ---------------------------------------------------------------- making one

/// Queue a report. One of a name in a show: made again, it takes the place of the last.
pub fn queue(c: &Connection, show_id: i64, o: &Opts) -> Result<i64> {
    let same = "kind='report' AND show_id=? AND label=?";
    if let Some(busy) = db::one(c, &format!("SELECT o.id FROM outputs o JOIN jobs j ON j.kind='report' AND j.ref_id=o.id AND j.status IN ('queued','running') WHERE o.{}", same.replace(" AND ", " AND o.")), &[json!(show_id), json!(o.title)])? {
        bail!("\u{201c}{}\u{201d} is being made now (report {})", o.title, i(&busy, "id").unwrap_or(0));
    }
    db::exec(c, &format!("DELETE FROM outputs WHERE {same}"), &[json!(show_id), json!(o.title)])?;
    let out = db::insert(c, "INSERT INTO outputs (show_id, kind, label, status, detail, at) VALUES (?, 'report', ?, 'queued', ?, ?)", &[json!(show_id), json!(o.title), json!({"options": opts_json(o)}), json!(db::now())])?;
    jobs::enqueue(c, "report", show_id, None, None, Some(out), &format!("report: {}", o.title))?;
    Ok(out)
}

/// Take a report off the list, and its files with it.
pub fn remove(c: &Connection, id: i64) -> Result<()> {
    let row = db::must(c, "SELECT * FROM outputs WHERE id=? AND kind='report'", &[json!(id)], "report")?;
    for what in ["html", "pdf", "csv"] {
        let p = s(&row["detail"]["files"], what);
        if !p.is_empty() {
            let _ = std::fs::remove_file(&p);
        }
    }
    db::exec(c, "DELETE FROM outputs WHERE id=?", &[json!(id)])?;
    Ok(())
}

pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let out_id = job.ref_id.ok_or_else(|| anyhow!("nothing to make"))?;
    let started = std::time::Instant::now();
    let res = (|| -> Result<(PathBuf, Value)> {
        let (mut r, dir, named) = {
            let c = ctx.db();
            let row = db::must(&c, "SELECT * FROM outputs WHERE id=?", &[json!(out_id)], "report")?;
            let o = opts(&row["detail"]["options"])?;
            let r = collect(&c, job.show_id, &o)?;
            let set = finish::section(&r.show, "reports");
            let dir = match storage::work_root(&c, &r.show)? {
                Some(root) => root.join(s(&set, "folder")),
                None => ctx.data_dir.join("reports").join(job.show_id.to_string()),
            };
            db::exec(&c, "UPDATE outputs SET status='running' WHERE id=?", &[json!(out_id)])?;
            (r, dir, s(&set, "browser"))
        };
        let total = r.items.iter().filter(|x| !matches!(x.pic, Pic::None)).count().max(1);
        let (mut done, mut without) = (0, 0);
        for n in 0..r.items.len() {
            if matches!(r.items[n].pic, Pic::None) {
                if r.items[n].what != "line" {
                    without += 1;
                }
                continue;
            }
            if ctx.cancelled(job.id) {
                bail!("cancelled");
            }
            jobs::progress(ctx, job.id, 0.9 * done as f64 / total as f64, &format!("pictures of {}", r.items[n].name));
            let got = pictures(ctx, job.id, &r.items[n].pic, r.opts.frames);
            if got.is_empty() {
                without += 1;
            }
            r.items[n].thumbs = got;
            done += 1;
        }
        std::fs::create_dir_all(&dir)?;
        let stem = scheme::clean(&r.opts.title).chars().take(110).collect::<String>();
        let mut stem = if stem.is_empty() { "report".to_string() } else { stem };
        // two reports whose names come to the same file name each keep their own files
        {
            let c = ctx.db();
            let base = stem.clone();
            let mut n = 1;
            while db::one(&c, "SELECT 1 x FROM outputs WHERE kind='report' AND id!=? AND path=?", &[json!(out_id), json!(dir.join(format!("{stem}.html")).to_string_lossy())])?.is_some() {
                n += 1;
                stem = format!("{base} ({n})");
            }
        }
        let groups = tree(&r);
        let made = chrono::Local::now().format("%a %-d %b %Y at %H:%M").to_string();
        let page = dir.join(format!("{stem}.html"));
        // a report already at this name is not written over
        crate::keep::write(&page, html(&r, &groups, &made).as_bytes())?;
        let sheet = dir.join(format!("{stem}.csv"));
        crate::keep::write(&sheet, &csv(&r, &groups)?)?;
        let mut files = json!({"html": page.to_string_lossy(), "csv": sheet.to_string_lossy()});
        let mut notes: Vec<String> = Vec::new();
        if r.opts.pdf {
            jobs::progress(ctx, job.id, 0.92, "printing it to a PDF");
            match browser(&named) {
                Some(b) => {
                    let pdf = dir.join(format!("{stem}.pdf"));
                    match print_pdf(ctx, job.id, &b, &page, &pdf) {
                        Ok(()) => files["pdf"] = json!(pdf.to_string_lossy()),
                        Err(e) => notes.push(format!("No PDF: {e}. Open the page and print it from a browser instead.")),
                    }
                }
                None => notes.push("No PDF: no Chrome, Chromium, Edge or Brave was found on this computer to print it with. Open the page and print it from any browser instead.".into()),
            }
        }
        if without > 0 {
            notes.push(format!("{} without a picture: no copy of {} could be read, or no picture could be made of {}.", plural(without, "item is", "items are"), if without == 1 { "it" } else { "them" }, if without == 1 { "it" } else { "them" }));
        }
        let mut all = Stats::default();
        for it in &r.items {
            add(&mut all, it);
        }
        let bytes = |p: &str| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let detail = json!({
            "options": opts_json(&r.opts), "files": files, "notes": notes, "words": stat_words(&all), "items": r.items.iter().filter(|x| x.what != "line").count(),
            "nothing": r.items.iter().filter(|x| x.what == "line" && x.flags.first().map(|f| f.0) == Some("warn")).count(),
            "seconds": started.elapsed().as_secs(), "sizes": {"html": bytes(&s(&files, "html")), "pdf": bytes(&s(&files, "pdf")), "csv": bytes(&s(&files, "csv"))},
        });
        Ok((page, detail))
    })();
    let c = ctx.db();
    match res {
        Ok((page, detail)) => {
            db::exec(&c, "UPDATE outputs SET status='done', path=?, error=NULL, detail=?, at=? WHERE id=?", &[json!(page.to_string_lossy()), detail, json!(db::now()), json!(out_id)])?;
            Ok(())
        }
        Err(e) => {
            db::exec(&c, "UPDATE outputs SET status='failed', error=?, at=? WHERE id=?", &[json!(e.to_string()), json!(db::now()), json!(out_id)])?;
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_as_text() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
        assert_eq!(b64(&[0xff, 0xd8, 0xff, 0xe0]), "/9j/4A==");
        assert_eq!((size(0), size(1023), size(1536), size(52_428_800), size(10_600_000_000)), ("0 B".into(), "1023 B".into(), "1.50 KB".into(), "50.0 MB".into(), "9.87 GB".into()));
        assert_eq!((hms(0.0), hms(59.6), hms(2400.0), hms(36_000.0)), ("0:00:00".into(), "0:01:00".into(), "0:40:00".into(), "10:00:00".into()));
        assert_eq!(fractions(1), vec![0.5]);
        assert_eq!(fractions(3), vec![0.1, 0.5, 0.9]);
        assert_eq!(fractions(5).len(), 5);
    }

    /// A show of two days and two rooms with recordings, a deck and a session with
    /// nothing; one report by day, space, session and one by space, day, session.
    fn show() -> (Connection, i64, PathBuf) {
        let path = std::env::temp_dir().join(format!("wyvern-report-{}-{}.db", std::process::id(), std::thread::current().name().unwrap_or("t").replace("::", "-")));
        let _ = std::fs::remove_file(&path);
        let c = db::open(&path).unwrap();
        let show = db::insert(&c, "INSERT INTO shows (name, folder_name, venue, start_date, end_date) VALUES ('Show & Tell','Show','The Hall','2026-12-10','2026-12-11')", &[]).unwrap();
        db::seed_show(&c, show).unwrap();
        let space = |name: &str, order: i64| db::insert(&c, "INSERT INTO spaces (show_id, name, code, sort_order) VALUES (?,?,?,?)", &[json!(show), json!(name), json!(name), json!(order)]).unwrap();
        let (hall, room) = (space("Main Hall", 0), space("Room B", 1));
        let sess = |space: i64, title: &str, date: &str, start: &str, end: &str| db::insert(&c, "INSERT INTO sessions (show_id, space_id, title, speakers, date, start_time, end_time) VALUES (?,?,?,'Ada Lovelace',?,?,?)",
                                                                                             &[json!(show), json!(space), json!(title), json!(date), json!(start), json!(end)]).unwrap();
        let s1 = sess(hall, "Opening <keynote>", "2026-12-10", "09:00", "10:00");
        let _s2 = sess(hall, "Second talk", "2026-12-10", "10:20", "11:00");
        let s3 = sess(room, "Workshop", "2026-12-10", "09:00", "10:00");
        let s4 = sess(hall, "Day two opener", "2026-12-11", "09:00", "10:00");
        let ty = |code: &str| i(&db::must(&c, "SELECT id FROM recording_types WHERE show_id=? AND code=?", &[json!(show), json!(code)], "type").unwrap(), "id").unwrap();
        let rec = |name: &str, space: i64, session: Option<i64>, typ: &str, day: &str, start: &str, end: &str, verdict: Option<&str>| {
            db::insert(&c, "INSERT INTO assets (show_id, source_path, rel_path, file_name, size, mtime, kind, duration, width, height, fps, vcodec, acodec, channels, timecode, rec_start, rec_end, space_id, type_id, session_id,
                                              sort_status, dest_rel, hash, hash_algo, verdict, inspect_summary, created_at, probe)
                           VALUES (?,?,?,?,1073741824,1,'video',3600,1920,1080,25,'h264','aac',2,'09:00:00:00',?,?,?,?,?,'auto',?,'abcd1234','xxh64',?,?,'now','{\"format\":\"QuickTime / MOV\",\"bit_rate\":\"8000000\",\"streams\":[{\"type\":\"video\",\"profile\":\"High\",\"pix_fmt\":\"yuv420p\"},{\"type\":\"audio\",\"sample_rate\":\"48000\"}]}')",
                       &[json!(show), json!(format!("/card/{name}")), json!(name), json!(name), json!(format!("{day}T{start}")), json!(format!("{day}T{end}")), json!(space), json!(ty(typ)), json!(session),
                         json!(format!("01_INGEST/{name}")), json!(verdict), json!({"counts": {"audio_dropout": 2, "stutter": 0}})]).unwrap()
        };
        rec("hall-pgm-1.mp4", hall, Some(s1), "PGM", "2026-12-10", "08:58:00", "11:02:00", Some("ISSUES"));
        rec("hall-cam-1.mp4", hall, Some(s1), "CAM-ISO", "2026-12-10", "08:58:30", "09:58:30", Some("CLEAN"));
        rec("room-pgm-1.mp4", room, Some(s3), "PGM", "2026-12-10", "08:59:00", "09:59:00", None);
        rec("hall-pgm-2.mp4", hall, Some(s4), "PGM", "2026-12-11", "08:59:00", "09:59:00", Some("CLEAN"));
        rec("stray.mp4", room, None, "PGM", "2026-12-11", "18:00:00", "19:00:00", None);
        let deck = db::insert(&c, "INSERT INTO decks (show_id, session_id, space_id, kind, name, key, dir_rel, status, created_at) VALUES (?,?,?,'deck','Opening keynote','openingkeynote','03_PRESENTATIONS/x','received','now')", &[json!(show), json!(s1), json!(hall)]).unwrap();
        db::insert(&c, "INSERT INTO deck_versions (deck_id, show_id, version, origin, source_path, file_name, format, size, mtime, hash, stored_rel, status, meta, verdict, created_at)
                        VALUES (?,?,1,'upload','/in/Opening FINAL.pptx','Opening FINAL.pptx','pptx',5242880,1,'ffee','03_PRESENTATIONS/x/v1/Opening FINAL.pptx','stored','{\"slides\":42,\"aspect\":\"16:9\",\"app\":\"Microsoft PowerPoint\"}','CLEAN','2026-12-09T18:00:00')",
                   &[json!(deck), json!(show)]).unwrap();
        (c, show, path)
    }

    fn titles(groups: &[Group]) -> Vec<String> {
        groups.iter().map(|g| g.title.clone()).collect()
    }

    #[test]
    fn the_same_things_in_either_order() {
        let (c, show, path) = show();
        let o = opts(&json!({"kind": "recordings", "levels": ["day", "space", "session"]})).unwrap();
        assert_eq!(o.title, "Recordings by day, space, session");
        let r = collect(&c, show, &o).unwrap();
        let g = tree(&r);
        assert_eq!(titles(&g), vec!["Day 1 \u{00b7} Thursday 10 December 2026", "Day 2 \u{00b7} Friday 11 December 2026"]);
        assert_eq!(titles(&g[0].groups), vec!["Main Hall", "Room B"]);
        assert_eq!(titles(&g[0].groups[0].groups), vec!["09:00\u{2013}10:00  Opening <keynote>", "10:20\u{2013}11:00  Second talk"]);
        // the opening's two recordings in the order they started; the second talk has none of its own, but the programme ran through it
        let names = |g: &Group| g.items.iter().map(|n| r.items[*n].name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&g[0].groups[0].groups[0]), vec!["hall-pgm-1.mp4", "hall-cam-1.mp4"]);
        assert_eq!(names(&g[0].groups[0].groups[1]), vec!["Recorded in hall-pgm-1.mp4, which is listed under 09:00\u{2013}10:00  Opening <keynote>."]);
        assert_eq!(titles(&g[1].groups[1].groups), vec!["Not in a session"]);
        let st = stats(&r, &g[0]);
        assert_eq!((st.recordings, st.seconds, st.bytes), (3, 10_800.0, 3 << 30));
        assert_eq!(stat_words(&st), "3 recordings \u{00b7} 3:00:00 \u{00b7} 3.00 GB");

        // the other way round: the same five recordings, grouped by room first
        let o2 = opts(&json!({"kind": "recordings", "levels": ["space", "day", "session"], "empty_sessions": false})).unwrap();
        let r2 = collect(&c, show, &o2).unwrap();
        let g2 = tree(&r2);
        assert_eq!(titles(&g2), vec!["Main Hall", "Room B"]);
        assert_eq!(titles(&g2[0].groups), vec!["Day 1 \u{00b7} Thursday 10 December 2026", "Day 2 \u{00b7} Friday 11 December 2026"]);
        assert_eq!(stats(&r2, &g2[0]).recordings + stats(&r2, &g2[1]).recordings, 5);
        // by type alone, and in one list
        let r3 = collect(&c, show, &opts(&json!({"kind": "recordings", "levels": ["type"], "empty_sessions": false})).unwrap()).unwrap();
        assert_eq!(titles(&tree(&r3)), vec!["Programme", "Camera ISO"]);
        let r4 = collect(&c, show, &opts(&json!({"kind": "recordings", "levels": [], "empty_sessions": false})).unwrap()).unwrap();
        let flat = tree(&r4);
        assert_eq!((flat.len(), flat[0].items.len(), flat[0].title.as_str()), (1, 5, ""));
        // one day of one room
        let r5 = collect(&c, show, &opts(&json!({"kind": "recordings", "days": ["2026-12-10"], "spaces": [r.spaces.iter().find(|x| s(x.1, "name") == "Room B").unwrap().0]})).unwrap()).unwrap();
        assert_eq!(r5.items.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), vec!["room-pgm-1.mp4"]);
        assert!(opts(&json!({"levels": ["week"]})).is_err());
        drop(c);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn content_and_both_together() {
        let (c, show, path) = show();
        let r = collect(&c, show, &opts(&json!({"kind": "content"})).unwrap()).unwrap();
        let decks: Vec<&Item> = r.items.iter().filter(|x| x.what == "deck").collect();
        assert_eq!(decks.len(), 1);
        let d = decks[0];
        assert_eq!((d.name.as_str(), d.path.as_str(), d.day.as_str()), ("Opening keynote", "03_PRESENTATIONS/x/v1/Opening FINAL.pptx", "2026-12-10"));
        let fact = |it: &Item, k: &str| it.facts.iter().find(|x| x.0 == k).map(|x| x.1.clone()).unwrap_or_default();
        assert_eq!((fact(d, "File"), fact(d, "Slides"), fact(d, "Status"), fact(d, "Checksum")), ("Opening FINAL.pptx \u{00b7} 5.00 MB".into(), "42 \u{00b7} 16:9 \u{00b7} pptx".into(), "received, not approved".into(), "xxh64 ffee".into()));
        // every other session was expecting a deck
        assert_eq!(r.items.iter().filter(|x| x.what == "line" && x.name == "No deck was received.").count(), 3);

        let r = collect(&c, show, &opts(&json!({"kind": "mixed", "levels": ["day", "space", "session"]})).unwrap()).unwrap();
        let g = tree(&r);
        let opening = &g[0].groups[0].groups[0];
        assert_eq!(opening.items.iter().map(|n| (r.items[*n].chip.as_str(), r.items[*n].name.as_str())).collect::<Vec<_>>(), vec![("PGM", "hall-pgm-1.mp4"), ("CAM-ISO", "hall-cam-1.mp4"), ("DECK", "Opening keynote")]);
        let rec = &r.items[opening.items[0]];
        assert_eq!(fact(rec, "Recorded"), "Thu 10 Dec 2026  08:58:00 \u{2192} 11:02:00");
        assert_eq!(fact(rec, "Picture"), "1920\u{00d7}1080 \u{00b7} 25 fps \u{00b7} h264 High \u{00b7} yuv420p");
        assert_eq!(fact(rec, "Sound"), "aac \u{00b7} 2 ch \u{00b7} 48000 Hz");
        assert_eq!(fact(rec, "File"), "QuickTime / MOV \u{00b7} 8.0 Mb/s \u{00b7} 1.00 GB");
        assert_eq!(fact(rec, "Found"), "2 \u{00d7} Audio dropout");
        assert_eq!(rec.flags.iter().map(|f| f.0).collect::<Vec<_>>(), vec!["bad", "bad"]);
        // on its source only, so its path is where it is there, not where it will be filed
        assert_eq!(rec.path, "hall-pgm-1.mp4");

        // the page: escaped, every heading there, nothing recorded said once for the session with nothing at all
        let page = html(&r, &g, "now");
        assert!(page.contains("Opening &lt;keynote&gt;") && !page.contains("Opening <keynote>"));
        assert!(page.contains("<h1>Show &amp; Tell</h1>"));
        assert!(page.contains("<h2><span>Day 1 \u{00b7} Thursday 10 December 2026</span>"));
        assert!(page.contains("--n: 3;") && page.contains("size: A4 landscape"));
        assert!(page.contains("<h6>To look at"));
        assert_eq!(page.matches("class=\"item\"").count(), 6);
        assert_eq!(page.matches("<article").count(), page.matches("</article>").count());
        // the table: one line a thing, a column for every fact
        let sheet = String::from_utf8(csv(&r, &g).unwrap()).unwrap();
        let mut rd = ::csv::Reader::from_reader(sheet.as_bytes());
        let head: Vec<String> = rd.headers().unwrap().iter().map(String::from).collect();
        assert!(head.starts_with(&["Kind".to_string(), "Type".to_string(), "Day".to_string()]) && head.contains(&"Start timecode".to_string()) && head.contains(&"Slides".to_string()));
        // no two columns share a name
        assert_eq!(head.iter().collect::<std::collections::HashSet<_>>().len(), head.len(), "{head:?}");
        let rows: Vec<::csv::StringRecord> = rd.records().map(|x| x.unwrap()).collect();
        assert_eq!(rows.len(), r.items.len());
        assert_eq!((&rows[0][0], &rows[0][7], &rows[0][5]), ("recording", "hall-pgm-1.mp4", "Opening <keynote>"));
        let o = outline(&r);
        assert_eq!((o["items"].as_i64(), o["groups"][0]["groups"][0]["title"].as_str()), (Some(6), Some("Main Hall")));
        drop(c);
        let _ = std::fs::remove_file(&path);
    }
}

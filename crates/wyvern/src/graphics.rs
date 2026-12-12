//! The show's graphics: the artwork that goes over, under and around its pictures, and
//! the holding slides that stand between sessions. A folder of them is read, and each
//! file is given a role, a space and where it can be told a session, from where it sat
//! and what it is called.

use crate::db::{self, i, s};
use crate::{decks, scheme, storage};
use anyhow::{anyhow, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// What a piece of artwork is for.
pub const ROLES: &[(&str, &str)] = &[
    ("overlay", "Overlay: sits over the picture, see-through where the camera and slides show"),
    ("card", "Title card: shown before the session"),
    ("background", "Background: sits under everything"),
    ("header", "Header: a strip along the top"),
    ("footer", "Footer: a strip along the bottom"),
    ("holding", "Holding slide: on screen between sessions"),
    ("other", "Other"),
];

const STILL: &[&str] = &["png", "jpg", "jpeg", "tif", "tiff", "webp", "bmp"];
const MOVING: &[&str] = &["mp4", "mov", "m4v", "webm", "mkv"];

fn words(v: &str) -> Vec<String> {
    v.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
}

fn norm(v: &str) -> String {
    v.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// The role a file's folders and name point to: that of the nearest of them that names
/// one, the file's own name first. A folder that names several ("Overlays, Speaker
/// Cards, Break Slides, lectern graphics", as a whole pack arrives) says nothing about
/// any one file in it, and is passed over.
pub fn guess_role(parts: &[String]) -> &'static str {
    const NAMED: &[(&str, &[&str])] = &[
        ("overlay", &["overlay", "overlays", "frame", "frames", "surround"]),
        ("card", &["card", "cards", "title", "titles", "slate", "slates"]),
        ("holding", &["break", "holding", "hold", "lunch", "welcome", "interval", "standby"]),
        ("background", &["background", "backgrounds", "backdrop", "bg"]),
        ("header", &["header", "headers", "top"]),
        ("footer", &["footer", "footers", "bottom"]),
    ];
    for part in parts.iter().rev() {
        let w = words(part);
        let named: Vec<&str> = NAMED.iter().filter(|(_, x)| w.iter().any(|y| x.contains(&y.as_str()))).map(|(role, _)| *role).collect();
        if let [one] = named.as_slice() {
            return one;
        }
    }
    "other"
}

/// The day a path names ("Day 2", "day2", or a date of the show), as a date.
fn day_of(parts: &[String], dates: &[String]) -> Option<String> {
    for p in parts {
        let w = words(p);
        for (k, x) in w.iter().enumerate() {
            let n = if x == "day" { w.get(k + 1).and_then(|v| v.parse::<usize>().ok()) } else { x.strip_prefix("day").and_then(|v| v.parse::<usize>().ok()) };
            if let Some(d) = n.and_then(|n| dates.get(n.checked_sub(1)?)) {
                return Some(d.clone());
            }
        }
        let flat = norm(p);
        if let Some(d) = dates.iter().find(|d| flat.contains(&d.replace('-', ""))) {
            return Some(d.clone());
        }
    }
    None
}

/// Who a piece filed to a session is taken to have been made for: the session's title and
/// speakers as they are now. If the session changed on the day and the file's own name
/// carries a name of the speaker the schedule had before (and not of the one it has
/// now), it was made for that one.
pub fn made_for(c: &Connection, session_id: &Value, file_name: &str) -> (Value, Value) {
    let Some(se) = session_id.as_i64().and_then(|id| db::one(c, "SELECT title, speakers, was FROM sessions WHERE id=?", &[json!(id)]).ok().flatten()) else {
        return (Value::Null, Value::Null);
    };
    // whole words, not parts of words: "Li" is a name and is also in "slide"
    let words = |v: &str| -> Vec<String> { v.split(|ch: char| !ch.is_alphanumeric()).map(norm).filter(|w| w.chars().count() >= 2).collect() };
    let (name, now) = (words(file_name), words(&s(&se, "speakers")));
    let was = &se["was"];
    let before = was.is_object() && words(&s(was, "speakers")).iter().any(|w| name.contains(w) && !now.contains(w));
    if before {
        (was["title"].clone(), was["speakers"].clone())
    } else {
        (se["title"].clone(), se["speakers"].clone())
    }
}

/// A piece filed to a session that is not for the session as it now is, in words; None
/// if it is. It is for a speaker and a title, never for a slot: after a swap on the day
/// what the slot had is the other speaker's. (A session given without its speakers is
/// not judged.)
pub fn not_for(g: &Value, session: &Value) -> Option<String> {
    if session.get("speakers").is_none() || !(g["for_speakers"].is_string() || g["for_title"].is_string()) {
        return None;
    }
    let (was_who, now_who) = (norm(&s(g, "for_speakers")), norm(&s(session, "speakers")));
    let other = if was_who.is_empty() && now_who.is_empty() { norm(&s(g, "for_title")) != norm(&s(session, "title")) } else { was_who != now_who };
    other.then(|| {
        let who = |speakers: String, title: String| match (speakers.trim().is_empty(), title.trim().is_empty()) {
            (false, false) => format!("{} (\"{}\")", speakers.trim(), title.trim()),
            (false, true) => speakers.trim().to_string(),
            (true, _) => format!("\"{}\"", title.trim()),
        };
        format!("{} was made for {}, and this session is now {}: it is not used", s(g, "name"), who(s(g, "for_speakers"), s(g, "for_title")), who(s(session, "speakers"), s(session, "title")))
    })
}

/// The artwork filed to a session that is not for the session as it now is, each in words.
pub fn strays(c: &Connection, show_id: i64, session: &Value) -> Result<Vec<String>> {
    Ok(db::q(c, "SELECT * FROM graphics WHERE show_id=? AND session_id=? AND superseded_by IS NULL ORDER BY id", &[json!(show_id), session["id"].clone()])?.iter().filter_map(|g| not_for(g, session)).collect())
}

/// The number a file name leads with: its place in the running order.
fn order_of(name: &str) -> Option<usize> {
    let digits: String = name.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
    let rest = name.trim()[digits.len()..].chars().next();
    // "3 - Name" and "03_Name" are places in an order; "2026..." and "1920x1080" are not
    (!digits.is_empty() && digits.len() <= 3 && rest.map(|c| !c.is_alphanumeric()).unwrap_or(false)).then(|| digits.parse().ok()).flatten()
}

/// Which space and session a piece of artwork is for.
fn place(c: &Connection, show: &Value, parts: &[String]) -> Result<(Option<i64>, Option<i64>, String)> {
    let show_id = i(show, "id").unwrap_or(0);
    let spaces = db::q(c, "SELECT * FROM spaces WHERE show_id=?", &[json!(show_id)])?;
    let folders: Vec<String> = parts[..parts.len().saturating_sub(1)].iter().map(|p| norm(p)).collect();
    let space = spaces
        .iter()
        .find(|sp| folders.iter().any(|f| *f == norm(&s(sp, "name")) || (!s(sp, "code").is_empty() && *f == norm(&s(sp, "code")))))
        .or_else(|| spaces.iter().filter(|sp| norm(&s(sp, "name")).len() >= 4).find(|sp| folders.iter().any(|f| f.contains(&norm(&s(sp, "name"))))));
    let space_id = space.and_then(|sp| i(sp, "id"));
    let (by_name, _) = decks::match_session(c, show_id, parts, space_id)?;
    let by_name = by_name.filter(|se| space_id.is_none() || se["space_id"].as_i64() == space_id);
    // its place in the day's running order in that space
    let day = day_of(parts, &db::show_dates(show));
    let by_order = match (space_id, &day, parts.last().and_then(|n| order_of(n))) {
        (Some(sp), Some(d), Some(n)) if n >= 1 => db::q(c, "SELECT * FROM sessions WHERE show_id=? AND space_id=? AND date=? ORDER BY start_time, id", &[json!(show_id), json!(sp), json!(d)])?.into_iter().nth(n - 1),
        _ => None,
    };
    let title = |se: &Value| format!("{} {}", s(se, "start_time"), s(se, "title"));
    Ok(match (by_name, by_order) {
        (Some(a), Some(b)) if a["id"] == b["id"] => (a["space_id"].as_i64().or(space_id), i(&a, "id"), "session by its name and its place in the running order".into()),
        (Some(a), Some(b)) => (a["space_id"].as_i64().or(space_id), i(&a, "id"), format!("session by its name; its number in the running order points to {}", title(&b))),
        (Some(a), None) => (a["space_id"].as_i64().or(space_id), i(&a, "id"), "session by its name".into()),
        (None, Some(b)) => (space_id, i(&b, "id"), "session by its place in the running order".into()),
        (None, None) => (space_id, None, if space_id.is_some() { "for the whole space".into() } else { String::new() }),
    })
}

fn files_under(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        if name.starts_with('.') || name.starts_with('_') {
            continue;
        }
        if p.is_dir() {
            if depth > 0 {
                files_under(&p, depth - 1, out);
            }
        } else if p.extension().and_then(|e| e.to_str()).map(|e| STILL.contains(&e.to_ascii_lowercase().as_str()) || MOVING.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false) {
            out.push(p);
        }
    }
}

/// Width, height and (for a moving picture) length of a file.
fn measure(path: &Path) -> (Option<i64>, Option<i64>, Option<f64>) {
    let Ok(mut cmd) = crate::tool_cmd("ffprobe") else { return (None, None, None) };
    let Ok(out) = cmd.args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height:format=duration", "-of", "json"]).arg(path).output() else { return (None, None, None) };
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    let moving = path.extension().and_then(|e| e.to_str()).map(|e| MOVING.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false);
    (v["streams"][0]["width"].as_i64(), v["streams"][0]["height"].as_i64(), v["format"]["duration"].as_str().and_then(|d| d.parse().ok()).filter(|_| moving))
}

/// Unpack a pack of artwork that came as one file (a `.zip`) and give the folder to
/// read. It goes under `base`, in a folder of the pack's name that is not there yet. On
/// a Mac `ditto` does it: `unzip` stops part-way through a pack with accented names in
/// it. A pack that holds one folder and nothing else gives that folder.
pub fn unpacked(pack: &Path, base: &Path) -> Result<PathBuf> {
    if !pack.is_file() {
        return Err(anyhow!("{} is not a file", pack.display()));
    }
    let stem = scheme::clean(&pack.file_stem().unwrap_or_default().to_string_lossy());
    let dest = (1..1000).map(|n| base.join(if n == 1 { stem.clone() } else { format!("{stem} {n}") })).find(|d| !d.exists()).ok_or_else(|| anyhow!("no free folder to unpack into"))?;
    std::fs::create_dir_all(&dest)?;
    let by_ditto = cfg!(target_os = "macos") && std::process::Command::new("ditto").args(["-x", "-k"]).arg(pack).arg(&dest).status().map(|st| st.success()).unwrap_or(false);
    if !by_ditto {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(pack)?).map_err(|e| anyhow!("{} could not be read as a .zip ({e})", pack.display()))?;
        for k in 0..zip.len() {
            let mut entry = zip.by_index(k)?;
            // a name that would climb out of the folder is passed over
            let Some(rel) = entry.enclosed_name() else { continue };
            let to = dest.join(rel);
            if entry.is_dir() {
                std::fs::create_dir_all(&to)?;
            } else {
                if let Some(d) = to.parent() {
                    std::fs::create_dir_all(d)?;
                }
                std::io::copy(&mut entry, &mut std::fs::File::create(&to)?)?;
            }
        }
    }
    let inside: Vec<PathBuf> = std::fs::read_dir(&dest)?.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| !p.file_name().map(|n| n.to_string_lossy().starts_with('.') || n == "__MACOSX").unwrap_or(true)).collect();
    Ok(match inside.as_slice() {
        [one] if one.is_dir() => one.clone(),
        _ => dest,
    })
}

/// Read a folder of artwork into the show. Files are copied into the show folder (under
/// `03_GRAPHICS`, keeping the folders they sat in) when the show has one on this
/// machine, and used where they are when it has not.
///
/// The folder may be one that was read before, or the whole pack sent again with a few
/// pieces changed in it, so each file is known by what is in it, not by its name:
///
/// - a file the show already holds, under whatever name, is passed over;
/// - a file that is new takes its place among the rest;
/// - a file that has the name and place of one already held and is not the same, or
///   that is for a session which already has a piece of that role, *takes the place*
///   of that one. The one before is not removed and not written over: where the new
///   file would land on it, it is first given its `OLD` name. It stays in the list,
///   marked as superseded, and is no longer chosen for anything made from now on.
///   What was made with it (an editor's folder, a finished file) is listed, to be
///   made again.
///
/// A role, space or session set by hand is kept, and passes to the piece that takes
/// its place. `role`: the role of everything in the folder, or none to tell each
/// file's from its path.
pub fn scan(c: &Connection, show_id: i64, folder: &Path, role: Option<&str>) -> Result<Value> {
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let root = storage::work_root(c, &show)?.map(|r| r.join("03_GRAPHICS"));
    scan_into(c, &show, folder, role, root.as_deref())
}

pub fn scan_into(c: &Connection, show: &Value, folder: &Path, role: Option<&str>, root: Option<&Path>) -> Result<Value> {
    if !folder.is_dir() {
        return Err(anyhow!("{} is not a folder", folder.display()));
    }
    if let Some(r) = role {
        if !ROLES.iter().any(|x| x.0 == r) {
            return Err(anyhow!("{r} is not a role"));
        }
    }
    let show_id = i(show, "id").unwrap_or(0);
    // artwork read before it was known by its content
    for g in db::q(c, "SELECT id, path FROM graphics WHERE show_id=? AND hash IS NULL", &[json!(show_id)])? {
        if let Ok(h) = storage::hash_file(Path::new(&s(&g, "path")), "xxh64") {
            db::exec(c, "UPDATE graphics SET hash=? WHERE id=?", &[json!(h), g["id"].clone()])?;
        }
    }
    let mut files = Vec::new();
    files_under(folder, 6, &mut files);
    let top = folder.file_name().and_then(|n| n.to_str()).unwrap_or("graphics").to_string();
    let (mut added, mut updated, mut same) = (0, 0, 0);
    let mut changed: Vec<Value> = Vec::new();
    let mut passed: Vec<Value> = Vec::new();
    for src in &files {
        let rel = src.strip_prefix(folder).unwrap_or(src).to_string_lossy().replace('\\', "/");
        let rel = format!("{top}/{rel}");
        let parts = decks::path_parts(&rel);
        let name = src.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let hash = storage::hash_file(src, "xxh64")?;
        // where it goes: into the show folder, unless it is there already
        let dst = root.filter(|root| !src.starts_with(root)).map(|root| root.join(rel.split('/').map(scheme::clean).collect::<Vec<_>>().join("/")));
        let path = dst.clone().unwrap_or_else(|| src.clone());
        let at = path.to_string_lossy().to_string();
        let rows = db::q(c, "SELECT * FROM graphics WHERE show_id=? ORDER BY id", &[json!(show_id)])?;
        let here = rows.iter().find(|g| s(g, "path") == at);
        // this very file, as it was read before (one that has been superseded too: it is not new again)
        if let Some(old) = here.filter(|g| s(g, "hash") == hash) {
            let (w, h, dur) = measure(&path);
            if s(old, "note") != "set by hand" && old["superseded_by"].is_null() {
                // what was told from the path last time may be told better now; what a person set stays
                let (space_id, session_id, note) = place(c, show, &parts)?;
                // who it was made for stays as first told while it stays with its session: read again after a swap,
                // the same file is not suddenly the new speaker's
                let (for_title, for_speakers) = if json!(session_id) == old["session_id"] && (old["for_title"].is_string() || old["for_speakers"].is_string()) {
                    (old["for_title"].clone(), old["for_speakers"].clone())
                } else {
                    made_for(c, &json!(session_id), &name)
                };
                db::exec(c, "UPDATE graphics SET role=?, space_id=?, session_id=?, note=?, width=?, height=?, duration=?, at=?, for_title=?, for_speakers=? WHERE id=?",
                         &[json!(role.unwrap_or_else(|| guess_role(&parts))), json!(space_id), json!(session_id), json!(note), json!(w), json!(h), json!(dur), json!(db::now()), for_title, for_speakers, old["id"].clone()])?;
            } else {
                db::exec(c, "UPDATE graphics SET width=?, height=?, duration=?, at=? WHERE id=?", &[json!(w), json!(h), json!(dur), json!(db::now()), old["id"].clone()])?;
            }
            if old["superseded_by"].is_null() || dst.is_none() {
                updated += 1;
            } else {
                // brought from outside again after a later piece took its place
                passed.push(json!({"id": old["id"], "name": name, "by": in_use_for(&rows, old).map(|t| s(t, "name"))}));
            }
            continue;
        }
        // held already under another name or in another place: there is nothing to take in
        if rows.iter().any(|g| s(g, "hash") == hash && g["superseded_by"].is_null() && Path::new(&s(g, "path")).is_file()) {
            same += 1;
            continue;
        }
        // The same, byte for byte, as a piece that a later one took the place of: it is not new again. Reading an
        // older folder does not undo what came after it; a person can put the piece back into use by hand.
        if let Some(old) = rows.iter().find(|g| s(g, "hash") == hash && !g["superseded_by"].is_null() && Path::new(&s(g, "path")).is_file()) {
            passed.push(json!({"id": old["id"], "name": name, "by": in_use_for(&rows, old).map(|t| s(t, "name"))}));
            continue;
        }
        let (space_id, session_id, note) = place(c, show, &parts)?;
        let guessed = role.unwrap_or_else(|| guess_role(&parts)).to_string();
        // A file used where it lies that has been changed where it lies: there is no earlier one to keep.
        if let (Some(old), None) = (here, &dst) {
            let (w, h, dur) = measure(&path);
            db::exec(c, "UPDATE graphics SET hash=?, width=?, height=?, duration=?, at=? WHERE id=?", &[json!(hash), json!(w), json!(h), json!(dur), json!(db::now()), old["id"].clone()])?;
            changed.push(json!({"id": old["id"], "name": name, "role": s(old, "role"), "space_id": old["space_id"], "session_id": old["session_id"], "replaces": [], "kept_as": Value::Null,
                                "note": "changed where it lies: it is used from there, so there is no earlier one to keep"}));
            continue;
        }
        // what it takes the place of: the one with its name and place, and any of its role for its session
        let mut was: Vec<Value> = here.filter(|g| g["superseded_by"].is_null()).into_iter().cloned().collect();
        let hand = was.first().filter(|o| s(o, "note") == "set by hand").cloned();
        let (role_n, space_n, session_n, note_n) = match &hand {
            Some(o) => (s(o, "role"), o["space_id"].clone(), o["session_id"].clone(), "set by hand".to_string()),
            None => (guessed, json!(space_id), json!(session_id), note),
        };
        if session_n.is_i64() {
            let more: Vec<Value> = rows.iter().filter(|g| g["superseded_by"].is_null() && s(g, "role") == role_n && g["session_id"] == session_n && s(g, "hash") != hash && !was.iter().any(|o| o["id"] == g["id"])).cloned().collect();
            was.extend(more);
        }
        let mut kept_as = None;
        if let Some(dst) = &dst {
            if let Some(d) = dst.parent() {
                std::fs::create_dir_all(d)?;
            }
            // whatever is there under this name is kept, under a name that says so; the very same thing is left
            let there = dst.is_file() && crate::keep::same(src, dst);
            if let Some(to) = if there { None } else { crate::keep::aside(dst)? } {
                kept_as = Some(to.file_name().unwrap_or_default().to_string_lossy().to_string());
                db::exec(c, "UPDATE graphics SET path=? WHERE show_id=? AND path=?", &[json!(to.to_string_lossy()), json!(show_id), json!(at)])?;
            }
            if !there {
                std::fs::copy(src, dst)?;
            }
        }
        let (w, h, dur) = measure(&path);
        let (for_title, for_speakers) = made_for(c, &session_n, &name);
        let id = db::insert(c, "INSERT INTO graphics (show_id, role, space_id, session_id, name, path, width, height, duration, note, at, hash, for_title, for_speakers) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                            &[json!(show_id), json!(role_n), space_n.clone(), session_n.clone(), json!(name), json!(at), json!(w), json!(h), json!(dur), json!(note_n), json!(db::now()), json!(hash), for_title, for_speakers])?;
        if was.is_empty() {
            added += 1;
            continue;
        }
        for o in &was {
            db::exec(c, "UPDATE graphics SET superseded_by=?, superseded_at=? WHERE id=?", &[json!(id), json!(db::now()), o["id"].clone()])?;
        }
        changed.push(json!({"id": id, "name": name, "role": role_n, "space_id": space_n, "session_id": session_n, "replaces": was.iter().map(|o| s(o, "name")).collect::<Vec<_>>(), "kept_as": kept_as}));
    }
    // what was made with the artwork before, to be made again
    let mut again: Vec<Value> = Vec::new();
    for se in db::q(c, "SELECT id, title, space_id FROM sessions WHERE show_id=? ORDER BY date, start_time, id", &[json!(show_id)])? {
        let touched = changed.iter().any(|ch| if ch["session_id"].is_i64() { ch["session_id"] == se["id"] } else { ch["space_id"].is_null() || ch["space_id"] == se["space_id"] });
        if !touched {
            continue;
        }
        let made: Vec<String> = db::q(c, "SELECT DISTINCT kind FROM outputs WHERE session_id=? AND status='done' AND kind IN ('handoff','render')", &[se["id"].clone()])?
            .iter()
            .map(|o| if s(o, "kind") == "handoff" { "the editor's folder".to_string() } else { "the finished file".to_string() })
            .collect();
        if !made.is_empty() {
            again.push(json!({"session_id": se["id"], "title": s(&se, "title"), "made": made}));
        }
    }
    Ok(json!({"found": files.len(), "added": added, "updated": updated, "same": same, "changed": changed, "passed": passed, "again": again, "copied_to": root.map(|r| r.to_string_lossy().to_string())}))
}

/// The piece in use in the place of one that was replaced: the end of the line of pieces
/// that took its place. None when nothing in use stands there.
fn in_use_for<'a>(rows: &'a [Value], g: &'a Value) -> Option<&'a Value> {
    let (mut top, mut steps) = (g, 0);
    while let Some(n) = i(top, "superseded_by") {
        match rows.iter().find(|x| i(x, "id") == Some(n)) {
            Some(x) if steps < 1000 => {
                top = x;
                steps += 1;
            }
            _ => break,
        }
    }
    (top["id"] != g["id"] && top["superseded_by"].is_null()).then_some(top)
}

/// Put a piece that another took the place of back into use, by hand. What is in use in
/// its place, and anything else of its role for its session, is marked as replaced by
/// it. No file is touched.
pub fn again(c: &Connection, id: i64) -> Result<Value> {
    let g = db::must(c, "SELECT * FROM graphics WHERE id=?", &[json!(id)], "artwork")?;
    if g["superseded_by"].is_null() {
        return Err(anyhow!("{} is in use already", s(&g, "name")));
    }
    if !Path::new(&s(&g, "path")).is_file() {
        return Err(anyhow!("its file is no longer at {}", s(&g, "path")));
    }
    let rows = db::q(c, "SELECT * FROM graphics WHERE show_id=? ORDER BY id", &[g["show_id"].clone()])?;
    let mut out: Vec<&Value> = in_use_for(&rows, &g).into_iter().collect();
    if g["session_id"].is_i64() {
        for x in rows.iter().filter(|x| x["superseded_by"].is_null() && x["id"] != g["id"] && s(x, "role") == s(&g, "role") && x["session_id"] == g["session_id"]) {
            if !out.iter().any(|o| o["id"] == x["id"]) {
                out.push(x);
            }
        }
    }
    db::exec(c, "UPDATE graphics SET superseded_by=NULL, superseded_at=NULL WHERE id=?", &[json!(id)])?;
    for o in &out {
        db::exec(c, "UPDATE graphics SET superseded_by=?, superseded_at=? WHERE id=?", &[json!(id), json!(db::now()), o["id"].clone()])?;
    }
    Ok(json!({"id": id, "name": s(&g, "name"), "replaces": out.iter().map(|o| s(o, "name")).collect::<Vec<_>>()}))
}

/// The artwork of one role for a session: the session's own, else its space's, else the
/// show's. The newest read wins among equals, and a piece that another has taken the
/// place of is not chosen; nor is one filed to the session that was made for whoever
/// the session was before a change on the day.
pub fn for_session(c: &Connection, show_id: i64, session: &Value, role: &str) -> Result<Option<Value>> {
    let rows = db::q(c, "SELECT * FROM graphics WHERE show_id=? AND role=? AND superseded_by IS NULL ORDER BY id DESC", &[json!(show_id), json!(role)])?;
    let there = |g: &&Value| Path::new(&s(g, "path")).is_file();
    Ok(rows
        .iter()
        .filter(there)
        .find(|g| g["session_id"].is_i64() && g["session_id"] == session["id"] && not_for(g, session).is_none())
        .or_else(|| rows.iter().filter(there).find(|g| g["session_id"].is_null() && g["space_id"].is_i64() && g["space_id"] == session["space_id"]))
        .or_else(|| rows.iter().filter(there).find(|g| g["session_id"].is_null() && g["space_id"].is_null()))
        .cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(p: &str) -> Vec<String> {
        decks::path_parts(p)
    }

    /// A pack read, and the same pack sent again with one overlay changed under its own name, one changed under
    /// another name, one renamed and one new.
    #[test]
    fn a_pack_sent_again_is_compared_by_what_is_in_it() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE shows (id INTEGER PRIMARY KEY, name TEXT, start_date TEXT, end_date TEXT, dates TEXT);
             CREATE TABLE spaces (id INTEGER PRIMARY KEY, show_id INTEGER, name TEXT, code TEXT);
             CREATE TABLE sessions (id INTEGER PRIMARY KEY, show_id INTEGER, space_id INTEGER, external_id TEXT, title TEXT, date TEXT, start_time TEXT, end_time TEXT, speakers TEXT, was TEXT);
             CREATE TABLE outputs (id INTEGER PRIMARY KEY, show_id INTEGER, asset_id INTEGER, session_id INTEGER, kind TEXT, label TEXT, path TEXT, status TEXT, error TEXT, detail TEXT, at TEXT);
             CREATE TABLE graphics (id INTEGER PRIMARY KEY, show_id INTEGER, role TEXT, space_id INTEGER, session_id INTEGER, name TEXT, path TEXT, width INTEGER, height INTEGER, duration REAL, note TEXT, at TEXT,
                                    hash TEXT, superseded_by INTEGER, superseded_at TEXT, for_title TEXT, for_speakers TEXT);
             INSERT INTO shows VALUES (1, 'Show', '2026-12-10', '2026-12-10', NULL);
             INSERT INTO spaces VALUES (1, 1, 'Room A', 'A');
             INSERT INTO sessions VALUES (1, 1, 1, 'S1', 'Drawing in the background', '2026-12-10', '10:20', '11:00', 'Ana Okafor', NULL),
                                         (2, 1, 1, 'S2', 'Shaders for the rest of us', '2026-12-10', '11:20', '12:00', 'Jörg Müller', NULL),
                                         (3, 1, 1, 'S3', 'A third talk', '2026-12-10', '13:00', '13:40', 'Li Wei', NULL);
             INSERT INTO outputs VALUES (1, 1, NULL, 1, 'handoff', '', '/x', 'done', NULL, NULL, ''), (2, 1, NULL, 2, 'handoff', '', '/y', 'done', NULL, NULL, ''), (3, 1, NULL, 2, 'render', '', '/z', 'done', NULL, NULL, '');",
        )
        .unwrap();
        let show = db::must(&c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap();
        let dir = std::env::temp_dir().join(format!("wyvern-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (first, again, root) = (dir.join("sent/Graphics"), dir.join("sent again/Graphics"), dir.join("show/03_GRAPHICS"));
        let put = |base: &Path, rel: &str, what: &str| {
            std::fs::create_dir_all(base.join(rel).parent().unwrap()).unwrap();
            std::fs::write(base.join(rel), what).unwrap();
        };
        put(&first, "Overlays/Room A/Day 1/1 - overlay_Okafor.png", "okafor");
        put(&first, "Overlays/Room A/Day 1/2 - overlay_Muller.png", "muller, his name spelt wrong");
        put(&first, "Overlays/Room A/Day 1/3 - overlay_Wei.png", "wei");
        put(&first, "Break Slides/lunch.png", "lunch");
        let r = scan_into(&c, &show, &first, None, Some(&root)).unwrap();
        assert_eq!((r["found"].as_i64(), r["added"].as_i64(), r["same"].as_i64(), r["changed"].as_array().unwrap().len()), (Some(4), Some(4), Some(0), 0));
        // read again as it is: nothing new, nothing changed
        let r = scan_into(&c, &show, &first, None, Some(&root)).unwrap();
        assert_eq!((r["added"].as_i64(), r["updated"].as_i64(), r["changed"].as_array().unwrap().len()), (Some(0), Some(4), 0));
        let pick = |sid: i64| for_session(&c, 1, &json!({"id": sid, "space_id": 1}), "overlay").unwrap().map(|g| (s(&g, "name"), std::fs::read_to_string(s(&g, "path")).unwrap()));
        assert_eq!(pick(2), Some(("2 - overlay_Muller.png".into(), "muller, his name spelt wrong".into())));

        // the pack sent again: Okafor's changed under its own name, Müller's under a corrected name, Wei's the same
        // under a name that drifted, and one for the lectern that is new
        put(&again, "Overlays/Room A/Day 1/1 - overlay_Okafor.png", "okafor, new title");
        put(&again, "Overlays/Room A/Day 1/2 - overlay_Müller.png", "müller");
        put(&again, "Overlays/Room A/Day 1/3 - Copy of overlay_Wei.png", "wei");
        put(&again, "Break Slides/lunch.png", "lunch");
        put(&again, "Lectern/rooms.png", "rooms");
        let r = scan_into(&c, &show, &again, None, Some(&root)).unwrap();
        assert_eq!((r["found"].as_i64(), r["added"].as_i64(), r["updated"].as_i64(), r["same"].as_i64()), (Some(5), Some(1), Some(1), Some(1)), "{r}");
        let changed = r["changed"].as_array().unwrap();
        assert_eq!(changed.len(), 2, "{r}");
        assert_eq!((s(&changed[0], "name"), changed[0]["replaces"].clone(), s(&changed[0], "kept_as")), ("1 - overlay_Okafor.png".into(), json!(["1 - overlay_Okafor.png"]), "1 - overlay_Okafor OLD.png".into()));
        assert_eq!((s(&changed[1], "name"), changed[1]["replaces"].clone(), changed[1]["kept_as"].clone()), ("2 - overlay_Müller.png".into(), json!(["2 - overlay_Muller.png"]), Value::Null));
        // nothing is gone: the one written over by name is beside the new one as OLD, the other under its own name
        let at = root.join("Graphics/Overlays/Room A/Day 1");
        let read = |n: &str| std::fs::read_to_string(at.join(n)).unwrap_or_default();
        assert_eq!((read("1 - overlay_Okafor.png"), read("1 - overlay_Okafor OLD.png")), ("okafor, new title".into(), "okafor".into()));
        assert_eq!((read("2 - overlay_Müller.png"), read("2 - overlay_Muller.png")), ("müller".into(), "muller, his name spelt wrong".into()));
        assert!(!at.join("3 - Copy of overlay_Wei.png").exists());
        // the ones before are still listed, marked, and point at files that are there; the new ones are what a session gets
        let old: Vec<Value> = db::q(&c, "SELECT * FROM graphics WHERE superseded_by IS NOT NULL ORDER BY id", &[]).unwrap();
        assert_eq!(old.iter().map(|g| (s(g, "name"), Path::new(&s(g, "path")).is_file(), s(g, "path").ends_with("OLD.png"))).collect::<Vec<_>>(),
                   [("1 - overlay_Okafor.png".to_string(), true, true), ("2 - overlay_Muller.png".to_string(), true, false)]);
        assert_eq!(pick(1), Some(("1 - overlay_Okafor.png".into(), "okafor, new title".into())));
        assert_eq!(pick(2), Some(("2 - overlay_Müller.png".into(), "müller".into())));
        assert_eq!(pick(3), Some(("3 - overlay_Wei.png".into(), "wei".into())));
        // what was made with the artwork before is named: both sessions' folders, and the second's finished file
        assert_eq!(r["again"], json!([{"session_id": 1, "title": "Drawing in the background", "made": ["the editor's folder"]}, {"session_id": 2, "title": "Shaders for the rest of us", "made": ["the editor's folder", "the finished file"]}]));
        // read the show's own folder, set-aside file and all: nothing is taken for new, and nothing changes hands
        let r = scan_into(&c, &show, &root.join("Graphics"), None, Some(&root)).unwrap();
        assert_eq!((r["added"].as_i64(), r["changed"].as_array().unwrap().len(), db::q(&c, "SELECT id FROM graphics", &[]).unwrap().len()), (Some(0), 0, 7), "{r}");
        assert_eq!(pick(1), Some(("1 - overlay_Okafor.png".into(), "okafor, new title".into())));
        // the first pack read again: what a later piece took the place of is not new again, under its own name or
        // under the name that was written over, and that is said
        let r = scan_into(&c, &show, &first, None, Some(&root)).unwrap();
        assert_eq!((r["added"].as_i64(), r["updated"].as_i64(), r["changed"].as_array().unwrap().len()), (Some(0), Some(2), 0), "{r}");
        assert_eq!(r["passed"].as_array().unwrap().iter().map(|p| (s(p, "name"), s(p, "by"))).collect::<Vec<_>>(),
                   [("1 - overlay_Okafor.png".to_string(), "1 - overlay_Okafor.png".to_string()), ("2 - overlay_Muller.png".to_string(), "2 - overlay_Müller.png".to_string())], "{r}");
        assert_eq!(pick(1), Some(("1 - overlay_Okafor.png".into(), "okafor, new title".into())));
        assert_eq!(pick(2), Some(("2 - overlay_Müller.png".into(), "müller".into())));
        assert!(!at.join("1 - overlay_Okafor OLD 2.png").exists());
        // put back into use by hand, it is what the session gets, and the one that had its place is the one marked
        let id_of = |n: &str| i(&db::must(&c, "SELECT id FROM graphics WHERE name=?", &[json!(n)], "artwork").unwrap(), "id").unwrap();
        let r = super::again(&c, id_of("2 - overlay_Muller.png")).unwrap();
        assert_eq!(r["replaces"], json!(["2 - overlay_Müller.png"]));
        assert_eq!(pick(2), Some(("2 - overlay_Muller.png".into(), "muller, his name spelt wrong".into())));
        assert!(super::again(&c, id_of("2 - overlay_Muller.png")).is_err());
        // the pack that had replaced it, read again, does not take that back
        let r = scan_into(&c, &show, &again, None, Some(&root)).unwrap();
        assert_eq!((r["changed"].as_array().unwrap().len(), r["passed"].as_array().unwrap().len(), s(&r["passed"][0], "by")), (0, 1, "2 - overlay_Muller.png".into()), "{r}");
        assert_eq!(pick(2), Some(("2 - overlay_Muller.png".into(), "muller, his name spelt wrong".into())));
        // and back the other way, as it was
        super::again(&c, id_of("2 - overlay_Müller.png")).unwrap();
        assert_eq!(pick(2), Some(("2 - overlay_Müller.png".into(), "müller".into())));
        assert_eq!(db::q(&c, "SELECT id FROM graphics", &[]).unwrap().len(), 7);
        // a role set by hand passes to the piece that takes its place
        db::exec(&c, "UPDATE graphics SET role='card', note='set by hand' WHERE name='lunch.png'", &[]).unwrap();
        put(&again, "Break Slides/lunch.png", "lunch, new times");
        let r = scan_into(&c, &show, &again, None, Some(&root)).unwrap();
        assert_eq!((r["changed"].as_array().unwrap().len(), s(&r["changed"][0], "role"), s(&r["changed"][0], "kept_as")), (1, "card".into(), "lunch OLD.png".into()), "{r}");

        // used where it lies (a show with no folder on this machine): changed there, it is said, and there is nothing to keep
        let loose = dir.join("loose");
        put(&loose, "Overlays/Room A/Day 1/1 - overlay_Okafor.png", "okafor");
        c.execute_batch("DELETE FROM graphics").unwrap();
        scan_into(&c, &show, &loose, None, None).unwrap();
        put(&loose, "Overlays/Room A/Day 1/1 - overlay_Okafor.png", "okafor, changed");
        let r = scan_into(&c, &show, &loose, None, None).unwrap();
        assert_eq!((r["changed"].as_array().unwrap().len(), db::q(&c, "SELECT id FROM graphics", &[]).unwrap().len()), (1, 1));
        assert!(s(&r["changed"][0], "note").contains("no earlier one to keep"));

        // a pack that came as a .zip, with an accented name in it, is unpacked to a folder of its own and its one folder given
        let zipped = dir.join("Graphics pack.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&zipped).unwrap());
        use std::io::Write;
        for (name, what) in [("Graphics/Overlays/2 - overlay_Müller.png", "müller"), ("Graphics/Lectern/rooms.png", "rooms")] {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(what.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        let got = unpacked(&zipped, &dir.join("packs")).unwrap();
        assert_eq!(got, dir.join("packs/Graphics pack/Graphics"));
        assert_eq!(std::fs::read_to_string(got.join("Overlays/2 - overlay_Müller.png")).unwrap(), "müller");
        // unpacked again, it goes beside the first, not over it
        assert_eq!(unpacked(&zipped, &dir.join("packs")).unwrap(), dir.join("packs/Graphics pack 2/Graphics"));
        assert!(unpacked(&dir.join("nothing.zip"), &dir.join("packs")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_role_is_told_from_the_path() {
        assert_eq!(guess_role(&parts("Overlays/Room A/Day 1/1 - EV26_1-speaker_video-overlay_1920x1080_Okafor.png")), "overlay");
        assert_eq!(guess_role(&parts("Speaker cards/Room A/Day 1/1 - Okafor.png")), "card");
        assert_eq!(guess_role(&parts("Break Slides/ev_animation_lunch.mp4")), "holding");
        assert_eq!(guess_role(&parts("Graphics/Backgrounds/blue.jpg")), "background");
        assert_eq!(guess_role(&parts("Graphics/footer strip.png")), "footer");
        assert_eq!(guess_role(&parts("Lectern/rooms.jpg")), "other");
        // a whole pack in a folder named after everything in it: each file by its own folder, and the lectern's art
        // is not an overlay for the whole show
        let pack = "Overlays, Speaker Cards, Break Slides, lectern graphics";
        assert_eq!(guess_role(&parts(&format!("{pack}/Lectern/EV26_CITY_MEZZANINE.jpg"))), "other");
        assert_eq!(guess_role(&parts(&format!("{pack}/Speaker cards/Auditorium/Day 1/1 - EV26_CITY_1-speakercard_1920x1080_Okafor.png"))), "card");
        assert_eq!(guess_role(&parts(&format!("{pack}/Overlays/Room A/Day 2/3_EV26_CITY_1-speaker_video-overlay_1920x1080_Osei.png"))), "overlay");
        assert_eq!(guess_role(&parts(&format!("{pack}/Break Slides/EV26_CITY_lunch break slide.jpg"))), "holding");
        // the nearest wins: a holding slide filed under the cards' folder
        assert_eq!(guess_role(&parts("Speaker cards/Room A/welcome.png")), "holding");
    }

    #[test]
    fn a_day_and_a_place_in_the_order_are_read() {
        let dates = vec!["2026-12-10".to_string(), "2026-12-11".to_string()];
        assert_eq!(day_of(&parts("Overlays/Room A/Day 2/3 - x.png"), &dates), Some("2026-12-11".into()));
        assert_eq!(day_of(&parts("Overlays/day1/x.png"), &dates), Some("2026-12-10".into()));
        assert_eq!(day_of(&parts("Overlays/2026-12-11/x.png"), &dates), Some("2026-12-11".into()));
        assert_eq!(day_of(&parts("Overlays/Day 3/x.png"), &dates), None);
        assert_eq!(day_of(&parts("Overlays/Monday/x.png"), &dates), None);
        assert_eq!(order_of("3 - EV26_overlay_Okafor"), Some(3));
        assert_eq!(order_of("03_Okafor"), Some(3));
        assert_eq!(order_of("1920x1080 overlay"), None);
        assert_eq!(order_of("2026-12-10 overlay"), None);
        assert_eq!(order_of("Okafor"), None);
    }

    /// A speaker is swapped on the day. The overlay the slot had carries the first speaker's name: it is not
    /// the new speaker's, however it was filed, and it does not become so by being read again. The new
    /// speaker's own, when it comes, is.
    #[test]
    fn artwork_is_for_a_speaker_and_not_for_a_slot() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE shows (id INTEGER PRIMARY KEY, name TEXT, start_date TEXT, end_date TEXT, dates TEXT);
             CREATE TABLE spaces (id INTEGER PRIMARY KEY, show_id INTEGER, name TEXT, code TEXT);
             CREATE TABLE sessions (id INTEGER PRIMARY KEY, show_id INTEGER, space_id INTEGER, external_id TEXT, title TEXT, date TEXT, start_time TEXT, end_time TEXT, speakers TEXT, was TEXT);
             CREATE TABLE outputs (id INTEGER PRIMARY KEY, show_id INTEGER, asset_id INTEGER, session_id INTEGER, kind TEXT, label TEXT, path TEXT, status TEXT, error TEXT, detail TEXT, at TEXT);
             CREATE TABLE graphics (id INTEGER PRIMARY KEY, show_id INTEGER, role TEXT, space_id INTEGER, session_id INTEGER, name TEXT, path TEXT, width INTEGER, height INTEGER, duration REAL, note TEXT, at TEXT,
                                    hash TEXT, superseded_by INTEGER, superseded_at TEXT, for_title TEXT, for_speakers TEXT);
             INSERT INTO shows VALUES (1, 'Show', '2026-12-10', '2026-12-10', NULL);
             INSERT INTO spaces VALUES (1, 1, 'Room A', 'A');
             INSERT INTO sessions VALUES (1, 1, 1, 'S1', 'Drawing in the background', '2026-12-10', '10:20', '11:00', 'Ana Okafor', NULL),
                                         (2, 1, 1, 'S2', 'A third talk', '2026-12-10', '11:20', '12:00', 'Li Wei', NULL);",
        )
        .unwrap();
        let show = db::must(&c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap();
        let dir = std::env::temp_dir().join(format!("wyvern-artfor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let put = |pack: &str, rel: &str, body: &str| {
            let p = dir.join(pack).join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        let session = |id: i64| db::must(&c, "SELECT * FROM sessions WHERE id=?", &[json!(id)], "session").unwrap();
        let pick = |id: i64| for_session(&c, 1, &session(id), "overlay").unwrap().map(|g| s(&g, "name"));
        put("first", "Overlays/Room A/Day 1/1 - overlay_Okafor.png", "okafor");
        put("first", "Overlays/Room A/Day 1/2 - overlay_Wei.png", "wei");
        scan_into(&c, &show, &dir.join("first"), None, None).unwrap();
        assert_eq!((pick(1), pick(2)), (Some("1 - overlay_Okafor.png".into()), Some("2 - overlay_Wei.png".into())));
        assert!(strays(&c, 1, &session(2)).unwrap().is_empty());
        // the second speaker is swapped
        c.execute("UPDATE sessions SET title='Rewrite, refactor or reagent', speakers='Kit Quill', was='{\"title\": \"A third talk\", \"speakers\": \"Li Wei\"}' WHERE id=2", []).unwrap();
        assert_eq!((pick(1), pick(2)), (Some("1 - overlay_Okafor.png".into()), None));
        assert_eq!(strays(&c, 1, &session(2)).unwrap(), ["2 - overlay_Wei.png was made for Li Wei (\"A third talk\"), and this session is now Kit Quill (\"Rewrite, refactor or reagent\"): it is not used"]);
        // the pack read again, as it is: the same file is still Li Wei's
        scan_into(&c, &show, &dir.join("first"), None, None).unwrap();
        assert_eq!(pick(2), None);
        // Li Wei's overlay made again under its own name, second in the running order as before: by its place it is
        // filed to the slot, and by its name it is still not the new speaker's
        put("again", "Overlays/Room A/Day 1/2 - overlay_Wei.png", "wei, a new logo");
        scan_into(&c, &show, &dir.join("again"), None, None).unwrap();
        assert_eq!(pick(2), None);
        // the new speaker's own arrives, and is used
        put("swap", "Overlays/Room A/Day 1/2 - overlay_Quill.png", "quill");
        scan_into(&c, &show, &dir.join("swap"), None, None).unwrap();
        assert_eq!(pick(2), Some("2 - overlay_Quill.png".into()));
        // a session given without its speakers (a caller that only knows which session) is not judged
        assert_eq!(for_session(&c, 1, &json!({"id": 1, "space_id": 1}), "overlay").unwrap().map(|g| s(&g, "name")), Some("1 - overlay_Okafor.png".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn artwork_is_placed_on_its_space_and_session() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE shows (id INTEGER PRIMARY KEY, name TEXT, start_date TEXT, end_date TEXT, dates TEXT);
             CREATE TABLE spaces (id INTEGER PRIMARY KEY, show_id INTEGER, name TEXT, code TEXT);
             CREATE TABLE sessions (id INTEGER PRIMARY KEY, show_id INTEGER, space_id INTEGER, external_id TEXT, title TEXT, date TEXT, start_time TEXT, end_time TEXT, speakers TEXT);
             INSERT INTO shows VALUES (1, 'Show', '2026-12-10', '2026-12-11', NULL);
             INSERT INTO spaces VALUES (1, 1, 'Room A', 'A'), (2, 1, 'Gallery Hall', 'GH');
             INSERT INTO sessions VALUES (1, 1, 1, 'S1', 'Drawing in the background', '2026-12-10', '10:20', '11:00', 'Ana Okafor'),
               (2, 1, 1, 'S2', 'Protecting the gateway', '2026-12-10', '11:15', '11:55', 'Li Feng'),
               (3, 1, 1, 'S3', 'Yet another performance talk', '2026-12-11', '10:20', '11:00', 'Sam Harlow; Jo Hollo'),
               (4, 1, 2, 'S4', 'Rewrite, refactor or reagent', '2026-12-10', '10:20', '11:00', 'Kit Quill');",
        )
        .unwrap();
        let show = db::must(&c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap();
        let at = |p: &str| place(&c, &show, &parts(p)).unwrap();
        // the name and the number agree
        let (sp, se, note) = at("Overlays/Room A/Day 1/2 - EV26_1-speaker_video-overlay_1920x1080_Feng.png");
        assert_eq!((sp, se), (Some(1), Some(2)));
        assert!(note.contains("name") && note.contains("running order"), "{note}");
        // a name nobody has: the number places it
        let (sp, se, note) = at("Overlays/Room A/Day 2/1 - EV26_1-speaker_video-overlay_1920x1080_TBC.png");
        assert_eq!((sp, se), (Some(1), Some(3)));
        assert!(note.contains("running order"), "{note}");
        // the name wins over a number that points elsewhere, and says so
        let (sp, se, note) = at("Overlays/Room A/Day 1/2 - EV26_1-speaker_video-overlay_1920x1080_Okafor.png");
        assert_eq!((sp, se), (Some(1), Some(1)));
        assert!(note.contains("points to 11:15"), "{note}");
        // artwork for a whole space, and for the show
        assert_eq!(at("Overlays/Gallery Hall/generic overlay.png"), (Some(2), None, "for the whole space".into()));
        assert_eq!(at("Break Slides/ev_animation_break.mp4"), (None, None, String::new()));
    }
}

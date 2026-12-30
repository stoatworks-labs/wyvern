//! The storage scheme: where a recording lives inside the show folder, worked out from
//! a per-type folder and file-name template.

use crate::db::{self, i, s};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;

pub const TOKENS: &[(&str, &str)] = &[
    ("show", "show name"),
    ("code", "show code"),
    ("date", "recording date, YYYY-MM-DD"),
    ("daynum", "day of the show, 1 upwards"),
    ("space", "theatre / stage / zone name"),
    ("space_code", "space short code"),
    ("type", "recording type code"),
    ("input", "what the input is called in its space's input map (empty where it is in none)"),
    ("seq", "the number the recorder gave the file, as it wrote it; where it gave none, the recording start, HHMMSS"),
    ("session_id", "session id from the schedule"),
    ("title", "session title"),
    ("speakers", "session speakers"),
    ("start", "session start (or recording start), HHMM"),
    ("rec_start", "recording start, HHMMSS"),
    ("original", "original file name with extension"),
    ("stem", "original file name without extension"),
    ("filed", "the folder the recording is filed in (for what goes beside it, such as a Proxy folder)"),
    ("ext", "extension with its dot"),
    ("source", "offload label (card or recorder name)"),
    ("relpath", "folder the file sat in on the source"),
    ("preset", "transcode preset name (transcodes only)"),
];

/// The end of a name, as every system will take it. Windows cannot open a folder whose
/// name ends in a full stop or a space (and a copying tool may drop it, or stall on
/// it), so neither is left there, however the name came to end that way: a speaker who
/// is "Jr.", a title cut to length at a full stop.
pub fn ends(v: &str) -> &str {
    v.trim().trim_end_matches(|c: char| c == '.' || c.is_whitespace())
}

/// One part of a path as every system will take it: its end tidied, and not one of the
/// names Windows keeps for its devices.
pub fn segment(v: &str) -> String {
    const KEPT: &[&str] = &["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"];
    let t = ends(v);
    let stem = t.split('.').next().unwrap_or("").trim();
    if KEPT.iter().any(|k| k.eq_ignore_ascii_case(stem)) {
        format!("_{t}")
    } else {
        t.to_string()
    }
}

/// Make a value safe as one path segment.
pub fn clean(v: &str) -> String {
    let t: String = v
        .chars()
        .map(|c| if "/\\:*?\"<>|".contains(c) || c.is_control() { '-' } else { c })
        .collect();
    ends(t.trim().trim_start_matches('.')).trim_start().to_string()
}

/// As `clean`, with runs of whitespace turned into single hyphens.
pub fn slug(v: &str) -> String {
    clean(v).split_whitespace().collect::<Vec<_>>().join("-")
}

pub fn render(tpl: &str, tok: &HashMap<String, String>) -> String {
    let mut out = tpl.to_string();
    for (k, v) in tok {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    // each part of the path as every system will take it ("." and ".." come to nothing)
    out.split('/')
        .map(segment)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

pub fn split_ext(name: &str) -> (String, String) {
    match name.rfind('.') {
        Some(p) if p > 0 => (name[..p].to_string(), name[p..].to_string()),
        _ => (name.to_string(), String::new()),
    }
}

pub fn tokens(c: &Connection, asset: &Value, show: &Value) -> Result<HashMap<String, String>> {
    let mut t = HashMap::new();
    let get = |sql: &str, id: Option<i64>| -> Result<Value> {
        Ok(match id {
            Some(id) => db::one(c, sql, &[json!(id)])?.unwrap_or(Value::Null),
            None => Value::Null,
        })
    };
    let space = get("SELECT * FROM spaces WHERE id=?", i(asset, "space_id"))?;
    let typ = get("SELECT * FROM recording_types WHERE id=?", i(asset, "type_id"))?;
    let session = get("SELECT * FROM sessions WHERE id=?", i(asset, "session_id"))?;
    let input = get("SELECT * FROM inputs WHERE id=?", i(asset, "input_id"))?;
    let offload = get("SELECT * FROM offloads WHERE id=?", i(asset, "offload_id"))?;

    let rec = s(asset, "rec_start");
    let date = if rec.len() >= 10 { rec[..10].to_string() } else { s(&session, "date") };
    let daynum = db::show_dates(show)
        .iter()
        .position(|d| *d == date)
        .map(|p| (p + 1).to_string())
        .unwrap_or_else(|| "0".into());
    let hhmm = |v: &str| v.chars().filter(|c| c.is_ascii_digit()).take(4).collect::<String>();
    let start = if !s(&session, "start_time").is_empty() {
        hhmm(&s(&session, "start_time"))
    } else if rec.len() >= 16 {
        hhmm(&rec[11..])
    } else {
        String::new()
    };
    let (stem, ext) = split_ext(&s(asset, "file_name"));
    let rel = s(asset, "rel_path");
    let relpath = rel.rsplit_once('/').map(|x| x.0.to_string()).unwrap_or_default();
    let or = |v: String, d: &str| if v.is_empty() { d.to_string() } else { v };
    let mut title = slug(&s(&session, "title"));
    if title.chars().count() > 60 {
        title = title.chars().take(60).collect();
    }

    t.insert("show".into(), clean(&s(show, "name")));
    t.insert("code".into(), clean(&s(show, "code")));
    t.insert("date".into(), or(date, "undated"));
    t.insert("daynum".into(), daynum);
    t.insert("space".into(), or(slug(&s(&space, "name")), "_NoSpace"));
    t.insert("space_code".into(), or(slug(&s(&space, "code")), "_NoSpace"));
    t.insert("type".into(), or(clean(&s(&typ, "code")), "_NoType"));
    t.insert("session_id".into(), clean(&s(&session, "external_id")));
    t.insert("title".into(), title);
    t.insert("speakers".into(), slug(&s(&session, "speakers").replace([',', ';'], " ")));
    t.insert("start".into(), start);
    let rec_start = if rec.len() >= 19 { rec[11..19].replace(':', "") } else { String::new() };
    t.insert("input".into(), slug(&crate::inputs::label(&input)));
    t.insert("seq".into(), or(s(asset, "seq"), &rec_start));
    t.insert("rec_start".into(), rec_start);
    t.insert("original".into(), clean(&s(asset, "file_name")));
    t.insert("stem".into(), clean(&stem));
    t.insert("ext".into(), ext);
    t.insert("source".into(), or(slug(&s(&offload, "label")), "source"));
    t.insert(
        "relpath".into(),
        relpath.split('/').map(clean).collect::<Vec<_>>().join("/"),
    );
    t.insert("preset".into(), String::new());
    Ok(t)
}

/// Tidy a rendered file name: no doubled or dangling separators where a token was empty.
fn tidy_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if "_- ".contains(ch) && out.chars().last().map(|l| "_- ".contains(l)).unwrap_or(true) {
            continue;
        }
        out.push(ch);
    }
    out.trim_end_matches(['_', '-', ' ', '.']).to_string()
}

/// Path of a recording relative to the show folder, before collisions are resolved.
pub fn dest_rel(c: &Connection, asset: &Value, show: &Value) -> Result<String> {
    // A sidecar goes beside its recording, and takes the recording's new name if it has
    // been given one: C0001M01.XML stays findable as the M01 of whatever C0001 became.
    if let Some(lead) = i(asset, "companion_of").map(|id| db::one(c, "SELECT file_name, dest_rel FROM assets WHERE id=?", &[json!(id)])).transpose()?.flatten() {
        let (lead_dest, own) = (s(&lead, "dest_rel"), s(asset, "file_name"));
        if let (false, Some(tail)) = (lead_dest.is_empty(), crate::sort::companion_tail(&s(&lead, "file_name"), &own)) {
            let (dir, file) = lead_dest.rsplit_once('/').unwrap_or(("", lead_dest.as_str()));
            let (stem, ext) = split_ext(file);
            let name = if tail.starts_with('.') { format!("{stem}{ext}{}", split_ext(&own).1) } else { format!("{stem}{tail}{}", split_ext(&own).1) };
            return Ok(format!("{dir}/{name}").trim_start_matches('/').to_string());
        }
    }
    let tok = tokens(c, asset, show)?;
    let typ = match i(asset, "type_id") {
        Some(id) => db::one(c, "SELECT * FROM recording_types WHERE id=?", &[json!(id)])?,
        None => None,
    };
    let Some(typ) = typ else {
        let dir = render(&s(show, "unsorted_template"), &tok);
        return Ok(format!("{dir}/{}", tok["original"]).trim_start_matches('/').to_string());
    };
    let dir = render(&s(&typ, "folder_template"), &tok);
    let tpl = s(&typ, "name_template");
    let tpl = if tpl.trim().is_empty() { "{original}".to_string() } else { tpl };
    let has_ext = tpl.contains("{original}") || tpl.contains("{ext}");
    let mut name = clean(&render(&tpl.replace('/', "-"), &tok));
    if !has_ext {
        name = format!("{}{}", tidy_name(&name), tok["ext"]);
    }
    if name.is_empty() || name == tok["ext"] {
        name = tok["original"].clone();
    }
    Ok(format!("{dir}/{name}").trim_start_matches('/').to_string())
}

/// Recompute and store one asset's destination, steering round any other recording
/// already filed under the same name.
pub fn refresh(c: &Connection, asset_id: i64) -> Result<String> {
    let asset = db::must(c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[asset["show_id"].clone()], "show")?;
    let base = dest_rel(c, &asset, &show)?;
    let (stem, ext) = split_ext(&base);
    let mut rel = base.clone();
    let mut n = 1;
    let mut clash = Value::Null;
    while let Some(other) = db::one(
        c,
        "SELECT id FROM assets WHERE show_id=? AND dest_rel=? AND id!=? AND status NOT IN ('duplicate','excluded','replaced')",
        &[asset["show_id"].clone(), json!(rel), json!(asset_id)],
    )? {
        if clash.is_null() {
            clash = other["id"].clone();
        }
        n += 1;
        rel = format!("{stem}_{n}{ext}");
    }
    db::exec(c, "UPDATE assets SET dest_rel=?, clash=? WHERE id=?", &[json!(rel), clash, json!(asset_id)])?;
    // its sidecars go with it
    for comp in db::q(c, "SELECT id FROM assets WHERE companion_of=? AND id!=?", &[json!(asset_id), json!(asset_id)])? {
        crate::sort::follow(c, i(&comp, "id").unwrap_or(0))?;
    }
    Ok(rel)
}

pub fn refresh_show(c: &Connection, show_id: i64) -> Result<()> {
    for a in db::q(c, "SELECT id FROM assets WHERE show_id=? ORDER BY id", &[json!(show_id)])? {
        refresh(c, a["id"].as_i64().unwrap_or(0))?;
    }
    Ok(())
}

/// The names of a recording, for something made from it: its stem is the name it has
/// in storage, not the one it came in with. A renamed recording keeps its new name, and
/// two recordings that came in under the same name (filed as `x.mp4` and `x_2.mp4`)
/// make two files, not one written over by the other.
pub fn made_from(c: &Connection, asset: &Value, show: &Value) -> Result<HashMap<String, String>> {
    let mut tok = tokens(c, asset, show)?;
    if let Some(d) = asset.get("dest_rel").and_then(|d| d.as_str()).filter(|d| !d.is_empty()) {
        let file = d.rsplit('/').next().unwrap_or(d);
        tok.insert("stem".into(), split_ext(file).0);
        // the folder it is filed in: where something that goes beside it (a proxy) is put
        tok.insert("filed".into(), d.rsplit_once('/').map(|(dir, _)| dir.to_string()).unwrap_or_default());
    }
    Ok(tok)
}

/// Where a transcode of `asset` made with `preset` goes, relative to the show folder.
pub fn transcode_rel(c: &Connection, asset: &Value, show: &Value, preset: &Value) -> Result<String> {
    let mut tok = made_from(c, asset, show)?;
    tok.insert("preset".into(), slug(&s(preset, "name")));
    let dir = render(&s(preset, "folder_template"), &tok);
    let tpl = s(preset, "name_template");
    let tpl = if tpl.trim().is_empty() { "{stem}".to_string() } else { tpl };
    let name = tidy_name(&clean(&render(&tpl.replace('/', "-"), &tok)));
    let ext = s(preset, "ext");
    Ok(format!("{dir}/{name}.{}", ext.trim_start_matches('.')).trim_start_matches('/').to_string())
}

/// Example paths for the scheme editor, using a real session where there is one.
pub fn preview(c: &Connection, show_id: i64) -> Result<Value> {
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let session = db::one(
        c,
        "SELECT * FROM sessions WHERE show_id=? AND space_id IS NOT NULL ORDER BY date, start_time LIMIT 1",
        &[json!(show_id)],
    )?;
    let space = db::one(c, "SELECT id FROM spaces WHERE show_id=? ORDER BY sort_order, name LIMIT 1", &[json!(show_id)])?;
    let date = session
        .as_ref()
        .map(|x| s(x, "date"))
        .filter(|d| !d.is_empty())
        .or_else(|| db::show_dates(&show).first().cloned())
        .unwrap_or_else(|| "2026-01-01".into());
    let start = session.as_ref().map(|x| s(x, "start_time")).filter(|x| !x.is_empty()).unwrap_or_else(|| "10:00".into());
    let mut out = Vec::new();
    for t in db::q(c, "SELECT * FROM recording_types WHERE show_id=? ORDER BY sort_order, id", &[json!(show_id)])? {
        let audio = s(&t, "content") == "audio";
        let asset = json!({
            "show_id": show_id, "type_id": t["id"],
            "space_id": session.as_ref().map(|x| x["space_id"].clone()).or(space.as_ref().map(|x| x["id"].clone())),
            "session_id": session.as_ref().map(|x| x["id"].clone()),
            "file_name": if audio { "REC0007.WAV" } else { "CLIP0007.mov" },
            "rel_path": if audio { "REC0007.WAV" } else { "DCIM/CLIP0007.mov" },
            "rec_start": format!("{date}T{}:00", &start[..start.len().min(5)]),
        });
        out.push(json!({"type_id": t["id"], "code": t["code"], "path": dest_rel(c, &asset, &show)?}));
    }
    let unsorted = json!({"show_id": show_id, "file_name": "MYSTERY.mov", "rel_path": "PRIVATE/MYSTERY.mov",
                          "rec_start": format!("{date}T10:00:00")});
    Ok(json!({
        "folder": s(&show, "folder_name"),
        "types": out,
        "unsorted": dest_rel(c, &unsorted, &show)?,
        "tokens": TOKENS.iter().map(|(k, d)| json!({"token": k, "help": d})).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_every_system_takes() {
        // a folder whose name ends in a full stop or a space cannot be opened on Windows
        assert_eq!((clean("Walter Pemberton Jr."), clean("Jr. ."), clean(" .hidden. "), slug("Walter Pemberton Jr.")), ("Walter Pemberton Jr".into(), "Jr".into(), "hidden".into(), "Walter-Pemberton-Jr".to_string()));
        assert_eq!((segment("Day 1 ."), segment("con"), segment("NUL.txt"), segment("Console"), segment("..")), ("Day 1".into(), "_con".into(), "_NUL.txt".into(), "Console".into(), String::new()));
        // wherever a name that ends so lands in a path, and however it came to (cut to length, typed that way)
        let tok: HashMap<String, String> = [("speakers", "Walter-Pemberton-Jr."), ("space", "Room A. "), ("title", "What is v2."), ("start", "1115")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(render("01_REC/{space}/{start}_{speakers}/./../{title}/", &tok), "01_REC/Room A/1115_Walter-Pemberton-Jr/What is v2");
        assert_eq!(render("{start}_{speakers}", &tok), "1115_Walter-Pemberton-Jr");
        assert_eq!(tidy_name("1115_Walter-Pemberton-Jr._"), "1115_Walter-Pemberton-Jr");
    }

    /// Two recordings that came in under one name are filed as `x.mp4` and `x_2.mp4`: what is made from each is
    /// named for the one it was made from, so neither is written over by the other (found on the dry run,
    /// where a 5 MB stray took the repaired-sound name of the 8-hour recording beside it).
    #[test]
    fn two_recordings_of_one_name_make_two_files() {
        let dir = std::env::temp_dir().join(format!("wyvern-madefrom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = crate::db::open(&dir.join("t.db")).unwrap();
        c.execute("INSERT INTO shows (id, name, folder_name) VALUES (1, 'S', 'show')", []).unwrap();
        for (id, rel) in [(1, "01_INGEST/Day1/Room-DEFG/PGM/RoomDEFG_ (6).mp4"), (2, "01_INGEST/Day1/Room-DEFG/PGM/RoomDEFG_ (6)_2.mp4"), (3, "")] {
            c.execute("INSERT INTO assets (id, show_id, offload_id, source_path, rel_path, file_name, size, mtime, dest_rel, created_at) VALUES (?, 1, NULL, '', '', 'RoomDEFG_ (6).mp4', 0, 0, ?, '')", rusqlite::params![id, rel]).unwrap();
        }
        let show = crate::db::must(&c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap();
        let stem = |id: i64| {
            let a = crate::db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(id)], "asset").unwrap();
            made_from(&c, &a, &show).unwrap()["stem"].clone()
        };
        // not yet filed: the name it came in with
        assert_eq!((stem(1), stem(2), stem(3)), ("RoomDEFG_ (6)".to_string(), "RoomDEFG_ (6)_2".to_string(), "RoomDEFG_ (6)".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

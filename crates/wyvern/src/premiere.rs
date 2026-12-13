//! The link to Premiere Pro.
//!
//! Premiere lets a panel inside it change a project: bring files in, make bins, move
//! items between them, add markers. So the link is a panel of Wyvern's own
//! (`static/premiere`, handed out as `wyvern.ccx`) that asks Wyvern what a project of
//! the show should hold and brings the open project up to it: each recording in a bin
//! for its session and type, with a marker wherever inspection found something, and
//! each session's timeline, every time its editor's folder is made, as a bin of its own
//! with the version in its name.
//!
//! Wyvern keeps nothing of what the panel has done: the panel reads the project as it is
//! each time, so it brings in only what is not there, moves only what is still in one
//! of Wyvern's own bins, and marks only what it has not marked. What an editor has done
//! (their own bins, markers, sequences) is never touched.

use crate::db::{self, i, s};
use crate::{board, keep, storage};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

/// What a project of the show should hold, as the panel asks for it.
pub fn wanted(c: &Connection, show: &Value) -> Result<Value> {
    let show_id = i(show, "id").unwrap_or(0);
    let types: HashMap<i64, String> = db::q(c, "SELECT id, name FROM recording_types WHERE show_id=?", &[json!(show_id)])?.iter().filter_map(|t| Some((i(t, "id")?, s(t, "name")))).collect();
    let checks: HashMap<String, String> = crate::inspect::catalogue().as_array().into_iter().flatten().map(|ch| (s(ch, "id"), s(ch, "name"))).collect();
    let mut sessions: HashMap<i64, String> = HashMap::new();
    let mut recordings = Vec::new();
    let mut unreadable = 0;
    for r in board::recordings(c, show_id)? {
        let Some(path) = storage::readable(c, &r.asset)? else {
            unreadable += 1;
            continue;
        };
        let id = i(&r.asset, "id").unwrap_or(0);
        let session = match i(&r.asset, "session_id") {
            Some(sid) => match sessions.get(&sid) {
                Some(n) => n.clone(),
                None => {
                    let n = db::one(c, "SELECT * FROM sessions WHERE id=?", &[json!(sid)])?.map(|se| crate::timeline::name_of(c, &se)).unwrap_or_else(|| "No session".into());
                    sessions.insert(sid, n.clone());
                    n
                }
            },
            None => "No session".into(),
        };
        let findings: Vec<Value> = db::q(c, "SELECT id, check_id, start, end, confidence, detail FROM events WHERE asset_id=? AND confidence<>'low' ORDER BY start", &[json!(id)])?
            .iter()
            .map(|e| {
                let (a, b) = (db::f(e, "start").unwrap_or(0.0), db::f(e, "end").unwrap_or(0.0));
                let check = s(e, "check_id");
                let win = s(&e["detail"], "window");
                json!({"id": i(e, "id"), "name": checks.get(&check).cloned().unwrap_or(check), "at": a, "len": (b - a).max(0.0),
                       "note": format!("{:.2} s{}; {} confidence", b - a, if win.is_empty() { String::new() } else { format!(", in the {win} box") }, s(e, "confidence"))})
            })
            .collect();
        recordings.push(json!({
            "id": id, "file": s(&r.asset, "file_name"), "path": path.to_string_lossy(), "kind": s(&r.asset, "kind"),
            "session": session, "type": i(&r.asset, "type_id").and_then(|t| types.get(&t).cloned()).unwrap_or_else(|| "Other".into()),
            "findings": findings,
        }));
    }
    Ok(json!({"show": s(show, "name"), "recordings": recordings, "unreadable": unreadable, "timelines": timelines(c, show_id)?}))
}

/// Each session's timeline as its editor's folder last has it: the Premiere XML there,
/// and its version, one more than the earlier ones set aside beside it.
fn timelines(c: &Connection, show_id: i64) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let rows = db::q(c, "SELECT * FROM outputs WHERE id IN (SELECT MAX(id) FROM outputs WHERE show_id=? AND kind='handoff' AND status='done' AND session_id IS NOT NULL GROUP BY session_id) ORDER BY path", &[json!(show_id)])?;
    for row in rows {
        let dir = Path::new(&s(&row, "path")).to_path_buf();
        let Some(xml) = row["detail"]["files"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).find(|f| f.ends_with(" (Premiere).xml")).map(String::from) else { continue };
        let file = dir.join(&xml);
        if !file.is_file() {
            continue;
        }
        let before = std::fs::read_dir(&dir)?.filter_map(|e| e.ok()).filter(|e| keep::plain_name(&e.file_name().to_string_lossy()).as_deref() == Some(xml.as_str())).count();
        let name = xml.trim_end_matches(" (Premiere).xml").to_string();
        out.push(json!({"session": i(&row, "session_id"), "name": format!("{name} v{}", before + 1), "path": file.to_string_lossy(), "made": s(&row, "at")}));
    }
    Ok(out)
}

/// A session's Premiere XML with the files it names moved from Wyvern's `from` to the
/// editor's `to`: for Wyvern on a server, which sees the storage under another name.
pub fn timeline_as_seen(c: &Connection, show_id: i64, session: i64, from: &str, to: &str) -> Result<(String, String)> {
    let t = timelines(c, show_id)?.into_iter().find(|t| t["session"].as_i64() == Some(session)).ok_or_else(|| anyhow::anyhow!("no timeline for that session"))?;
    let text = std::fs::read_to_string(t["path"].as_str().unwrap_or_default())?;
    Ok((t["name"].as_str().unwrap_or_default().to_string(), moved_urls(&text, from, to)))
}

/// Every `<pathurl>` under `from` put under `to`.
fn moved_urls(xml: &str, from: &str, to: &str) -> String {
    let (from, to) = (from.trim_end_matches('/'), to.trim_end_matches('/'));
    if from.is_empty() || to.is_empty() {
        return xml.to_string();
    }
    const HEAD: &str = "<pathurl>file://localhost";
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(at) = rest.find(HEAD) {
        let (before, after) = rest.split_at(at + HEAD.len());
        out.push_str(before);
        let end = after.find("</pathurl>").unwrap_or(after.len());
        let path = decode(&after[..end]);
        let moved = match path.strip_prefix(from) {
            Some(tail) if tail.is_empty() || tail.starts_with('/') => format!("{to}{tail}"),
            _ => path,
        };
        out.push_str(crate::timeline::file_url(Path::new(&moved), "").trim_start_matches("file://"));
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The panel's files, kept inside the program.
const PANEL: [(&str, &str); 3] = [
    ("manifest.json", include_str!("../static/premiere/manifest.json")),
    ("index.html", include_str!("../static/premiere/index.html")),
    ("index.js", include_str!("../static/premiere/index.js")),
];

/// The panel as Premiere installs it: a `.ccx` is a zip of the plugin's folder.
pub fn ccx() -> Result<Vec<u8>> {
    use std::io::Write;
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, text) in PANEL {
            z.start_file(name, opt)?;
            z.write_all(text.as_bytes())?;
        }
        z.finish()?;
    }
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeline_is_moved_to_where_the_editor_sees_the_storage() {
        let x = "<file><pathurl>file://localhost/mnt/storage/Show%20%26%20Tell/2%20CAMERA/A.mp4</pathurl></file><pathurl>file://localhost/mnt/storagex/B.mp4</pathurl><pathurl>file://localhost/elsewhere/C%C3%A9.wav</pathurl>";
        let m = moved_urls(x, "/mnt/storage/", "/Volumes/Show Storage");
        assert_eq!(m, "<file><pathurl>file://localhost/Volumes/Show%20Storage/Show%20%26%20Tell/2%20CAMERA/A.mp4</pathurl></file><pathurl>file://localhost/mnt/storagex/B.mp4</pathurl><pathurl>file://localhost/elsewhere/C%C3%A9.wav</pathurl>");
        assert_eq!(moved_urls(x, "", "/Volumes/S"), x);
    }

    #[test]
    fn the_panel_is_told_what_the_project_should_hold() {
        let dir = std::env::temp_dir().join(format!("wyvern-premiere-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = db::open(&dir.join("t.db")).unwrap();
        c.execute("INSERT INTO shows (id, name, folder_name) VALUES (1, 'Harbour Summit', 's')", []).unwrap();
        c.execute("INSERT INTO spaces (id, show_id, name, code) VALUES (1, 1, 'Main Stage', 'MS')", []).unwrap();
        c.execute("INSERT INTO sessions (id, show_id, space_id, title, date, start_time, end_time, speakers) VALUES (1, 1, 1, 'Opening', '2026-12-12', '09:00', '10:00', 'Dana Hollis')", []).unwrap();
        c.execute("INSERT INTO recording_types (id, show_id, code, name, content, folder_template) VALUES (1, 1, 'CAM-ISO', 'Camera ISO', 'camera', ''), (2, 1, 'AUDIO', 'Audio', 'audio', '')", []).unwrap();
        let file = |name: &str| {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            p.to_string_lossy().to_string()
        };
        let (cam, wav) = (file("A001_C001.mp4"), file("MAIN_0001.wav"));
        let add = |path: &str, name: &str, kind: &str, typ: i64, session: Option<i64>| {
            db::insert(&c, "INSERT INTO assets (show_id, source_path, rel_path, file_name, size, mtime, kind, duration, width, height, fps, acodec, channels, rec_start, space_id, type_id, session_id, created_at)
                            VALUES (1,?,?,?,1,1,?,100,1920,1080,25,'aac',2,'2026-12-12T09:05:00',1,?,?,'now')",
                       &[json!(path), json!(name), json!(name), json!(kind), json!(typ), json!(session)]).unwrap()
        };
        let a = add(&cam, "A001_C001.mp4", "video", 1, Some(1));
        add(&wav, "MAIN_0001.wav", "audio", 2, None);
        add("/nowhere/B001_C001.mp4", "B001_C001.mp4", "video", 1, Some(1));
        c.execute("INSERT INTO events (asset_id, check_id, start, end, confidence, detail) VALUES (?, 'black', 30, 32, 'high', '{\"window\":\"slides\"}'), (?, 'black', 50, 51, 'low', '{}')", [a, a]).unwrap();

        // the editor's folder, made three times: two set aside, the third is v3
        let ed = dir.join("0900 Main Stage Dana Hollis");
        std::fs::create_dir_all(&ed).unwrap();
        for n in ["0900 Main Stage Dana Hollis (Premiere).xml", "0900 Main Stage Dana Hollis (Premiere) OLD.xml", "0900 Main Stage Dana Hollis (Premiere) OLD 2.xml", "0900 Main Stage Dana Hollis OLD.fcpxml"] {
            std::fs::write(ed.join(n), b"<xmeml/>").unwrap();
        }
        crate::finish::put_output(&c, 1, None, Some(1), "handoff", "", Some(ed.to_string_lossy().to_string()), "done", None, json!({"files": ["0900 Main Stage Dana Hollis (Premiere).xml"]})).unwrap();

        let show = db::must(&c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap();
        let w = wanted(&c, &show).unwrap();
        assert_eq!(w["show"], "Harbour Summit");
        assert_eq!(w["unreadable"], 1, "{w}");
        let recs = w["recordings"].as_array().unwrap();
        assert_eq!(recs.len(), 2);
        let cam = recs.iter().find(|r| r["file"] == "A001_C001.mp4").unwrap();
        assert_eq!((cam["type"].as_str(), cam["path"].as_str()), (Some("Camera ISO"), Some(file("A001_C001.mp4").as_str())));
        assert!(cam["session"].as_str().unwrap().contains("Dana Hollis"), "{cam}");
        let f = cam["findings"].as_array().unwrap();
        assert_eq!(f.len(), 1, "a low-confidence finding is left out: {cam}");
        assert_eq!((f[0]["at"].as_f64(), f[0]["len"].as_f64()), (Some(30.0), Some(2.0)));
        assert_eq!(f[0]["note"], "2.00 s, in the slides box; high confidence");
        let wav = recs.iter().find(|r| r["file"] == "MAIN_0001.wav").unwrap();
        assert_eq!((wav["session"].as_str(), wav["type"].as_str()), (Some("No session"), Some("Audio")));
        let t = w["timelines"].as_array().unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0]["name"], "0900 Main Stage Dana Hollis v3");
        assert!(t[0]["path"].as_str().unwrap().ends_with("0900 Main Stage Dana Hollis (Premiere).xml"));

        // the panel's package holds the plugin's files, and its manifest says what it is
        let z = ccx().unwrap();
        let mut a = zip::ZipArchive::new(std::io::Cursor::new(z)).unwrap();
        let names: Vec<String> = (0..a.len()).map(|n| a.by_index(n).unwrap().name().unwrap().to_string()).collect();
        assert_eq!(names, vec!["manifest.json", "index.html", "index.js"]);
        let m: Value = serde_json::from_str(PANEL[0].1).unwrap();
        assert_eq!((m["host"]["app"].as_str(), m["manifestVersion"].as_i64()), (Some("premierepro"), Some(5)));
    }
}

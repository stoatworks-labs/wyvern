//! Changes on the day: a speaker swapped, a session moved, a session cancelled.
//!
//! A schedule is edited freely while an event is planned. Once footage is being filed
//! and folders made under a session's name, a change is a different thing: what was
//! made under the old name is still on disk and in somebody's project, and a session
//! that did not happen is not a session whose recording is missing. So a change on the
//! day is recorded as one. The session as the schedule had it is kept beside it
//! (`was`), with when it changed and why; a cancelled session stays in the schedule,
//! marked, and nothing is expected for it. Recordings then find their sessions by the
//! schedule as it now is, and a folder already made under the old name is left where
//! it is with a READ ME that says what happened and where to look instead.

use crate::db::{self, i, s};
use crate::{scheme, sort};
use anyhow::{anyhow, bail, Result};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::path::Path;

/// What of a session a change on the day can change, and is kept of how it was.
pub const KEPT: &[&str] = &["title", "speakers", "date", "start_time", "end_time", "space_id"];

fn same(key: &str, a: &Value, b: &Value) -> bool {
    let text = |v: &Value| match v {
        Value::String(t) if key.ends_with("_time") => t.trim().chars().take(5).collect::<String>(),
        Value::String(t) => t.trim().to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    text(a) == text(b)
}

/// Why nothing is owed for a session, in a few words: it was cancelled, or it took place
/// and the client asked for it not to be recorded. None for a session that is on.
/// (`cancelled` holds which: 0 on, 1 cancelled, 2 not recorded at the client's request.)
pub fn off(se: &Value) -> Option<&'static str> {
    match i(se, "cancelled") {
        Some(1) => Some("cancelled"),
        Some(2) => Some("not recorded: client's request"),
        _ => None,
    }
}

/// Record a change on the day to session `id`. `body` holds whichever of title,
/// speakers, date, start_time, end_time and space_id are now different, `state` ("on",
/// "cancelled", or "not_recorded" for one that took place and that the client asked
/// not to have recorded; `cancelled` true or false is still read), and `note` (what happened, in a few words); or `undo` to put the session back as
/// the schedule had it. Gives back the session, how many recordings now belong to
/// another session, and the change in words.
pub fn apply(c: &Connection, id: i64, body: &Value) -> Result<Value> {
    let se = db::must(c, "SELECT * FROM sessions WHERE id=?", &[json!(id)], "session")?;
    let show_id = i(&se, "show_id").unwrap_or(0);
    let look = "SELECT id, session_id FROM assets WHERE show_id=? AND status NOT IN ('duplicate','replaced') ORDER BY companion_of IS NOT NULL, id";
    let before = db::q(c, look, &[json!(show_id)])?;
    if body["undo"] == json!(true) {
        let was = se["was"].as_object().cloned().ok_or_else(|| anyhow!("this session has not been changed on the day"))?;
        let of = |k: &str| was.get(k).cloned().unwrap_or(Value::Null);
        db::exec(c, "UPDATE sessions SET title=?, speakers=?, date=?, start_time=?, end_time=?, space_id=?, cancelled=0, was=NULL, changed_at=NULL, change_note='' WHERE id=?",
                 &[of("title"), of("speakers"), of("date"), of("start_time"), of("end_time"), of("space_id"), json!(id)])?;
    } else {
        let mut now = Map::new();
        for k in KEPT {
            now.insert(k.to_string(), body.get(*k).filter(|v| !v.is_null()).cloned().unwrap_or_else(|| se[*k].clone()));
        }
        let was_state = i(&se, "cancelled").unwrap_or(0);
        let state = match body.get("state").and_then(|v| v.as_str()) {
            Some("on") => 0,
            Some("cancelled") => 1,
            Some("not_recorded") => 2,
            Some(other) => bail!("\"{other}\" is not a state a session can be in"),
            None => body.get("cancelled").and_then(|v| v.as_bool().map(|b| b as i64).or_else(|| v.as_i64())).map(|n| n.clamp(0, 2)).unwrap_or(was_state),
        };
        let note = if body.get("note").is_some() { s(body, "note").trim().to_string() } else { s(&se, "change_note") };
        let differs = |a: &Map<String, Value>, b: &Value| KEPT.iter().any(|k| !same(k, &a[*k], &b[*k]));
        if !differs(&now, &se) && state == was_state && note == s(&se, "change_note") {
            bail!("nothing about the session was changed");
        }
        if now["title"].as_str().unwrap_or("").trim().is_empty() {
            bail!("a session needs a title");
        }
        // how the schedule had it: kept from the first change, not from the latest
        let was = if se["was"].is_object() {
            se["was"].clone()
        } else {
            let mut w = Map::new();
            for k in KEPT {
                w.insert(k.to_string(), se[*k].clone());
            }
            let space = i(&se, "space_id").and_then(|sp| db::one(c, "SELECT name FROM spaces WHERE id=?", &[json!(sp)]).ok().flatten()).map(|sp| s(&sp, "name")).unwrap_or_default();
            w.insert("space".into(), json!(space));
            Value::Object(w)
        };
        // back to how it was, and on: no longer a change
        let back = state == 0 && !differs(&now, &was);
        db::exec(c, "UPDATE sessions SET title=?, speakers=?, date=?, start_time=?, end_time=?, space_id=?, cancelled=?, was=?, changed_at=?, change_note=? WHERE id=?",
                 &[now["title"].clone(), now["speakers"].clone(), now["date"].clone(), now["start_time"].clone(), now["end_time"].clone(), now["space_id"].clone(), json!(state),
                   if back { Value::Null } else { was }, if back { Value::Null } else { json!(db::now()) }, json!(if back { String::new() } else { note }), json!(id)])?;
    }
    // recordings find their sessions by the schedule as it is now, and are named after them
    for a in &before {
        sort::autosort(c, i(a, "id").unwrap_or(0))?;
    }
    scheme::refresh_show(c, show_id)?;
    let after = db::q(c, look, &[json!(show_id)])?;
    let moved = before.iter().zip(after.iter()).filter(|(b, a)| b["session_id"] != a["session_id"]).count();
    let row = db::must(c, "SELECT * FROM sessions WHERE id=?", &[json!(id)], "session")?;
    let said = words(c, &row);
    Ok(json!({"session": row, "recordings_moved": moved, "words": said}))
}

/// What changed about a session on the day, in a sentence or two; None if nothing did.
pub fn words(c: &Connection, se: &Value) -> Option<String> {
    let state = i(se, "cancelled").unwrap_or(0);
    let was = &se["was"];
    if state == 0 && !was.is_object() {
        return None;
    }
    let mut parts = Vec::new();
    if was.is_object() {
        if !same("title", &was["title"], &se["title"]) {
            parts.push(format!("the title was \"{}\"", s(was, "title")));
        }
        if !same("speakers", &was["speakers"], &se["speakers"]) {
            let who = s(was, "speakers").trim().to_string();
            parts.push(if who.is_empty() { "no speaker was named".to_string() } else if who.contains([';', ',', '&']) || who.contains(" and ") { format!("the speakers were {who}") } else { format!("the speaker was {who}") });
        }
        if !same("date", &was["date"], &se["date"]) {
            parts.push(format!("the date was {}", s(was, "date")));
        }
        if !same("start_time", &was["start_time"], &se["start_time"]) || !same("end_time", &was["end_time"], &se["end_time"]) {
            let t = |k: &str| s(was, k).chars().take(5).collect::<String>();
            parts.push(format!("the time was {}-{}", t("start_time"), t("end_time")));
        }
        if was["space_id"] != se["space_id"] {
            let name = Some(s(was, "space")).filter(|n| !n.is_empty()).or_else(|| i(was, "space_id").and_then(|sp| db::one(c, "SELECT name FROM spaces WHERE id=?", &[json!(sp)]).ok().flatten()).map(|sp| s(&sp, "name")));
            parts.push(format!("the space was {}", name.unwrap_or_else(|| "not set".into())));
        }
    }
    let when: String = s(se, "changed_at").replace('T', " ").chars().take(16).collect();
    let mut out = match state {
        1 => format!("This session was cancelled ({when})."),
        2 => format!("This session took place and was not recorded, at the client's request ({when})."),
        _ => format!("This session changed on the day ({when})."),
    };
    if !parts.is_empty() {
        let all = parts.join("; ");
        out.push_str(&format!(" Before: {all}{}", if all.ends_with('.') { "" } else { "." }));
    }
    let note = s(se, "change_note");
    if !note.trim().is_empty() {
        out.push_str(&format!(" {}{}", note.trim(), if note.trim().ends_with(['.', '!', '?']) { "" } else { "." }));
    }
    Some(out)
}

/// The name of the READ ME left in a folder made under a session's old name.
pub const READ_ME: &str = "READ ME - this session changed.txt";

/// Where `to` is, as seen from the folder `from`: "beside this folder" for a sibling, a
/// path through the folders they share otherwise. The folders may be opened on another
/// computer, where the whole path would mean nothing.
fn from_here(from: &Path, to: &Path) -> String {
    let (a, b): (Vec<_>, Vec<_>) = (from.components().collect(), to.components().collect());
    let shared = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    if shared == 0 {
        return to.display().to_string();
    }
    let down = b[shared..].iter().map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/");
    match a.len() - shared {
        1 if b.len() - shared == 1 => format!("{down}    (beside this folder)"),
        ups => format!("{}{down}    ({} up from this folder, then down)", "../".repeat(ups), if ups == 1 { "one folder".to_string() } else { format!("{ups} folders") }),
    }
}

/// Leave word in a folder that was made under a session's old name: what happened, and
/// where the folder for the session as it now is. Nothing in the old folder is touched.
pub fn read_me(old: &Path, new: &Path, said: Option<&str>) -> Result<()> {
    let text = format!(
        "READ ME\r\n=======\r\n\r\nThis folder was made for a session as the schedule then had it:\r\n\r\n    {}\r\n\r\n{}\r\n\r\nThe folder for the session as it is now:\r\n\r\n    {}\r\n\r\n\
         Nothing in this folder has been removed or changed, and timelines and projects that use its files go on working. New work should start from the new folder.\r\n\r\nWritten by Wyvern, {}.\r\n",
        old.file_name().unwrap_or_default().to_string_lossy(),
        said.unwrap_or("The session's name or its place in the schedule has changed since."),
        from_here(old, new),
        db::now().replace('T', " "),
    );
    // the same word, but for when it was written, is not written again; other word does not write over it
    let body = |t: &str| t.split("Written by Wyvern").next().unwrap_or("").to_string();
    if std::fs::read_to_string(old.join(READ_ME)).map(|have| body(&have) == body(&text)).unwrap_or(false) {
        return Ok(());
    }
    crate::keep::write(&old.join(READ_ME), text.as_bytes())?;
    Ok(())
}

/// Leave word in a folder of the one-copy layout that recordings were moved out of.
pub fn moved_out(old: &Path, lines: &[String], said: Option<&str>) -> Result<()> {
    use std::io::Write;
    let file = old.join("READ ME - recordings moved.txt");
    let new = !file.is_file();
    let mut fh = std::fs::OpenOptions::new().create(true).append(true).open(&file)?;
    if new {
        write!(fh, "READ ME\r\n=======\r\n\r\nThe schedule changed after this folder was made. Recordings that were filed here are now filed under the session they belong to. Nothing was copied twice and nothing was deleted.\r\n")?;
    }
    write!(fh, "\r\n{}{}\r\n", db::now().replace('T', " "), said.map(|w| format!(": {w}")).unwrap_or_default())?;
    for l in lines {
        write!(fh, "    {l}\r\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_on_the_day_is_kept_as_one() {
        let path = std::env::temp_dir().join(format!("wyvern-changes-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let c = db::open(&path).unwrap();
        let show = db::insert(&c, "INSERT INTO shows (name, folder_name, start_date, end_date, time_source) VALUES ('Show','Show','2026-12-10','2026-12-11','mtime_end')", &[]).unwrap();
        db::seed_show(&c, show).unwrap();
        let space = |name: &str, code: &str| db::insert(&c, "INSERT INTO spaces (show_id, name, code) VALUES (?,?,?)", &[json!(show), json!(name), json!(code)]).unwrap();
        let (room_a, room_b) = (space("Room A", "A"), space("Room B", "B"));
        let sess = |space: i64, title: &str, who: &str, start: &str, end: &str| db::insert(&c, "INSERT INTO sessions (show_id, space_id, title, speakers, date, start_time, end_time) VALUES (?,?,?,?,'2026-12-10',?,?)",
                                                                                            &[json!(show), json!(space), json!(title), json!(who), json!(start), json!(end)]).unwrap();
        let (first, second) = (sess(room_a, "Compose in anger", "Ada Lovelace", "10:20", "11:00"), sess(room_a, "Gradle, slowly", "Walter Pemberton Jr.", "11:15", "11:55"));
        // a name that ends in a full stop does not double it
        let got = apply(&c, second, &json!({"speakers": "Grace Hopper"})).unwrap();
        assert!(got["words"].as_str().unwrap().ends_with("Before: the speaker was Walter Pemberton Jr."), "{got}");
        apply(&c, second, &json!({"undo": true})).unwrap();
        let off = db::insert(&c, "INSERT INTO offloads (show_id, source_path, label, created_at) VALUES (?, '/Volumes/Untitled', 'Untitled', 'now')", &[json!(show)]).unwrap();
        // last written at 11:00 by its own clock, 40 minutes long
        use chrono::TimeZone;
        let mtime = chrono::Local.with_ymd_and_hms(2026, 12, 10, 11, 0, 0).unwrap().timestamp();
        let clip = db::insert(&c, "INSERT INTO assets (show_id, offload_id, source_path, rel_path, file_name, size, mtime, kind, probe, duration, fps, rec_start, rec_end, created_at)
                                   VALUES (?,?,'/Volumes/Untitled/CLIP/ROOMA0001.MP4','CLIP/ROOMA0001.MP4','ROOMA0001.MP4',1,?,'video','{\"streams\":[]}',2400,50,'2026-12-10T10:20:00','2026-12-10T11:00:00','now')",
                              &[json!(show), json!(off), json!(mtime)]).unwrap();
        sort::derive(&c, clip).unwrap();
        let of = |id: i64| db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(id)], "asset").unwrap();
        assert_eq!(i(&of(clip), "session_id"), Some(first));

        // nothing different: said, not recorded
        assert_eq!(apply(&c, first, &json!({"title": "Compose in anger", "start_time": "10:20:00"})).unwrap_err().to_string(), "nothing about the session was changed");
        // the speaker is swapped
        let got = apply(&c, first, &json!({"speakers": "Grace Hopper", "note": "Ada was ill"})).unwrap();
        assert_eq!(got["words"], json!(format!("This session changed on the day ({}). Before: the speaker was Ada Lovelace. Ada was ill.", s(&got["session"], "changed_at").replace('T', " ").chars().take(16).collect::<String>())));
        assert_eq!((got["session"]["was"]["speakers"].as_str(), got["session"]["was"]["space"].as_str(), got["recordings_moved"].as_i64()), (Some("Ada Lovelace"), Some("Room A"), Some(0)));
        // changed again: how the schedule first had it is what is kept
        let got = apply(&c, first, &json!({"speakers": "Grace Hopper; Alan Kay", "space_id": room_b})).unwrap();
        assert_eq!((got["session"]["was"]["speakers"].as_str(), got["session"]["was"]["space_id"].as_i64()), (Some("Ada Lovelace"), Some(room_a)));
        assert!(got["words"].as_str().unwrap().contains("the speaker was Ada Lovelace; the space was Room A. Ada was ill."), "{got}");
        // the session left the room the recording was made in: the recording no longer belongs to it
        assert_eq!((got["recordings_moved"].as_i64(), i(&of(clip), "session_id")), (Some(1), None));
        // put back by hand: no longer a change
        let got = apply(&c, first, &json!({"speakers": "Ada Lovelace", "space_id": room_a})).unwrap();
        assert_eq!((got["session"]["was"].is_null(), got["words"].is_null(), i(&of(clip), "session_id")), (true, true, Some(first)));

        // cancelled: it stays in the schedule and claims no recording
        let got = apply(&c, first, &json!({"cancelled": true, "note": "room flooded"})).unwrap();
        assert_eq!((i(&got["session"], "cancelled"), i(&of(clip), "session_id")), (Some(1), None));
        assert!(got["words"].as_str().unwrap().starts_with("This session was cancelled (") && got["words"].as_str().unwrap().ends_with("). room flooded."), "{got}");
        // undone
        let got = apply(&c, first, &json!({"undo": true})).unwrap();
        assert_eq!((i(&got["session"], "cancelled"), got["session"]["was"].is_null(), i(&of(clip), "session_id")), (Some(0), true, Some(first)));
        // it took place and the client asked for it not to be recorded: a state of its own, which claims no recording either
        let got = apply(&c, first, &json!({"state": "not_recorded", "note": "asked by the client on the morning"})).unwrap();
        assert_eq!((i(&got["session"], "cancelled"), super::off(&got["session"]), i(&of(clip), "session_id")), (Some(2), Some("not recorded: client's request"), None));
        assert!(got["words"].as_str().unwrap().starts_with("This session took place and was not recorded, at the client's request (") && got["words"].as_str().unwrap().ends_with("). asked by the client on the morning."), "{got}");
        assert_eq!(apply(&c, first, &json!({"state": "postponed"})).unwrap_err().to_string(), "\"postponed\" is not a state a session can be in");
        // on again: no longer a change
        let got = apply(&c, first, &json!({"state": "on"})).unwrap();
        assert_eq!((i(&got["session"], "cancelled"), super::off(&got["session"]), got["session"]["was"].is_null(), i(&of(clip), "session_id")), (Some(0), None, true, Some(first)));
        assert_eq!(apply(&c, first, &json!({"undo": true})).unwrap_err().to_string(), "this session has not been changed on the day");
        assert_eq!(apply(&c, second, &json!({"title": " "})).unwrap_err().to_string(), "a session needs a title");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn word_is_left_in_a_folder_made_under_the_old_name() {
        let dir = std::env::temp_dir().join(format!("wyvern-readme-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (old, new) = (dir.join("1020 A Ada Lovelace"), dir.join("1020 A Grace Hopper"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("keep.txt"), b"x").unwrap();
        read_me(&old, &new, Some("This session changed on the day (2026-12-10 09:58). Before: the speakers were Ada Lovelace. Ada was ill.")).unwrap();
        let text = std::fs::read_to_string(old.join("READ ME - this session changed.txt")).unwrap();
        assert!(text.contains("    1020 A Ada Lovelace\r\n") && text.contains("Before: the speakers were Ada Lovelace. Ada was ill.") && text.contains("    1020 A Grace Hopper    (beside this folder)\r\n"), "{text}");
        assert_eq!(from_here(&dir.join("Day1/Room A/1020 A Ada"), &dir.join("Day1/Room B/1020 B Ada")), "../../Room B/1020 B Ada    (2 folders up from this folder, then down)");
        assert!(old.join("keep.txt").is_file());
        moved_out(&old, &["programme/RoomA_.mp4  ->  Day 1/Room A/10.20 Compose in anger - Grace Hopper/programme/RoomA_.mp4".into()], None).unwrap();
        moved_out(&old, &["camera/C0001.MP4  ->  Day 1/Room A/10.20 Compose in anger - Grace Hopper/camera/C0001.MP4".into()], Some("Ada was ill.")).unwrap();
        let text = std::fs::read_to_string(old.join("READ ME - recordings moved.txt")).unwrap();
        assert_eq!((text.matches("The schedule changed after this folder was made.").count(), text.matches("  ->  ").count(), text.contains(": Ada was ill.")), (1, 2, true), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

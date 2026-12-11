//! Automatic sorting: which space, recording type and session a file belongs to,
//! from where it sat on the source and when it was recorded. Anything the user has
//! placed by hand (sort_status = manual) is left alone.

use crate::db::{self, i, s};
use crate::{probe, scheme};
use anyhow::Result;
use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use rusqlite::Connection;
use serde_json::{json, Value};

fn norm(v: &str) -> String {
    v.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

fn words(v: &str) -> Vec<String> {
    v.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
}

/// How strongly `needle` (a name, code or pattern) shows up in the path parts.
/// Short needles must match a whole word; longer ones may sit inside a part.
fn score(needle: &str, parts: &[String]) -> usize {
    let n = norm(needle);
    if n.is_empty() {
        return 0;
    }
    for p in parts {
        if words(p).iter().any(|w| *w == n) || (n.len() >= 3 && norm(p).contains(&n)) {
            return n.len();
        }
    }
    0
}

fn best<'a>(cands: &'a [Value], parts: &[String], names: impl Fn(&Value) -> Vec<String>) -> Option<&'a Value> {
    let mut top: Option<(usize, &Value)> = None;
    let mut tie = false;
    for c in cands {
        let sc = names(c).iter().map(|n| score(n, parts)).max().unwrap_or(0);
        if sc == 0 {
            continue;
        }
        match top {
            Some((t, _)) if sc == t => tie = true,
            Some((t, _)) if sc < t => {}
            _ => {
                top = Some((sc, c));
                tie = false;
            }
        }
    }
    if tie { None } else { top.map(|t| t.1) }
}

pub fn session_span(sess: &Value) -> Option<(NaiveDateTime, NaiveDateTime)> {
    let d = NaiveDate::parse_from_str(&s(sess, "date"), "%Y-%m-%d").ok()?;
    let t = |k: &str| {
        let v = s(sess, k);
        NaiveTime::parse_from_str(&v, "%H:%M").or_else(|_| NaiveTime::parse_from_str(&v, "%H:%M:%S")).ok()
    };
    let a = d.and_time(t("start_time")?);
    let mut b = d.and_time(t("end_time").unwrap_or(t("start_time")? + Duration::minutes(30)));
    if b <= a {
        b += Duration::days(1);
    }
    Some((a, b))
}

/// The session in `space_id` this recording overlaps most, with the seconds of overlap.
pub fn match_session(c: &Connection, show_id: i64, space_id: i64, a: NaiveDateTime, b: NaiveDateTime) -> Result<Option<(Value, i64)>> {
    let mut top: Option<(Value, i64)> = None;
    for sess in db::q(c, "SELECT * FROM sessions WHERE show_id=? AND space_id=?", &[json!(show_id), json!(space_id)])? {
        let Some((sa, sb)) = session_span(&sess) else { continue };
        let ov = (b.min(sb) - a.max(sa)).num_seconds();
        if ov > 0 && top.as_ref().map(|t| ov > t.1).unwrap_or(true) {
            top = Some((sess, ov));
        }
    }
    Ok(top)
}

/// Is `other` a file a camera or recorder wrote to go with the recording `media`: its
/// sidecar, index or thumbnail, named after it (C0001.MP4 has C0001M01.XML)? If so,
/// what the name adds to the recording's: a few letters and digits after its stem
/// ("M01", or nothing), or the recording's own extension (C0001.MP4.xmp).
pub fn companion_tail(media: &str, other: &str) -> Option<String> {
    let (ms, mext) = scheme::split_ext(media);
    let (os, _) = scheme::split_ext(other);
    if ms.is_empty() || media == other {
        return None;
    }
    if os.to_lowercase() == media.to_lowercase() && !mext.is_empty() {
        return Some(mext);
    }
    let head = os.get(..ms.len())?;
    if head.to_lowercase() != ms.to_lowercase() {
        return None;
    }
    let rest = &os[ms.len()..];
    (rest.len() <= 4 && rest.chars().all(|c| c.is_ascii_alphanumeric())).then(|| rest.to_string())
}

/// File a companion with the recording it belongs to: same space, type and session,
/// and (see `scheme::dest_rel`) the same folder under the same name.
pub fn follow(c: &Connection, asset_id: i64) -> Result<()> {
    let a = db::must(c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
    let lead = match i(&a, "companion_of") {
        Some(id) => db::one(c, "SELECT * FROM assets WHERE id=?", &[json!(id)])?,
        None => None,
    };
    let Some(lead) = lead.filter(|_| s(&a, "sort_status") != "manual") else { return Ok(()) };
    db::exec(
        c,
        "UPDATE assets SET space_id=?, type_id=?, session_id=?, sort_status=?, sort_note=? WHERE id=?",
        &[lead["space_id"].clone(), lead["type_id"].clone(), lead["session_id"].clone(),
          json!(if s(&lead, "sort_status") == "unsorted" { "unsorted" } else { "auto" }), json!(format!("filed with {}", s(&lead, "file_name"))), json!(asset_id)],
    )?;
    scheme::refresh(c, asset_id)?;
    Ok(())
}

/// After an offload has been read: tie each file that is not a recording to the
/// recording it was written for, if it sat in the same folder under its name. Such a
/// file has no recording time or session of its own, and filed on its own it lands
/// apart from its recording, where nothing that reads it will look.
pub fn link_companions(c: &Connection, offload_id: i64) -> Result<()> {
    let rows = db::q(
        c,
        "SELECT id, kind, rel_path, file_name, sort_status, companion_of FROM assets WHERE offload_id=? AND status NOT IN ('duplicate','excluded')",
        &[json!(offload_id)],
    )?;
    let folder = |a: &Value| s(a, "rel_path").rsplit_once('/').map(|x| x.0.to_string()).unwrap_or_default();
    let mut media: std::collections::HashMap<String, Vec<&Value>> = std::collections::HashMap::new();
    for a in rows.iter().filter(|a| s(a, "kind") != "other") {
        media.entry(folder(a)).or_default().push(a);
    }
    for a in rows.iter().filter(|a| s(a, "kind") == "other" && s(a, "sort_status") != "manual") {
        // the recording with the longest name that fits: C00010M01.XML is C00010's, not C0001's
        let lead = media
            .get(&folder(a))
            .into_iter()
            .flatten()
            .filter(|m| companion_tail(&s(m, "file_name"), &s(a, "file_name")).is_some())
            .max_by_key(|m| scheme::split_ext(&s(m, "file_name")).0.len());
        let Some(lead) = lead else { continue };
        if i(a, "companion_of") != i(lead, "id") {
            db::exec(c, "UPDATE assets SET companion_of=? WHERE id=?", &[lead["id"].clone(), a["id"].clone()])?;
        }
        follow(c, i(a, "id").unwrap_or(0))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn companions_are_known_by_name() {
        let tail = |m: &str, o: &str| companion_tail(m, o);
        assert_eq!(tail("C0001.MP4", "C0001M01.XML").as_deref(), Some("M01"));
        assert_eq!(tail("GALLERY0003.MXF", "gallery0003m01.xml").as_deref(), Some("m01"));
        assert_eq!(tail("clip.mov", "clip.srt").as_deref(), Some(""));
        assert_eq!(tail("C0001.MP4", "C0001.MP4.xmp").as_deref(), Some(".MP4"));
        assert_eq!(tail("C0001.MP4", "C0002M01.XML"), None);
        assert_eq!(tail("C0001.MP4", "C0001 notes for the editor.txt"), None);
        assert_eq!(tail("C0001.MP4", "C0001.MP4"), None);
    }

    /// A card as a Sony camcorder leaves it, offloaded: each sidecar is filed beside its
    /// clip, and follows it when the clip is renamed or moved to another session.
    #[test]
    fn a_sidecar_is_filed_with_its_recording() {
        let path = std::env::temp_dir().join(format!("wyvern-sort-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let c = db::open(&path).unwrap();
        let show = db::insert(&c, "INSERT INTO shows (name, folder_name, start_date, end_date) VALUES ('Show','Show','2026-12-10','2026-12-11')", &[]).unwrap();
        db::seed_show(&c, show).unwrap();
        let space = db::insert(&c, "INSERT INTO spaces (show_id, name, code) VALUES (?, 'Gallery Hall', 'GH')", &[json!(show)]).unwrap();
        let sess = |start: &str, end: &str| db::insert(&c, "INSERT INTO sessions (show_id, space_id, title, date, start_time, end_time) VALUES (?,?,?,?,?,?)",
                                                       &[json!(show), json!(space), json!("Talk"), json!("2026-12-10"), json!(start), json!(end)]).unwrap();
        let (_first, second) = (sess("11:15", "11:35"), sess("13:50", "14:30"));
        let off = db::insert(&c, "INSERT INTO offloads (show_id, source_path, label, created_at) VALUES (?, '/card', 'Gallery Hall cam', 'now')", &[json!(show)]).unwrap();
        let add = |name: &str, kind: &str, rec: Option<(&str, &str)>| {
            let id = db::insert(&c, "INSERT INTO assets (show_id, offload_id, source_path, rel_path, file_name, size, mtime, kind, rec_start, rec_end, created_at) VALUES (?,?,?,?,?,1,1,?,?,?,'now')",
                                &[json!(show), json!(off), json!(format!("/card/XDROOT/Clip/{name}")), json!(format!("XDROOT/Clip/{name}")), json!(name), json!(kind),
                                  json!(rec.map(|r| format!("2026-12-10T{}", r.0))), json!(rec.map(|r| format!("2026-12-10T{}", r.1)))]).unwrap();
            autosort(&c, id).unwrap();
            id
        };
        // the sidecar is read first here, as it is when its name sorts ahead of the clip's
        let xml = add("GALLERY0003M01.XML", "other", None);
        let clip = add("GALLERY0003.MXF", "video", Some(("11:12:01", "11:37:30")));
        let stray = add("MEDIAPRO.XML", "other", None);
        let dest = |id: i64| s(&db::must(&c, "SELECT dest_rel FROM assets WHERE id=?", &[json!(id)], "asset").unwrap(), "dest_rel");
        // on its own it has no day to be filed under
        assert_eq!(dest(xml), "01_INGEST/Day0_undated/Gallery-Hall/CAM-ISO/GALLERY0003M01.XML");
        link_companions(&c, off).unwrap();
        assert_eq!(dest(clip), "01_INGEST/Day1_2026-12-10/Gallery-Hall/CAM-ISO/GALLERY0003.MXF");
        assert_eq!(dest(xml), "01_INGEST/Day1_2026-12-10/Gallery-Hall/CAM-ISO/GALLERY0003M01.XML");
        assert_eq!(dest(stray), "01_INGEST/Day0_undated/Gallery-Hall/CAM-ISO/MEDIAPRO.XML");
        let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(xml)], "asset").unwrap();
        assert_eq!((i(&a, "companion_of"), s(&a, "sort_note")), (Some(clip), "filed with GALLERY0003.MXF".into()));
        assert!(i(&a, "session_id").is_some());

        // the clip renamed by the scheme, and moved to another session by hand
        db::exec(&c, "UPDATE recording_types SET name_template='{start}_{stem}' WHERE show_id=?", &[json!(show)]).unwrap();
        db::exec(&c, "UPDATE assets SET session_id=?, sort_status='manual' WHERE id=?", &[json!(second), json!(clip)]).unwrap();
        scheme::refresh(&c, clip).unwrap();
        assert_eq!(dest(clip), "01_INGEST/Day1_2026-12-10/Gallery-Hall/CAM-ISO/1350_GALLERY0003.MXF");
        assert_eq!(dest(xml), "01_INGEST/Day1_2026-12-10/Gallery-Hall/CAM-ISO/1350_GALLERY0003M01.XML");
        assert_eq!(i(&db::must(&c, "SELECT session_id FROM assets WHERE id=?", &[json!(xml)], "asset").unwrap(), "session_id"), Some(second));
        drop(c);
        let _ = std::fs::remove_file(&path);
    }
}

pub fn autosort(c: &Connection, asset_id: i64) -> Result<()> {
    let a = db::must(c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
    if s(&a, "sort_status") == "manual" {
        scheme::refresh(c, asset_id)?;
        return Ok(());
    }
    if i(&a, "companion_of").is_some() {
        // goes where its recording goes
        return follow(c, asset_id);
    }
    let show_id = i(&a, "show_id").unwrap_or(0);
    let offload = match i(&a, "offload_id") {
        Some(id) => db::one(c, "SELECT * FROM offloads WHERE id=?", &[json!(id)])?.unwrap_or(Value::Null),
        None => Value::Null,
    };
    let spaces = db::q(c, "SELECT * FROM spaces WHERE show_id=?", &[json!(show_id)])?;
    let types = db::q(c, "SELECT * FROM recording_types WHERE show_id=?", &[json!(show_id)])?;

    // Folders and the file name itself, nearest first, then the card label.
    let rel = s(&a, "rel_path");
    let mut parts: Vec<String> = rel.split('/').rev().map(|p| scheme::split_ext(p).0).collect();
    let src = s(&a, "source_path");
    let depth = rel.split('/').count();
    let above: Vec<&str> = src.split('/').rev().skip(depth).take(3).collect();
    parts.extend(above.iter().map(|p| p.to_string()));
    parts.push(s(&offload, "label"));

    let mut notes = Vec::new();
    let mut space_id = None;
    if let Some(sp) = best(&spaces, &parts, |x| vec![s(x, "name"), s(x, "code")]) {
        space_id = i(sp, "id");
        notes.push(format!("space from path ({})", s(sp, "name")));
    } else if let Some(id) = i(&offload, "space_id") {
        space_id = Some(id);
        notes.push("space from offload default".into());
    } else if spaces.len() == 1 {
        space_id = i(&spaces[0], "id");
        notes.push("only one space in the show".into());
    }

    let mut type_id = None;
    let type_names = |x: &Value| {
        let mut v = vec![s(x, "code"), s(x, "name")];
        v.extend(s(x, "patterns").split(',').map(|p| p.trim().to_string()));
        v
    };
    let kind = s(&a, "kind");
    let audio_types: Vec<&Value> = types.iter().filter(|t| s(t, "content") == "audio").collect();
    if let Some(t) = best(&types, &parts, type_names) {
        type_id = i(t, "id");
        notes.push(format!("type from path ({})", s(t, "code")));
    } else if kind == "audio" && audio_types.len() == 1 {
        type_id = i(audio_types[0], "id");
        notes.push("audio-only file".into());
    } else if let Some(id) = i(&offload, "type_id") {
        type_id = Some(id);
        notes.push("type from offload default".into());
    }

    let mut session_id = None;
    let span = probe::parse_dt(&s(&a, "rec_start")).zip(probe::parse_dt(&s(&a, "rec_end")));
    match (space_id, span) {
        (Some(sp), Some((ra, rb))) if kind != "other" => match match_session(c, show_id, sp, ra, rb)? {
            Some((sess, ov)) => {
                let (sa, sb) = session_span(&sess).unwrap();
                let rec_len = (rb - ra).num_seconds().max(1);
                if ov >= 60 || ov * 5 >= rec_len {
                    session_id = i(&sess, "id");
                    let pct = 100 * ov / (sb - sa).num_seconds().max(1);
                    notes.push(format!("session by time, covers {pct}% of slot"));
                } else {
                    notes.push("no session: overlap with the schedule too short".into());
                }
            }
            None => notes.push("no session at that time in this space".into()),
        },
        (Some(_), None) if kind != "other" => notes.push("no recording time in the file".into()),
        _ => {}
    }

    let status = if space_id.is_some() && type_id.is_some() { "auto" } else { "unsorted" };
    if space_id.is_none() {
        notes.push("space unknown".into());
    }
    if type_id.is_none() {
        notes.push("type unknown".into());
    }
    db::exec(
        c,
        "UPDATE assets SET space_id=?, type_id=?, session_id=?, sort_status=?, sort_note=? WHERE id=?",
        &[json!(space_id), json!(type_id), json!(session_id), json!(status), json!(notes.join("; ")), json!(asset_id)],
    )?;
    scheme::refresh(c, asset_id)?;
    Ok(())
}

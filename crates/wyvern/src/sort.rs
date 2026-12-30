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
/// Short needles must match a whole word; longer ones may sit inside a part, but not
/// inside a Tascam, which is not a "cam".
fn score(needle: &str, parts: &[String]) -> usize {
    let n = norm(needle);
    if n.is_empty() {
        return 0;
    }
    for p in parts {
        if words(p).iter().any(|w| *w == n) || (n.len() >= 3 && norm(p).replace("tascam", " ").contains(&n)) {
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
    // a cancelled session did not happen: whatever was recorded in its slot is not its recording
    for sess in db::q(c, "SELECT * FROM sessions WHERE show_id=? AND space_id=? AND cancelled=0", &[json!(show_id), json!(space_id)])? {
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
    let Some(lead) = lead.filter(|_| s(&a, "sort_status") != "manual" && fixed_of(&a).is_empty()) else { return Ok(()) };
    db::exec(
        c,
        "UPDATE assets SET space_id=?, type_id=?, session_id=?, input_id=?, seq=?, sort_status=?, sort_note=? WHERE id=?",
        &[lead["space_id"].clone(), lead["type_id"].clone(), lead["session_id"].clone(), lead["input_id"].clone(), json!(s(&lead, "seq")),
          json!(if s(&lead, "sort_status") == "unsorted" { "unsorted" } else { "auto" }), json!(format!("filed with {}", s(&lead, "file_name"))), json!(asset_id)],
    )?;
    if s(&lead, "status") == "excluded" && lead["ruled"]["exclude"] == json!(true) {
        // a filter left its recording out: it goes with it
        db::exec(c, "UPDATE assets SET status='excluded' WHERE id=? AND status='scanned'", &[json!(asset_id)])?;
    }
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
        "SELECT id, kind, rel_path, file_name, sort_status, companion_of FROM assets WHERE offload_id=? AND status NOT IN ('duplicate','excluded','replaced')",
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

    /// A camera whose clock is an hour fast, on a card that does not say which room it
    /// was in. A filter says both; a person then overrules the filter, one thing at a
    /// time, and hands each thing back.
    #[test]
    fn a_filter_and_a_hand_each_have_their_say() {
        use chrono::TimeZone;
        let path = std::env::temp_dir().join(format!("wyvern-fix-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let c = db::open(&path).unwrap();
        let show = db::insert(&c, "INSERT INTO shows (name, folder_name, start_date, end_date, time_source) VALUES ('Show','Show','2026-12-10','2026-12-11','mtime_end')", &[]).unwrap();
        db::seed_show(&c, show).unwrap();
        let space = |name: &str, code: &str| db::insert(&c, "INSERT INTO spaces (show_id, name, code) VALUES (?,?,?)", &[json!(show), json!(name), json!(code)]).unwrap();
        let (room_a, room_bc) = (space("Room A", "A"), space("Room BC", "BC"));
        let sess = |space: i64, title: &str, start: &str, end: &str| db::insert(&c, "INSERT INTO sessions (show_id, space_id, title, date, start_time, end_time) VALUES (?,?,?,'2026-12-10',?,?)",
                                                                                 &[json!(show), json!(space), json!(title), json!(start), json!(end)]).unwrap();
        let (a_1020, bc_1020, bc_1115) = (sess(room_a, "A at 10:20", "10:20", "11:00"), sess(room_bc, "BC at 10:20", "10:20", "11:00"), sess(room_bc, "BC at 11:15", "11:15", "11:55"));
        let cam = i(&db::must(&c, "SELECT id FROM recording_types WHERE show_id=? AND code='CAM-ISO'", &[json!(show)], "type").unwrap(), "id").unwrap();
        let pgm = i(&db::must(&c, "SELECT id FROM recording_types WHERE show_id=? AND code='PGM'", &[json!(show)], "type").unwrap(), "id").unwrap();
        let off = db::insert(&c, "INSERT INTO offloads (show_id, source_path, label, created_at) VALUES (?, '/Volumes/Untitled', 'Untitled', 'now')", &[json!(show)]).unwrap();
        // last written at 11:55 by its own clock, 35 minutes long: it says it started at 11:20
        let mtime = chrono::Local.with_ymd_and_hms(2026, 12, 10, 11, 55, 0).unwrap().timestamp();
        let add = |name: &str| db::insert(&c, "INSERT INTO assets (show_id, offload_id, source_path, rel_path, file_name, size, mtime, kind, probe, duration, fps, rec_start, rec_end, created_at)
                                               VALUES (?,?,?,?,?,1,?,'video','{\"streams\":[]}',2100,50,'2026-12-10T11:20:00','2026-12-10T11:55:00','now')",
                                          &[json!(show), json!(off), json!(format!("/Volumes/Untitled/CLIP/{name}")), json!(format!("CLIP/{name}")), json!(name), json!(mtime)]).unwrap();
        let clip = add("ROOMBC0001.MP4");
        let get = |id: i64| db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(id)], "asset").unwrap();
        let place = |id: i64| { let a = get(id); (i(&a, "space_id"), i(&a, "type_id"), i(&a, "session_id"), s(&a, "rec_start")[11..].to_string(), s(&a, "sort_status")) };

        // nothing says what it is: the name gives the room, and its own clock the later session
        derive(&c, clip).unwrap();
        assert_eq!(place(clip), (Some(room_bc), None, Some(bc_1115), "11:20:00".into(), "unsorted".into()));

        let rule = |name: &str, conds: Value, actions: Value| db::insert(&c, "INSERT INTO ingest_rules (show_id, strand, name, conditions, actions) VALUES (?, 'recording', ?, ?, ?)", &[json!(show), json!(name), conds, actions]).unwrap();
        rule("50 a second is a camera", json!([{"field": "fps", "op": "is", "value": 50}]), json!({"type_id": cam}));
        let fast = rule("Room BC camera clock", json!([{"field": "name", "op": "like", "value": "ROOMBC*"}]), json!({"shift": -3600}));
        derive(&c, clip).unwrap();
        assert_eq!(place(clip), (Some(room_bc), Some(cam), Some(bc_1020), "10:20:00".into(), "auto".into()));
        let note = s(&get(clip), "sort_note");
        assert!(note.contains("type by the filter \u{201c}50 a second is a camera\u{201d}") && note.contains("time moved \u{2212}01:00:00 by the filter \u{201c}Room BC camera clock\u{201d}"), "{note}");
        assert_eq!(s(&get(clip), "dest_rel"), "01_INGEST/Day1_2026-12-10/Room-BC/CAM-ISO/ROOMBC0001.MP4");

        // a person says it was Room A: the session is found again there, the filter's type stays
        let set = |k: &str, v: Value| fix(&c, clip, &[(k.to_string(), v)].into_iter().collect(), &[]).unwrap();
        set("space_id", json!(room_a));
        assert_eq!(place(clip), (Some(room_a), Some(cam), Some(a_1020), "10:20:00".into(), "manual".into()));
        assert!(s(&get(clip), "sort_note").starts_with("space set by hand; type by the filter"));
        // and that it is the programme, whatever the filter says
        set("type_id", json!(pgm));
        assert_eq!(place(clip).1, Some(pgm));
        // the time set by hand: the filter's hour no longer comes off it, and no session is at that time
        set("rec_start", json!("2026-12-10T14:00:00"));
        let a = get(clip);
        assert_eq!((s(&a, "rec_start"), s(&a, "rec_end"), i(&a, "session_id")), ("2026-12-10T14:00:00".into(), "2026-12-10T14:35:00".into(), None));
        // "not in a session" can be said outright, and a session chosen settles the space
        set("session_id", Value::Null);
        assert!(s(&get(clip), "sort_note").contains("set by hand: not in a session"));
        fix(&c, clip, &[("session_id".to_string(), json!(bc_1115))].into_iter().collect(), &["space_id".to_string()]).unwrap();
        assert_eq!(place(clip), (Some(room_bc), Some(pgm), Some(bc_1115), "14:00:00".into(), "manual".into()));

        // each thing handed back on its own, then everything
        fix(&c, clip, &Default::default(), &["rec_start".to_string(), "session_id".to_string()]).unwrap();
        assert_eq!(place(clip), (Some(room_bc), Some(pgm), Some(bc_1020), "10:20:00".into(), "manual".into()));
        fix(&c, clip, &Default::default(), &FIXABLE.iter().map(|k| k.to_string()).collect::<Vec<_>>()).unwrap();
        assert_eq!(place(clip), (Some(room_bc), Some(cam), Some(bc_1020), "10:20:00".into(), "auto".into()));
        assert!(get(clip)["fixed"].is_null());

        // a filter leaves files out; one a person brings back stays; a copied one is never left out
        let copied = add("ROOMBC0002.MP4");
        db::exec(&c, "UPDATE assets SET status='copied' WHERE id=?", &[json!(copied)]).unwrap();
        db::exec(&c, "UPDATE ingest_rules SET actions=? WHERE id=?", &[json!({"exclude": true}), json!(fast)]).unwrap();
        derive(&c, clip).unwrap();
        derive(&c, copied).unwrap();
        assert_eq!((s(&get(clip), "status"), s(&get(copied), "status")), ("excluded".into(), "copied".into()));
        db::exec(&c, "UPDATE assets SET status='scanned' WHERE id=?", &[json!(clip)]).unwrap();
        fix(&c, clip, &[("include".to_string(), json!(true))].into_iter().collect(), &[]).unwrap();
        assert_eq!((s(&get(clip), "status"), s(&get(clip), "sort_status")), ("scanned".into(), "auto".into()));
        // the filter switched off: what it left out comes back
        let third = add("ROOMBC0003.MP4");
        derive(&c, third).unwrap();
        assert_eq!(s(&get(third), "status"), "excluded");
        db::exec(&c, "UPDATE ingest_rules SET enabled=0 WHERE id=?", &[json!(fast)]).unwrap();
        derive(&c, third).unwrap();
        assert_eq!((s(&get(third), "status"), s(&get(third), "rec_start")), ("scanned".into(), "2026-12-10T11:20:00".into()));
        drop(c);
        let _ = std::fs::remove_file(&path);
    }
}

/// What a person may set over what is worked out for a recording.
pub const FIXABLE: &[&str] = &["space_id", "type_id", "session_id", "input_id", "rec_start"];

/// What has been set by hand for a recording. One placed by hand before each thing
/// could be set on its own has all three of its places set.
pub fn fixed_of(a: &Value) -> serde_json::Map<String, Value> {
    match a["fixed"].as_object() {
        Some(m) => m.clone(),
        None if s(a, "sort_status") == "manual" => ["space_id", "type_id", "session_id"].iter().map(|k| (k.to_string(), a[*k].clone())).collect(),
        None => Default::default(),
    }
}

/// Work out everything about a recording that is worked out: what the show's ingest
/// filters say of it, when it was recorded, and where it belongs. What a person has
/// set is kept; a filter comes next; the path and the clock last.
pub fn derive(c: &Connection, asset_id: i64) -> Result<()> {
    let a = db::must(c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
    if i(&a, "companion_of").is_none() {
        let show_id = i(&a, "show_id").unwrap_or(0);
        let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
        let label = match i(&a, "offload_id") {
            Some(id) => db::one(c, "SELECT label FROM offloads WHERE id=?", &[json!(id)])?.map(|o| s(&o, "label")).unwrap_or_default(),
            None => String::new(),
        };
        let ruled = crate::rules::apply(&crate::rules::load(c, show_id, "recording")?, &crate::rules::of_asset(&a, &show, &label));
        db::exec(c, "UPDATE assets SET ruled=? WHERE id=?", &[ruled.clone(), json!(asset_id)])?;
        // a filter leaves out only what has not been copied, and never what a person brought back
        let fixed = fixed_of(&a);
        if ruled["exclude"] == json!(true) && fixed.get("include") != Some(&json!(true)) {
            db::exec(c, "UPDATE assets SET status='excluded' WHERE id=? AND status='scanned'", &[json!(asset_id)])?;
        } else if a["ruled"]["exclude"] == json!(true) && s(&a, "status") == "excluded" {
            // the filter that left it out no longer does
            db::exec(c, "UPDATE assets SET status='scanned' WHERE id=?", &[json!(asset_id)])?;
        }
        let slow = offload_shift(c, &a)?;
        retime(c, &a, &show, &ruled, &fixed, slow)?;
    }
    autosort(c, asset_id)
}

/// The seconds a recording's times are moved by for the clock of the recorder it came from.
fn offload_shift(c: &Connection, a: &Value) -> Result<i64> {
    Ok(match i(a, "offload_id") {
        Some(id) => db::one(c, "SELECT shift FROM offloads WHERE id=?", &[json!(id)])?.and_then(|o| i(&o, "shift")).unwrap_or(0),
        None => 0,
    })
}

/// When a recording ran: as set by hand; else where its sound was found against the
/// programme; else its own clock, by the filter's choice of clock or the show's, moved
/// by what its recorder's clock was out and by what a filter says.
fn retime(c: &Connection, a: &Value, show: &Value, ruled: &Value, fixed: &serde_json::Map<String, Value>, by_recorder: i64) -> Result<()> {
    let dur = db::f(a, "duration");
    let span = if let Some(start) = fixed.get("rec_start").and_then(|v| v.as_str()).and_then(probe::parse_dt) {
        let end = start + Duration::milliseconds((dur.unwrap_or(0.0) * 1000.0) as i64);
        Some((start.format("%Y-%m-%dT%H:%M:%S").to_string(), end.format("%Y-%m-%dT%H:%M:%S").to_string()))
    } else if a["sync"]["confident"] == json!(true) {
        // set where its sound was found; a time set by hand since then has been taken off again
        crate::finish::parse_ts(&s(&a["sync"], "start")).map(|t| {
            let whole = t + Duration::milliseconds(500);
            let whole = whole - Duration::nanoseconds(chrono::Timelike::nanosecond(&whole) as i64);
            let end = whole + Duration::milliseconds((dur.unwrap_or(0.0) * 1000.0) as i64);
            (whole.format("%Y-%m-%dT%H:%M:%S").to_string(), end.format("%Y-%m-%dT%H:%M:%S").to_string())
        })
    } else if s(a, "kind") != "other" && a["probe"].is_object() {
        let source = Some(s(ruled, "time_source")).filter(|t| !t.is_empty()).unwrap_or_else(|| s(show, "time_source"));
        Some(probe::span(&a["probe"], dur, i(a, "mtime").unwrap_or(0), &source, i(ruled, "shift").unwrap_or(0) + by_recorder))
    } else {
        None
    };
    if let Some((start, end)) = span {
        if start != s(a, "rec_start") || end != s(a, "rec_end") {
            db::exec(c, "UPDATE assets SET rec_start=?, rec_end=? WHERE id=?", &[json!(start), json!(end), a["id"].clone()])?;
        }
    }
    Ok(())
}

/// Where a recording belongs: its space, recording type and session. Each is what a
/// person set if they set it, else what a filter says, else what its path and its time
/// say. (`derive` reads the filters first; this uses what they said.) A type its space's
/// input map gives comes after a filter's and before one guessed from the path.
pub fn autosort(c: &Connection, asset_id: i64) -> Result<()> {
    let a = db::must(c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
    let fixed = fixed_of(&a);
    let by_hand = |k: &str| fixed.contains_key(k);
    if i(&a, "companion_of").is_some() && !["space_id", "type_id", "session_id", "input_id"].iter().any(|k| by_hand(k)) {
        // goes where its recording goes
        return follow(c, asset_id);
    }
    let ruled = &a["ruled"];
    let by_rule = |k: &str| i(ruled, k).map(|v| (v, s(&ruled["by"], k)));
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
    if by_hand("space_id") {
        space_id = fixed["space_id"].as_i64();
        notes.push("space set by hand".into());
    } else if let Some((id, rule)) = by_rule("space_id").filter(|(id, _)| spaces.iter().any(|x| i(x, "id") == Some(*id))) {
        space_id = Some(id);
        notes.push(format!("space by the filter \u{201c}{rule}\u{201d}"));
    } else if let Some(id) = i(&offload, "recorder_space_id").filter(|id| spaces.iter().any(|x| i(x, "id") == Some(*id))) {
        // where the recorder stood is known; a name on its card is only a guess at it
        space_id = Some(id);
        notes.push(format!("space of the recorder \u{201c}{}\u{201d}", s(&offload, "recorder")));
    } else if let Some(sp) = best(&spaces, &parts, |x| vec![s(x, "name"), s(x, "code")]) {
        space_id = i(sp, "id");
        notes.push(format!("space from path ({})", s(sp, "name")));
    } else if let Some(id) = i(&offload, "space_id") {
        space_id = Some(id);
        notes.push("space from offload default".into());
    } else if spaces.len() == 1 {
        space_id = i(&spaces[0], "id");
        notes.push("only one space in the show".into());
    }

    let after_space = notes.len();
    let kind = s(&a, "kind");

    let mut session_id = None;
    let span = probe::parse_dt(&s(&a, "rec_start")).zip(probe::parse_dt(&s(&a, "rec_end")));
    let ruled_session = match by_rule("session_id") {
        Some((id, rule)) => db::one(c, "SELECT id, space_id FROM sessions WHERE id=? AND show_id=?", &[json!(id), json!(show_id)])?.map(|se| (se, rule)),
        None => None,
    };
    if by_hand("session_id") {
        session_id = fixed["session_id"].as_i64();
        notes.push(if session_id.is_some() { "session set by hand".into() } else { "set by hand: not in a session".to_string() });
        // a session belongs to a space: choosing one settles the other, unless that was chosen too
        if let (Some(sid), false) = (session_id, by_hand("space_id")) {
            if let Some(sp) = db::one(c, "SELECT space_id FROM sessions WHERE id=?", &[json!(sid)])?.and_then(|x| i(&x, "space_id")) {
                space_id = Some(sp);
            }
        }
    } else if let Some((se, rule)) = ruled_session {
        session_id = i(&se, "id");
        notes.push(format!("session by the filter \u{201c}{rule}\u{201d}"));
        if !by_hand("space_id") {
            space_id = i(&se, "space_id").or(space_id);
        }
    } else {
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
    }
    // What its space's input map says of the name its recorder gave it. The space is settled
    // by now: a session chosen for it can have moved it.
    let mut said = Vec::new();
    let map = match space_id {
        Some(sp) => crate::inputs::map_of(c, sp)?,
        None => Vec::new(),
    };
    let mut named: Vec<String> = parts[..depth.min(parts.len())].to_vec();
    named.push(s(&offload, "label"));
    let input: Option<&Value> = if by_hand("input_id") {
        said.push("input set by hand".to_string());
        fixed["input_id"].as_i64().and_then(|id| map.iter().find(|x| i(x, "id") == Some(id)))
    } else {
        match crate::inputs::which(&map, &named) {
            crate::inputs::Hit::One(x, part) => {
                said.push(format!("input {} by the space's map (\u{201c}{part}\u{201d})", crate::inputs::label(x)));
                Some(x)
            }
            crate::inputs::Hit::Both(a, b) => {
                said.push(format!("two inputs of the space's map fit it, {a} and {b}: neither used"));
                None
            }
            crate::inputs::Hit::None => {
                if !map.is_empty() && kind != "other" {
                    said.push("in none of the inputs of its space's map".into());
                }
                None
            }
        }
    };
    let seq = crate::inputs::number(&parts[0], input);

    let mut type_id = None;
    let type_names = |x: &Value| {
        let mut v = vec![s(x, "code"), s(x, "name")];
        v.extend(s(x, "patterns").split(',').map(|p| p.trim().to_string()));
        v
    };
    let audio_types: Vec<&Value> = types.iter().filter(|t| s(t, "content") == "audio").collect();
    if by_hand("type_id") {
        type_id = fixed["type_id"].as_i64();
        said.push("type set by hand".into());
    } else if let Some((id, rule)) = by_rule("type_id").filter(|(id, _)| types.iter().any(|x| i(x, "id") == Some(*id))) {
        type_id = Some(id);
        said.push(format!("type by the filter \u{201c}{rule}\u{201d}"));
    } else if let Some(t) = input.and_then(|x| types.iter().find(|t| i(t, "id").is_some() && i(t, "id") == i(x, "type_id"))) {
        // an input's sound on its own (an ATEM writes both) is sound, not a camera
        let picture = matches!(s(t, "content").as_str(), "camera" | "slides");
        type_id = i(if kind == "audio" && picture && audio_types.len() == 1 { audio_types[0] } else { t }, "id");
    } else if let Some(t) = best(&types, &parts, type_names) {
        type_id = i(t, "id");
        said.push(format!("type from path ({})", s(t, "code")));
    } else if kind == "audio" && audio_types.len() == 1 {
        type_id = i(audio_types[0], "id");
        said.push("audio-only file".into());
    } else if let Some(id) = i(&offload, "type_id") {
        type_id = Some(id);
        said.push("type from offload default".into());
    }
    notes.splice(after_space..after_space, said);

    if by_hand("rec_start") {
        notes.push("time set by hand".into());
    } else if a["sync"]["confident"] != json!(true) {
        if let Some(n) = i(ruled, "shift").filter(|n| *n != 0) {
            notes.push(format!("time moved {}{} by the filter \u{201c}{}\u{201d}", if n < 0 { "\u{2212}" } else { "+" }, crate::talks::hms(n.abs()), s(&ruled["by"], "shift")));
        }
        if let Some(n) = i(&offload, "shift").filter(|n| *n != 0 && kind != "other") {
            notes.push(format!("time moved {}{} for the recorder's clock", if n < 0 { "\u{2212}" } else { "+" }, crate::talks::hms(n.abs())));
        }
        if !s(ruled, "time_source").is_empty() {
            notes.push(format!("clock chosen by the filter \u{201c}{}\u{201d}", s(&ruled["by"], "time_source")));
        }
    }

    let placed = ["space_id", "type_id", "session_id", "input_id"].iter().any(|k| by_hand(k));
    let status = if placed { "manual" } else if space_id.is_some() && type_id.is_some() { "auto" } else { "unsorted" };
    if space_id.is_none() {
        notes.push("space unknown".into());
    }
    if type_id.is_none() {
        notes.push("type unknown".into());
    }
    db::exec(
        c,
        "UPDATE assets SET space_id=?, type_id=?, session_id=?, input_id=?, seq=?, sort_status=?, sort_note=? WHERE id=?",
        &[json!(space_id), json!(type_id), json!(session_id), json!(input.and_then(|x| i(x, "id"))), json!(seq), json!(status), json!(notes.join("; ")), json!(asset_id)],
    )?;
    scheme::refresh(c, asset_id)?;
    Ok(())
}

/// Set things by hand for a recording, or hand them back. `set`: the things to set
/// (space_id, type_id, session_id, each a number or null for "none"; rec_start, a time).
/// `unset`: the things to hand back to be worked out. Then everything is worked out
/// again around what is now set.
pub fn fix(c: &Connection, asset_id: i64, set: &serde_json::Map<String, Value>, unset: &[String]) -> Result<()> {
    let a = db::must(c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
    let mut fixed = fixed_of(&a);
    for (k, v) in set {
        if !FIXABLE.contains(&k.as_str()) && k != "include" {
            anyhow::bail!("{k} cannot be set by hand");
        }
        if k == "rec_start" && v.as_str().and_then(probe::parse_dt).is_none() {
            anyhow::bail!("{} is not a date and time (2026-12-10T10:20:00)", v);
        }
        fixed.insert(k.clone(), v.clone());
    }
    for k in unset {
        fixed.remove(k);
    }
    // only what is here is set by hand from now on, however it was placed before
    let keep = if fixed.is_empty() { Value::Null } else { Value::Object(fixed) };
    db::exec(c, "UPDATE assets SET fixed=?, sort_status=CASE WHEN sort_status='manual' THEN 'auto' ELSE sort_status END WHERE id=?", &[keep, json!(asset_id)])?;
    derive(c, asset_id)
}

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

pub fn autosort(c: &Connection, asset_id: i64) -> Result<()> {
    let a = db::must(c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
    if s(&a, "sort_status") == "manual" {
        scheme::refresh(c, asset_id)?;
        return Ok(());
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

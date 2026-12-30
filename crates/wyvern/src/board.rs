//! What there is for each session, at a glance.
//!
//! One row a session, one cell a thing it needs: the programme recording, what
//! inspection found inside the talk, the camera and slide recordings, the repaired
//! sound, the voice track, where the talk starts and ends, its artwork, and each
//! finished output. A cell is green (there, and nothing found), amber (there, but look),
//! red (missing or failed) or grey (nothing expected, or not done yet), and carries what
//! it was judged on, so that the page can show the recording, the finding or the file
//! behind it.

use crate::db::{self, f, i, s};
use crate::{finish, talks};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};

/// A recording with a place on a day's clock.
pub struct Rec {
    pub asset: Value,
    pub content: String,
    pub date: String,
    /// seconds of that day
    pub start: f64,
    pub dur: f64,
}

/// Every live recording of a show that has a space, a type and a start.
pub fn recordings(c: &Connection, show_id: i64) -> Result<Vec<Rec>> {
    let mut out = Vec::new();
    for a in db::q(
        c,
        "SELECT a.*, t.content AS content FROM assets a JOIN recording_types t ON t.id=a.type_id
         WHERE a.show_id=? AND a.space_id IS NOT NULL AND a.kind IN ('video','audio') AND a.status NOT IN ('duplicate','excluded','replaced') ORDER BY a.rec_start, a.id",
        &[json!(show_id)],
    )? {
        let (Some(start), Some(dur)) = (finish::start_of(&a), f(&a, "duration")) else { continue };
        if dur <= 0.0 {
            continue;
        }
        use chrono::Timelike;
        let secs = start.time().num_seconds_from_midnight() as f64 + start.time().nanosecond() as f64 / 1e9;
        out.push(Rec { content: s(&a, "content"), date: start.date().format("%Y-%m-%d").to_string(), start: secs, dur, asset: a });
    }
    Ok(out)
}

/// The recordings of one kind made in a session's space on its day.
pub fn of_session<'a>(recs: &'a [Rec], session: &Value, content: &str) -> Vec<&'a Rec> {
    let (space, date) = (i(session, "space_id"), s(session, "date"));
    recs.iter().filter(|r| r.content == content && i(&r.asset, "space_id") == space && r.date == date).collect()
}

/// The stretch of its day a session takes: its talk where that is known, else its
/// slot. With whether it is the talk.
pub fn window(session: &Value) -> Option<(f64, f64, bool)> {
    if let Some((a, b, _, _)) = talks::cut_of(session) {
        return Some((a as f64, b as f64, true));
    }
    let (a, b) = (talks::sod(&s(session, "start_time"))?, talks::sod(&s(session, "end_time"))?);
    (b > a).then_some((a as f64, b as f64, false))
}

/// How much of `a`..`b` the recordings cover between them (0 to 1), and the gaps.
pub fn coverage(recs: &[&Rec], a: f64, b: f64) -> (f64, Vec<(f64, f64)>) {
    let mut spans: Vec<(f64, f64)> = recs.iter().map(|r| (r.start.max(a), (r.start + r.dur).min(b))).filter(|x| x.1 > x.0).collect();
    spans.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    let (mut at, mut have, mut gaps) = (a, 0.0, Vec::new());
    for (x, y) in spans {
        if x > at + 0.5 {
            gaps.push((at, x));
        }
        if y > at {
            have += y - x.max(at);
            at = y;
        }
    }
    if b > at + 0.5 {
        gaps.push((at, b));
    }
    (if b > a { (have / (b - a)).min(1.0) } else { 0.0 }, gaps)
}

const ORDER: [&str; 4] = ["none", "good", "warn", "bad"];
fn worst<'a>(a: &'a str, b: &'a str) -> &'a str {
    let rank = |x: &str| ORDER.iter().position(|o| *o == x).unwrap_or(0);
    if rank(b) > rank(a) {
        b
    } else {
        a
    }
}

fn cell(state: &str, text: impl Into<String>, items: Vec<Value>) -> Value {
    json!({"state": state, "text": text.into(), "items": items})
}

/// Mark what was made before a later change: a finished file, an editor's folder or a
/// Resolve timeline whose session's times, files, findings or layout are no longer what
/// it was made from. Each such item says which; its cell turns to a warning.
pub fn mark_behind(c: &Connection, show_id: i64, board: &mut Value) -> Result<()> {
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let layouts = db::q(c, "SELECT * FROM layouts WHERE show_id=?", &[json!(show_id)])?;
    let Some(rows) = board["sessions"].as_array_mut() else { return Ok(()) };
    for row in rows.iter_mut() {
        let kept = |it: &Value| it["status"] == json!("done") && it["detail"]["made_from"].is_object();
        if !row["cells"].as_object().map(|m| m.values().any(|cl| cl["items"].as_array().into_iter().flatten().any(kept))).unwrap_or(false) {
            continue;
        }
        let Some(se) = db::one(c, "SELECT * FROM sessions WHERE id=?", &[row["id"].clone()])? else { continue };
        let Ok(now) = crate::handoff::made_from(c, &show, &se) else { continue };
        let mut any = false;
        for cl in row["cells"].as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
            let mut told = false;
            for it in cl["items"].as_array_mut().into_iter().flatten().filter(|it| kept(it)) {
                let mut n = now.clone();
                if let Some(l) = layouts.iter().find(|l| it["what"] == json!("output") && l["id"] == it["detail"]["layout_id"]) {
                    n["layout"] = json!(crate::render::layout_part(l));
                }
                let b = crate::timeline::behind(&it["detail"]["made_from"], &n);
                if !b.is_empty() {
                    it["behind"] = json!(b);
                    told = true;
                }
            }
            if told {
                any = true;
                if cl["state"] == json!("good") {
                    cl["state"] = json!("warn");
                }
                cl["text"] = json!(format!("{}, behind", s(cl, "text")));
            }
        }
        if any {
            let states: Vec<String> = row["cells"].as_object().into_iter().flat_map(|m| m.values()).map(|cl| s(cl, "state")).collect();
            row["state"] = json!(states.iter().fold("none", |w, st| worst(w, st)));
            for k in ["good", "warn", "bad"] {
                row[k] = json!(states.iter().filter(|st| st.as_str() == k).count());
            }
        }
    }
    Ok(())
}

fn rec_item(r: &Rec, a: f64, b: f64) -> Value {
    json!({"what": "recording", "asset_id": r.asset["id"], "name": r.asset["file_name"], "from": talks::hms(r.start.round() as i64), "to": talks::hms((r.start + r.dur).round() as i64),
           "covers": ((r.start + r.dur).min(b) - r.start.max(a)).max(0.0).round(), "placed": if r.asset["sync"]["confident"] == json!(true) { "by its sound" } else if finish::has_clock(&r.asset) { "by its clock" } else { "by its file's date" }})
}

/// The table: its columns, and a row a session.
pub fn build(c: &Connection, show_id: i64) -> Result<Value> {
    let recs = recordings(c, show_id)?;
    let sessions = db::q(c, "SELECT * FROM sessions WHERE show_id=? ORDER BY date, start_time, space_id, id", &[json!(show_id)])?;
    let events = db::q(c, "SELECT e.id, e.asset_id, e.check_id, e.start, e.end, e.confidence, e.detail, e.snapshot FROM events e JOIN assets a ON a.id=e.asset_id WHERE a.show_id=? ORDER BY e.asset_id, e.start", &[json!(show_id)])?;
    let outputs = db::q(c, "SELECT * FROM outputs WHERE show_id=? ORDER BY id", &[json!(show_id)])?;
    let art = db::q(c, "SELECT id, role, space_id, session_id, name, for_title, for_speakers FROM graphics WHERE show_id=? AND superseded_by IS NULL ORDER BY id", &[json!(show_id)])?;
    let layouts = db::q(c, "SELECT id, name FROM layouts WHERE show_id=? AND enabled=1 ORDER BY id", &[json!(show_id)])?;
    let any = |content: &str| recs.iter().any(|r| r.content == content);
    let (any_cam, any_slides, any_art) = (any("camera"), any("slides"), art.iter().any(|g| matches!(s(g, "role").as_str(), "overlay" | "card")));
    let mut columns = vec![
        json!({"key": "programme", "label": "Programme", "help": "A programme recording that covers the session."}),
        json!({"key": "picture", "label": "Picture", "help": "What inspection found in the programme recording inside the session."}),
        json!({"key": "camera", "label": "Camera", "help": "A camera recording that covers the session, placed on the day's clock."}),
        json!({"key": "slides", "label": "Slides", "help": "A slide recording that covers the session."}),
        json!({"key": "repair", "label": "Sound repair", "help": "The programme sound, with its dropouts filled."}),
        json!({"key": "voice", "label": "Voice", "help": "The levelled voice track."}),
        json!({"key": "talk", "label": "Talk", "help": "Where the talk starts and ends."}),
        json!({"key": "art", "label": "Artwork", "help": "The session's overlay and title card."}),
    ];
    for l in &layouts {
        columns.push(json!({"key": format!("out{}", i(l, "id").unwrap_or(0)), "label": s(l, "name"), "help": "The finished file built to this layout."}));
    }
    columns.push(json!({"key": "handoff", "label": "Hand-off", "help": "The editor's folder for the session: timelines and notes."}));
    let any_resolve = outputs.iter().any(|o| s(o, "kind") == "resolve");
    if any_resolve {
        columns.push(json!({"key": "resolve", "label": "Resolve", "help": "The session's timeline, built in the DaVinci Resolve project."}));
    }
    let mut rows = Vec::new();
    for se in &sessions {
        if i(se, "space_id").is_none() || s(se, "date").is_empty() {
            continue;
        }
        let Some((a, b, found)) = window(se) else { continue };
        let sid = i(se, "id");
        let hm = |t: f64| talks::hms(t.round() as i64);
        let mut cells = serde_json::Map::new();
        // the programme
        let pgm = of_session(&recs, se, "programme");
        let used: Vec<&Rec> = pgm.iter().copied().filter(|r| r.start < b && r.start + r.dur > a).collect();
        let (cov, gaps) = coverage(&used, a, b);
        let gap_words = |g: &[(f64, f64)]| g.iter().map(|(x, y)| format!("{}–{}", hm(*x), hm(*y))).collect::<Vec<_>>().join(", ");
        cells.insert("programme".into(), if used.is_empty() {
            cell("bad", "none", vec![])
        } else if cov < 0.995 {
            cell("warn", format!("{:.0}%: missing {}", cov * 100.0, gap_words(&gaps)), used.iter().map(|r| rec_item(r, a, b)).collect())
        } else {
            cell("good", if used.len() > 1 { format!("{} files", used.len()) } else { "there".into() }, used.iter().map(|r| rec_item(r, a, b)).collect())
        });
        // what inspection found inside the session
        let mut found_items = Vec::new();
        let (mut high, mut medium, mut bad_secs) = (0, 0, 0.0);
        let inspected = !used.is_empty() && used.iter().all(|r| !s(&r.asset, "inspected_at").is_empty());
        for r in &used {
            let (from, to) = (a - r.start, b - r.start);
            for e in events.iter().filter(|e| e["asset_id"] == r.asset["id"]) {
                let (es, ee) = (f(e, "start").unwrap_or(0.0), f(e, "end").unwrap_or(0.0));
                let conf = s(e, "confidence");
                if ee < from || es > to || conf == "low" {
                    continue;
                }
                if conf == "high" {
                    high += 1;
                    bad_secs += ee - es;
                } else {
                    medium += 1;
                }
                found_items.push(json!({"what": "finding", "asset_id": r.asset["id"], "name": r.asset["file_name"], "check": e["check_id"], "at": hm(r.start + es), "in_file": es, "seconds": ((ee - es) * 100.0).round() / 100.0,
                                        "confidence": conf, "window": e["detail"]["window"], "snapshot": e["snapshot"]}));
            }
        }
        cells.insert("picture".into(), if used.is_empty() {
            cell("none", "", vec![])
        } else if !inspected {
            cell("none", "not inspected", vec![])
        } else if high + medium == 0 {
            cell("good", "nothing found", vec![])
        } else {
            cell(if bad_secs > 30.0 { "bad" } else { "warn" }, format!("{} to look at", high + medium), found_items)
        });
        // the camera and the slides, where the show records them apart
        for (kind, expected) in [("camera", any_cam), ("slides", any_slides)] {
            let own = of_session(&recs, se, kind);
            let used: Vec<&Rec> = own.iter().copied().filter(|r| r.start < b && r.start + r.dur > a).collect();
            // each input has its own to cover: one camera does not make up for another that stopped
            let mut short = Vec::new();
            for (input, own) in crate::inputs::lanes(c, own.clone(), |r| &r.asset)?.iter().filter(|x| x.0.is_some()) {
                let (cov, gaps) = coverage(own, a, b);
                if cov < 0.995 {
                    short.push(format!("{} {:.0}%: missing {}", crate::inputs::label(input.as_ref().unwrap_or(&Value::Null)), cov * 100.0, gap_words(&gaps)));
                }
            }
            let (cov, gaps) = coverage(&used, a, b);
            let loose = used.iter().any(|r| r.asset["sync"]["confident"] != json!(true) && !finish::has_clock(&r.asset));
            let items: Vec<Value> = used.iter().map(|r| rec_item(r, a, b)).collect();
            cells.insert(kind.into(), if used.is_empty() {
                cell("none", if expected { "none" } else { "" }, vec![])
            } else if !short.is_empty() {
                cell("warn", short.join("; "), items)
            } else if cov < 0.995 {
                cell("warn", format!("{:.0}%: missing {}", cov * 100.0, gap_words(&gaps)), items)
            } else if loose {
                cell("warn", "placed by its file's date only", items)
            } else {
                cell("good", "there", items)
            });
        }
        // the sound made from the programme
        for (kind, key) in [("soundfix", "repair"), ("voice", "voice")] {
            let mut state = "none";
            let mut words = Vec::new();
            let mut items = Vec::new();
            for r in used.iter().filter(|r| !s(&r.asset, "acodec").is_empty()) {
                match outputs.iter().find(|o| s(o, "kind") == kind && o["asset_id"] == r.asset["id"]) {
                    None => words.push("not done".to_string()),
                    Some(o) => {
                        let d = &o["detail"];
                        let (st, w) = match (kind, s(o, "status").as_str()) {
                            ("soundfix", "done") if d["sound_replaced"] == json!(true) => ("warn", "SOUND REPLACED: the camera's, the recording's own came in far too quiet".to_string()),
                            ("soundfix", "done") => {
                                let (n, cam) = (d["patched"].as_array().map(|p| p.len()).unwrap_or(0), d["camera"].as_array().map(|p| p.len()).unwrap_or(0));
                                (if cam > 0 { "warn" } else { "good" }, format!("{n} dropouts filled{}", if cam > 0 { format!(", {cam} stretch(es) from the camera's sound") } else { String::new() }))
                            }
                            ("soundfix", "none") => ("good", "no dropouts".to_string()),
                            ("voice", "done") => ("good", format!("{:.1} LUFS", f(d, "lufs_out").unwrap_or(0.0))),
                            ("voice", "none") => ("warn", "silent".to_string()),
                            (_, "failed") => ("bad", format!("failed: {}", s(o, "error"))),
                            (_, other) => ("none", other.to_string()),
                        };
                        state = worst(state, st);
                        words.push(w);
                        items.push(json!({"what": "sound", "output_id": o["id"], "status": o["status"], "path": o["path"], "of": r.asset["file_name"], "asset_id": r.asset["id"], "detail": d}));
                    }
                }
            }
            if words.iter().any(|w| w == "not done") && state == "good" {
                state = "warn";
            }
            cells.insert(key.into(), cell(state, words.join("; "), items));
        }
        // the talk
        let cut = talks::cut_of(se);
        cells.insert("talk".into(), match &cut {
            Some((x, y, how_a, how_b)) => {
                let edge = how_a == "at recording edge" || how_b == "at recording edge";
                let dead = how_a == "after dead sound" || how_b == "at dead sound";
                // a start that the sound does not hold its level from: a cough, a microphone check, the room
                let quiet = talks::opens_quietly(se);
                let words = match quiet {
                    Some(Some(t)) => format!(": the start may be early, the talk's level is reached at about {}", talks::hms(t)),
                    Some(None) => ": the start is well under the talk's level, which no whole minute reaches".to_string(),
                    None if dead => format!(": against dead sound in the recording, the talk may {} in it", match (how_a == "after dead sound", how_b == "at dead sound") {
                        (true, true) => "have begun and may run on",
                        (true, false) => "have begun",
                        _ => "run on",
                    }),
                    None if edge => ": at a recording's edge".to_string(),
                    None if how_a == "set by hand" || how_b == "set by hand" => ": set by hand".to_string(),
                    None => String::new(),
                };
                cell(if edge || dead || quiet.is_some() { "warn" } else { "good" }, format!("{}–{}{words}", talks::hms(*x), talks::hms(*y)),
                     vec![json!({"what": "talk", "start": x, "end": y, "start_edge": how_a, "end_edge": how_b, "note": se["cut_note"], "found": se["bounds"], "steady_at": quiet.flatten(), "opens_quietly": quiet.is_some()})])
            }
            None if used.is_empty() => cell("none", "", vec![]),
            None if se["bounds"].is_object() => cell("bad", "not found in the sound", vec![json!({"what": "talk", "found": se["bounds"]})]),
            None => cell("none", "not looked for", vec![]),
        });
        // its artwork
        // its own: filed to it, and made for who it now is (after a swap what the slot had is the other speaker's)
        let mine = |role: &str| art.iter().find(|g| s(g, "role") == role && g["session_id"].as_i64() == sid && crate::graphics::not_for(g, se).is_none());
        let (overlay, card) = (mine("overlay"), mine("card"));
        let mut items: Vec<Value> = [overlay, card].iter().flatten().map(|g| json!({"what": "artwork", "graphic_id": g["id"], "name": g["name"], "role": g["role"]})).collect();
        let strays: Vec<&Value> = art.iter().filter(|g| g["session_id"].as_i64() == sid && crate::graphics::not_for(g, se).is_some()).collect();
        for g in &strays {
            items.push(json!({"what": "artwork", "graphic_id": g["id"], "name": g["name"], "role": g["role"], "not_for": crate::graphics::not_for(g, se)}));
        }
        cells.insert("art".into(), match (overlay.is_some(), card.is_some()) {
            (a, b) if !strays.is_empty() && !(a && b) => cell("warn", "made for another speaker", items),
            (true, true) => cell("good", "overlay and title card", items),
            (true, false) => cell("warn", "no title card", items),
            (false, true) => cell("warn", "no overlay", items),
            (false, false) => cell(if any_art { "bad" } else { "none" }, if any_art { "none" } else { "" }, items),
        });
        // what has been built
        for l in &layouts {
            let o = outputs.iter().find(|o| s(o, "kind") == "render" && o["session_id"].as_i64() == sid && o["detail"]["layout_id"] == l["id"]);
            cells.insert(format!("out{}", i(l, "id").unwrap_or(0)), match o {
                None => cell("none", "not built", vec![]),
                Some(o) => {
                    let item = vec![json!({"what": "output", "output_id": o["id"], "status": o["status"], "path": o["path"], "layout": l["name"], "detail": o["detail"], "error": o["error"], "at": o["at"]})];
                    match s(o, "status").as_str() {
                        "done" => {
                            let notes = o["detail"]["notes"].as_array().map(|n| n.len()).unwrap_or(0);
                            cell(if notes > 0 { "warn" } else { "good" }, if notes > 0 { format!("built, {notes} note(s)") } else { "built".into() }, item)
                        }
                        "failed" => cell("bad", "failed", item),
                        other => cell("none", other.to_string(), item),
                    }
                }
            });
        }
        // the editor's folder
        let hand = outputs.iter().rev().find(|o| s(o, "kind") == "handoff" && o["session_id"].as_i64() == sid);
        cells.insert("handoff".into(), match hand {
            None => cell("none", "not made", vec![]),
            Some(o) => {
                let item = vec![json!({"what": "handoff", "output_id": o["id"], "status": o["status"], "path": o["path"], "detail": o["detail"], "error": o["error"], "at": o["at"]})];
                let notes = o["detail"]["notes"].as_array().map(|a| a.len()).unwrap_or(0);
                match s(o, "status").as_str() {
                    "done" => cell("good", if notes > 0 { format!("made, {notes} note(s)") } else { "made".to_string() }, item),
                    "failed" => cell("bad", "failed", item),
                    other => cell("none", other.to_string(), item),
                }
            }
        });
        // its timeline in Resolve
        if any_resolve {
            let sent = outputs.iter().rev().find(|o| s(o, "kind") == "resolve" && o["session_id"].as_i64() == sid);
            cells.insert("resolve".into(), match sent {
                None => cell("none", "not sent", vec![]),
                Some(o) => {
                    let item = vec![json!({"what": "resolve", "output_id": o["id"], "status": o["status"], "detail": o["detail"], "error": o["error"], "at": o["at"]})];
                    let tl = &o["detail"]["timeline"];
                    match s(o, "status").as_str() {
                        "done" if tl["not_placed"].as_array().map(|a| !a.is_empty()).unwrap_or(false) => cell("warn", "built, pieces missing", item),
                        // read back from Resolve and not all as asked
                        "done" if tl["read_back"]["wrong"].as_array().map(|a| !a.is_empty()).unwrap_or(false) || tl["switches"]["not_as_asked"].as_array().map(|a| !a.is_empty()).unwrap_or(false) => cell("warn", "built, not all as asked", item),
                        "done" => cell("good", s(tl, "status"), item),
                        "failed" => cell("bad", "failed", item),
                        // Resolve stopped answering part-way: what it built is not known
                        "unknown" => cell("warn", "not known", item),
                        other => cell("none", other.to_string(), item),
                    }
                }
            });
        }
        // A session that is off (cancelled, or not recorded at the client's request) is owed nothing: what there is
        // for it is shown, what there is not is not a fault.
        let off = crate::changes::off(se);
        if let Some(why) = off {
            for (_, c) in cells.iter_mut() {
                // what is not there is not "not yet": it is not needed, and says why
                let nothing = c["state"] == json!("none") && c["items"].as_array().map(|a| a.is_empty()).unwrap_or(true);
                if nothing || matches!(c["state"].as_str(), Some("bad") | Some("warn")) {
                    c["state"] = json!("none");
                    c["text"] = json!(format!("not needed: {why}"));
                }
            }
            // a recording that runs through a session the client asked not to have recorded is something to be told
            if i(se, "cancelled") == Some(2) {
                for k in ["programme", "camera", "slides"] {
                    if let Some(c) = cells.get_mut(k).filter(|c| c["items"].as_array().map(|a| !a.is_empty()).unwrap_or(false)) {
                        c["state"] = json!("warn");
                        c["text"] = json!("a recording runs through it: the client asked for this session not to be recorded");
                    }
                }
            }
        }
        let state = cells.values().fold("none", |w, c| worst(w, c["state"].as_str().unwrap_or("none"))).to_string();
        let counts = |k: &str| cells.values().filter(|c| c["state"] == json!(k)).count();
        rows.push(json!({
            "id": se["id"], "title": se["title"], "speakers": se["speakers"], "date": se["date"], "start_time": se["start_time"], "end_time": se["end_time"], "space_id": se["space_id"],
            "from": hm(a), "to": hm(b), "seconds": b - a, "talk_found": found, "state": state, "good": counts("good"), "warn": counts("warn"), "bad": counts("bad"), "cells": cells,
            "cancelled": off.is_some(), "off": off, "changed": crate::changes::words(c, se),
        }));
    }
    Ok(json!({"columns": columns, "sessions": rows}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(start: f64, dur: f64) -> Rec {
        Rec { asset: json!({}), content: "programme".into(), date: "2026-12-10".into(), start, dur }
    }

    #[test]
    fn cover_is_counted_once_and_gaps_are_named() {
        let (a, b) = (1000.0, 2000.0);
        let (r1, r2, r3) = (rec(900.0, 500.0), rec(1300.0, 300.0), rec(1700.0, 1000.0));
        let (cov, gaps) = coverage(&[&r1, &r2, &r3], a, b);
        // 1000-1400, 1400-1600 (the overlap counted once), 1700-2000
        assert!((cov - 0.9).abs() < 1e-9, "{cov}");
        assert_eq!(gaps, vec![(1600.0, 1700.0)]);
        let (cov, gaps) = coverage(&[], a, b);
        assert_eq!((cov, gaps), (0.0, vec![(1000.0, 2000.0)]));
        let whole = rec(0.0, 5000.0);
        assert_eq!(coverage(&[&whole], a, b), (1.0, vec![]));
    }

    #[test]
    fn the_worst_of_a_row_is_its_colour() {
        assert_eq!(worst("none", "good"), "good");
        assert_eq!(worst("good", "none"), "good");
        assert_eq!(worst("good", "warn"), "warn");
        assert_eq!(worst("bad", "warn"), "bad");
    }
}

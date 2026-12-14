//! Finishing: what is done to recordings after they are safe, to get from a room's raw
//! programme and camera files to something that can be published or handed to an editor.
//! This module holds the show's settings for that work and what the stages share.

use crate::db::{self, f, i, s};
use anyhow::Result;
use chrono::NaiveDateTime;
use rusqlite::Connection;
use serde_json::{json, Value};

/// What a show starts with. A show's own `finish` settings are laid over these.
pub fn defaults() -> Value {
    json!({
        // the programme picture: its size, and the boxes inside it
        "frame": [1920, 1080],
        "windows": [],
        "inset": 10,
        // where sound made from a recording goes, inside the show folder
        "sound_folder": "05_EDIT/Audio-Mixes/Day{daynum}_{date}/{space}",
        // what counts as a dropout: fault_ms 0 finds the fault's own length
        "dropouts": {"min_ms": 15, "max_ms": 90, "fault_ms": 0, "floor": 3, "signal": 20},
        // a programme recording's sound taken from its camera: when it is this many dB under the
        // space's usual level against its camera's, where it is dead for this long, and across a
        // break between two recordings no longer than this
        "camera_sound": {"on": true, "too_low_db": 12, "min_dead_s": 3, "max_gap_s": 40},
        // the voice track: the sound chain it is made through (an id of the library; null: Wyvern's default),
        // and one for a space where it should differ, by the space's id
        "voice": {"chain": null, "spaces": {}},
        // finding a talk in the programme's sound: seconds kept either side of it, the
        // level under which a second is silent, how far under the talk's own level counts
        // as quiet, the longest pause that does not end it, the shortest block that is a
        // talk, how far outside its slot a talk may start and run, and how alike the
        // slide box must be to a holding slide to count as one
        // splitting a recording that ran all day into a piece for each session: where the pieces go; which
        // recording of those made together is looked at (programme, slides or camera) and which listened to;
        // the box looked at (a box of the set-up by name, or empty: the whole frame); a second at or under
        // quiet_db, or rel_db under the usual speech, is quiet; the shortest changeover; how far either side of
        // the schedule a changeover is looked for; how far the box must change at once to be a new picture;
        // seconds between looks; reading words with tesseract, in which box, how often, in which language;
        // seconds kept either side; the shortest piece; how close in start recordings made together are
        "split": {"folder": "05_EDIT/Split/Day{daynum}_{date}/{space}", "look": "slides", "hear": "programme", "box": "",
                  "quiet_db": -50, "rel_db": 25, "min_gap": 20, "search": 900, "change": 30, "step": 2,
                  "ocr": false, "ocr_box": "", "ocr_every": 30, "lang": "eng", "handle": 5, "min_piece": 300, "together_s": 5},
        "talks": {"handle": 5, "quiet_db": -58, "rel_db": 10, "bridge": 45, "min_block": 120, "look_before": 900, "look_after": 1200, "hold_match": 25},
        // the editor's folders: where they go, whether each session's files are put in
        // its folder (clone: a copy that takes no room until it is changed or moved to
        // another disk; none: the timelines point at the files where they are), and
        // whether patch clips are made for black flashes in the slide box
        // patch clips: for black flashes in the slide box, for the box black to the end of a recording
        // (held up to end_hold_s seconds), and across a break between recordings of up to gap_hold_s
        // seen: the kinds of finding (check ids) of which a person has looked at one on this job
        "handoff": {"folder": "07_HANDOFF/Day{daynum}_{date}/{space}", "media": "clone", "patches": true, "end_hold_s": 120, "gap_hold_s": 40, "seen": []},
        // camera grades, set in the editing program and never rendered: whether the Resolve link sets them on
        // the camera clips, whether the editor's folders get a .cdl beside each graded clip, the show's grade, and a
        // space's own by the space's id (see grade.rs)
        "grade": {"resolve": true, "sidecars": true, "default": {"lut": "auto", "offset": null, "slope": [1, 1, 1], "power": [1, 1, 1], "saturation": 1}, "spaces": {}},
        // one copy of every recording, by session: where, and the days that are final
        "backup": {"folder": "08_BACKUP", "final_days": []},
        // copies out: the drives (each a name, the folder on the drive to copy into, and what goes
        // there: "backup", "handoff"); whether a copy starts by itself as soon as something is made
        // and proved; how long another program must have had nothing open where a copy is going,
        // once it has been seen at work there; and the size up to which a note, a list or a timeline
        // that has changed is sent again (anything else on a drive that differs is left alone)
        "deliver": {"drives": [], "auto": false, "quiet_s": 120, "small_mb": 8, "updates": "09_UPDATES"},
        // reports of what was recorded and received: where they are written, and a
        // Chromium browser to print them to PDF with (empty: the first one found)
        "reports": {"folder": "09_REPORTS", "browser": ""},
        // the link to DaVinci Resolve: which project library (current: whichever Resolve
        // has open; disk: a local one by name; server: a project server by name and
        // address; cloud: a Blackmagic Cloud library, which Resolve must be signed in
        // to), the project, the folder of the library it is in, a project file to start a
        // new project from, one to write afterwards, and the Python to run the link with
        "resolve": {"library": "current", "library_name": "", "server": "", "project": "", "folder": "", "cloud_media": "", "cloud_collab": false, "cloud_sync": "none",
                    "template": "", "export": "", "python": "", "replace": false,
                    // take_over: Wyvern may save and close the project Resolve has open to open its own, or to
                    // switch library; source: "folders" points Resolve at the editor's folders where they have
                    // been made, "storage" always at the recordings where they are filed
                    // limit_min: how long Resolve is given to build one timeline before Wyvern stops waiting
                    "take_over": false, "source": "folders", "limit_min": 30},
        // the link to Final Cut Pro: on, the recordings are sent as they are filed, filed again or
        // inspected; the library (a .fcpbundle: made there if there is none; empty: Final Cut asks);
        // send: opened in Final Cut on this computer (else only written); timelines: each editor's
        // folder made sends its session's timeline as a project; folder: where the files are kept
        "finalcut": {"on": false, "library": "", "send": true, "timelines": true, "folder": "10_FINALCUT"},
    })
}

/// One part of a show's finishing settings, each of its values over the default.
pub fn section(show: &Value, key: &str) -> Value {
    let mut out = defaults()[key].clone();
    if let (Some(o), Some(own)) = (out.as_object_mut(), show["finish"][key].as_object()) {
        for (k, v) in own {
            if !v.is_null() {
                o.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

/// A show's finishing settings over the defaults.
pub fn settings(show: &Value) -> Value {
    let mut out = defaults();
    if let (Some(o), Some(own)) = (out.as_object_mut(), show["finish"].as_object()) {
        for (k, v) in own {
            if !v.is_null() {
                o.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

/// Times to the millisecond, as they are stored where seconds are not enough.
pub const TS: &str = "%Y-%m-%dT%H:%M:%S%.3f";

pub fn parse_ts(v: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(v, "%Y-%m-%dT%H:%M:%S%.f").ok()
}

/// The time a file says it was made, in this machine's time, with its fractions.
fn creation_time(asset: &Value) -> Option<NaiveDateTime> {
    let look = |tags: &Value| {
        tags.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case("creation_time")).and_then(|(_, v)| v.as_str()).and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
    };
    let p = &asset["probe"];
    look(&p["tags"])
        .or_else(|| p["streams"].as_array().and_then(|a| a.iter().find_map(|x| look(&x["tags"]))))
        .map(|d| d.with_timezone(&chrono::Local).naive_local())
}

/// Does the recording carry a clock of its own? One that does not has only the date the
/// file was last written, less its length, to say when it started.
pub fn has_clock(asset: &Value) -> bool {
    creation_time(asset).is_some()
}

/// When a recording started by its own clock, to the millisecond where the file says.
pub fn clock_start(asset: &Value) -> Option<NaiveDateTime> {
    if let Some(t) = parse_ts(&s(&asset["sync"], "clock_start")) {
        return Some(t);
    }
    let rs = crate::probe::parse_dt(&s(asset, "rec_start"))?;
    // the file's own time carries the fraction of a second that the stored start drops
    match creation_time(asset) {
        Some(t) if (t - rs).num_milliseconds().abs() < 1000 => Some(t),
        _ => Some(rs),
    }
}

/// When a recording started on the programme's clock: where its sound was found
/// against the programme, or its own clock when it has not been placed that way.
pub fn start_of(asset: &Value) -> Option<NaiveDateTime> {
    if asset["sync"]["confident"] == json!(true) {
        if let Some(t) = parse_ts(&s(&asset["sync"], "start")) {
            return Some(t);
        }
    }
    clock_start(asset)
}

/// A box of the programme picture (the camera box, the slide box), in the pixels of one
/// recording, drawn in a little so that its border is not looked at.
#[derive(Clone, Debug, PartialEq)]
pub struct Win {
    pub name: String,
    /// camera or slides
    pub content: String,
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
    /// the same box as fractions of the frame: left, top, right, bottom
    pub bbox: [f64; 4],
}

/// The show's boxes, scaled to a recording `width` x `height` pixels and drawn in by the
/// show's margin, for looking at.
pub fn windows_of(show: &Value, width: i64, height: i64) -> Vec<Win> {
    windows_at(show, width, height, None)
}

/// The same, drawn in by `inset` pixels of the show's frame (0: the boxes whole, for
/// taking a picture out of).
pub fn windows_at(show: &Value, width: i64, height: i64, inset: Option<f64>) -> Vec<Win> {
    let st = settings(show);
    let (fw, fh) = (st["frame"][0].as_f64().unwrap_or(1920.0).max(1.0), st["frame"][1].as_f64().unwrap_or(1080.0).max(1.0));
    let inset = inset.unwrap_or_else(|| f(&st, "inset").unwrap_or(10.0)).max(0.0);
    let mut out = Vec::new();
    for w in st["windows"].as_array().into_iter().flatten() {
        let g = |k: &str| f(w, k).unwrap_or(0.0);
        let (sx, sy) = (width as f64 / fw, height as f64 / fh);
        // whole even pixels, never outside the box asked for
        let (up, down) = (|v: f64| ((v / 2.0 - 1e-9).ceil() * 2.0) as i64, |v: f64| ((v / 2.0 + 1e-9).floor() * 2.0) as i64);
        let (x0, y0) = (up((g("x") + inset) * sx), up((g("y") + inset) * sy));
        let (x1, y1) = (down((g("x") + g("w") - inset) * sx).min(width), down((g("y") + g("h") - inset) * sy).min(height));
        if x1 - x0 < 16 || y1 - y0 < 16 || x0 < 0 || y0 < 0 {
            continue;
        }
        let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
        out.push(Win {
            name: Some(s(w, "name")).filter(|n| !n.is_empty()).unwrap_or_else(|| s(w, "content")),
            content: s(w, "content"),
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
            bbox: [r3(g("x") / fw), r3(g("y") / fh), r3((g("x") + g("w")) / fw), r3((g("y") + g("h")) / fh)],
        });
    }
    out
}

/// The boxes of a piece of foreground art: the fully transparent rectangles of a PNG
/// made to sit over the programme, left to right. The art is read through ffmpeg.
pub fn windows_in_art(path: &std::path::Path) -> Result<(i64, i64, Vec<[i64; 4]>)> {
    let probe = crate::probe::ffprobe(path)?;
    let v = probe["streams"].as_array().and_then(|a| a.iter().find(|x| x["codec_type"] == "video")).cloned().unwrap_or(Value::Null);
    let (w, h) = (i(&v, "width").unwrap_or(0), i(&v, "height").unwrap_or(0));
    if w < 16 || h < 16 {
        anyhow::bail!("{} is not a picture", path.display());
    }
    let out = crate::tool_cmd("ffmpeg")?
        .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-vf", "format=rgba,alphaextract,format=gray", "-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()?;
    let a = out.stdout;
    if a.len() != (w * h) as usize {
        anyhow::bail!("{} has no transparency to find the boxes by", path.display());
    }
    Ok((w, h, clear_boxes(&a, w as usize, h as usize)))
}

/// Bounding boxes [x, y, w, h] of the fully transparent areas of an alpha plane, left to
/// right: columns holding any clear pixel, split where more than 5 columns have none.
pub fn clear_boxes(alpha: &[u8], w: usize, h: usize) -> Vec<[i64; 4]> {
    let col_clear: Vec<bool> = (0..w).map(|x| (0..h).any(|y| alpha[y * w + x] == 0)).collect();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (x, clear) in col_clear.iter().enumerate() {
        if !clear {
            continue;
        }
        match spans.last_mut() {
            Some(sp) if x - sp.1 <= 5 => sp.1 = x,
            _ => spans.push((x, x)),
        }
    }
    let mut out = Vec::new();
    for (x0, x1) in spans {
        let rows: Vec<usize> = (0..h).filter(|y| (x0..=x1).any(|x| alpha[y * w + x] == 0)).collect();
        if let (Some(y0), Some(y1)) = (rows.first(), rows.last()) {
            if x1 - x0 >= 16 && y1 - y0 >= 16 {
                out.push([x0 as i64, *y0 as i64, (x1 - x0 + 1) as i64, (y1 - y0 + 1) as i64]);
            }
        }
    }
    out
}

/// Record a file made from a recording or for a session, replacing what was recorded
/// for the same thing before. `status`: done, none (nothing needed making) or failed.
#[allow(clippy::too_many_arguments)]
pub fn put_output(c: &Connection, show_id: i64, asset_id: Option<i64>, session_id: Option<i64>, kind: &str, label: &str, path: Option<String>, status: &str, error: Option<&str>, detail: Value) -> Result<i64> {
    db::exec(c, "DELETE FROM outputs WHERE kind=? AND asset_id IS ? AND session_id IS ? AND label=?", &[json!(kind), json!(asset_id), json!(session_id), json!(label)])?;
    db::insert(
        c,
        "INSERT INTO outputs (show_id, asset_id, session_id, kind, label, path, status, error, detail, at) VALUES (?,?,?,?,?,?,?,?,?,?)",
        &[json!(show_id), json!(asset_id), json!(session_id), json!(kind), json!(label), json!(path), json!(status), json!(error), detail, json!(db::now())],
    )
}

/// The file of an output that was made and is still there.
pub fn output_file(c: &Connection, kind: &str, asset_id: Option<i64>, session_id: Option<i64>, label: &str) -> Result<Option<std::path::PathBuf>> {
    let row = db::one(c, "SELECT path FROM outputs WHERE kind=? AND asset_id IS ? AND session_id IS ? AND label=? AND status='done'", &[json!(kind), json!(asset_id), json!(session_id), json!(label)])?;
    Ok(row.map(|r| std::path::PathBuf::from(s(&r, "path"))).filter(|p| p.is_file()))
}

/// Save a show's finishing settings: only the keys given change.
pub fn save(c: &Connection, show_id: i64, changes: &Value) -> Result<Value> {
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let mut own = show["finish"].as_object().cloned().unwrap_or_default();
    for (k, v) in changes.as_object().into_iter().flatten() {
        if defaults().get(k).is_none() {
            anyhow::bail!("{k} is not a finishing setting");
        }
        if k == "grade" {
            crate::grade::check(&v["default"]).or_else(|e| if v["default"].is_null() { Ok(()) } else { Err(e) })?;
            for g in v["spaces"].as_object().into_iter().flat_map(|o| o.values()) {
                crate::grade::check(g)?;
            }
        }
        if v.is_null() {
            own.remove(k);
        } else {
            own.insert(k.clone(), v.clone());
        }
    }
    db::exec(c, "UPDATE shows SET finish=? WHERE id=?", &[Value::Object(own), json!(show_id)])?;
    Ok(settings(&db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_are_found_in_foreground_art() {
        // 200x100 of art with two clear boxes and a stray clear pixel
        let (w, h) = (200usize, 100usize);
        let mut a = vec![255u8; w * h];
        for y in 30..70 {
            for x in 10..50 {
                a[y * w + x] = 0;
            }
            for x in 60..180 {
                a[y * w + x] = if y < 80 { 0 } else { 255 };
            }
        }
        a[5 * w + 195] = 0;
        assert_eq!(clear_boxes(&a, w, h), vec![[10, 30, 40, 40], [60, 30, 120, 40]]);
    }

    #[test]
    fn boxes_are_scaled_to_the_recording() {
        let show = json!({"finish": {"windows": [{"name": "camera", "content": "camera", "x": 60, "y": 374, "w": 360, "h": 351},
                                                  {"content": "slides", "x": 481, "y": 374, "w": 1138, "h": 645},
                                                  {"content": "slides", "x": 0, "y": 0, "w": 20, "h": 20}]}});
        let w = windows_of(&show, 1920, 1080);
        assert_eq!(w.len(), 2, "a box too small to look at is left out");
        assert_eq!((w[0].x, w[0].y, w[0].w, w[0].h), (70, 384, 340, 330));
        assert_eq!((w[1].name.as_str(), w[1].x, w[1].y, w[1].w, w[1].h), ("slides", 492, 384, 1116, 624));
        assert_eq!(w[0].bbox, [0.031, 0.346, 0.219, 0.671]);
        // the same boxes in a 1280x720 recording
        let w = windows_of(&show, 1280, 720);
        assert_eq!((w[0].x, w[0].y, w[0].w, w[0].h), (48, 256, 224, 220));
        assert!(windows_of(&json!({}), 1920, 1080).is_empty());
    }
}

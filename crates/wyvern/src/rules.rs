//! Ingest filters: a show's own rules about the files coming in.
//!
//! A filter is a list of conditions on a file's name, where it sat, and its metadata,
//! and what to do with a file that meets them: leave it out, say which space,
//! recording type or session it is for, read its time from another clock, or move its
//! time by a fixed amount. Filters are read in order; a later one that sets the same
//! thing wins, unless an earlier one says to stop there. What a person sets by hand
//! always wins over a filter (see `sort`).

use crate::db::{self, f, i, s};
use crate::{probe, scheme};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Map, Value};

/// (id, label, number or text, the strands it is known in: r recordings, p presentations)
pub const FIELDS: &[(&str, &str, &str, &str)] = &[
    ("name", "File name", "text", "rp"),
    ("stem", "File name without its extension", "text", "rp"),
    ("ext", "Extension", "text", "rp"),
    ("folder", "Folder it was in on the source", "text", "rp"),
    ("path", "Folder and file name on the source", "text", "rp"),
    ("source", "Whole path of the source file", "text", "rp"),
    ("label", "Label of the card or source", "text", "rp"),
    ("size_mb", "Size, MB", "number", "rp"),
    ("format", "Format (pptx, keynote, pdf, media…)", "text", "p"),
    ("kind", "Kind (video, audio, other)", "text", "r"),
    ("minutes", "Length, minutes", "number", "r"),
    ("width", "Picture width", "number", "r"),
    ("height", "Picture height", "number", "r"),
    ("fps", "Frames a second", "number", "r"),
    ("vcodec", "Video codec", "text", "r"),
    ("acodec", "Audio codec", "text", "r"),
    ("profile", "Codec profile", "text", "r"),
    ("pix_fmt", "Pixel format", "text", "r"),
    ("channels", "Audio channels", "number", "r"),
    ("timecode", "Start timecode", "text", "r"),
    ("container", "Container", "text", "r"),
    ("date", "Date recorded, by the file's clock (YYYY-MM-DD)", "text", "r"),
    ("time", "Time recorded, by the file's clock (HH:MM)", "text", "r"),
    ("camera", "Camera make and model", "text", "r"),
    ("tag", "A metadata tag, by name", "text", "r"),
];

/// (id, words, what it compares: text, number or nothing)
pub const OPS: &[(&str, &str, &str)] = &[
    ("is", "is", "text"),
    ("isnt", "is not", "text"),
    ("contains", "contains", "text"),
    ("lacks", "does not contain", "text"),
    ("starts", "starts with", "text"),
    ("ends", "ends with", "text"),
    ("like", "matches (* any run, ? any one)", "text"),
    ("unlike", "does not match (* any run, ? any one)", "text"),
    ("empty", "is empty", ""),
    ("filled", "is not empty", ""),
    ("gt", "is more than", "number"),
    ("ge", "is at least", "number"),
    ("lt", "is less than", "number"),
    ("le", "is at most", "number"),
    ("between", "is between", "number"),
];

pub fn catalogue() -> Value {
    json!({
        "fields": FIELDS.iter().map(|x| json!({"id": x.0, "label": x.1, "type": x.2, "recording": x.3.contains('r'), "presentation": x.3.contains('p')})).collect::<Vec<_>>(),
        "ops": OPS.iter().map(|x| json!({"id": x.0, "label": x.1, "takes": x.2})).collect::<Vec<_>>(),
        "clocks": probe::TIME_SOURCES.iter().map(|x| json!({"id": x.0, "label": x.1})).collect::<Vec<_>>(),
    })
}

/// Does `text` match `pattern`, where * stands for any run of characters and ? for any
/// one? Case is ignored.
pub fn wild(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            // let the last * take one more character
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// What is known about one file, for the conditions to be tried on.
pub struct Facts {
    known: Map<String, Value>,
    /// what was kept of its probe, for tags by name
    probe: Value,
}

impl Facts {
    /// A fact as text ("" when it is not known), and as a number when it is one.
    pub fn get(&self, field: &str, key: &str) -> (String, Option<f64>) {
        if field == "tag" {
            return (probe::kept_tag(&self.probe, key.trim()).unwrap_or_default(), None);
        }
        match self.known.get(field) {
            Some(Value::String(t)) => (t.clone(), t.trim().parse().ok()),
            Some(Value::Number(n)) => {
                let v = n.as_f64().unwrap_or(0.0);
                (if v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v}") }, Some(v))
            }
            _ => (String::new(), None),
        }
    }
}

fn file_facts(rel: &str, source: &str, label: &str, size: i64) -> Map<String, Value> {
    let name = rel.rsplit('/').next().unwrap_or(rel).to_string();
    let (stem, ext) = scheme::split_ext(&name);
    let mut m = Map::new();
    m.insert("name".into(), json!(name));
    m.insert("stem".into(), json!(stem));
    m.insert("ext".into(), json!(ext.trim_start_matches('.').to_lowercase()));
    m.insert("folder".into(), json!(rel.rsplit_once('/').map(|x| x.0).unwrap_or("")));
    m.insert("path".into(), json!(rel));
    m.insert("source".into(), json!(source));
    m.insert("label".into(), json!(label));
    m.insert("size_mb".into(), json!((size as f64 / 1_048_576.0 * 100.0).round() / 100.0));
    m
}

/// What is known about a recording. Its date and time are its own clock's, by the
/// show's choice of clock: not as a filter or a person has since moved them.
pub fn of_asset(asset: &Value, show: &Value, label: &str) -> Facts {
    let mut m = file_facts(&s(asset, "rel_path"), &s(asset, "source_path"), label, i(asset, "size").unwrap_or(0));
    let p = &asset["probe"];
    m.insert("kind".into(), json!(s(asset, "kind")));
    for k in ["width", "height", "fps", "channels"] {
        if let Some(v) = f(asset, k) {
            m.insert(k.into(), json!(v));
        }
    }
    if let Some(d) = f(asset, "duration") {
        m.insert("minutes".into(), json!((d / 60.0 * 100.0).round() / 100.0));
    }
    for k in ["vcodec", "acodec", "timecode"] {
        m.insert(k.into(), json!(s(asset, k)));
    }
    m.insert("container".into(), json!(s(p, "format")));
    let video = p["streams"].as_array().and_then(|a| a.iter().find(|x| x["type"] == "video"));
    for k in ["profile", "pix_fmt"] {
        m.insert(k.into(), json!(video.map(|v| s(v, k)).unwrap_or_default()));
    }
    let cam = &asset["colour"]["camera"];
    m.insert("camera".into(), json!([s(cam, "make"), s(cam, "model")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" ")));
    if s(asset, "kind") != "other" && p.is_object() {
        let (start, _) = probe::span(p, f(asset, "duration"), i(asset, "mtime").unwrap_or(0), &s(show, "time_source"), 0);
        m.insert("date".into(), json!(start[..10].to_string()));
        m.insert("time".into(), json!(start[11..16].to_string()));
    }
    Facts { known: m, probe: p.clone() }
}

/// What is known about a file arriving as a presentation.
pub fn of_file(rel: &str, source: &str, label: &str, size: i64, format: &str) -> Facts {
    let mut m = file_facts(rel, source, label, size);
    m.insert("format".into(), json!(format));
    Facts { known: m, probe: Value::Null }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|t| t.trim().parse().ok()))
}

fn text(v: &Value) -> String {
    match v {
        Value::String(t) => t.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// One condition against a file. A text value may give several, separated by |: any
/// of them will do (and for "is not", "does not contain" and "does not match", none may).
pub fn test(cond: &Value, facts: &Facts) -> bool {
    let (have, have_n) = facts.get(&s(cond, "field"), &s(cond, "key"));
    let (want, low) = (text(&cond["value"]), have.to_lowercase());
    let any = |hit: &dyn Fn(&str) -> bool| want.split('|').map(|w| w.trim()).filter(|w| !w.is_empty()).any(hit);
    let num = |hit: &dyn Fn(f64, f64) -> bool| match (have_n, number(&cond["value"])) {
        (Some(a), Some(b)) => hit(a, b),
        _ => false,
    };
    match s(cond, "op").as_str() {
        "is" => any(&|w| w.to_lowercase() == low || matches!((have_n, w.parse::<f64>().ok()), (Some(a), Some(b)) if a == b)),
        "isnt" => !want.is_empty() && !any(&|w| w.to_lowercase() == low || matches!((have_n, w.parse::<f64>().ok()), (Some(a), Some(b)) if a == b)),
        "contains" => any(&|w| low.contains(&w.to_lowercase())),
        "lacks" => !want.is_empty() && !any(&|w| low.contains(&w.to_lowercase())),
        "starts" => any(&|w| low.starts_with(&w.to_lowercase())),
        "ends" => any(&|w| low.ends_with(&w.to_lowercase())),
        "like" => any(&|w| wild(w, &have)),
        "unlike" => !want.is_empty() && !any(&|w| wild(w, &have)),
        "empty" => have.trim().is_empty(),
        "filled" => !have.trim().is_empty(),
        "gt" => num(&|a, b| a > b),
        "ge" => num(&|a, b| a >= b),
        "lt" => num(&|a, b| a < b),
        "le" => num(&|a, b| a <= b),
        "between" => match (have_n, number(&cond["value"]), number(&cond["value2"])) {
            (Some(a), Some(lo), Some(hi)) => a >= lo.min(hi) && a <= lo.max(hi),
            _ => false,
        },
        _ => false,
    }
}

/// What is wrong with a filter as it is written, in words; nothing when it can be used.
pub fn problems(rule: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let strand = if s(rule, "strand") == "presentation" { 'p' } else { 'r' };
    let conds = rule["conditions"].as_array().cloned().unwrap_or_default();
    if conds.is_empty() {
        out.push("It has no conditions, so it applies to every file.".to_string());
    }
    for (n, c) in conds.iter().enumerate() {
        let n = n + 1;
        let Some(field) = FIELDS.iter().find(|x| x.0 == s(c, "field")) else {
            out.push(format!("Condition {n}: choose what to look at."));
            continue;
        };
        if !field.3.contains(strand) {
            out.push(format!("Condition {n}: \"{}\" is not known for {}.", field.1, if strand == 'p' { "presentations as they arrive" } else { "recordings" }));
        }
        if field.0 == "tag" && s(c, "key").trim().is_empty() {
            out.push(format!("Condition {n}: name the tag to look at."));
        }
        let Some(op) = OPS.iter().find(|x| x.0 == s(c, "op")) else {
            out.push(format!("Condition {n}: choose how to compare."));
            continue;
        };
        match op.2 {
            "text" if text(&c["value"]).is_empty() => out.push(format!("Condition {n}: give something to compare with.")),
            "number" if number(&c["value"]).is_none() || (op.0 == "between" && number(&c["value2"]).is_none()) => out.push(format!("Condition {n}: \"{}\" needs a number.", op.1)),
            _ => {}
        }
    }
    let acts = rule["actions"].as_object().cloned().unwrap_or_default();
    if !acts.iter().any(|(_, v)| !v.is_null() && *v != json!(false) && *v != json!("") && *v != json!(0)) {
        out.push("It does nothing yet: choose what to do with a file it matches.".to_string());
    }
    out
}

fn meets(rule: &Value, facts: &Facts) -> bool {
    let conds = rule["conditions"].as_array().cloned().unwrap_or_default();
    if i(rule, "match_all").unwrap_or(1) != 0 {
        conds.iter().all(|c| test(c, facts))
    } else {
        conds.is_empty() || conds.iter().any(|c| test(c, facts))
    }
}

/// The things a filter can set. `exclude`: leave the file out. `shift`: seconds to move
/// its time by. `time_source`: the clock to read.
pub const ACTIONS: &[&str] = &["exclude", "space_id", "type_id", "session_id", "time_source", "shift"];

/// Try a show's filters on a file, in order. Returns what they set, and under "by" the
/// name of the filter that set each thing; Null when none of them matched.
pub fn apply(rules: &[Value], facts: &Facts) -> Value {
    let mut out = Map::new();
    let mut by = Map::new();
    let mut names = Vec::new();
    for r in rules {
        if !meets(r, facts) {
            continue;
        }
        let name = Some(s(r, "name")).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| format!("filter {}", i(r, "id").unwrap_or(0)));
        names.push(json!(name));
        for k in ACTIONS {
            let v = &r["actions"][*k];
            let set = match *k {
                "exclude" => v.as_bool().unwrap_or(v.as_i64().unwrap_or(0) != 0),
                "shift" => v.as_i64().unwrap_or(0) != 0,
                "time_source" => !s(&r["actions"], k).is_empty(),
                _ => v.as_i64().is_some(),
            };
            if set {
                out.insert(k.to_string(), if *k == "exclude" { json!(true) } else { v.clone() });
                by.insert(k.to_string(), json!(name));
            }
        }
        if i(r, "stop").unwrap_or(0) != 0 {
            break;
        }
    }
    if names.is_empty() {
        return Value::Null;
    }
    out.insert("rules".into(), Value::Array(names));
    out.insert("by".into(), Value::Object(by));
    Value::Object(out)
}

/// A show's filters for one strand that are switched on, in the order they are read.
pub fn load(c: &Connection, show_id: i64, strand: &str) -> Result<Vec<Value>> {
    db::q(c, "SELECT * FROM ingest_rules WHERE show_id=? AND strand=? AND enabled=1 ORDER BY sort_order, id", &[json!(show_id), json!(strand)])
}

/// Which of the files already in the show a filter would match: how many, and the
/// first few by name. The filter need not be saved yet.
pub fn matches(c: &Connection, show_id: i64, rule: &Value) -> Result<Value> {
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let mut names = Vec::new();
    let (mut total, mut hit) = (0, 0);
    let mut seen = |name: String, facts: &Facts| {
        total += 1;
        if meets(rule, facts) {
            hit += 1;
            if names.len() < 12 {
                names.push(name);
            }
        }
    };
    if s(rule, "strand") == "presentation" {
        for v in db::q(c, "SELECT v.source_path, v.file_name, v.size, v.format, i.source, i.label FROM deck_versions v LEFT JOIN intakes i ON i.id=v.intake_id WHERE v.show_id=? ORDER BY v.id", &[json!(show_id)])? {
            let (path, root) = (s(&v, "source_path"), s(&v, "source"));
            let rel = path.strip_prefix(&root).map(|r| r.trim_start_matches('/').to_string()).filter(|r| !r.is_empty() && !root.is_empty()).unwrap_or_else(|| s(&v, "file_name"));
            seen(s(&v, "file_name"), &of_file(&rel, &path, &s(&v, "label"), i(&v, "size").unwrap_or(0), &s(&v, "format")));
        }
    } else {
        for a in db::q(c, "SELECT a.*, o.label AS offload_label FROM assets a LEFT JOIN offloads o ON o.id=a.offload_id WHERE a.show_id=? AND a.companion_of IS NULL ORDER BY a.rec_start, a.id", &[json!(show_id)])? {
            seen(s(&a, "file_name"), &of_asset(&a, &show, &s(&a, "offload_label")));
        }
    }
    Ok(json!({"matched": hit, "of": total, "names": names, "problems": problems(rule)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stars_and_question_marks() {
        assert!(wild("*.mp4", "RoomA_ (4).MP4"));
        assert!(wild("Room?_*", "RoomA_ (4).mp4"));
        assert!(!wild("Room?_*", "RoomBC_ (4).mp4"));
        assert!(wild("*CAM*ISO*", "x/CAM 2/ISO/clip.mov"));
        assert!(wild("C????.MXF", "C0001.mxf"));
        assert!(!wild("C????.MXF", "C00010.mxf"));
        assert!(wild("*", ""));
        assert!(!wild("a*b", "a"));
        assert!(wild("a*b*c", "aXbXbXc"));
    }

    fn rec() -> Facts {
        let asset = json!({
            "rel_path": "PRIVATE/M4ROOT/CLIP/ROOMBC0001.MP4", "source_path": "/Volumes/CAM B/PRIVATE/M4ROOT/CLIP/ROOMBC0001.MP4", "size": 10_600_000_000i64,
            "kind": "video", "width": 1920, "height": 1080, "fps": 50.0, "channels": 2, "duration": 2400.0, "vcodec": "h264", "acodec": "pcm_s16be", "timecode": "10:17:42:08",
            "mtime": 1_797_000_000, "colour": {"camera": {"make": "Sony", "model": "PXW-Z90"}},
            "probe": {"format": "QuickTime / MOV", "tags": {"creation_time": "2026-12-10T10:17:42.000000Z", "com.apple.proapps.clipID": "x"},
                      "streams": [{"type": "video", "profile": "High", "pix_fmt": "yuv420p", "tags": {"handler_name": "Video Media Handler"}}]},
        });
        of_asset(&asset, &json!({"time_source": "creation_time"}), "Room BC camera, card 1")
    }

    #[test]
    fn conditions_read_names_and_metadata() {
        let f = rec();
        let c = |field: &str, op: &str, value: Value| json!({"field": field, "op": op, "value": value});
        assert!(test(&c("name", "like", json!("ROOM*.mp4")), &f));
        assert!(test(&c("ext", "is", json!("mov | mp4")), &f));
        assert!(!test(&c("ext", "isnt", json!("mov|mp4")), &f));
        assert!(test(&c("folder", "contains", json!("m4root")), &f));
        assert!(test(&c("label", "starts", json!("room bc")), &f));
        assert!(test(&c("fps", "is", json!("50")), &f));
        assert!(test(&c("fps", "gt", json!(30)), &f));
        assert!(test(&c("minutes", "ge", json!("40")), &f));
        assert!(!test(&c("minutes", "lt", json!(40)), &f));
        assert!(test(&json!({"field": "height", "op": "between", "value": 720, "value2": "1080"}), &f));
        assert!(test(&c("camera", "contains", json!("z90")), &f));
        assert!(test(&c("pix_fmt", "is", json!("yuv420p")), &f));
        assert!(test(&c("size_mb", "gt", json!(10000)), &f));
        assert!(test(&c("date", "is", json!("2026-12-10")), &f));
        assert!(test(&json!({"field": "tag", "key": "Handler_Name", "op": "contains", "value": "video"}), &f));
        assert!(test(&json!({"field": "tag", "key": "reel", "op": "empty"}), &f));
        // something not known is never more or less than anything
        assert!(!test(&c("fps", "gt", json!("fast")), &f));
        assert!(!test(&c("nothing", "is", json!("x")), &f));
        // an empty thing to compare with matches nothing, either way round
        assert!(!test(&c("name", "contains", json!("")), &f));
        assert!(!test(&c("name", "lacks", json!("")), &f));
    }

    #[test]
    fn filters_are_read_in_order() {
        let f = rec();
        let rule = |name: &str, conds: Value, actions: Value, stop: i64| json!({"name": name, "match_all": 1, "conditions": conds, "actions": actions, "stop": stop});
        let rules = vec![
            rule("cameras at 50", json!([{"field": "fps", "op": "is", "value": 50}, {"field": "kind", "op": "is", "value": "video"}]), json!({"type_id": 2, "time_source": "timecode"}), 0),
            rule("not this card", json!([{"field": "label", "op": "contains", "value": "Room A"}]), json!({"exclude": true}), 0),
            rule("room BC clock an hour fast", json!([{"field": "name", "op": "like", "value": "ROOMBC*"}]), json!({"space_id": 5, "shift": -3600, "type_id": 3}), 1),
            rule("never reached", json!([]), json!({"space_id": 9}), 0),
        ];
        let out = apply(&rules, &f);
        assert_eq!(out["rules"], json!(["cameras at 50", "room BC clock an hour fast"]));
        assert_eq!((out["type_id"].as_i64(), out["space_id"].as_i64(), out["shift"].as_i64(), out["time_source"].as_str()), (Some(3), Some(5), Some(-3600), Some("timecode")));
        assert_eq!(out["by"], json!({"type_id": "room BC clock an hour fast", "time_source": "cameras at 50", "space_id": "room BC clock an hour fast", "shift": "room BC clock an hour fast"}));
        assert!(out["exclude"].is_null());
        // any one condition is enough when the filter says so
        let either = json!({"name": "either", "match_all": 0, "conditions": [{"field": "ext", "op": "is", "value": "wav"}, {"field": "height", "op": "ge", "value": 1080}], "actions": {"exclude": true}});
        assert_eq!(apply(&[either], &f)["exclude"], json!(true));
        assert!(apply(&[rule("no", json!([{"field": "ext", "op": "is", "value": "wav"}]), json!({"exclude": true}), 0)], &f).is_null());
    }

    #[test]
    fn a_filter_that_cannot_work_says_why() {
        let p = problems(&json!({"strand": "presentation", "conditions": [{"field": "fps", "op": "gt", "value": "x"}, {"field": "tag", "op": "is", "value": "a"}, {"field": "name", "op": "contains", "value": ""}], "actions": {}}));
        assert_eq!(p.len(), 6, "{p:?}");
        assert!(problems(&json!({"strand": "recording", "conditions": [{"field": "ext", "op": "is", "value": "xml"}], "actions": {"exclude": true}})).is_empty());
        // a presentation is known by its name, where it sat and its format
        let f = of_file("Day 1/Room A/09.30 Ada Lovelace/Keynote FINAL v3.pptx", "/Volumes/USB/Day 1/Room A/09.30 Ada Lovelace/Keynote FINAL v3.pptx", "Client batch 2", 52_428_800, "pptx");
        assert!(test(&json!({"field": "folder", "op": "like", "value": "Day 1/Room A/*"}), &f));
        assert!(test(&json!({"field": "size_mb", "op": "is", "value": 50}), &f));
        assert!(test(&json!({"field": "format", "op": "is", "value": "pptx|keynote"}), &f));
    }
}

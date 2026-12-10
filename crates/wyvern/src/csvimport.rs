//! Schedule import: read a CSV, guess which column is which, let the user correct the
//! mapping, then create or update sessions (and the spaces they name).

use crate::db::{self, i, s};
use anyhow::{anyhow, Result};
use chrono::{NaiveDate, NaiveTime};
use rusqlite::Connection;
use serde_json::{json, Map, Value};

/// Importable fields: key, label, header words that suggest it.
pub const FIELDS: &[(&str, &str, &[&str])] = &[
    ("title", "Title", &["title", "sessiontitle", "session", "sessionname", "name", "talk", "talktitle"]),
    ("space", "Theatre / stage / zone", &["room", "theatre", "theater", "stage", "zone", "space", "location", "hall", "venue", "track room"]),
    ("date", "Date", &["date", "day", "sessiondate"]),
    ("start", "Start time", &["start", "starttime", "starts", "begin", "from", "startsat", "timestart"]),
    ("end", "End time", &["end", "endtime", "ends", "finish", "to", "endsat", "timeend"]),
    ("slot", "Time slot (start-end in one column)", &["slot", "time", "times", "timeslot"]),
    ("duration", "Duration (minutes)", &["duration", "minutes", "mins", "length"]),
    ("speakers", "Speakers", &["speakers", "speaker", "presenter", "presenters", "host", "hosts", "panel", "panellists"]),
    ("summary", "Summary", &["summary", "description", "abstract", "synopsis", "blurb"]),
    ("requirements", "Production requirements", &["requirements", "production", "productionrequirements", "tech", "technical", "av", "avrequirements", "techrequirements", "productionnotes"]),
    ("track", "Track", &["track", "stream", "category", "theme"]),
    ("external_id", "Session ID", &["id", "sessionid", "ref", "reference", "code", "sessioncode"]),
    ("notes", "Notes", &["notes", "note", "comments", "comment"]),
];

fn norm(v: &str) -> String {
    v.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

fn read(text: &str) -> Result<(Vec<String>, Vec<Vec<String>>)> {
    let text = text.trim_start_matches('\u{feff}');
    // Tab- and semicolon-separated exports are common; take whichever splits the header most.
    let head = text.lines().next().unwrap_or("");
    let delim = [b',', b'\t', b';'].into_iter().max_by_key(|d| head.matches(*d as char).count()).unwrap_or(b',');
    let mut rd = csv::ReaderBuilder::new().delimiter(delim).flexible(true).has_headers(false).from_reader(text.as_bytes());
    let mut rows: Vec<Vec<String>> = Vec::new();
    for r in rd.records() {
        let r = r.map_err(|e| anyhow!("could not read the CSV: {e}"))?;
        let v: Vec<String> = r.iter().map(|x| x.trim().to_string()).collect();
        if v.iter().any(|x| !x.is_empty()) {
            rows.push(v);
        }
    }
    if rows.is_empty() {
        return Err(anyhow!("the file is empty"));
    }
    let headers = rows.remove(0);
    Ok((headers, rows))
}

/// Headers, the first rows, and a suggested mapping of field -> column index.
pub fn preview(text: &str) -> Result<Value> {
    let (headers, rows) = read(text)?;
    let mut mapping = Map::new();
    let mut used = vec![false; headers.len()];
    for pass in 0..2 {
        for (key, _, words) in FIELDS {
            if mapping.contains_key(*key) {
                continue;
            }
            let hit = headers.iter().enumerate().find(|(n, h)| {
                let h = norm(h);
                !used[*n] && !h.is_empty() && words.iter().any(|w| if pass == 0 { h == norm(w) } else { h.contains(&norm(w)) && norm(w).len() >= 4 })
            });
            if let Some((n, _)) = hit {
                used[n] = true;
                mapping.insert(key.to_string(), json!(n));
            }
        }
    }
    Ok(json!({
        "headers": headers,
        "rows": rows.iter().take(8).collect::<Vec<_>>(),
        "total": rows.len(),
        "mapping": mapping,
        "fields": FIELDS.iter().map(|(k, l, _)| json!({"key": k, "label": l})).collect::<Vec<_>>(),
    }))
}

pub fn parse_date(v: &str, day_first: bool) -> Option<NaiveDate> {
    let v = v.trim();
    let head = v.split(['T', ' ']).next().unwrap_or(v);
    let slash: &[&str] = if day_first { &["%d/%m/%Y", "%d/%m/%y", "%m/%d/%Y"] } else { &["%m/%d/%Y", "%m/%d/%y", "%d/%m/%Y"] };
    for (text, fmts) in [
        (head, &["%Y-%m-%d", "%Y/%m/%d", "%d-%m-%Y", "%d.%m.%Y"][..]),
        (head, slash),
        (v, &["%d %b %Y", "%d %B %Y", "%A %d %B %Y", "%a %d %b %Y", "%B %d, %Y", "%b %d, %Y", "%A, %B %d, %Y", "%A, %d %B %Y"][..]),
    ] {
        for f in fmts {
            if let Ok(d) = NaiveDate::parse_from_str(text, f) {
                return Some(d);
            }
        }
    }
    None
}

pub fn parse_time(v: &str) -> Option<NaiveTime> {
    let v = v.trim();
    // a full timestamp: keep the time part
    let v = match v.split_once('T').or_else(|| v.split_once(' ').filter(|(a, _)| a.contains('-') || a.contains('/'))) {
        Some((_, t)) => t.trim_end_matches('Z').split(['+', '.']).next().unwrap_or(t),
        None => v,
    };
    let up = v.to_uppercase().replace('.', ":");
    for f in ["%H:%M", "%H:%M:%S", "%I:%M %p", "%I:%M%p", "%I %p", "%I%p", "%H%M"] {
        if let Ok(t) = NaiveTime::parse_from_str(&up, f) {
            return Some(t);
        }
    }
    None
}

fn split_slot(v: &str) -> Option<(NaiveTime, NaiveTime)> {
    for sep in [" - ", "–", "—", " to ", "-"] {
        if let Some((a, b)) = v.split_once(sep) {
            if let (Some(a), Some(b)) = (parse_time(a), parse_time(b)) {
                return Some((a, b));
            }
        }
    }
    None
}

/// Create and update sessions from the CSV. `opts`: mapping {field: column},
/// default_date, default_space_id, day_first, update_existing.
pub fn commit(c: &Connection, show_id: i64, text: &str, opts: &Value) -> Result<Value> {
    let (_, rows) = read(text)?;
    let col = |row: &Vec<String>, key: &str| -> String {
        opts["mapping"][key].as_u64().and_then(|n| row.get(n as usize)).cloned().unwrap_or_default()
    };
    let day_first = opts["day_first"].as_bool().unwrap_or(true);
    let update = opts["update_existing"].as_bool().unwrap_or(true);
    let default_date = s(opts, "default_date");
    let (mut created, mut updated, mut spaces_created) = (0, 0, 0);
    let mut skipped = Vec::new();
    let tx = c.unchecked_transaction()?;
    for (n, row) in rows.iter().enumerate() {
        let line = n + 2;
        let title = col(row, "title");
        if title.is_empty() {
            skipped.push(json!({"row": line, "reason": "no title"}));
            continue;
        }
        let start_raw = col(row, "start");
        let date = [col(row, "date"), start_raw.clone()]
            .iter()
            .find_map(|v| parse_date(v, day_first))
            .map(|d| d.format("%Y-%m-%d").to_string())
            .or_else(|| (!default_date.is_empty()).then(|| default_date.clone()));
        let mut start = parse_time(&start_raw);
        let mut end = parse_time(&col(row, "end"));
        if let Some((a, b)) = split_slot(&col(row, "slot")) {
            start = start.or(Some(a));
            end = end.or(Some(b));
        }
        if let (Some(a), None, Ok(m)) = (start, end, col(row, "duration").trim().parse::<f64>()) {
            end = Some(a + chrono::Duration::seconds((m * 60.0) as i64));
        }
        let Some(date) = date else {
            skipped.push(json!({"row": line, "title": title, "reason": "no date that could be read"}));
            continue;
        };
        let Some(start) = start else {
            skipped.push(json!({"row": line, "title": title, "reason": "no start time that could be read"}));
            continue;
        };
        let space_name = col(row, "space");
        let space_id = if space_name.is_empty() {
            i(opts, "default_space_id")
        } else {
            let found = db::q(&tx, "SELECT id, name, code FROM spaces WHERE show_id=?", &[json!(show_id)])?
                .into_iter()
                .find(|sp| norm(&s(sp, "name")) == norm(&space_name) || (!s(sp, "code").is_empty() && norm(&s(sp, "code")) == norm(&space_name)));
            match found {
                Some(sp) => i(&sp, "id"),
                None => {
                    spaces_created += 1;
                    Some(db::insert(&tx, "INSERT INTO spaces (show_id, name, sort_order) VALUES (?,?,(SELECT COUNT(*) FROM spaces WHERE show_id=?))",
                                    &[json!(show_id), json!(space_name), json!(show_id)])?)
                }
            }
        };
        let seps: &[char] = if opts["split_commas"].as_bool().unwrap_or(true) { &[';', '|', '\n', ',', '&'] } else { &[';', '|', '\n'] };
        let speakers = col(row, "speakers")
            .split(seps)
            .map(|x| x.trim())
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        let ext = col(row, "external_id");
        let st = start.format("%H:%M").to_string();
        let existing = if !update {
            None
        } else if !ext.is_empty() {
            db::one(&tx, "SELECT id FROM sessions WHERE show_id=? AND external_id=?", &[json!(show_id), json!(ext)])?
        } else {
            db::one(&tx, "SELECT id FROM sessions WHERE show_id=? AND space_id IS ? AND date=? AND start_time=? AND title=?",
                    &[json!(show_id), json!(space_id), json!(date), json!(st), json!(title)])?
        };
        let vals = vec![
            json!(space_id), json!(ext), json!(title), json!(date), json!(st),
            json!(end.map(|e| e.format("%H:%M").to_string())), json!(speakers), json!(col(row, "summary")),
            json!(col(row, "requirements")), json!(col(row, "track")), json!(col(row, "notes")),
        ];
        match existing.and_then(|e| i(&e, "id")) {
            Some(id) => {
                let mut v = vals;
                v.push(json!(id));
                db::exec(&tx, "UPDATE sessions SET space_id=?, external_id=?, title=?, date=?, start_time=?, end_time=?, speakers=?, summary=?, requirements=?, track=?, notes=? WHERE id=?", &v)?;
                updated += 1;
            }
            None => {
                let mut v = vec![json!(show_id)];
                v.extend(vals);
                db::exec(&tx, "INSERT INTO sessions (show_id, space_id, external_id, title, date, start_time, end_time, speakers, summary, requirements, track, notes) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)", &v)?;
                created += 1;
            }
        }
    }
    tx.commit()?;
    Ok(json!({"created": created, "updated": updated, "spaces_created": spaces_created, "skipped": skipped}))
}

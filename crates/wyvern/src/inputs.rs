//! Input maps: what each input of a theatre's recorder is.
//!
//! A multicorder (vMix's MultiCorder, an ATEM that records every input, a rack of
//! HyperDecks) writes one file for each input and names it after the input: `Cam 1`,
//! `Cam 2`. What was plugged into each differs from theatre to theatre, so each space has
//! a map of its own: the name in the file, the recording type it is, and what to call it.
//!
//! A name is read as its words and whole numbers, so `Cam 1` is in `Show CAM 1 07` and in
//! `cam01_0007` and is not in `Cam 11`. The number the recorder gave the file is what is
//! left once the input's name and any date and time are set aside. It is kept as written,
//! noughts and gaps and all: nothing here counts.

use crate::api::{E, R, S};
use crate::db::{self, i, s};
use crate::{jobs, probe, sort};
use anyhow::{anyhow, bail, Result};
use axum::extract::{Path, State};
use axum::routing::post;
use axum::{Json, Router};
use rusqlite::Connection;
use serde_json::{json, Value};

pub fn routes() -> Router<std::sync::Arc<crate::Ctx>> {
    Router::new()
        .route("/api/shows/{id}/inputs/copy", post(copy))
        .route("/api/shows/{id}/inputs/preview", post(preview))
}

// ---------------------------------------------------------------- reading a name

/// A run of letters or a run of digits.
#[derive(Debug, Clone, PartialEq)]
struct Tok {
    text: String,
    digits: bool,
}

fn toks(v: &str) -> Vec<Tok> {
    let mut out: Vec<Tok> = Vec::new();
    let mut open = false;
    for c in v.chars() {
        if !c.is_alphanumeric() {
            open = false;
            continue;
        }
        let digits = c.is_ascii_digit();
        match out.last_mut().filter(|t| open && t.digits == digits) {
            Some(t) => t.text.extend(c.to_lowercase()),
            None => out.push(Tok { text: c.to_lowercase().collect(), digits }),
        }
        open = true;
    }
    out
}

/// `1` and `01` are one input. `0001` is not: that is a recorder's count.
fn same(a: &Tok, b: &Tok) -> bool {
    if a.digits && b.digits && a.text.len() <= 2 && b.text.len() <= 2 {
        return a.text.parse::<u8>().ok() == b.text.parse::<u8>().ok();
    }
    a.digits == b.digits && a.text == b.text
}

const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];

fn month_word(t: &Tok) -> bool {
    !t.digits && (MONTHS.contains(&t.text.as_str()) || t.text == "sept" || (t.text.len() == 3 && MONTHS.iter().any(|m| m.starts_with(&t.text))))
}

/// How many pieces from `at` are a date, or nothing.
fn date_at(t: &[Tok], at: usize) -> Option<usize> {
    let num = |k: usize, lens: std::ops::RangeInclusive<usize>, r: std::ops::RangeInclusive<u32>| t.get(at + k).is_some_and(|x| x.digits && lens.contains(&x.text.len()) && x.text.parse().is_ok_and(|n: u32| r.contains(&n)));
    let year = |k| num(k, 4..=4, 1990..=2099);
    let day = |k| num(k, 1..=2, 1..=31);
    let month = |k| num(k, 1..=2, 1..=12);
    let word = |k: usize| t.get(at + k).is_some_and(month_word);
    if (year(0) && month(1) && day(2)) || (day(0) && month(1) && year(2)) || (month(0) && day(1) && year(2)) || (day(0) && word(1) && year(2)) || (word(0) && day(1) && year(2)) || (year(0) && word(1) && day(2)) {
        return Some(3);
    }
    // 20261230, 30122026, and with the time run on: 20261230101500
    let one = t.get(at).filter(|x| x.digits)?;
    let whole = |v: &str| {
        let n = |a: usize, b: usize| v[a..b].parse::<u32>().unwrap_or(0);
        ((1990..=2099).contains(&n(0, 4)) && (1..=12).contains(&n(4, 6)) && (1..=31).contains(&n(6, 8))) || ((1..=31).contains(&n(0, 2)) && (1..=12).contains(&n(2, 4)) && (1990..=2099).contains(&n(4, 8)))
    };
    (matches!(one.text.len(), 8 | 12 | 14) && whole(&one.text[..8])).then_some(1)
}

/// How many pieces from `at`, straight after a date, are a time of day.
fn time_at(t: &[Tok], at: usize) -> usize {
    let mut k = at;
    if t.get(k).is_some_and(|x| ["t", "at"].contains(&x.text.as_str())) {
        k += 1;
    }
    let part = |k: usize, max: u32| t.get(k).is_some_and(|x| x.digits && x.text.len() <= 2 && x.text.parse::<u32>().is_ok_and(|n| n < max));
    let run = |v: &str| v.as_bytes().chunks(2).enumerate().all(|(n, c)| std::str::from_utf8(c).ok().and_then(|c| c.parse::<u32>().ok()).is_some_and(|x| x < if n == 0 { 24 } else { 60 }));
    if part(k, 24) && part(k + 1, 60) {
        k += if part(k + 2, 60) { 3 } else { 2 };
    } else if t.get(k).is_some_and(|x| x.digits && x.text.len() == 6 && run(&x.text)) {
        k += 1;
    } else {
        return 0;
    }
    if t.get(k).is_some_and(|x| ["am", "pm"].contains(&x.text.as_str())) {
        k += 1;
    }
    k - at
}

/// Which pieces of a name are a date and time.
fn stamped(t: &[Tok]) -> Vec<bool> {
    let mut out = vec![false; t.len()];
    let mut k = 0;
    while k < t.len() {
        match date_at(t, k) {
            Some(n) => {
                let n = n + time_at(t, k + n);
                out[k..k + n].iter_mut().for_each(|x| *x = true);
                k += n;
            }
            None => k += 1,
        }
    }
    out
}

/// The names an input goes by, from its row: `Cam 1, Camera 1`.
fn names(input: &Value) -> Vec<Vec<Tok>> {
    s(input, "name").split(',').map(toks).filter(|t| !t.is_empty()).collect()
}

/// Where one of an input's names is in `t`: the longest of them, and the last place it is.
fn find(input: &Value, t: &[Tok], stamp: &[bool]) -> Option<(usize, usize)> {
    names(input)
        .iter()
        .filter_map(|n| (0..=t.len().checked_sub(n.len())?).rev().find(|&at| (0..n.len()).all(|k| !stamp[at + k] && same(&n[k], &t[at + k]))).map(|at| (at, n.len())))
        .max_by_key(|x| x.1)
}

pub enum Hit<'a> {
    /// the input, and the part of the path that named it
    One(&'a Value, String),
    /// two inputs fit as well as each other
    Both(String, String),
    None,
}

/// The input of `map` that the first of `parts` to name one names. The most exact name
/// wins: `Cam 1 Backup` over `Cam 1`.
pub fn which<'a>(map: &'a [Value], parts: &[String]) -> Hit<'a> {
    for p in parts {
        let t = toks(p);
        let stamp = stamped(&t);
        let mut hits: Vec<(usize, &Value)> = map.iter().filter_map(|x| find(x, &t, &stamp).map(|h| (h.1, x))).collect();
        hits.sort_by_key(|h| std::cmp::Reverse(h.0));
        match hits.as_slice() {
            [] => continue,
            [a, b, ..] if a.0 == b.0 => return Hit::Both(label(a.1), label(b.1)),
            [a, ..] => return Hit::One(a.1, p.clone()),
        }
    }
    Hit::None
}

/// The number a recorder gave a file, as it wrote it: what follows the input's name, or
/// leads the whole name. With no input known, what the name ends in.
pub fn number(stem: &str, input: Option<&Value>) -> String {
    let t = toks(stem);
    let stamp = stamped(&t);
    let hit = input.and_then(|x| find(x, &t, &stamp));
    let free = |k: &usize| t[*k].digits && !stamp[*k];
    let got = match hit {
        Some((at, n)) => (at + n..t.len()).rev().find(free).or_else(|| (at > 0).then_some(0).filter(free)),
        None => t.len().checked_sub(1).filter(free),
    };
    got.map(|k| t[k].text.clone()).unwrap_or_default()
}

/// What an input is called: its label, or the name in the file where it has none.
pub fn label(input: &Value) -> String {
    let l = s(input, "label").trim().to_string();
    if l.is_empty() { s(input, "name").split(',').next().unwrap_or("").trim().to_string() } else { l }
}

/// The inputs of a space, in order.
pub fn map_of(c: &Connection, space_id: i64) -> Result<Vec<Value>> {
    db::q(c, "SELECT * FROM inputs WHERE space_id=? ORDER BY sort_order, id", &[json!(space_id)])
}

/// Recordings of one kind made in one space, apart by the input each is of: those of the
/// space's map in its order, then the ones of no input together. Inputs run at the same
/// time, so one is never to be laid over another; files of one input follow each other.
pub fn lanes<T>(c: &Connection, recs: Vec<T>, asset: impl Fn(&T) -> &Value) -> Result<Vec<(Option<Value>, Vec<T>)>> {
    let map = match recs.first().and_then(|r| i(asset(r), "space_id")) {
        Some(sp) => map_of(c, sp)?,
        None => Vec::new(),
    };
    let mut out: Vec<(Option<Value>, Vec<T>)> = map.into_iter().map(|x| (Some(x), Vec::new())).chain([(None, Vec::new())]).collect();
    let last = out.len() - 1;
    for r in recs {
        let id = i(asset(&r), "input_id");
        let k = out[..last].iter().position(|(x, _)| id.is_some() && x.as_ref().and_then(|x| i(x, "id")) == id).unwrap_or(last);
        out[k].1.push(r);
    }
    out.retain(|(_, r)| !r.is_empty());
    Ok(out)
}

/// Do any two of these (start, length) run together for more than a minute between `a` and
/// `b`? With no input to tell them apart, only the later of the two is laid.
pub fn together(spans: &[(f64, f64)], a: f64, b: f64) -> bool {
    let cut: Vec<(f64, f64)> = spans.iter().map(|(s, d)| (s.max(a), (s + d).min(b))).collect();
    cut.iter().enumerate().any(|(n, x)| cut[n + 1..].iter().any(|y| x.1.min(y.1) - x.0.max(y.0) > 60.0))
}

// ---------------------------------------------------------------- keeping a map

/// An input as it is about to be saved: a mistake in it is said before it is kept.
pub fn valid(c: &Connection, x: &Value) -> Result<()> {
    let mine = names(x);
    if mine.is_empty() {
        bail!("an input needs the name its files have, such as Cam 1");
    }
    let Some(space) = i(x, "space_id") else { bail!("an input belongs to a space: choose one") };
    if db::one(c, "SELECT 1 x FROM spaces WHERE id=? AND show_id=?", &[json!(space), x["show_id"].clone()])?.is_none() {
        bail!("that space is not one of this show's");
    }
    if let Some(t) = i(x, "type_id") {
        if db::one(c, "SELECT 1 x FROM recording_types WHERE id=? AND show_id=?", &[json!(t), x["show_id"].clone()])?.is_none() {
            bail!("that type is not one of this show's");
        }
    }
    let alike = |a: &[Tok], b: &[Tok]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y));
    for o in map_of(c, space)?.iter().filter(|o| i(o, "id") != i(x, "id")) {
        if let Some(n) = names(o).iter().find(|n| mine.iter().any(|m| alike(m, n))) {
            bail!("{} is already in this space's map", n.iter().map(|t| t.text.clone()).collect::<Vec<_>>().join(" "));
        }
        // tracks and layers go by it
        if label(o).to_lowercase() == label(x).to_lowercase() {
            bail!("another input of this space is already called {}", label(o));
        }
    }
    Ok(())
}

/// Put one space's map into another. What the other already has is left as it is.
pub fn copy_map(c: &Connection, show_id: i64, from: i64, to: i64) -> Result<(usize, Vec<String>)> {
    if from == to {
        bail!("choose another space to copy from");
    }
    if db::q(c, "SELECT id FROM spaces WHERE show_id=? AND id IN (?,?)", &[json!(show_id), json!(from), json!(to)])?.len() != 2 {
        bail!("those are not both spaces of this show");
    }
    let t = db::table("inputs")?;
    let (mut n, mut left) = (0, Vec::new());
    for x in map_of(c, from)? {
        let row = json!({"show_id": show_id, "space_id": to, "name": x["name"], "type_id": x["type_id"], "label": x["label"], "sort_order": x["sort_order"]});
        match valid(c, &row) {
            Ok(()) => {
                db::insert_row(c, t, &row)?;
                n += 1;
            }
            Err(_) => left.push(label(&x)),
        }
    }
    Ok((n, left))
}

async fn copy(State(c): S, Path(id): Path<i64>, Json(b): Json<Value>) -> R {
    let (Some(from), Some(to)) = (i(&b, "from"), i(&b, "to")) else { return Err(E::from(anyhow!("say which space to copy from, and to"))) };
    let (n, left) = copy_map(&c.db(), id, from, to)?;
    Ok(Json(json!({"copied": n, "left": left})))
}

// ---------------------------------------------------------------- trying it

/// The most files a look goes through.
const MOST: usize = 500;

/// What would be done with files of these names, by the sorting itself: they are put in as
/// if from a card, read, and taken out again. `names`: (path on the source, when it was
/// last written, its size), the last two where the file is there to look at.
pub fn try_names(c: &Connection, show_id: i64, space_id: Option<i64>, root: &str, label_: &str, files: &[(String, Option<i64>, i64)]) -> Result<Value> {
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    c.execute_batch("SAVEPOINT trying")?;
    let res = (|| -> Result<Value> {
        let off = db::insert(c, "INSERT INTO offloads (show_id, source_path, label, space_id, created_at) VALUES (?,?,?,?,'')", &[json!(show_id), json!(root), json!(label_), json!(space_id)])?;
        let day = db::show_dates(&show).first().cloned().unwrap_or_else(|| db::now()[..10].to_string());
        let mut ids = Vec::new();
        for (rel, mtime, size) in files {
            let name = rel.rsplit('/').next().unwrap_or(rel);
            let kind = probe::kind_of(name);
            // a name alone says nothing of when: ten in the morning of the first day
            let at = match mtime.and_then(|m| chrono::DateTime::from_timestamp(m, 0)) {
                Some(t) => t.with_timezone(&chrono::Local).format("%Y-%m-%dT%H:%M:%S").to_string(),
                None => format!("{day}T10:00:00"),
            };
            let at = if kind == "other" { Value::Null } else { json!(at) };
            let dup = match mtime {
                Some(m) => jobs::duplicate_of(c, show_id, name, *size as u64, *m)?,
                None => None,
            };
            let id = db::insert(
                c,
                "INSERT INTO assets (show_id, offload_id, source_path, rel_path, file_name, size, mtime, kind, rec_start, rec_end, status, created_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,'')",
                &[json!(show_id), json!(off), json!(format!("{}/{rel}", root.trim_end_matches('/'))), json!(rel), json!(name), json!(size), json!(mtime.unwrap_or(0)), json!(kind), at.clone(), at, json!(if dup.is_some() { "duplicate" } else { "scanned" })],
            )?;
            sort::derive(c, id)?;
            ids.push(id);
        }
        sort::link_companions(c, off)?;
        let mut out = Vec::new();
        for id in ids {
            let a = db::must(c, "SELECT a.*, o.file_name AS clash_name FROM assets a LEFT JOIN assets o ON o.id=a.clash WHERE a.id=?", &[json!(id)], "file")?;
            out.push(json!({"file": a["rel_path"], "kind": a["kind"], "space_id": a["space_id"], "type_id": a["type_id"], "input_id": a["input_id"], "number": a["seq"], "sorted": a["sort_status"],
                            "dest": a["dest_rel"], "note": a["sort_note"], "status": a["status"], "clash": a["clash_name"]}));
        }
        Ok(Value::Array(out))
    })();
    c.execute_batch("ROLLBACK TO trying; RELEASE trying")?;
    res
}

/// `text`: names, one a line; or `path`: a folder to read the names from. Nothing is kept.
async fn preview(State(c): S, Path(id): Path<i64>, Json(b): Json<Value>) -> R {
    let path = s(&b, "path").trim().to_string();
    let out = tokio::task::spawn_blocking(move || -> Result<Value> {
        let (mut files, mut root, mut more) = (Vec::new(), String::new(), false);
        if path.is_empty() {
            for l in s(&b, "text").lines().map(|l| l.trim().replace('\\', "/")).filter(|l| !l.is_empty()) {
                files.push((l.trim_start_matches('/').to_string(), None, 0));
            }
        } else {
            for f in jobs::footage_in(std::path::Path::new(&path))?.0 {
                let Ok(md) = std::fs::metadata(&f) else { continue };
                let rel = f.strip_prefix(&path).unwrap_or(&f).to_string_lossy().replace('\\', "/");
                files.push((rel, Some(filetime::FileTime::from_last_modification_time(&md).unix_seconds()), md.len() as i64));
            }
            root = path;
        }
        if files.len() > MOST {
            files.truncate(MOST);
            more = true;
        }
        let label = Some(s(&b, "label")).filter(|l| !l.trim().is_empty()).unwrap_or_else(|| root.rsplit('/').next().unwrap_or("").to_string());
        Ok(json!({"files": try_names(&c.db(), id, i(&b, "space_id"), &root, &label, &files)?, "more": more, "timed": !root.is_empty()}))
    })
    .await??;
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(id: i64, name: &str, label: &str) -> Value {
        json!({"id": id, "name": name, "label": label})
    }

    #[test]
    fn an_input_is_known_by_whole_words_and_numbers() {
        let map = [input(1, "Cam 1", "Wide"), input(2, "Cam 2, Camera 2", "Lectern"), input(10, "Cam 10", ""), input(4, "Cam 1 Backup", "Spare"), input(5, "PGM", "")];
        let of = |name: &str| match which(&map, &[name.to_string()]) {
            Hit::One(x, _) => i(x, "id").unwrap(),
            Hit::Both(..) => -1,
            Hit::None => 0,
        };
        // as recorders write them
        assert_eq!((of("Cam 1 - 30 December 2026 - 10-15-00 AM"), of("Show CAM 1 01"), of("cam01_0007"), of("CAMERA_2_0003")), (1, 1, 1, 2));
        // eleven is not one, one's first clip is not ten, and a count is not an input
        assert_eq!((of("Cam 11 - 30 December 2026"), of("Show CAM 10 01"), of("Show CAM 1 0"), of("CAM_0001"), of("Tascam 1")), (0, 10, 1, 0, 0));
        // the longer name wins; two as good as each other are neither
        assert_eq!((of("Cam 1 backup 0004"), of("Cam 1 and Cam 2"), of("PGM_0001"), of("programme")), (4, -1, 5, 0));
        // a date is not an input: the 1st of the 2nd
        assert!(matches!(which(&[input(1, "1", "")], &["Rec 1-2-2026".to_string()]), Hit::None));
        // the file name speaks before the folder, and the folder where the name says nothing
        let parts = ["C0001".to_string(), "Cam 2".to_string()];
        assert!(matches!(which(&map, &parts), Hit::One(x, _) if x["id"] == 2));
    }

    #[test]
    fn the_recorders_number_is_kept_as_it_wrote_it() {
        let (cam1, wide) = (input(1, "Cam 1", ""), input(2, "Wide", ""));
        let n = |name: &str, x: &Value| number(name, Some(x));
        assert_eq!((n("Show CAM 1 01", &cam1), n("Cam1_0007", &cam1), n("0012 Cam 1", &cam1), n("Wide (6)", &wide), n("Cam 1", &cam1)), ("01".into(), "0007".into(), "0012".into(), "6".into(), "".to_string()));
        // a date and a time are not a number, however they are written; a number beside them is
        for v in ["Cam 1 - 30 December 2026 - 10-15-00 AM", "Cam 1 2026-12-30 10-15-00", "Cam1_20261230_101500", "Cam 1 30.12.2026", "Cam 1 Dec 30 2026 at 9.05 pm", "Cam1-20261230101500", "Cam 1 2026-12-30T10-15-00", "MultiCorder1 - Cam 1 - 30 December 2026 - 10-15-00"] {
            assert_eq!(n(v, &cam1), "", "{v}");
        }
        assert_eq!((n("Cam 1 2026-12-30 10-15-00 0007", &cam1), n("Cam 1 0007 2026-12-30", &cam1)), ("0007".to_string(), "0007".to_string()));
        assert_eq!((number("C0001", None), number("ROOMBC0012", None), number("Interview", None)), ("0001".to_string(), "0012".to_string(), String::new()));
    }

    struct Bed {
        c: Connection,
        show: i64,
        a: i64,
        b: i64,
    }

    fn ty(c: &Connection, code: &str) -> i64 {
        i(&db::must(c, "SELECT id FROM recording_types WHERE code=?", &[json!(code)], "type").unwrap(), "id").unwrap()
    }

    fn bed() -> Bed {
        let c = db::open_memory().unwrap();
        let show = db::insert(&c, "INSERT INTO shows (name, folder_name, start_date, end_date) VALUES ('Show','Show','2026-12-30','2026-12-31')", &[]).unwrap();
        db::seed_show(&c, show).unwrap();
        let space = |name: &str| db::insert(&c, "INSERT INTO spaces (show_id, name) VALUES (?,?)", &[json!(show), json!(name)]).unwrap();
        let (a, b) = (space("Theatre One"), space("Theatre Two"));
        let t = db::table("inputs").unwrap();
        // the fourth input is the slides in one theatre and a camera in the other
        for (n, (space, name, code, label)) in [(a, "Cam 1", "CAM-ISO", "Wide"), (a, "Cam 2", "CAM-ISO", "Lectern"), (a, "Cam 4", "SLIDES-ISO", "Slides"), (b, "Cam 4", "CAM-ISO", "Audience")].iter().enumerate() {
            let row = json!({"show_id": show, "space_id": space, "name": name, "type_id": ty(&c, code), "label": label, "sort_order": n});
            valid(&c, &row).unwrap();
            db::insert_row(&c, t, &row).unwrap();
        }
        Bed { c, show, a, b }
    }

    fn tried(b: &Bed, space: Option<i64>, names: &[&str]) -> Vec<Value> {
        let files: Vec<_> = names.iter().map(|n| (n.to_string(), None, 0)).collect();
        try_names(&b.c, b.show, space, "", "", &files).unwrap().as_array().unwrap().clone()
    }

    #[test]
    fn each_theatres_map_says_what_its_inputs_are() {
        let b = bed();
        let got = tried(&b, None, &["Theatre One/Cam 4_0003.mov", "Theatre Two/Cam 4_0003.mov", "Theatre One/Cam 9_0001.mov"]);
        let dest: Vec<String> = got.iter().map(|x| s(x, "dest")).collect();
        assert_eq!(dest, ["01_INGEST/Day1_2026-12-30/Theatre-One/SLIDES-ISO/Cam 4_0003.mov", "01_INGEST/Day1_2026-12-30/Theatre-Two/CAM-ISO/Cam 4_0003.mov", "01_INGEST/Day1_2026-12-30/Theatre-One/CAM-ISO/Cam 9_0001.mov"]);
        assert_eq!((s(&got[0], "number"), got[2]["input_id"].clone()), ("0003".into(), Value::Null));
        assert!(s(&got[2], "note").contains("in none of the inputs"), "{}", got[2]);
        // an input's sound on its own is sound, and a sidecar goes with its recording
        let got = tried(&b, Some(b.a), &["Show CAM 4 01.wav", "Cam 1_0002.mxf", "Cam 1_0002M01.XML"]);
        assert_eq!((got[0]["type_id"].as_i64(), s(&got[2], "number"), got[2]["input_id"].clone()), (Some(ty(&b.c, "AUDIO")), "0002".into(), got[1]["input_id"].clone()));
        assert!(got[1]["input_id"].is_i64());
        // a look leaves nothing behind
        for t in ["assets", "offloads"] {
            assert!(db::q(&b.c, &format!("SELECT id FROM {t}"), &[]).unwrap().is_empty());
        }
    }

    #[test]
    fn the_number_goes_into_the_name_and_a_clash_is_told() {
        let b = bed();
        db::exec(&b.c, "UPDATE recording_types SET name_template='{space_code}_{input}_{seq}'", &[]).unwrap();
        db::exec(&b.c, "UPDATE spaces SET code='T1' WHERE id=?", &[json!(b.a)]).unwrap();
        // gaps stay gaps; a recorder that began again at 1 is told of; a name with only its date gives its start
        let got = tried(&b, Some(b.a), &["Cam 1_0007.mov", "Cam 1_0009.mov", "card2/Cam 1_0007.mov", "Cam 2 - 30 December 2026 - 10-15-00.mp4"]);
        let file = |k: usize| s(&got[k], "dest").rsplit('/').next().unwrap().to_string();
        assert_eq!([file(0), file(1), file(2), file(3)], ["T1_Wide_0007.mov", "T1_Wide_0009.mov", "T1_Wide_0007_2.mov", "T1_Lectern_100000.mp4"]);
        assert_eq!((got[0]["clash"].clone(), s(&got[2], "clash"), s(&got[3], "number")), (Value::Null, "Cam 1_0007.mov".into(), String::new()));
    }

    #[test]
    fn a_filter_and_a_hand_come_before_the_map() {
        let b = bed();
        let c = &b.c;
        let off = db::insert(c, "INSERT INTO offloads (show_id, source_path, label, space_id, created_at) VALUES (?,'/x','x',?,'')", &[json!(b.show), json!(b.a)]).unwrap();
        let id = db::insert(c, "INSERT INTO assets (show_id, offload_id, source_path, rel_path, file_name, size, mtime, kind, created_at) VALUES (?,?,'/x/Cam 1_0001.mov','Cam 1_0001.mov','Cam 1_0001.mov',1,1,'video','')", &[json!(b.show), json!(off)]).unwrap();
        let now = || { sort::derive(c, id).unwrap(); let a = db::must(c, "SELECT * FROM assets WHERE id=?", &[json!(id)], "a").unwrap(); (i(&a, "type_id"), i(&a, "input_id"), s(&a, "sort_status")) };
        let map = map_of(c, b.a).unwrap();
        let (wide, slides) = (i(&map[0], "id"), i(&map[2], "id"));
        assert_eq!(now(), (Some(ty(c, "CAM-ISO")), wide, "auto".into()));
        let rule = db::insert(c, "INSERT INTO ingest_rules (show_id, name, conditions, actions) VALUES (?,'r',?,?)", &[json!(b.show), json!([{"field": "name", "op": "like", "value": "Cam 1*"}]), json!({"type_id": ty(c, "PGM")})]).unwrap();
        assert_eq!(now(), (Some(ty(c, "PGM")), wide, "auto".into()));
        db::exec(c, "DELETE FROM ingest_rules WHERE id=?", &[json!(rule)]).unwrap();
        // the leads were swapped: said by hand, the input brings its type with it, and is handed back
        sort::fix(c, id, &[("input_id".to_string(), json!(slides))].into_iter().collect(), &[]).unwrap();
        assert_eq!(now(), (Some(ty(c, "SLIDES-ISO")), slides, "manual".into()));
        sort::fix(c, id, &Default::default(), &["input_id".to_string()]).unwrap();
        assert_eq!(now(), (Some(ty(c, "CAM-ISO")), wide, "auto".into()));
        // an input taken off the map: the recording stays, sorted by its path again
        db::exec(c, "DELETE FROM inputs WHERE id=?", &[json!(wide)]).unwrap();
        assert_eq!(now(), (Some(ty(c, "CAM-ISO")), None, "auto".into()));
    }

    #[test]
    fn a_map_is_checked_and_copied() {
        let b = bed();
        let row = |name: &str, label: &str| json!({"show_id": b.show, "space_id": b.a, "name": name, "label": label});
        assert!(valid(&b.c, &row(" - ", "")).is_err() && valid(&b.c, &row("cam-01", "x")).is_err() && valid(&b.c, &row("Cam 3", "wide")).is_err());
        assert!(valid(&b.c, &row("Cam 3", "Roving")).is_ok());
        assert!(valid(&b.c, &json!({"show_id": b.show + 1, "space_id": b.a, "name": "Cam 3"})).is_err());
        // what is there stays: Theatre Two's Cam 4 is still its audience
        assert_eq!(copy_map(&b.c, b.show, b.a, b.b).unwrap(), (2, vec!["Slides".to_string()]));
        assert_eq!(map_of(&b.c, b.b).unwrap().iter().map(label).collect::<Vec<_>>(), ["Wide", "Lectern", "Audience"]);
    }

    /// Three cameras and the slides, all running through one talk: a track each, in the
    /// map's order, and none laid over another.
    #[test]
    fn inputs_that_ran_together_have_a_track_each() {
        let b = bed();
        let c = &b.c;
        let dir = std::env::temp_dir().join(format!("wyvern-inputs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let session = db::insert(c, "INSERT INTO sessions (show_id, space_id, title, date, start_time, end_time) VALUES (?,?,'Talk','2026-12-30','10:00','10:30')", &[json!(b.show), json!(b.a)]).unwrap();
        let off = db::insert(c, "INSERT INTO offloads (show_id, source_path, label, space_id, created_at) VALUES (?,?,'x',?,'')", &[json!(b.show), json!(dir.to_string_lossy()), json!(b.a)]).unwrap();
        let add = |rel: &str, from: &str, to: &str, secs: f64| {
            let at = dir.join(rel);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(&at, rel).unwrap();
            let id = db::insert(c, "INSERT INTO assets (show_id, offload_id, source_path, rel_path, file_name, size, mtime, kind, duration, fps, rec_start, rec_end, status, created_at) VALUES (?,?,?,?,?,1,1,'video',?,25,?,?,'scanned','')",
                                &[json!(b.show), json!(off), json!(at.to_string_lossy()), json!(rel), json!(rel.rsplit('/').next()), json!(secs), json!(format!("2026-12-30T{from}")), json!(format!("2026-12-30T{to}"))]).unwrap();
            sort::autosort(c, id).unwrap();
        };
        let tracks = || {
            let show = db::must(c, "SELECT * FROM shows", &[], "show").unwrap();
            let se = db::must(c, "SELECT * FROM sessions WHERE id=?", &[json!(session)], "session").unwrap();
            let tl = crate::timeline::for_session(c, &show, &se).unwrap();
            let t: Vec<(String, Vec<String>)> = tl.tracks.iter().filter(|t| !t.clips.is_empty()).map(|t| (t.name.clone(), t.clips.iter().map(|k| format!("{} {:.0}+{:.0}", tl.media[k.media].name, k.at, k.len)).collect())).collect();
            (t, crate::timeline::run_together(c, b.show, &se).unwrap().len())
        };
        // started seconds apart, as they are; the lectern camera in two files, one after the other
        add("Cam 2/C0001.MP4", "09:50:02", "10:10:02", 1200.0);
        add("Cam 2/C0002.MP4", "10:10:02", "10:40:02", 1800.0);
        add("Cam 1/C0001.MP4", "09:50:00", "10:40:00", 3000.0);
        add("Cam 4/C0001.MP4", "09:50:04", "10:40:04", 3000.0);
        let (t, unsaid) = tracks();
        assert_eq!(t, [
            ("Camera - Wide".to_string(), vec!["C0001.MP4 0+1810".to_string()]),
            // the same name from another camera says whose it is, as both go in one folder
            ("Camera - Lectern".to_string(), vec!["Lectern - C0001.MP4 0+607".to_string(), "C0002.MP4 607+1203".to_string()]),
            ("Slides".to_string(), vec!["C0001.MP4 0+1810".to_string()]),
        ]);
        assert_eq!(unsaid, 0);
        // one camera that stopped is told of, though the other ran on
        db::exec(c, "UPDATE assets SET status='excluded' WHERE file_name='C0002.MP4'", &[]).unwrap();
        let board = crate::board::build(c, b.show).unwrap().to_string();
        assert!(board.contains("Lectern 33%: missing"), "{board}");
        // with no map there is nothing to tell them apart: one track as ever, and it is said
        db::exec(c, "DELETE FROM inputs", &[]).unwrap();
        let (t, unsaid) = tracks();
        assert_eq!((t[0].0.as_str(), t.iter().filter(|t| t.0.starts_with("Camera")).count(), unsaid), ("Camera", 1, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

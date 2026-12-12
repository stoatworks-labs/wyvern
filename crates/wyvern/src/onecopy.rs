//! One copy of every recording, filed by day, space and session: the folder that goes
//! on the client's drives.
//!
//! It is built from clones, proved, and then handed over a day at a time. What was
//! learnt doing that for real is built in:
//!
//! - **Proved, not assumed.** "Everything matches" means: every recording Wyvern has
//!   for the day is in the folder once, under its own name and at its own size;
//!   nothing else is in there; and each is the same byte for byte as the recording. A
//!   clone that still shares its disk blocks with the recording is the same by
//!   construction, and that is checked directly; anything else is read in full.
//! - **A final day is never rebuilt or rearranged.** Once a day is final, somebody may
//!   be copying it, or have copied it. Footage that turns up later waits: Wyvern says
//!   how many files would be added and where, and adds them only when told to. An add
//!   only adds. It is proved again afterwards, and the folders that are new are
//!   listed, because those are what still has to go to the drives.
//! - **Nothing is changed in a folder that is being copied from.** A day's folder is
//!   marked while it is worked on (a copy out passes it over), and the work waits for
//!   a copy that is inside it, Wyvern's or another program's.
//! - A recording's sidecar files travel with it. Two recordings of one name in one
//!   folder both keep a place. A file that could not be read is still filed, in
//!   "could not be read", and listed.

use crate::db::{self, f, i, s};
use crate::handoff::{place, safe};
use crate::jobs::{self, Job};
use crate::{board, finish, names, push, scheme, storage, Ctx};
use anyhow::{anyhow, bail, Result};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// A file that belongs in the layout.
#[derive(Debug, Clone)]
pub struct Want {
    /// what the book knows it by (the id of its asset)
    pub key: String,
    pub src: PathBuf,
    pub day: String,
    /// day/space/session/kind/name
    pub path: String,
    pub size: u64,
    /// what changed about its session on the day, in words
    pub said: Option<String>,
}

/// What is to be done about one file.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// it is where it belongs
    Keep,
    /// it is in the layout under another session: it moves, and is not copied twice
    Move(String),
    Add,
    /// its day is final: it waits to be asked for
    Waits,
    /// it is in a final day, elsewhere than it would be put now: it stays
    Stays,
}

const UNREADABLE: &str = "could not be read";

fn numbered(path: &str, n: usize) -> String {
    let (dir, name) = path.rsplit_once('/').map(|(d, n)| (format!("{d}/"), n)).unwrap_or((String::new(), path));
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{dir}{stem} ({n}).{ext}"),
        _ => format!("{dir}{name} ({n})"),
    }
}

/// Two files wanted at one place both get a place: the one the book already has there
/// keeps it, the other is numbered.
pub fn settle(wants: &mut [Want], held: &Map<String, Value>) {
    let mut taken: HashMap<String, String> = HashMap::new();
    for w in wants.iter() {
        if held.get(&w.key).and_then(|v| v.as_str()) == Some(w.path.as_str()) {
            taken.entry(names::key(&w.path)).or_insert_with(|| w.key.clone());
        }
    }
    for w in wants.iter_mut() {
        let base = w.path.clone();
        let mut n = 1;
        while taken.get(&names::key(&w.path)).map(|k| *k != w.key).unwrap_or(false) {
            n += 1;
            w.path = numbered(&base, n);
        }
        taken.insert(names::key(&w.path), w.key.clone());
    }
}

/// Everything that belongs in the layout and can be read on this computer.
pub fn wanted(c: &Connection, show: &Value) -> Result<Vec<Want>> {
    let show_id = i(show, "id").unwrap_or(0);
    let dates = db::show_dates(show);
    let day_of = |date: &str| dates.iter().position(|d| d == date).map(|k| format!("Day {}", k + 1)).unwrap_or_else(|| if date.is_empty() { "No day".to_string() } else { date.to_string() });
    let recs = board::recordings(c, show_id)?;
    let sessions = db::q(c, "SELECT * FROM sessions WHERE show_id=? AND space_id IS NOT NULL AND cancelled=0 ORDER BY date, start_time, id", &[json!(show_id)])?;
    let spaces = db::q(c, "SELECT id, name FROM spaces WHERE show_id=?", &[json!(show_id)])?;
    let space_of = |a: &Value| spaces.iter().find(|sp| sp["id"] == a["space_id"]).map(|sp| safe(&s(sp, "name"))).unwrap_or_default();
    let size_of = |a: &Value, src: &Path| i(a, "size").filter(|n| *n > 0).map(|n| n as u64).unwrap_or_else(|| std::fs::metadata(src).map(|m| m.len()).unwrap_or(0));
    let mut out = Vec::new();
    // what travels with a recording: the files its camera wrote beside it
    let with = |a: &Value, day: &str, folder: &str, said: &Option<String>, out: &mut Vec<Want>| -> Result<()> {
        for comp in db::q(c, "SELECT * FROM assets WHERE companion_of=? AND status NOT IN ('duplicate','excluded','replaced') ORDER BY id", &[a["id"].clone()])? {
            if let Some(src) = storage::readable(c, &comp)? {
                out.push(Want { key: i(&comp, "id").unwrap_or(0).to_string(), size: size_of(&comp, &src), src, day: day.to_string(), path: format!("{day}/{folder}/{}", s(&comp, "file_name")), said: said.clone() });
            }
        }
        Ok(())
    };
    let mut seen: BTreeSet<i64> = BTreeSet::new();
    for r in &recs {
        seen.insert(i(&r.asset, "id").unwrap_or(0));
        let Some(src) = storage::readable(c, &r.asset)? else { continue };
        let day = day_of(&r.date);
        // the session it shares most time with
        let mut best: Option<(f64, &Value)> = None;
        for se in sessions.iter().filter(|se| se["space_id"] == r.asset["space_id"] && s(se, "date") == r.date) {
            if let Some((a, b, _)) = board::window(se) {
                let shared = (r.start + r.dur).min(b) - r.start.max(a);
                if shared > 0.0 && best.map(|x| shared > x.0).unwrap_or(true) {
                    best = Some((shared, se));
                }
            }
        }
        let folder = match best {
            Some((_, se)) => safe(&format!("{} {} - {}", s(se, "start_time").chars().take(5).collect::<String>().replace(':', "."), s(se, "title"), s(se, "speakers"))),
            None => "not in a session".to_string(),
        };
        let said = best.and_then(|(_, se)| crate::changes::words(c, se));
        let folder = format!("{}/{}/{}", space_of(&r.asset), scheme::segment(folder.trim_end_matches(" -")), r.content);
        out.push(Want { key: i(&r.asset, "id").unwrap_or(0).to_string(), size: size_of(&r.asset, &src), src, day: day.clone(), path: format!("{day}/{folder}/{}", s(&r.asset, "file_name")), said: said.clone() });
        with(&r.asset, &day, &folder, &said, &mut out)?;
    }
    // a recording nothing could be read from is still somebody's recording: it is filed, apart, and listed
    for a in db::q(c, "SELECT * FROM assets WHERE show_id=? AND space_id IS NOT NULL AND kind IN ('video','audio') AND companion_of IS NULL AND status NOT IN ('duplicate','excluded','replaced') ORDER BY id", &[json!(show_id)])? {
        if seen.contains(&i(&a, "id").unwrap_or(0)) || f(&a, "duration").map(|d| d > 0.0).unwrap_or(false) {
            continue;
        }
        let Some(src) = storage::readable(c, &a)? else { continue };
        let day = day_of(&finish::start_of(&a).map(|t| t.date().format("%Y-%m-%d").to_string()).unwrap_or_default());
        let folder = format!("{}/{UNREADABLE}", space_of(&a));
        out.push(Want { key: i(&a, "id").unwrap_or(0).to_string(), size: size_of(&a, &src), src, day: day.clone(), path: format!("{day}/{folder}/{}", s(&a, "file_name")), said: None });
        with(&a, &day, &folder, &None, &mut out)?;
    }
    Ok(out)
}

fn in_day(path: &str, day: &str) -> bool {
    path.strip_prefix(day).map(|r| r.starts_with('/')).unwrap_or(false)
}

/// The folder of a session a path is in: day/space/session.
fn folder_of(path: &str) -> String {
    path.split('/').take(3).collect::<Vec<_>>().join("/")
}

/// What is to be done about each file. `add_to`: a final day the person has asked to
/// have its late footage added to.
pub fn plan(root: &Path, wants: &[Want], held: &Map<String, Value>, finals: &[String], add_to: Option<&str>) -> Vec<Act> {
    wants
        .iter()
        .map(|w| {
            let was = held.get(&w.key).and_then(|v| v.as_str()).filter(|p| root.join(p).is_file());
            let fin = finals.contains(&w.day);
            match was {
                Some(p) if p == w.path => Act::Keep,
                // a final day is not rearranged, and nothing is taken out of one
                Some(p) if fin || finals.iter().any(|d| in_day(p, d)) => Act::Stays,
                Some(p) => Act::Move(p.to_string()),
                None if fin && add_to != Some(w.day.as_str()) => Act::Waits,
                None => Act::Add,
            }
        })
        .collect()
}

/// What a run did.
#[derive(Default, Debug)]
pub struct Laid {
    pub added: Vec<String>,
    pub moved: usize,
    pub kept: usize,
    pub stays: usize,
    /// by final day: the files that wait to be asked for
    pub waits: BTreeMap<String, Vec<String>>,
    /// session folders that were not there before
    pub new_folders: Vec<String>,
    /// files that could not be put where they belong, and why
    pub refused: Vec<String>,
    /// the days something was added to or moved in
    pub changed: BTreeSet<String>,
}

/// The dry run: what `plan` comes to, with nothing done.
pub fn tally(wants: &[Want], acts: &[Act], root: &Path) -> Laid {
    let mut l = Laid::default();
    for (w, act) in wants.iter().zip(acts) {
        match act {
            Act::Keep => l.kept += 1,
            Act::Stays => l.stays += 1,
            Act::Move(_) => l.moved += 1,
            Act::Waits => l.waits.entry(w.day.clone()).or_default().push(w.path.clone()),
            Act::Add => l.added.push(w.path.clone()),
        }
        if matches!(act, Act::Add | Act::Waits | Act::Move(_)) {
            let folder = folder_of(&w.path);
            if !root.join(&folder).is_dir() && !l.new_folders.contains(&folder) {
                l.new_folders.push(folder);
            }
        }
    }
    l
}

/// Do what was planned. With `only`, nothing outside that day is touched. `say` is told
/// how far along and what is in hand, and stops the work by answering false.
pub fn lay(root: &Path, wants: &[Want], acts: &[Act], held: &mut Map<String, Value>, only: Option<&str>, say: &mut dyn FnMut(f64, &str) -> bool) -> Result<Laid> {
    std::fs::create_dir_all(root)?;
    let mut l = Laid::default();
    let mut guards: BTreeMap<String, push::Making> = BTreeMap::new();
    let total = wants.len().max(1);
    // the session folders recordings were moved out of: what went, where to, and why
    let mut went: BTreeMap<String, (Vec<String>, Option<String>)> = BTreeMap::new();
    for (n, (w, act)) in wants.iter().zip(acts).enumerate() {
        let frac = n as f64 / total as f64;
        if !say(frac, &format!("{}: {}", w.day, w.path.rsplit('/').next().unwrap_or(""))) {
            bail!("cancelled");
        }
        let outside = only.map(|d| d != w.day).unwrap_or(false);
        match act {
            Act::Keep => l.kept += 1,
            Act::Stays => l.stays += 1,
            Act::Waits => l.waits.entry(w.day.clone()).or_default().push(w.path.clone()),
            Act::Move(_) | Act::Add if outside => {}
            Act::Move(from) => {
                for day in [w.day.as_str(), from.split('/').next().unwrap_or("")] {
                    if !guards.contains_key(day) {
                        guards.insert(day.to_string(), push::making(&root.join(day), &mut |m| say(frac, m))?);
                    }
                }
                let dst = root.join(&w.path);
                let folder = folder_of(&w.path);
                if !root.join(&folder).is_dir() && !l.new_folders.contains(&folder) {
                    l.new_folders.push(folder.clone());
                }
                if let Some(d) = dst.parent() {
                    std::fs::create_dir_all(d)?;
                }
                if dst.exists() {
                    l.refused.push(format!("{}: another file is already at the place it would move to", w.path));
                    continue;
                }
                std::fs::rename(root.join(from), &dst)?;
                l.moved += 1;
                l.changed.insert(w.day.clone());
                l.changed.insert(from.split('/').next().unwrap_or("").to_string());
                if folder_of(from) != folder {
                    let e = went.entry(folder_of(from)).or_insert_with(|| (Vec::new(), w.said.clone()));
                    e.0.push(format!("{}  ->  {}", from.split('/').skip(3).collect::<Vec<_>>().join("/"), w.path));
                }
                held.insert(w.key.clone(), json!(w.path));
            }
            Act::Add => {
                if !guards.contains_key(&w.day) {
                    guards.insert(w.day.clone(), push::making(&root.join(&w.day), &mut |m| say(frac, m))?);
                }
                let dst = root.join(&w.path);
                let folder = folder_of(&w.path);
                let new = !root.join(&folder).is_dir();
                // what is there under this name and is not this file is not written over
                if std::fs::metadata(&dst).map(|m| m.len() != w.size).unwrap_or(false) {
                    l.refused.push(format!("{}: a file of another size is already there, and was left", w.path));
                    continue;
                }
                place(&w.src, &dst)?;
                if new && !l.new_folders.contains(&folder) {
                    l.new_folders.push(folder);
                }
                l.added.push(w.path.clone());
                l.changed.insert(w.day.clone());
                held.insert(w.key.clone(), json!(w.path));
            }
        }
    }
    crate::keep::whole(&root.join("backup.json"), &serde_json::to_vec_pretty(&Value::Object(held.clone()))?)?;
    // a folder made under a session's old name is left where it is, with word of where its recordings went
    for (folder, (lines, said)) in &went {
        if root.join(folder).is_dir() {
            let _ = crate::changes::moved_out(&root.join(folder), lines, said.as_deref());
        }
    }
    Ok(l)
}

/// What a day holds, written beside it.
pub fn contents(root: &Path, day: &str, held: &Map<String, Value>, show: &str) -> Result<()> {
    if !root.join(day).is_dir() {
        return Ok(());
    }
    let mut lines: Vec<(String, String)> = held
        .values()
        .filter_map(|v| v.as_str())
        .filter(|v| in_day(v, day))
        .map(|v| {
            let size = std::fs::metadata(root.join(v)).map(|m| m.len()).unwrap_or(0);
            (v[day.len() + 1..].to_string(), format!("{:>10.1} MB  {}", size as f64 / 1e6, &v[day.len() + 1..]))
        })
        .collect();
    lines.sort();
    // the list before this one is kept beside it (CONTENTS OLD.txt), not written over
    let text = format!("{show} - {day}\r\nOne copy of every recording, under the session it mostly covers.\r\n{} files, written {}\r\n\r\n{}\r\n", lines.len(), db::now(), lines.iter().map(|l| l.1.as_str()).collect::<Vec<_>>().join("\r\n"));
    crate::keep::write(&root.join(day).join("CONTENTS.txt"), text.as_bytes())?;
    Ok(())
}

fn not_a_recording(name: &str) -> bool {
    name.starts_with('.') || ((name.starts_with("CONTENTS") || name.starts_with("READ ME")) && name.ends_with(".txt"))
}

/// Prove a day: every file the book has for it is there once at its own size, nothing
/// else is, and each is the same as its recording byte for byte.
pub fn verify(root: &Path, day: &str, wants: &[Want], held: &Map<String, Value>, say: &mut dyn FnMut(f64, &str) -> bool) -> Result<Value> {
    let by_key: HashMap<&str, &Want> = wants.iter().map(|w| (w.key.as_str(), w)).collect();
    // where the book says each file of this day is
    let mut book: HashMap<String, (&str, &str)> = HashMap::new();
    let mut twice: Vec<String> = Vec::new();
    for (key, v) in held {
        if let Some(p) = v.as_str().filter(|p| in_day(p, day)) {
            if book.insert(names::key(p), (key.as_str(), p)).is_some() {
                twice.push(p.to_string());
            }
        }
    }
    let (mut extra, mut differ, mut unchecked) = (Vec::new(), Vec::new(), Vec::new());
    let (mut files, mut bytes, mut clones, mut compared) = (0usize, 0u64, 0usize, 0usize);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let found: Vec<_> = walkdir::WalkDir::new(root.join(day)).sort_by_file_name().into_iter().flatten().filter(|e| e.file_type().is_file()).collect();
    let total = found.len().max(1);
    for (n, e) in found.iter().enumerate() {
        let name = e.file_name().to_string_lossy().to_string();
        if not_a_recording(&name) || e.path().components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
            continue;
        }
        let rel = format!("{day}/{}", e.path().strip_prefix(root.join(day)).unwrap_or(e.path()).to_string_lossy());
        if !say(n as f64 / total as f64, &format!("checking {rel}")) {
            bail!("cancelled");
        }
        let Some((key, _)) = book.get(&names::key(&rel)) else {
            extra.push(if crate::keep::is_old(&name) { format!("{rel} (a file that was set aside when another took its name)") } else { rel });
            continue;
        };
        seen.insert(names::key(&rel));
        files += 1;
        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
        bytes += size;
        let Some(w) = by_key.get(key) else {
            // its recording is not on this computer now: it cannot be compared
            unchecked.push(rel);
            continue;
        };
        let src_size = std::fs::metadata(&w.src).map(|m| m.len()).unwrap_or(0);
        if size != src_size {
            differ.push(format!("{rel}: {size} bytes here, {src_size} bytes the recording"));
            continue;
        }
        match storage::same_blocks(&w.src, e.path()) {
            Some(true) => clones += 1,
            _ => {
                compared += 1;
                if storage::hash_file(&w.src, "xxh64")? != storage::hash_file(e.path(), "xxh64")? {
                    differ.push(format!("{rel}: the same size as the recording, and not the same inside"));
                }
            }
        }
    }
    let mut missing: Vec<String> = book.iter().filter(|(k, _)| !seen.contains(*k)).map(|(_, (_, p))| p.to_string()).collect();
    missing.sort();
    let waiting = wants.iter().filter(|w| w.day == day && !held.contains_key(&w.key)).count();
    let ok = missing.is_empty() && extra.is_empty() && differ.is_empty() && twice.is_empty();
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let words = if ok {
        format!(
            "everything matches: {}, each there once under its own name and at its own size, nothing else there, and each the same as its recording byte for byte ({}{}{})",
            plural(files, "file", "files"),
            if clones > 0 { format!("{} sharing {} disk blocks with the recording", plural(clones, "clone", "clones"), if clones == 1 { "its" } else { "their" }) } else { String::new() },
            if clones > 0 && compared > 0 { ", " } else { "" },
            if compared > 0 { format!("{compared} read and compared in full") } else { String::new() },
        ) + &if unchecked.is_empty() {
            String::new()
        } else {
            format!(". {} in the folder from an earlier run and could not be compared: {} since been set aside from the show, or {} not on this computer. Left where {}", plural(unchecked.len(), "more file is", "more files are"),
                    if unchecked.len() == 1 { "its recording has" } else { "their recordings have" }, if unchecked.len() == 1 { "is" } else { "are" }, if unchecked.len() == 1 { "it is" } else { "they are" })
        }
    } else {
        let mut parts = Vec::new();
        for (list, what) in [(&missing, "missing"), (&extra, "there and not known"), (&differ, "not the same as the recording"), (&twice, "in the book twice")] {
            if !list.is_empty() {
                parts.push(format!("{} {what} ({}{})", list.len(), list.iter().take(3).cloned().collect::<Vec<_>>().join("; "), if list.len() > 3 { "; …" } else { "" }));
            }
        }
        format!("does not match: {}", parts.join(", "))
    };
    Ok(json!({"day": day, "ok": ok, "files": files, "bytes": bytes, "clones": clones, "compared": compared, "missing": missing, "extra": extra, "differ": differ, "twice": twice,
              "unchecked": unchecked, "waiting": waiting, "at": db::now(), "words": words}))
}

fn book_of(root: &Path) -> Map<String, Value> {
    std::fs::read(root.join("backup.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn finals_of(show: &Value) -> Vec<String> {
    finish::section(show, "backup")["final_days"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(String::from)).collect()
}

fn root_of(c: &Connection, show: &Value) -> Result<PathBuf> {
    Ok(storage::work_root(c, show)?.ok_or_else(|| anyhow!("no storage location of this show is mounted on this machine to write to"))?.join(s(&finish::section(show, "backup"), "folder")))
}

/// What waits for each final day, with nothing done: the dry run a person is shown
/// before they say "add".
pub fn waiting(c: &Connection, show: &Value) -> Result<Value> {
    let root = root_of(c, show)?;
    let held = book_of(&root);
    let mut wants = wanted(c, show)?;
    settle(&mut wants, &held);
    let finals = finals_of(show);
    let acts = plan(&root, &wants, &held, &finals, None);
    let mut days = Vec::new();
    for day in &finals {
        let of: Vec<&Want> = wants.iter().zip(&acts).filter(|(w, a)| w.day == *day && **a == Act::Waits).map(|(w, _)| w).collect();
        let mut folders: Vec<String> = of.iter().map(|w| folder_of(&w.path)).filter(|f| !root.join(f).is_dir()).collect();
        folders.sort();
        folders.dedup();
        days.push(json!({"day": day, "files": of.len(), "bytes": of.iter().map(|w| w.size).sum::<u64>(), "paths": of.iter().map(|w| w.path.clone()).collect::<Vec<_>>(), "new_folders": folders}));
    }
    Ok(json!({"root": root.to_string_lossy(), "days": days}))
}

enum Mode {
    /// bring the days that are not final up to date
    Build,
    /// add to a final day what has come in since: asked for by a person, each time
    Add(String),
    /// prove one day, or every day
    Verify(Option<String>),
}

fn go(ctx: &Ctx, job: &Job, mode: Mode) -> Result<()> {
    let (show, root, mut wants, before) = {
        let c = ctx.db();
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
        let root = root_of(&c, &show)?;
        let before = db::one(&c, "SELECT detail FROM outputs WHERE show_id=? AND kind='backup' AND label=''", &[json!(job.show_id)])?.map(|o| o["detail"].clone()).unwrap_or(Value::Null);
        (show.clone(), root, wanted(&c, &show)?, before)
    };
    let finals = finals_of(&show);
    let mut held = book_of(&root);
    settle(&mut wants, &held);
    let say = |frac: f64, m: &str| {
        jobs::progress(ctx, job.id, frac, m);
        !ctx.cancelled(job.id)
    };
    let (add_to, only_verify) = match &mode {
        Mode::Add(day) => {
            if !finals.contains(day) {
                bail!("{day} is not final: bring the folder up to date instead");
            }
            (Some(day.as_str()), false)
        }
        Mode::Build => (None, false),
        Mode::Verify(_) => (None, true),
    };
    let acts = plan(&root, &wants, &held, &finals, add_to);
    let laid = if only_verify { tally(&wants, &acts, &root) } else { lay(&root, &wants, &acts, &mut held, add_to, &mut |frac, m| say(frac * 0.6, m))? };
    // what each day holds, written beside it; then each day that changed is proved
    let mut all_days: Vec<String> = held.values().filter_map(|v| v.as_str()).filter_map(|v| v.split('/').next().map(String::from)).collect();
    all_days.sort();
    all_days.dedup();
    if !only_verify {
        for day in &all_days {
            if laid.changed.contains(day) || !root.join(day).join("CONTENTS.txt").is_file() {
                contents(&root, day, &held, &s(&show, "name"))?;
            }
        }
    }
    let mut days: Map<String, Value> = before["days"].as_object().cloned().unwrap_or_default();
    days.retain(|d, _| all_days.contains(d));
    let to_prove: Vec<&String> = all_days
        .iter()
        .filter(|d| match &mode {
            Mode::Verify(Some(one)) => *d == one,
            Mode::Verify(None) => true,
            _ => laid.changed.contains(*d) || !days.contains_key(*d),
        })
        .collect();
    for (n, day) in to_prove.iter().enumerate() {
        let (a, b) = (0.6 + 0.4 * n as f64 / to_prove.len() as f64, 0.4 / to_prove.len() as f64);
        days.insert((*day).clone(), verify(&root, day, &wants, &held, &mut |frac, m| say(a + b * frac, m))?);
    }
    for (day, v) in days.iter_mut() {
        v["final"] = json!(finals.contains(day));
        v["waiting"] = json!(laid.waits.get(day).map(|w| w.len()).unwrap_or(0));
    }
    let unreadable: Vec<&str> = held.values().filter_map(|v| v.as_str()).filter(|p| p.split('/').nth(2) == Some(UNREADABLE)).collect();
    let bad: Vec<String> = to_prove.iter().filter(|d| days[d.as_str()]["ok"] != json!(true)).map(|d| format!("{d} {}", s(&days[d.as_str()], "words"))).collect();
    let last = json!({"what": match &mode { Mode::Build => "build", Mode::Add(_) => "add", Mode::Verify(_) => "verify" }, "day": match &mode { Mode::Add(d) | Mode::Verify(Some(d)) => json!(d), _ => Value::Null },
                      "added": laid.added, "new_folders": laid.new_folders, "refused": laid.refused, "proved": to_prove, "at": db::now()});
    let detail = json!({"files": held.len(), "added": if only_verify { 0 } else { laid.added.len() }, "moved": if only_verify { 0 } else { laid.moved }, "unchanged": laid.kept + laid.stays,
                        "left_in_final_days": laid.waits.values().map(|w| w.len()).sum::<usize>(), "waiting": laid.waits.iter().map(|(d, w)| (d.clone(), json!(w.len()))).collect::<Map<String, Value>>(),
                        "new_folders": if only_verify { before["new_folders"].clone() } else { json!(laid.new_folders) }, "refused": laid.refused, "unreadable": unreadable, "days": days, "last": last});
    let problem = if !laid.refused.is_empty() { Some(laid.refused.join("; ")) } else if !bad.is_empty() { Some(bad.join("; ")) } else { None };
    let ready = !only_verify && problem.is_none() && !laid.changed.is_empty();
    {
        let c = ctx.db();
        finish::put_output(&c, job.show_id, None, None, "backup", "", Some(root.to_string_lossy().to_string()), if problem.is_some() { "failed" } else { "done" }, problem.as_deref(), detail)?;
        // what has just been made and proved goes to the drives at once, if that is asked for
        if ready {
            push::queue_ready(&c, &show, "backup")?;
        }
    }
    jobs::progress(ctx, job.id, 1.0, &match &mode {
        Mode::Verify(_) => format!("{} proved{}", to_prove.len(), if bad.is_empty() { String::new() } else { format!(", {} not matching", bad.len()) }),
        _ => format!("{} added, {} moved, {} as they were", laid.added.len(), laid.moved, laid.kept + laid.stays),
    });
    match problem {
        Some(p) => Err(anyhow!(p)),
        None => Ok(()),
    }
}

/// Bring the days that are not final up to date, and prove them.
pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    go(ctx, job, Mode::Build)
}

/// The day a job is about: its number among the days the layout or the show has.
fn day_of_job(ctx: &Ctx, job: &Job) -> Result<Option<String>> {
    let Some(n) = job.ref_id else { return Ok(None) };
    let c = ctx.db();
    let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
    Ok(day_names(&c, &show)?.get(n as usize).cloned())
}

/// Every day the layout has or would have, in order: a job names a day by its place here.
pub fn day_names(c: &Connection, show: &Value) -> Result<Vec<String>> {
    let mut days: Vec<String> = db::show_dates(show).iter().enumerate().map(|(k, _)| format!("Day {}", k + 1)).collect();
    let mut more: Vec<String> = finals_of(show);
    if let Ok(root) = root_of(c, show) {
        more.extend(book_of(&root).values().filter_map(|v| v.as_str()).filter_map(|v| v.split('/').next().map(String::from)));
    }
    more.sort();
    for d in more {
        if !days.contains(&d) {
            days.push(d);
        }
    }
    Ok(days)
}

/// Add to a final day what has come in since. Asked for by a person, each time.
pub fn add(ctx: &Ctx, job: &Job) -> Result<()> {
    let day = day_of_job(ctx, job)?.ok_or_else(|| anyhow!("no day was named"))?;
    go(ctx, job, Mode::Add(day))
}

/// Prove a day, or every day. Changes nothing.
pub fn check(ctx: &Ctx, job: &Job) -> Result<()> {
    let day = day_of_job(ctx, job)?;
    go(ctx, job, Mode::Verify(day))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wyvern-onecopy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ingest")).unwrap();
        dir
    }

    fn rec(dir: &Path, key: &str, day: &str, session: &str, kind: &str, name: &str, bytes: &[u8]) -> Want {
        let src = dir.join("ingest").join(format!("{key}-{name}"));
        std::fs::write(&src, bytes).unwrap();
        Want { key: key.into(), src, day: day.into(), path: format!("{day}/Room A/{session}/{kind}/{name}"), size: bytes.len() as u64, said: None }
    }

    fn build(root: &Path, wants: &mut Vec<Want>, finals: &[String], add_to: Option<&str>) -> (Laid, Map<String, Value>) {
        let mut held = book_of(root);
        settle(wants, &held);
        let acts = plan(root, wants, &held, finals, add_to);
        let laid = lay(root, wants, &acts, &mut held, add_to, &mut |_, _| true).unwrap();
        for day in &laid.changed {
            contents(root, day, &held, "A show").unwrap();
        }
        (laid, held)
    }

    #[test]
    fn everything_matches_or_it_is_said_what_does_not() {
        let dir = tree("verify");
        let root = dir.join("08_BACKUP");
        let big = vec![3u8; 300_000];
        let mut wants = vec![
            rec(&dir, "1", "Day 1", "10.20 Compose - Ada", "programme", "RoomA_.mp4", &big),
            rec(&dir, "2", "Day 1", "10.20 Compose - Ada", "camera", "C0001.MP4", b"camera one"),
            // the camera's own notes travel with its clip
            rec(&dir, "3", "Day 1", "10.20 Compose - Ada", "camera", "C0001M01.XML", b"<xml/>"),
            // two cards, one name, one folder: both get a place
            rec(&dir, "4", "Day 1", "10.20 Compose - Ada", "camera", "C0001.MP4", b"camera two!"),
            rec(&dir, "5", "Day 2", "09.00 Keynote", "programme", "RoomA_ (5).mp4", b"day two"),
        ];
        let (laid, held) = build(&root, &mut wants, &[], None);
        assert_eq!((laid.added.len(), laid.moved, laid.refused.len()), (5, 0, 0));
        assert_eq!(wants[3].path, "Day 1/Room A/10.20 Compose - Ada/camera/C0001 (2).MP4");
        assert_eq!(laid.new_folders, vec!["Day 1/Room A/10.20 Compose - Ada".to_string(), "Day 2/Room A/09.00 Keynote".to_string()]);
        assert!(std::fs::read_to_string(root.join("Day 1/CONTENTS.txt")).unwrap().contains("4 files"));
        // nothing is left marked as being made
        assert!(!root.join("Day 1").join(push::MAKING).exists());

        let v = verify(&root, "Day 1", &wants, &held, &mut |_, _| true).unwrap();
        assert_eq!((v["ok"].as_bool(), v["files"].as_i64(), v["clones"].as_i64().unwrap() + v["compared"].as_i64().unwrap()), (Some(true), Some(4), 4), "{v}");
        assert!(s(&v, "words").starts_with("everything matches: 4 files, each there once"), "{}", s(&v, "words"));
        // on a disk that clones, the clones are known for clones without being read
        if storage::same_blocks(&wants[0].src, &root.join(&wants[0].path)) == Some(true) {
            assert_eq!(v["clones"].as_i64(), Some(4));
        }
        // again: nothing to do, and the second card's file keeps its number
        let (laid, _) = build(&root, &mut wants, &[], None);
        assert_eq!((laid.added.len(), laid.kept), (0, 5));

        // a file nobody knows, a file gone, and a copy that is the right size and wrong inside
        std::fs::write(root.join("Day 1/Room A/10.20 Compose - Ada/programme/stray.mov"), b"?").unwrap();
        std::fs::remove_file(root.join("Day 1/Room A/10.20 Compose - Ada/camera/C0001M01.XML")).unwrap();
        let mut wrong = big.clone();
        wrong[150_000] = 4;
        std::fs::write(root.join("Day 1/Room A/10.20 Compose - Ada/programme/RoomA_.mp4"), &wrong).unwrap();
        let v = verify(&root, "Day 1", &wants, &held, &mut |_, _| true).unwrap();
        assert_eq!(v["ok"].as_bool(), Some(false));
        assert_eq!(v["extra"], json!(["Day 1/Room A/10.20 Compose - Ada/programme/stray.mov"]));
        assert_eq!(v["missing"], json!(["Day 1/Room A/10.20 Compose - Ada/camera/C0001M01.XML"]));
        assert_eq!(v["differ"], json!(["Day 1/Room A/10.20 Compose - Ada/programme/RoomA_.mp4: the same size as the recording, and not the same inside"]));
        assert!(s(&v, "words").starts_with("does not match: 1 missing"), "{}", s(&v, "words"));
        // the other day is untouched by any of it
        assert_eq!(verify(&root, "Day 2", &wants, &held, &mut |_, _| true).unwrap()["ok"].as_bool(), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_final_day_is_only_added_to_and_only_when_asked() {
        let dir = tree("final");
        let root = dir.join("08_BACKUP");
        let mut wants = vec![
            rec(&dir, "1", "Day 1", "10.20 Compose - Ada", "programme", "RoomA_.mp4", b"programme"),
            rec(&dir, "2", "Day 1", "11.15 Gradle - Arthur", "programme", "RoomA_ (2).mp4", b"second"),
        ];
        build(&root, &mut wants, &[], None);
        let finals = vec!["Day 1".to_string()];

        // the day is final. A camera card turns up late; and the schedule is corrected, so that one recording would now be filed elsewhere
        wants.push(rec(&dir, "3", "Day 1", "10.20 Compose - Ada", "camera", "C0001.MP4", b"late card"));
        wants.push(rec(&dir, "4", "Day 1", "14.00 Workshop - Bo", "camera", "C0002.MP4", b"late card 2"));
        wants[1].path = "Day 1/Room A/11.15 Gradle - Grace/programme/RoomA_ (2).mp4".into();
        let held = book_of(&root);
        let acts = plan(&root, &wants, &held, &finals, None);
        assert_eq!(acts, vec![Act::Keep, Act::Stays, Act::Waits, Act::Waits]);
        // the dry run: two files would be added, one folder would be new, and nothing has been done
        let dry = tally(&wants, &acts, &root);
        assert_eq!((dry.waits["Day 1"].len(), dry.new_folders.clone(), dry.added.len()), (2, vec!["Day 1/Room A/14.00 Workshop - Bo".to_string()], 0));
        // a run that was not asked to add leaves the day as it is
        let (laid, _) = build(&root, &mut wants, &finals, None);
        assert_eq!((laid.added.len(), laid.moved, laid.stays, laid.waits["Day 1"].len(), laid.changed.len()), (0, 0, 1, 2, 0));
        assert!(!root.join("Day 1/Room A/14.00 Workshop - Bo").exists());

        // asked: the two are added, nothing is moved or renamed, and the folder that is new is named
        let (laid, held) = build(&root, &mut wants, &finals, Some("Day 1"));
        assert_eq!((laid.added.len(), laid.moved, laid.stays, laid.waits.len()), (2, 0, 1, 0));
        assert_eq!(laid.new_folders, vec!["Day 1/Room A/14.00 Workshop - Bo".to_string()]);
        assert!(root.join("Day 1/Room A/11.15 Gradle - Arthur/programme/RoomA_ (2).mp4").is_file() && !root.join("Day 1/Room A/11.15 Gradle - Grace").exists());
        // proved again: the recording that stayed under its old session is still one of the day's files
        let v = verify(&root, "Day 1", &wants, &held, &mut |_, _| true).unwrap();
        assert_eq!((v["ok"].as_bool(), v["files"].as_i64(), v["waiting"].as_i64()), (Some(true), Some(4), Some(0)), "{v}");

        // a file already in a final day under the name of one that waits is not written over
        wants.push(rec(&dir, "5", "Day 1", "10.20 Compose - Ada", "camera", "C0009.MP4", b"the real one"));
        std::fs::write(root.join("Day 1/Room A/10.20 Compose - Ada/camera/C0009.MP4"), b"somebody else's").unwrap();
        let (laid, _) = build(&root, &mut wants, &finals, Some("Day 1"));
        assert_eq!((laid.added.len(), laid.refused.len()), (0, 1));
        assert_eq!(std::fs::read(root.join("Day 1/Room A/10.20 Compose - Ada/camera/C0009.MP4")).unwrap(), b"somebody else's");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_day_that_is_not_final_follows_the_schedule() {
        let dir = tree("moves");
        let root = dir.join("08_BACKUP");
        let mut wants = vec![rec(&dir, "1", "Day 1", "11.15 Gradle - Arthur", "programme", "RoomA_ (2).mp4", b"second")];
        build(&root, &mut wants, &[], None);
        wants[0].path = "Day 1/Room A/11.15 Gradle - Grace/programme/RoomA_ (2).mp4".into();
        wants[0].said = Some("the speaker was Arthur".into());
        let (laid, held) = build(&root, &mut wants, &[], None);
        assert_eq!((laid.moved, laid.added.len(), laid.new_folders.clone()), (1, 0, vec!["Day 1/Room A/11.15 Gradle - Grace".to_string()]));
        assert!(root.join("Day 1/Room A/11.15 Gradle - Arthur/READ ME - recordings moved.txt").is_file());
        assert_eq!(verify(&root, "Day 1", &wants, &held, &mut |_, _| true).unwrap()["ok"].as_bool(), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

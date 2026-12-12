//! What a drive holds when it leaves, and an update for it once it has gone.
//!
//! A drive leaves when its owner says so: on the job Wyvern is modelled on the editor's
//! drive was unplugged a minute after a copy ended, with one session's timeline not yet
//! on it, and the list of what it held was taken a quarter of an hour late, after the
//! folder here had changed again. So:
//!
//! - The last act of every copy out is a record of exactly what the drive holds: every
//!   file's place, size and time, and a checksum of the small ones (notes, lists,
//!   timelines). It is kept on this computer, one file a copy, never written over.
//! - Once the drive has gone, an update is everything made or changed here since that
//!   record (and since any update made before): a zip laid out from the top of the
//!   drive, so that it merges into the folders that are there; names put together as
//!   an exFAT or NTFS drive holds them; a READ ME inside and beside it that says how to
//!   put it on the drive and what it changes.
//! - Each update is kept in a list with what it carried, so the next one carries only
//!   what came after, and with where it was sent and by what route once that is known.
//!
//! Nothing here writes to a drive. A drive that is not there is never waited for.

use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::{finish, names, push, scheme, Ctx};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Not part of what a drive holds or of what is sent: Wyvern's own marks and
/// half-written files, and what a Mac leaves on a drive.
fn passed_over(name: &str) -> bool {
    name.contains(".wyvern-") || name == ".DS_Store" || name.starts_with("._") || name.starts_with(".Spotlight") || name == ".fseventsd" || name == ".Trashes" || name == ".TemporaryItems"
}

fn mtime(md: &std::fs::Metadata) -> i64 {
    filetime::FileTime::from_last_modification_time(md).unix_seconds()
}

/// One file: where it is under the folder (names put together, `/` between), its size,
/// its time, and a checksum if it is small.
fn entry(path: &Path, base: &Path, small: u64) -> Result<Value> {
    let md = std::fs::metadata(path)?;
    let rel = names::whole(&path.strip_prefix(base).unwrap_or(path).to_string_lossy().replace('\\', "/"));
    let mut f = json!({"p": rel, "s": md.len(), "t": mtime(&md)});
    if md.len() <= small {
        f["h"] = json!(crate::storage::hash_file(path, "sha256")?);
    }
    Ok(f)
}

/// Exactly what a folder on a drive holds now. `small`: files up to this size are read
/// and their checksum kept.
pub fn record(dst: &Path, small: u64) -> Result<Value> {
    if !dst.is_dir() {
        bail!("{} is not there", dst.display());
    }
    let top = push::volume(dst).1;
    let mut files = Vec::new();
    let mut bytes = 0u64;
    for e in walkdir::WalkDir::new(dst).sort_by_file_name().into_iter().filter_entry(|e| e.depth() == 0 || !passed_over(&e.file_name().to_string_lossy())) {
        let e = e?;
        if !e.file_type().is_file() {
            continue;
        }
        let f = entry(e.path(), dst, small)?;
        bytes += f["s"].as_u64().unwrap_or(0);
        files.push(f);
    }
    Ok(json!({
        "at": db::now(), "root": dst.to_string_lossy(), "volume": top.to_string_lossy(),
        // where the folder is from the top of the drive: what an update is laid out from
        "from_root": names::whole(&dst.strip_prefix(&top).unwrap_or(dst).to_string_lossy().replace('\\', "/")),
        "count": files.len(), "bytes": bytes, "small": small, "files": files,
    }))
}

fn folder(data_dir: &Path, show_id: i64, drive: &str) -> PathBuf {
    data_dir.join("drives").join(show_id.to_string()).join(scheme::clean(drive))
}

/// Keep a record: one file a copy, named for when it was taken.
pub fn save(data_dir: &Path, show_id: i64, drive: &str, what: &str, rec: &Value) -> Result<PathBuf> {
    let dir = folder(data_dir, show_id, drive);
    std::fs::create_dir_all(&dir)?;
    let stamp = s(rec, "at").replace(':', "").replace('T', " ");
    let mut path = dir.join(format!("{what} {stamp}.json"));
    let mut n = 1;
    while path.exists() {
        n += 1;
        path = dir.join(format!("{what} {stamp} ({n}).json"));
    }
    crate::keep::whole(&path, serde_json::to_string(rec)?.as_bytes())?;
    Ok(path)
}

/// The last record kept of what a drive holds of `what`.
pub fn latest(data_dir: &Path, show_id: i64, drive: &str, what: &str) -> Option<Value> {
    let dir = folder(data_dir, show_id, drive);
    let mut names: Vec<String> = std::fs::read_dir(&dir).ok()?.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with(&format!("{what} ")) && n.ends_with(".json")).collect();
    names.sort();
    // the newest that can be read: a record is written whole or not at all, so that is the last
    names.iter().rev().find_map(|n| serde_json::from_slice(&std::fs::read(dir.join(n)).ok()?).ok())
}

/// What the drive holds as far as is known here: the record, and then each update made
/// since in turn (the editor is told to apply them in order). By `names::key` of the
/// place: size, time, checksum.
pub fn holds(held: &Value, updates: &[Value]) -> HashMap<String, (u64, i64, Option<String>)> {
    let mut have = HashMap::new();
    for list in std::iter::once(&held["files"]).chain(updates.iter().map(|u| &u["files"])) {
        for f in list.as_array().into_iter().flatten() {
            have.insert(names::key(&s(f, "p")), (f["s"].as_u64().unwrap_or(0), i(f, "t").unwrap_or(0), f["h"].as_str().map(String::from)));
        }
    }
    have
}

/// A file an update carries.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub src: PathBuf,
    /// where it goes under the folder, names put together
    pub rel: String,
    pub size: u64,
    pub mtime: i64,
    pub hash: Option<String>,
    /// not on the drive at all; otherwise it takes the place of the one of its name there
    pub new: bool,
}

/// Everything in `src` that the drive does not hold as it is here: not there, another
/// size, another checksum (small files), or the same size and another time (a large
/// file made again at the same length; a drive keeps times to two seconds). Folders
/// still being made are passed over and named.
pub fn plan(src: &Path, have: &HashMap<String, (u64, i64, Option<String>)>, small: u64) -> Result<(Vec<Item>, Vec<String>)> {
    if !src.is_dir() {
        bail!("{} is not there", src.display());
    }
    let mut making = Vec::new();
    let mut items = Vec::new();
    let mut walk = walkdir::WalkDir::new(src).sort_by_file_name().into_iter();
    while let Some(e) = walk.next() {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        if e.depth() > 0 && passed_over(&name) {
            if e.file_type().is_dir() {
                walk.skip_current_dir();
            }
            continue;
        }
        if e.file_type().is_dir() {
            if push::being_made(e.path()) {
                making.push(e.path().strip_prefix(src).unwrap_or(e.path()).to_string_lossy().to_string());
                walk.skip_current_dir();
            }
            continue;
        }
        if !e.file_type().is_file() {
            continue;
        }
        let f = entry(e.path(), src, small)?;
        let (rel, size, t, hash) = (s(&f, "p"), f["s"].as_u64().unwrap_or(0), i(&f, "t").unwrap_or(0), f["h"].as_str().map(String::from));
        let same = match have.get(&names::key(&rel)) {
            None => None,
            Some((hs, ht, hh)) => Some(*hs == size && match (&hash, hh) {
                (Some(a), Some(b)) => a == b,
                _ => (t - ht).abs() <= 2,
            }),
        };
        if same != Some(true) {
            items.push(Item { src: e.path().to_path_buf(), rel, size, mtime: t, hash, new: same.is_none() });
        }
    }
    Ok((items, making))
}

fn size_words(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.1} GB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.0} MB", n as f64 / (1u64 << 20) as f64)
    } else {
        format!("{:.0} KB", (n as f64 / 1024.0).max(1.0))
    }
}

/// The READ ME that goes inside an update and beside it.
#[allow(clippy::too_many_arguments)]
pub fn read_me(show: &str, drive: &str, n: i64, zip_name: &str, held: &Value, earlier: usize, items: &[Item], making: &[String]) -> String {
    let from_root = s(held, "from_root");
    let volume = Path::new(&s(held, "volume")).file_name().map(|v| v.to_string_lossy().to_string()).unwrap_or_else(|| drive.to_string());
    let (new, changed): (Vec<&Item>, Vec<&Item>) = items.iter().partition(|x| x.new);
    let bytes: u64 = items.iter().map(|x| x.size).sum();
    let mut l = vec![
        format!("{show}: update {n} for the drive \"{drive}\""),
        format!("Made {} by Wyvern.", db::now().replace('T', " ")),
        String::new(),
        "WHAT THIS IS".into(),
        format!("Everything made or changed under \"{from_root}\" since the copy to this drive that ended {}{}: {} file(s), {}.",
                s(held, "at").replace('T', " "), match earlier { 0 => String::new(), 1 => " and the update before this one".into(), k => format!(" and the {k} updates before this one") }, items.len(), size_words(bytes)),
        String::new(),
        "HOW TO PUT IT ON THE DRIVE".into(),
        format!("Apply updates in order. This is number {n}{}.", if earlier > 0 { format!(": numbers 1 to {} go on first", n - 1) } else { String::new() }),
        "The zip is laid out from the top of the drive: each file goes to its place in the folders that are already there.".into(),
        String::new(),
        "On a Mac, in Terminal. A double-click does NOT merge a zip into folders that are already there: it makes a second folder beside them.".into(),
        format!("    ditto -x -k \"/path/to/{zip_name}\" \"/Volumes/{volume}\""),
        String::new(),
        "On Windows: right-click the zip, Extract All, choose the drive itself (E:\\ for example) as the place to extract to, and say yes when asked to merge folders and replace files.".into(),
        String::new(),
        "WHAT IT CHANGES".into(),
        format!("New on the drive: {}.", new.len()),
        format!("Takes the place of the file of its name on the drive: {}.{}", changed.len(),
                if changed.is_empty() { "" } else { " Where Wyvern kept the earlier one here, it is in this update too, beside the new one, as \"name OLD\"." }),
    ];
    if !making.is_empty() {
        l.push(format!("Not in this update, because they were still being made: {}.", making.join("; ")));
    }
    l.push(String::new());
    for (mark, list) in [("+", &new), ("~", &changed)] {
        for it in list.iter() {
            l.push(format!("  {mark} {} ({})", it.rel, size_words(it.size)));
        }
    }
    l.push(String::new());
    l.push("+ new    ~ takes the place of the one on the drive".into());
    l.join("\r\n") + "\r\n"
}

/// A file's time as a zip keeps it: local time, to two seconds.
fn zip_time(t: i64) -> zip::DateTime {
    use chrono::{Datelike, TimeZone, Timelike};
    chrono::Local.timestamp_opt(t, 0).single().and_then(|d| zip::DateTime::from_date_and_time(d.year().clamp(1980, 2107) as u16, d.month() as u8, d.day() as u8, d.hour() as u8, d.minute() as u8, d.second() as u8).ok()).unwrap_or_default()
}

/// Write an update: the READ ME at the top, then each file at its place from the top of
/// the drive. Written under a temporary name and given its name when it is whole.
/// `tick` is told of bytes written and says whether to go on.
pub fn write_zip(items: &[Item], from_root: &str, read_me: (&str, &str), out: &Path, tick: &mut dyn FnMut(u64) -> bool) -> Result<()> {
    let name = out.file_name().unwrap_or_default().to_string_lossy().to_string();
    let part = out.with_file_name(format!(".{name}{}", push::PART));
    let res = (|| -> Result<()> {
        let mut z = zip::ZipWriter::new(std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&part)?));
        let opt = |size: u64, t: i64, squeeze: bool| {
            zip::write::SimpleFileOptions::default()
                .compression_method(if squeeze { zip::CompressionMethod::Deflated } else { zip::CompressionMethod::Stored })
                .large_file(size >= u32::MAX as u64)
                .last_modified_time(zip_time(t))
                .unix_permissions(0o644)
        };
        z.start_file(read_me.0, opt(read_me.1.len() as u64, chrono::Local::now().timestamp(), true))?;
        z.write_all(read_me.1.as_bytes())?;
        let mut buf = vec![0u8; 1 << 20];
        for it in items {
            let entry = if from_root.is_empty() { it.rel.clone() } else { format!("{from_root}/{}", it.rel) };
            // text is squeezed; pictures and sound are as small as they will get and are only stored
            z.start_file(entry, opt(it.size, it.mtime, push::is_text(&it.rel) && it.size < (64 << 20)))?;
            let mut f = std::fs::File::open(&it.src)?;
            let mut done = 0u64;
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                z.write_all(&buf[..n])?;
                done += n as u64;
                if !tick(n as u64) {
                    bail!("cancelled");
                }
            }
            if done != it.size {
                bail!("{} changed while it was being read ({} bytes, not {})", it.rel, done, it.size);
            }
        }
        let mut w = z.finish()?;
        w.flush()?;
        w.get_ref().sync_all()?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    // read back: every file is in it at its place and its size
    let check = (|| -> Result<()> {
        let mut z = zip::ZipArchive::new(std::fs::File::open(&part)?)?;
        if z.len() != items.len() + 1 {
            bail!("the zip holds {} entries, not {}", z.len(), items.len() + 1);
        }
        for it in items {
            let entry = if from_root.is_empty() { it.rel.clone() } else { format!("{from_root}/{}", it.rel) };
            let f = z.by_name(&entry).map_err(|_| anyhow!("{entry} is not in the zip"))?;
            if f.size() != it.size {
                bail!("{entry} is {} bytes in the zip, not {}", f.size(), it.size);
            }
        }
        Ok(())
    })();
    if let Err(e) = check {
        let _ = std::fs::remove_file(&part);
        bail!("the update was written and did not read back whole: {e}");
    }
    // nothing of that name is written over
    crate::keep::aside(out)?;
    std::fs::rename(&part, out)?;
    Ok(())
}

/// The updates made for a drive so far, oldest first: rows of `outputs`.
pub fn updates(c: &rusqlite::Connection, show_id: i64, drive: &str, what: &str) -> Result<Vec<Value>> {
    Ok(db::q(c, "SELECT * FROM outputs WHERE kind='update' AND show_id=? ORDER BY id", &[json!(show_id)])?.into_iter().filter(|o| s(&o["detail"], "drive") == drive && s(&o["detail"], "what") == what).collect())
}

/// Queue an update of `what` for the drive named `drive`: the row of `outputs` that will
/// hold what it carried.
pub fn queue(c: &rusqlite::Connection, data_dir: &Path, show: &Value, drive: &str, what: &str) -> Result<i64> {
    let show_id = i(show, "id").unwrap_or(0);
    push::drives(show).into_iter().find(|d| s(d, "name") == drive).ok_or_else(|| anyhow!("there is no drive named {drive} in this show's copies out"))?;
    if latest(data_dir, show_id, drive, what).is_none() {
        bail!("there is no record of what {drive} held when a copy to it last ended: an update can only be made for a drive Wyvern has copied to and recorded");
    }
    let made = updates(c, show_id, drive, what)?;
    if let Some(o) = made.iter().find(|o| ["queued", "running"].contains(&s(o, "status").as_str())) {
        return Ok(i(o, "id").unwrap_or(0));
    }
    let n = made.iter().filter(|o| s(o, "status") == "done" && o["detail"]["count"].as_i64().unwrap_or(0) > 0).count() as i64 + 1;
    // an update that came to nothing, or failed, does not take a number: its row is made again
    let out = finish::put_output(c, show_id, None, None, "update", &format!("{what} > {drive} #{n}"), None, "queued", None, json!({"what": what, "drive": drive, "n": n}))?;
    jobs::enqueue(c, "update", show_id, None, None, Some(out), &format!("update {n} of {} for {drive}", if what == "backup" { "the one-copy folder" } else { "the editor's folders" }))?;
    Ok(out)
}

/// Where a show's updates are written.
fn updates_dir(c: &rusqlite::Connection, show: &Value, drive: &str) -> Result<PathBuf> {
    let root = crate::storage::work_root(c, show)?.ok_or_else(|| anyhow!("no storage location of this show is mounted on this computer"))?;
    let sub = s(&finish::section(show, "deliver"), "updates");
    Ok(root.join(if sub.trim().is_empty() { "09_UPDATES".to_string() } else { sub }).join(scheme::clean(drive)))
}

pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let out_id = job.ref_id.ok_or_else(|| anyhow!("nothing to make"))?;
    let set = |status: &str, path: Option<&str>, err: Option<&str>, detail: Option<Value>| {
        let c = ctx.db();
        let _ = db::exec(&c, "UPDATE outputs SET status=?, path=COALESCE(?, path), error=?, at=? WHERE id=?", &[json!(status), json!(path), json!(err), json!(db::now()), json!(out_id)]);
        if let Some(d) = detail {
            let _ = db::exec(&c, "UPDATE outputs SET detail=? WHERE id=?", &[d, json!(out_id)]);
        }
    };
    let res = (|| -> Result<(Option<PathBuf>, Value)> {
        let (show, what, drive, n, src, held, earlier, dir, small) = {
            let c = ctx.db();
            let row = db::must(&c, "SELECT * FROM outputs WHERE id=?", &[json!(out_id)], "output")?;
            let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
            let (what, drive, n) = (s(&row["detail"], "what"), s(&row["detail"], "drive"), i(&row["detail"], "n").unwrap_or(1));
            let held = latest(&ctx.data_dir, job.show_id, &drive, &what).ok_or_else(|| anyhow!("there is no record of what {drive} held"))?;
            // updates made since that record was taken; a copy to the drive since then starts the list again
            let earlier: Vec<Value> = updates(&c, job.show_id, &drive, &what)?.into_iter().filter(|o| s(o, "status") == "done" && i(o, "id") != Some(out_id) && s(&o["detail"]["basis"], "at") == s(&held, "at")).map(|o| o["detail"].clone()).collect();
            let small = (db::f(&finish::section(&show, "deliver"), "small_mb").unwrap_or(8.0).clamp(0.0, 1024.0) * 1048576.0) as u64;
            (show.clone(), what.clone(), drive.clone(), n, push::source(&c, &show, &what)?, held, earlier, updates_dir(&c, &show, &drive)?, small)
        };
        set("running", None, None, None);
        jobs::progress(ctx, job.id, 0.0, "looking at what has been made since the drive left");
        let (items, making) = plan(&src, &holds(&held, &earlier), small)?;
        let basis = json!({"at": held["at"], "count": held["count"], "bytes": held["bytes"], "updates": earlier.len()});
        if items.is_empty() {
            return Ok((None, json!({"what": what, "drive": drive, "n": n, "count": 0, "bytes": 0, "files": [], "basis": basis, "being_made": making})));
        }
        let folder_name = src.file_name().unwrap_or_default().to_string_lossy().to_string();
        let zip_name = format!("{folder_name} update {n:02} for {}.zip", scheme::clean(&drive));
        let text = read_me(&s(&show, "name"), &drive, n, &zip_name, &held, earlier.len(), &items, &making);
        let read_me_name = format!("READ ME {folder_name} update {n:02}.txt");
        let total: u64 = items.iter().map(|x| x.size).sum::<u64>().max(1);
        // the zip is written here, on this computer's storage: one that will not fit is said before it fills the disk
        let here = dir.ancestors().find(|p| p.is_dir()).unwrap_or(&dir).to_path_buf();
        if let Some(words) = push::free_bytes(&here).and_then(|f| push::too_big(total, f, &here.to_string_lossy())) {
            bail!("{words} The update for {drive} was not made: make room there, or copy to the drive itself when it is back.");
        }
        std::fs::create_dir_all(&dir)?;
        let out = dir.join(&zip_name);
        let (mut done, mut last) = (0u64, std::time::Instant::now());
        write_zip(&items, &s(&held, "from_root"), (&read_me_name, &text), &out, &mut |b| {
            done += b;
            if last.elapsed().as_millis() > 700 {
                last = std::time::Instant::now();
                jobs::progress(ctx, job.id, done as f64 / total as f64, &format!("{zip_name} · {} to go", size_words(total.saturating_sub(done))));
            }
            !ctx.cancelled(job.id)
        })?;
        // the same words beside the zip, for whoever sends it
        crate::keep::write(&dir.join(&read_me_name), text.as_bytes())?;
        let files: Vec<Value> = items.iter().map(|x| {
            let mut f = json!({"p": x.rel, "s": x.size, "t": x.mtime, "new": x.new});
            if let Some(h) = &x.hash {
                f["h"] = json!(h);
            }
            f
        }).collect();
        let detail = json!({"what": what, "drive": drive, "n": n, "count": items.len(), "bytes": total, "new": items.iter().filter(|x| x.new).count(), "zip_bytes": std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0),
                            "read_me": dir.join(&read_me_name).to_string_lossy(), "files": files, "basis": basis, "being_made": making, "sent": []});
        Ok((Some(out), detail))
    })();
    match res {
        Ok((out, detail)) => {
            let words = if detail["count"] == json!(0) { "nothing has been made or changed since".to_string() } else { format!("{} file(s), {}", detail["count"], size_words(detail["bytes"].as_u64().unwrap_or(0))) };
            set("done", out.as_ref().map(|p| p.to_string_lossy().to_string()).as_deref(), None, Some(detail));
            jobs::progress(ctx, job.id, 1.0, &words);
            Ok(())
        }
        Err(e) => {
            set(if e.to_string() == "cancelled" { "cancelled" } else { "failed" }, None, Some(&e.to_string()), None);
            Err(e)
        }
    }
}

/// Note where an update (or a copy) went and by what route: kept with what it carried.
/// The host a link goes to, in small letters; None if it is not a web address. "we.tl/t-abc" typed without
/// its "https://" counts as one.
fn link_host(link: &str) -> Option<String> {
    let l = link.trim().to_lowercase();
    if l.is_empty() || l.chars().any(char::is_whitespace) {
        return None;
    }
    let rest = l.strip_prefix("https://").or_else(|| l.strip_prefix("http://")).unwrap_or(&l);
    if rest.contains("://") {
        return None; // some other kind of address
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    let labels: Vec<&str> = host.split('.').collect();
    let plain = |x: &&str| !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let last = labels.last().copied().unwrap_or("");
    if labels.len() < 2 || !labels.iter().all(plain) || last.len() < 2 || !last.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some(host.to_string())
}

/// What may be wrong with the link given for an update that was sent; None if nothing is known to be.
///
/// On the job this comes from, the transfer's link was thought copied while the clipboard still held a link to
/// something else. Only what is known is judged: a link that is not a web address at all, and, for a transfer
/// said to be by WeTransfer, a link that does not go to WeTransfer.
pub(crate) fn link_doubt(route: &str, link: &str) -> Option<String> {
    let link = link.trim();
    if link.is_empty() {
        return None;
    }
    let Some(host) = link_host(link) else {
        return Some(format!("\"{link}\" is not a web address: what was copied last may not have been the link."));
    };
    let by: String = route.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
    if by.contains("wetransfer") && host != "we.tl" && host != "wetransfer.com" && !host.ends_with(".wetransfer.com") {
        return Some(format!("This link goes to {host}, not to WeTransfer (we.tl or wetransfer.com): what was copied last may not have been the transfer's link."));
    }
    None
}

/// Notes where an update went. A link that cannot be the transfer's is not noted: the answer is the doubt, and
/// nothing is written, until the same is sent again with "sure". It is then noted as given, with the doubt.
pub fn sent(c: &rusqlite::Connection, output_id: i64, body: &Value) -> Result<Value> {
    let o = db::must(c, "SELECT * FROM outputs WHERE id=?", &[json!(output_id)], "output")?;
    if s(&o, "kind") != "update" || s(&o, "status") != "done" {
        bail!("only an update that has been made can be marked as sent");
    }
    let (route, link, to, note) = (s(body, "route"), s(body, "link"), s(body, "to"), s(body, "note"));
    if route.trim().is_empty() && link.trim().is_empty() && to.trim().is_empty() {
        bail!("say at least how it was sent, or to whom");
    }
    let doubt = link_doubt(&route, &link);
    if let (Some(doubt), false) = (&doubt, body["sure"].as_bool().unwrap_or(false)) {
        return Ok(json!({"doubt": doubt}));
    }
    let mut d = o["detail"].clone();
    let mut list = d["sent"].as_array().cloned().unwrap_or_default();
    let mut entry = json!({"at": db::now(), "route": route.trim(), "link": link.trim(), "to": to.trim(), "note": note.trim()});
    if let Some(doubt) = doubt {
        entry["doubt"] = json!(doubt);
    }
    list.push(entry);
    d["sent"] = json!(list);
    db::exec(c, "UPDATE outputs SET detail=? WHERE id=?", &[d.clone(), json!(output_id)])?;
    Ok(json!({"sent": d["sent"]}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(path: &Path, bytes: &[u8], t: i64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(t, 0)).unwrap();
    }

    /// The transfer's link was thought copied while the clipboard held a link to something else. A link that
    /// cannot be the transfer's is questioned and nothing is noted; said to be right, it is noted as given.
    #[test]
    fn a_link_that_cannot_be_the_transfers_is_questioned() {
        for (route, link) in [
            ("WeTransfer", "https://we.tl/t-AbCdEf123"),
            ("we transfer", "we.tl/t-AbCdEf123"),
            ("WeTransfer", "https://acme.wetransfer.com/downloads/abc"),
            ("WeTransfer", "HTTPS://WeTransfer.com/downloads/abc?x=1"),
            ("WeTransfer", ""),
            ("a courier", ""),
            ("Dropbox", "https://www.dropbox.com/scl/fo/abc"),
            ("", "https://example.org:8443/x#y"),
        ] {
            assert_eq!(link_doubt(route, link), None, "{route} / {link}");
        }
        let d = link_doubt("WeTransfer", "https://www.youtube.com/watch?v=abc").unwrap();
        assert!(d.contains("www.youtube.com") && d.contains("we.tl"), "{d}");
        assert!(link_doubt("WeTransfer", "https://notwetransfer.com/x").is_some());
        assert!(link_doubt("WeTransfer", "https://we.tl.example.org/x").is_some());
        for link in ["07_HANDOFF update 01 for Client A.zip", "see the email", "ftp://files.example.org/x", "https://", "1.5"] {
            let d = link_doubt("by hand", link).unwrap();
            assert!(d.contains("not a web address"), "{link}: {d}");
        }

        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE outputs (id INTEGER PRIMARY KEY, show_id INTEGER, asset_id INTEGER, session_id INTEGER, kind TEXT, label TEXT, path TEXT, status TEXT, error TEXT, detail TEXT, at TEXT);
             INSERT INTO outputs VALUES (1, 1, NULL, NULL, 'update', 'handoff > Client A #1', '', 'done', NULL, '{\"n\":1}', '');",
        )
        .unwrap();
        let noted = |c: &rusqlite::Connection| db::must(c, "SELECT * FROM outputs WHERE id=1", &[], "output").unwrap()["detail"]["sent"].as_array().cloned().unwrap_or_default();
        let wrong = json!({"route": "WeTransfer", "to": "the editor", "link": "https://www.youtube.com/watch?v=abc"});
        let r = sent(&c, 1, &wrong).unwrap();
        assert!(r["doubt"].as_str().unwrap().contains("youtube"), "{r}");
        assert!(r.get("sent").is_none() && noted(&c).is_empty(), "nothing is noted while the link is in doubt");
        // the right link is noted without a word
        let r = sent(&c, 1, &json!({"route": "WeTransfer", "to": "the editor", "link": " https://we.tl/t-AbCdEf123 "})).unwrap();
        assert_eq!(r["sent"].as_array().unwrap().len(), 1);
        assert_eq!(r["sent"][0]["link"], "https://we.tl/t-AbCdEf123");
        assert!(r["sent"][0].get("doubt").is_none());
        // said to be right: noted as given, and the doubt with it
        let mut sure = wrong.clone();
        sure["sure"] = json!(true);
        let r = sent(&c, 1, &sure).unwrap();
        assert_eq!(noted(&c).len(), 2);
        assert_eq!(r["sent"][1]["link"], "https://www.youtube.com/watch?v=abc");
        assert!(r["sent"][1]["doubt"].as_str().unwrap().contains("youtube"));
    }

    /// A drive is copied to and recorded, and leaves. What is made and changed here afterwards goes into an update
    /// laid out from the top of the drive; applied to the drive's folders with ditto it merges into them; the next
    /// update carries only what came after the first.
    #[test]
    fn an_update_carries_what_came_after_the_drive_left() {
        let dir = std::env::temp_dir().join(format!("wyvern-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (here, drive) = (dir.join("show/07_HANDOFF"), dir.join("drive/exampleshow/07_HANDOFF"));
        let name = "Day1/1115 A Paco Marti\u{301}nez"; // as a Mac hands it over: the accent as a mark of its own
        let t0 = 1_797_000_000;
        for (rel, bytes) in [("NOTES.txt", &b"first"[..]), ("timeline.fcpxml", b"<a/>"), ("1 PROGRAMME/pgm.mp4", &[7u8; 5000]), ("4 SOUND/voice.wav", &[1u8; 3000])] {
            put(&here.join(name).join(rel), bytes, t0);
            put(&drive.join(names::whole(name)).join(rel), bytes, t0);
        }
        put(&drive.join("._junk"), b"x", t0);
        let small = 1000;
        let mut held = record(&drive, small).unwrap();
        assert_eq!((held["count"].clone(), held["bytes"].clone()), (json!(4), json!(8009)));
        assert!(s(&held, "from_root").ends_with("drive/exampleshow/07_HANDOFF"));
        // here the folder "drive" stands for the top of the drive
        held["from_root"] = json!("exampleshow/07_HANDOFF");
        let composed = names::whole(name);
        assert!(held["files"].as_array().unwrap().iter().all(|f| s(f, "p").starts_with(&composed)));
        // small files carry a checksum, large ones do not
        assert_eq!(held["files"].as_array().unwrap().iter().map(|f| f["h"].is_string()).collect::<Vec<_>>(), vec![false, false, true, true]);
        let kept = save(&dir.join("data"), 1, "Edit SSD", "handoff", &held).unwrap();
        assert_eq!(latest(&dir.join("data"), 1, "Edit SSD", "handoff").unwrap()["at"], held["at"]);
        assert!(latest(&dir.join("data"), 1, "Edit SSD", "backup").is_none());
        // a second record of the same second does not write over the first
        assert_ne!(save(&dir.join("data"), 1, "Edit SSD", "handoff", &held).unwrap(), kept);

        // nothing has changed: nothing to send
        assert_eq!(plan(&here, &holds(&held, &[]), small).unwrap().0, vec![]);
        // the notes are written again (the first kept as OLD), the voice track is made again at the same length,
        // a session's timeline that was not ready turns up, a folder is still being made
        std::fs::rename(here.join(name).join("NOTES.txt"), here.join(name).join("NOTES OLD.txt")).unwrap();
        put(&here.join(name).join("NOTES.txt"), b"again", t0 + 600);
        put(&here.join(name).join("4 SOUND/voice.wav"), &[2u8; 3000], t0 + 700);
        put(&here.join("Day1/1150 B Joe/timeline.fcpxml"), b"<b/>", t0 + 800);
        put(&here.join("Day1/1230 C Ann/NOTES.txt"), b"half", t0 + 900);
        std::fs::write(here.join("Day1/1230 C Ann").join(push::MAKING), std::process::id().to_string()).unwrap();
        let (items, making) = plan(&here, &holds(&held, &[]), small).unwrap();
        let got: Vec<(String, bool)> = items.iter().map(|x| (x.rel.replace(&composed, "MARTINEZ"), x.new)).collect();
        assert_eq!(got, vec![("MARTINEZ/4 SOUND/voice.wav".to_string(), false), ("MARTINEZ/NOTES OLD.txt".to_string(), true), ("MARTINEZ/NOTES.txt".to_string(), false), ("Day1/1150 B Joe/timeline.fcpxml".to_string(), true)]);
        assert_eq!(making, vec!["Day1/1230 C Ann"]);
        let text = read_me("Example Show", "Edit SSD", 1, "07_HANDOFF update 01 for Edit SSD.zip", &held, 0, &items, &making);
        assert!(text.contains("New on the drive: 2.") && text.contains("Takes the place of the file of its name on the drive: 2.") && text.contains("ditto -x -k") && text.contains("still being made: Day1/1230 C Ann"), "{text}");
        let zip = dir.join("out/07_HANDOFF update 01.zip");
        std::fs::create_dir_all(zip.parent().unwrap()).unwrap();
        write_zip(&items, &s(&held, "from_root"), ("READ ME.txt", &text), &zip, &mut |_| true).unwrap();
        // names inside are put together, whatever this disk handed over
        let z = zip::ZipArchive::new(std::fs::File::open(&zip).unwrap()).unwrap();
        let inside: Vec<String> = z.file_names().filter_map(|n| n.ok().map(|n| n.to_string())).collect();
        assert!(inside.iter().any(|n| n.ends_with(&format!("{composed}/NOTES.txt"))) && !inside.iter().any(|n| n.contains('\u{301}')), "{inside:?}");
        drop(z);
        // on the drive: merged into the folders that are there, the times kept, nothing else touched
        if cfg!(target_os = "macos") {
            let ok = std::process::Command::new("ditto").args(["-x", "-k"]).arg(&zip).arg(dir.join("drive")).status().unwrap();
            assert!(ok.success());
            let on = |rel: &str| drive.join(&composed).join(rel);
            assert_eq!(std::fs::read(on("NOTES.txt")).unwrap(), b"again");
            assert_eq!(std::fs::read(on("NOTES OLD.txt")).unwrap(), b"first");
            assert_eq!(std::fs::read(on("4 SOUND/voice.wav")).unwrap(), vec![2u8; 3000]);
            assert_eq!(std::fs::read(on("1 PROGRAMME/pgm.mp4")).unwrap(), vec![7u8; 5000]);
            assert!(drive.join("Day1/1150 B Joe/timeline.fcpxml").is_file());
            assert!((mtime(&std::fs::metadata(on("4 SOUND/voice.wav")).unwrap()) - (t0 + 700)).abs() <= 2);
            // and the drive now holds what is here, but for the folder still being made
            let now = record(&drive, small).unwrap();
            assert_eq!(plan(&here, &holds(&now, &[]), small).unwrap().0, vec![]);
        }
        // the next update: only what came after the first
        let first = json!({"files": items.iter().map(|x| json!({"p": x.rel, "s": x.size, "t": x.mtime, "h": x.hash})).collect::<Vec<_>>()});
        std::fs::remove_file(here.join("Day1/1230 C Ann").join(push::MAKING)).unwrap();
        let (items, making) = plan(&here, &holds(&held, &[first]), small).unwrap();
        assert_eq!(items.iter().map(|x| x.rel.as_str()).collect::<Vec<_>>(), vec!["Day1/1230 C Ann/NOTES.txt"]);
        assert!(making.is_empty());
        // a zip of that name is not written over
        write_zip(&items, "", ("READ ME.txt", "x"), &zip, &mut |_| true).unwrap();
        assert!(dir.join("out/07_HANDOFF update 01 OLD.zip").is_file());
        // stopped part-way: nothing is left under the name or beside it
        let stopped = dir.join("out/stopped.zip");
        assert!(write_zip(&items, "", ("READ ME.txt", "x"), &stopped, &mut |_| false).is_err());
        assert_eq!(std::fs::read_dir(dir.join("out")).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

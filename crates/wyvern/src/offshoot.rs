//! What happens after the card. A cascade's first step can be fast local storage used as
//! a cache: the card is copied there, proved, and can leave. Every other step goes on in
//! the background from the cache, so the card is not held while a NAS or a cloud service
//! catches up.
//!
//! - A later step on a filesystem (a NAS, a second drive) is an *onward* copy, one job a
//!   recording, made from the cache and held to the hash taken when the card was read.
//! - A step on an rclone remote (Box, Google Drive, Dropbox, OneDrive, Nextcloud, S3...)
//!   is sent up by one *upload* job for the show and that step. It sends the recordings,
//!   and what Wyvern has made from them, in an order the step chooses: everything, or the
//!   proxies and whatever has no proxy first and the originals after, or the proxies and
//!   whatever has no proxy only (as Blackmagic Cloud does). Each file is then listed on the
//!   remote with the remote's own hash and compared with the same hash taken here of the
//!   cache copy, once that copy has been hashed again and still matches the card.
//!   Nothing on the remote is written over: what a newer file replaces is moved aside to
//!   `.wyvern-replaced` beside the show's folder there.
//! - Every hash taken of a recording, where and when, and whether it matched, is kept as
//!   its chain of custody.
//! - A cache step can be set to clear a recording once it is safe elsewhere: as many
//!   copies on the other steps as the show's standard asks, every one checked by checksum
//!   against the card's hash. Only then, and only when that is turned on, is the cached
//!   file removed: at once, or after it has been kept some hours, or only while the cache
//!   is filling (oldest first). *Bring back* copies it in again from a copy that is
//!   proved, and proves it against the card's hash.

use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::storage::{self, Root};
use crate::Ctx;
use anyhow::{anyhow, bail, Result};
use axum::extract::{Path as P, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// One link in a recording's chain of custody.
#[allow(clippy::too_many_arguments)]
pub fn log(c: &rusqlite::Connection, asset_id: i64, event: &str, step: Option<usize>, location_id: Option<i64>, path: &str, algo: &str, hash: &str, ok: bool, note: &str) -> Result<()> {
    db::exec(
        c,
        "INSERT INTO custody (asset_id, at, event, step, location_id, path, algo, hash, ok, note) VALUES (?,?,?,?,?,?,?,?,?,?)",
        &[json!(asset_id), json!(db::now()), json!(event), json!(step), json!(location_id), json!(path), json!(algo), json!(hash), json!(ok as i64), json!(note)],
    )?;
    Ok(())
}

/// The custody link for a copy written to a filesystem step.
pub(crate) fn log_copy(c: &rusqlite::Connection, asset_id: i64, step: usize, loc: &Value, path: &str, algo: &str, res: &Result<storage::Outcome>) -> Result<()> {
    match res {
        Ok(o) => {
            let event = match o.method {
                "checksum" => "copied, read back and matched",
                "size" => "copied, checked by size",
                _ => "copied, not checked",
            };
            log(c, asset_id, event, Some(step), i(loc, "id"), path, algo, o.hash.as_deref().unwrap_or(""), true, "")
        }
        Err(e) if e.to_string() == "cancelled" => Ok(()),
        Err(e) => log(c, asset_id, "copy failed", Some(step), i(loc, "id"), path, algo, "", false, &e.to_string()),
    }
}

/// A step's own settings, kept in the cascade beside its location.
pub fn step_opt<'a>(step: &'a Value, key: &str) -> Option<&'a Value> {
    step.get(key).filter(|v| !v.is_null())
}

fn flag(step: &Value, key: &str) -> bool {
    step_opt(step, key).map(|v| v.as_bool().unwrap_or(v.as_i64().unwrap_or(0) != 0)).unwrap_or(false)
}

fn standard_of(c: &rusqlite::Connection, show: &Value) -> Result<Value> {
    Ok(match i(show, "standard_id") {
        Some(id) => db::one(c, "SELECT * FROM storage_standards WHERE id=?", &[json!(id)])?,
        None => None,
    }
    .unwrap_or(json!({"verify": "checksum", "algo": "xxh64", "copies": 1})))
}

/// A copy to a later filesystem step, made from the cache (or the step before), and held
/// to the hash taken when the card was read.
pub fn onward(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let n = job.ref_id.ok_or_else(|| anyhow!("no step"))? as usize;
    let (asset, show, step, loc, standard, copies) = {
        let c = ctx.db();
        let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[a["show_id"].clone()], "show")?;
        let steps = storage::cascade_steps(&c, &show)?;
        let (step, loc) = steps.get(n).cloned().ok_or_else(|| anyhow!("the cascade has no step {}", n + 1))?;
        let loc = loc.ok_or_else(|| anyhow!("step {}: storage location missing", n + 1))?;
        let copies = db::q(&c, "SELECT * FROM asset_copies WHERE asset_id=? ORDER BY step", &[json!(asset_id)])?;
        (a, show.clone(), step, loc, standard_of(&c, &show)?, copies)
    };
    let Root::Fs(root) = storage::root_of(&loc) else { bail!("step {} is not on a filesystem", n + 1) };
    let (algo, verify) = (s(&standard, "algo"), s(&standard, "verify"));
    // what it is made from: the step before if that is asked and there, else whichever proved copy is here, else the card
    let proved = |c: &Value| ["verified", "copied"].contains(&s(c, "status").as_str()) && Path::new(&s(c, "path")).is_file();
    let before = copies.iter().filter(|c| i(c, "step").unwrap_or(-1) < n as i64 && proved(c));
    let src = if step["source"].as_str() == Some("media") && Path::new(&s(&asset, "source_path")).is_file() {
        PathBuf::from(s(&asset, "source_path"))
    } else if let Some(c) = before.clone().max_by_key(|c| i(c, "step")) {
        PathBuf::from(s(c, "path"))
    } else if Path::new(&s(&asset, "source_path")).is_file() {
        PathBuf::from(s(&asset, "source_path"))
    } else {
        bail!("nothing to copy {} from: no proved copy is on this computer and the card is gone", s(&asset, "file_name"));
    };
    let dest = root.join(s(&show, "folder_name")).join(s(&asset, "dest_rel"));
    if !root.is_dir() {
        bail!("{} is not mounted", root.display());
    }
    let mut known = asset["hash"].as_str().filter(|_| s(&asset, "hash_algo") == algo).map(String::from);
    let size = i(&asset, "size").unwrap_or(0).max(1) as u64;
    let mut moved = 0u64;
    let label = format!("{} → {}", s(&asset, "file_name"), s(&loc, "name"));
    let mut last = std::time::Instant::now();
    let mut tick = |b: u64| {
        moved += b;
        if last.elapsed().as_millis() > 400 {
            last = std::time::Instant::now();
            jobs::progress(ctx, job.id, moved as f64 / (size * 2) as f64, &label);
        }
    };
    let res = storage::fs_copy(ctx, job.id, &loc, &src, &dest, &algo, &verify, &mut known, i(&asset, "mtime").unwrap_or(0), &mut tick);
    let c = ctx.db();
    let path = dest.to_string_lossy().to_string();
    let (status, method, hash, err) = match &res {
        Ok(o) => (o.status, Some(o.method), o.hash.clone(), None),
        Err(e) => ("failed", None, None, Some(e.to_string())),
    };
    db::exec(
        &c,
        "INSERT INTO asset_copies (asset_id, step, location_id, path, rel, status, method, hash, error, at) VALUES (?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(asset_id, step) DO UPDATE SET location_id=excluded.location_id, path=excluded.path, rel=excluded.rel,
           status=excluded.status, method=excluded.method, hash=excluded.hash, error=excluded.error, at=excluded.at",
        &[json!(asset_id), json!(n), loc["id"].clone(), json!(path), json!(s(&asset, "dest_rel")), json!(status), json!(method), json!(hash), json!(err), json!(db::now())],
    )?;
    log_copy(&c, asset_id, n, &loc, &path, &algo, &res)?;
    res?;
    clear_if_safe(&c, asset_id)?;
    Ok(())
}

/// The cache step of a show's cascade, when it is set to clear: its place in the cascade
/// and its options.
fn clearing_cache(c: &rusqlite::Connection, show: &Value) -> Result<Option<(usize, Value)>> {
    Ok(storage::cascade_steps(c, show)?
        .into_iter()
        .enumerate()
        .find(|(_, (st, loc))| flag(st, "cache") && flag(st, "clear") && loc.as_ref().map(|l| matches!(storage::root_of(l), Root::Fs(_))).unwrap_or(false))
        .map(|(k, (st, _))| (k, st)))
}

/// Work that never reads a recording's cache copy: reading the card, the copies on from
/// the cache and up to the cloud (which hold their own place), decks.
pub const NOT_READING: &[&str] = &["scan", "copy", "onward", "upload", "fetch", "intake", "deck_inspect", "deck_optimise", "deck_web", "deck_convert", "deck_deliver", "finalcut", "finalcut_changes"];

/// Other work on the show that may be reading from the cache (an inspection, a
/// transcode, a render): while any is queued or running, nothing is cleared from under
/// it. The job runner looks at the cache again when such work ends.
fn busy(c: &rusqlite::Connection, show_id: i64) -> Result<Option<String>> {
    let list = NOT_READING.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(",");
    Ok(db::one(c, &format!("SELECT kind FROM jobs WHERE show_id=? AND status IN ('queued','running') AND kind NOT IN ({list}) ORDER BY id LIMIT 1"), &[json!(show_id)])?
        .map(|r| s(&r, "kind")))
}

fn num(step: &Value, key: &str) -> f64 {
    step_opt(step, key).and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))).unwrap_or(0.0).max(0.0)
}

/// A recording whose cache copy could go: safe on enough other steps.
struct Safe {
    k: usize,
    cached: Value,
    good: Vec<String>,
}

/// Whether a recording is safe elsewhere: the standard must check by checksum, and the
/// other steps must hold as many proved copies as the standard asks, each tied to the
/// card's hash. `Err` carries why it cannot be, where that is worth saying.
fn safe(c: &rusqlite::Connection, asset: &Value, show: &Value, k: usize) -> Result<std::result::Result<Safe, Option<String>>> {
    let standard = standard_of(c, show)?;
    if s(&standard, "verify") != "checksum" {
        return Ok(Err(Some("the cache is not cleared: the show's standard does not check copies by checksum".into())));
    }
    let card = s(asset, "hash");
    if card.is_empty() || s(asset, "hash_algo") != s(&standard, "algo") {
        return Ok(Err(Some("the cache is not cleared: there is no hash from the card to hold the copies to".into())));
    }
    let copies = db::q(c, "SELECT * FROM asset_copies WHERE asset_id=? ORDER BY step", &[asset["id"].clone()])?;
    let Some(cached) = copies.iter().find(|r| i(r, "step") == Some(k as i64) && s(r, "status") == "verified") else { return Ok(Err(None)) };
    // a copy counts if it was read back and matched the card's hash (a filesystem step), or
    // the remote's own hash matched the same hash taken here of a copy that matched the card's
    let mut good = Vec::new();
    for r in copies.iter().filter(|r| i(r, "step") != Some(k as i64) && s(r, "status") == "verified") {
        let method = s(r, "method");
        let fs = method == "checksum" && s(r, "hash") == card && Path::new(&s(r, "path")).is_file();
        let remote = method.starts_with("checksum:");
        if fs || remote {
            good.push(s(r, "path"));
        }
    }
    if good.len() < i(&standard, "copies").unwrap_or(1).max(1) as usize {
        return Ok(Err(None));
    }
    Ok(Ok(Safe { k, cached: cached.clone(), good }))
}

/// Hours since a time Wyvern wrote (`db::now`).
fn hours_since(at: &str) -> f64 {
    chrono::NaiveDateTime::parse_from_str(at, "%Y-%m-%dT%H:%M:%S")
        .map(|t| (chrono::Local::now().naive_local() - t).num_seconds() as f64 / 3600.0)
        .unwrap_or(f64::MAX)
}

/// The cache copy removed, and why said in the recording's chain of custody.
fn remove(c: &rusqlite::Connection, asset: &Value, x: &Safe, why: &str) -> Result<String> {
    let path = PathBuf::from(s(&x.cached, "path"));
    if path.is_file() {
        std::fs::remove_file(&path).map_err(|e| anyhow!("the cache copy {} could not be cleared: {e}", path.display()))?;
    }
    let id = i(asset, "id").unwrap_or(0);
    db::exec(c, "UPDATE asset_copies SET status='cleared', at=? WHERE asset_id=? AND step=?", &[json!(db::now()), json!(id), json!(x.k)])?;
    let mut note = format!("safe on {} other step{}: {}", x.good.len(), if x.good.len() == 1 { "" } else { "s" }, x.good.join("; "));
    if !why.is_empty() {
        note = format!("{note}; {why}");
    }
    log(c, id, "cleared from the cache", Some(x.k), i(&x.cached, "location_id"), &path.to_string_lossy(), &s(asset, "hash_algo"), &s(asset, "hash"), true, &note)?;
    Ok(note)
}

/// Whether a recording's cache copy may go, and if so it goes. The cache step must be set
/// to clear and the recording must be safe elsewhere (see `safe`). The step can also ask
/// for the copy to be kept a while after it was cached (`keep_h`), or kept until the
/// cache is filling (`free_gb`: fewer than that many GB free on it). A cache that is
/// filling is cleared oldest first whatever the wait, because a full cache stops the next
/// card. What was decided is said either way.
pub fn clear_if_safe(c: &rusqlite::Connection, asset_id: i64) -> Result<Option<String>> {
    let asset = db::must(c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[asset["show_id"].clone()], "show")?;
    let Some((k, step)) = clearing_cache(c, &show)? else { return Ok(None) };
    if num(&step, "free_gb") > 0.0 {
        // which goes first depends on the others: the show's cache is looked at as a whole
        clear_all(c, i(&show, "id").unwrap_or(0))?;
        let gone = db::one(c, "SELECT 1 FROM asset_copies WHERE asset_id=? AND step=? AND status='cleared'", &[json!(asset_id), json!(k)])?.is_some();
        return Ok(gone.then(|| "cleared from the cache, which was filling".to_string()));
    }
    let x = match safe(c, &asset, &show, k)? {
        Ok(x) => x,
        Err(why) => return Ok(why),
    };
    if let Some(kind) = busy(c, i(&show, "id").unwrap_or(0))? {
        return Ok(Some(format!("safe, and kept in the cache until the {kind} work on this show is done")));
    }
    let keep = num(&step, "keep_h");
    if keep > 0.0 {
        let age = hours_since(&s(&x.cached, "at"));
        if age < keep {
            return Ok(Some(format!("safe, and kept in the cache for {keep} h after it was put there ({age:.1} h so far)")));
        }
        return remove(c, &asset, &x, &format!("kept {keep} h first")).map(Some);
    }
    remove(c, &asset, &x, "").map(Some)
}

/// Every recording of a show still in its cache, looked at again for clearing; how many
/// went. With `free_gb` set, those safe elsewhere go oldest first, only while the cache
/// has fewer than that many GB free.
pub fn clear_all(c: &rusqlite::Connection, show_id: i64) -> Result<usize> {
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let Some((k, step)) = clearing_cache(c, &show)? else { return Ok(0) };
    if busy(c, show_id)?.is_some() {
        return Ok(0);
    }
    let (keep, floor) = (num(&step, "keep_h"), num(&step, "free_gb"));
    let mut ready = Vec::new();
    for r in db::q(c, "SELECT a.* FROM asset_copies k JOIN assets a ON a.id=k.asset_id WHERE a.show_id=? AND k.step=? AND k.status='verified' ORDER BY k.at, a.id", &[json!(show_id), json!(k)])? {
        if let Ok(x) = safe(c, &r, &show, k)? {
            ready.push((r, x));
        }
    }
    let mut n = 0;
    for (asset, x) in ready {
        let why = if floor > 0.0 {
            let free = crate::push::free_bytes(Path::new(&s(&x.cached, "path")).parent().unwrap_or(Path::new("/"))).map(|b| b as f64 / 1e9);
            match free {
                Some(f) if f < floor => format!("the cache had {f:.1} GB free, under the {floor} GB it keeps"),
                // room enough, or it cannot be told: nothing more goes
                _ => break,
            }
        } else if keep > 0.0 {
            if hours_since(&s(&x.cached, "at")) < keep {
                continue;
            }
            format!("kept {keep} h first")
        } else {
            String::new()
        };
        remove(c, &asset, &x, &why)?;
        n += 1;
    }
    Ok(n)
}

/// Every show's cache looked at for clearing: what has waited long enough goes, and a
/// cache that is filling is cleared.
pub fn clear_every_show(c: &rusqlite::Connection) -> Result<usize> {
    let mut n = 0;
    for show in db::q(c, "SELECT id FROM shows WHERE cascade_id IS NOT NULL", &[])? {
        n += clear_all(c, i(&show, "id").unwrap_or(0))?;
    }
    Ok(n)
}

/// Bring a recording cleared from the cache back into it, from a proved copy, and prove it
/// against the card's hash.
pub fn fetch(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let (asset, copies) = {
        let c = ctx.db();
        (db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?,
         db::q(&c, "SELECT * FROM asset_copies WHERE asset_id=? ORDER BY step", &[json!(asset_id)])?)
    };
    let cleared = copies.iter().find(|r| s(r, "status") == "cleared").ok_or_else(|| anyhow!("{} has not been cleared from the cache", s(&asset, "file_name")))?;
    let dest = PathBuf::from(s(cleared, "path"));
    let (algo, card) = (s(&asset, "hash_algo"), s(&asset, "hash"));
    if card.is_empty() {
        bail!("there is no hash from the card to prove the copy brought back against");
    }
    let dir = dest.parent().ok_or_else(|| anyhow!("bad place"))?;
    std::fs::create_dir_all(dir)?;
    let mut tried = Vec::new();
    for r in copies.iter().filter(|r| s(r, "status") == "verified") {
        let from = s(r, "path");
        let tmp = dir.join(format!(".{}.wyvern-part", dest.file_name().unwrap_or_default().to_string_lossy()));
        let got = if Path::new(&from).is_file() {
            std::fs::copy(&from, &tmp).map(|_| ()).map_err(|e| anyhow!("{e}"))
        } else if from.contains(':') && !from.starts_with('/') {
            storage::rclone(&["copyto", &from, &tmp.to_string_lossy()]).map(|_| ())
        } else {
            continue;
        };
        let hash = got.and_then(|_| storage::stream(ctx, job.id, &tmp, None, &algo, &mut |_| {}));
        match hash {
            Ok(h) if h == card => {
                let _ = filetime::set_file_mtime(&tmp, filetime::FileTime::from_unix_time(i(&asset, "mtime").unwrap_or(0), 0));
                std::fs::rename(&tmp, &dest)?;
                let c = ctx.db();
                db::exec(&c, "UPDATE asset_copies SET status='verified', method='checksum', hash=?, error=NULL, at=? WHERE asset_id=? AND step=?", &[json!(card), json!(db::now()), json!(asset_id), cleared["step"].clone()])?;
                log(&c, asset_id, "brought back into the cache, matched the card", i(cleared, "step").map(|k| k as usize), i(cleared, "location_id"), &dest.to_string_lossy(), &algo, &card, true, &format!("from {from}"))?;
                return Ok(());
            }
            Ok(h) => {
                let _ = std::fs::remove_file(&tmp);
                log(&ctx.db(), asset_id, "a copy did not match the card", i(r, "step").map(|k| k as usize), i(r, "location_id"), &from, &algo, &h, false, "not brought back from it")?;
                tried.push(format!("{from}: does not match the card"));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                tried.push(format!("{from}: {e}"));
            }
        }
    }
    bail!("{} could not be brought back: {}", s(&asset, "file_name"), if tried.is_empty() { "there is no proved copy to bring it from".to_string() } else { tried.join("; ") })
}

/// One file to send up: where it is here, where it goes under the show's folder there.
#[derive(Clone, Debug)]
struct Item {
    local: PathBuf,
    rel: String,
    size: u64,
    mtime: i64,
    asset: Option<Value>,
    /// sent with the first pass: proxies, and whatever has no proxy
    first: bool,
}

/// What a show's folder here holds that Wyvern made (sound, editor's folders, finished
/// files, reports, proxies): everything that is not a recording's own copy, is not being
/// written, and has not changed for a while.
fn made_files(root: &Path, skip: &HashSet<String>, quiet: Duration) -> Vec<(PathBuf, String, u64, i64)> {
    let mut out = Vec::new();
    let mut todo = vec![root.to_path_buf()];
    let now = std::time::SystemTime::now();
    while let Some(dir) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name.contains(".wyvern-part") || name.contains("wyvern-corrupt") || name.contains(".part.") {
                continue;
            }
            let p = e.path();
            let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
            if md.is_dir() {
                todo.push(p);
                continue;
            }
            if !md.is_file() {
                continue;
            }
            let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
            if skip.contains(&rel) {
                continue;
            }
            let changed = md.modified().ok();
            if changed.and_then(|t| now.duration_since(t).ok()).map(|age| age < quiet).unwrap_or(false) {
                continue;
            }
            let mtime = changed.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            out.push((p, rel, md.len(), mtime));
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

/// The hash a remote keeps, best first, that rclone can also take of a file here.
const HASHES: &[&str] = &["sha1", "md5", "sha256", "quickxor", "dropbox", "crc32", "whirlpool", "hidrive", "mailru", "blake3", "xxh3", "xxh128"];

/// Send up to a remote step what it lacks, in the step's order, then prove it there.
pub fn upload(ctx: &Ctx, job: &Job) -> Result<()> {
    let n = job.ref_id.ok_or_else(|| anyhow!("no step"))? as usize;
    let out_label;
    let res = (|| -> Result<Value> {
        let (show, step, loc, root, items, held) = {
            let c = ctx.db();
            let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
            let steps = storage::cascade_steps(&c, &show)?;
            let (step, loc) = steps.get(n).cloned().ok_or_else(|| anyhow!("the cascade has no step {}", n + 1))?;
            let loc = loc.ok_or_else(|| anyhow!("step {}: storage location missing", n + 1))?;
            let Root::Rclone(remote) = storage::root_of(&loc) else { bail!("step {} is not an rclone remote", n + 1) };
            let root = storage::work_root(&c, &show)?;
            let (items, held) = plan(&c, &show, n, &step, &loc, root.as_deref())?;
            (show, step, loc, (remote, root), items, held)
        };
        let (remote, work) = root;
        let dest = format!("{remote}/{}", s(&show, "folder_name"));
        let mode = step_opt(&step, "mode").and_then(|v| v.as_str()).unwrap_or("all").to_string();
        let mut detail = json!({"location": s(&loc, "name"), "mode": mode, "dest": dest, "held": held, "passes": [], "sent": 0, "proved": 0, "by_size": 0, "failed": []});
        if items.is_empty() {
            return Ok(detail);
        }
        // room on the remote first, where it says
        let total: u64 = items.iter().map(|x| x.size).sum();
        if let Some(free) = storage::rclone(&["about", &format!("{remote}/"), "--json"]).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["free"].as_u64()) {
            if let Some(words) = crate::push::too_big(total, free, &s(&loc, "name")) {
                bail!("{words} Make room there, or send less to it.");
            }
        }
        let stamp = db::now().replace([':', 'T'], "-");
        let aside = format!("{remote}/.wyvern-replaced/{}/{stamp}", s(&show, "folder_name"));
        let passes: Vec<Vec<Item>> = {
            let (a, b): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|x| x.first);
            [a, b].into_iter().filter(|p| !p.is_empty()).collect()
        };
        let total = total.max(1);
        let mut sent_bytes = 0u64;
        for (k, pass) in passes.iter().enumerate() {
            detail["passes"].as_array_mut().unwrap().push(json!(pass.iter().map(|x| x.rel.clone()).collect::<Vec<_>>()));
            let base = sent_bytes;
            let words = if passes.len() > 1 && k == 0 { "proxies and what has no proxy" } else if passes.len() > 1 { "originals" } else { "files" };
            let mut say = |b: u64| {
                jobs::progress(ctx, job.id, (base + b) as f64 / total as f64, &format!("{} {words} → {}", pass.len(), s(&loc, "name")));
                !ctx.cancelled(job.id)
            };
            send(pass, work.as_deref(), &dest, &aside, step_opt(&step, "bwlimit").and_then(|v| v.as_str()).unwrap_or(""), &mut say)?;
            sent_bytes += pass.iter().map(|x| x.size).sum::<u64>();
            detail["sent"] = json!(detail["sent"].as_u64().unwrap_or(0) + pass.len() as u64);
            prove(ctx, job.id, &show, n, &loc, pass, &dest, step_opt(&step, "read_back").map(|v| v.as_bool() != Some(false)).unwrap_or(true), &mut detail)?;
        }
        Ok(detail)
    })();
    {
        let c = ctx.db();
        // a standard changed, or clearing turned on, since the copies were proved: look again
        if res.is_ok() {
            clear_all(&c, job.show_id)?;
        }
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
        let loc_name = storage::cascade_steps(&c, &show)?.get(n).and_then(|(_, l)| l.clone()).map(|l| s(&l, "name")).unwrap_or_default();
        out_label = format!("step {} {loc_name}", n + 1);
        match &res {
            Ok(d) => {
                let failed = d["failed"].as_array().map(|a| a.len()).unwrap_or(0);
                crate::finish::put_output(&c, job.show_id, None, None, "upload", &out_label, None, if failed > 0 { "failed" } else { "done" }, (failed > 0).then(|| format!("{failed} file(s) did not match on {loc_name}")).as_deref(), d.clone())?;
            }
            Err(e) => {
                crate::finish::put_output(&c, job.show_id, None, None, "upload", &out_label, None, "failed", Some(&e.to_string()), json!({}))?;
            }
        }
    }
    res.map(|_| ())
}

/// What a remote step lacks, and what it is not sent.
fn plan(c: &rusqlite::Connection, show: &Value, n: usize, step: &Value, loc: &Value, work: Option<&Path>) -> Result<(Vec<Item>, Vec<Value>)> {
    let mode = step_opt(step, "mode").and_then(|v| v.as_str()).unwrap_or("all");
    let quiet = Duration::from_secs_f64(step_opt(step, "quiet_s").and_then(|v| v.as_f64()).unwrap_or(120.0).max(0.0));
    let assets = db::q(c, "SELECT * FROM assets WHERE show_id=? AND IFNULL(dest_rel,'')<>'' AND status IN ('copied','verified') ORDER BY id", &[show["id"].clone()])?;
    // proxies made for editing, by the recording they are of
    let proxies: HashMap<i64, String> = db::q(c, "SELECT t.asset_id, t.out_path FROM transcodes t JOIN transcode_presets p ON p.id=t.preset_id WHERE p.proxy=1 AND t.status='done' AND p.show_id=?", &[show["id"].clone()])?
        .into_iter()
        .filter(|r| Path::new(&s(r, "out_path")).is_file())
        .filter_map(|r| Some((i(&r, "asset_id")?, s(&r, "out_path"))))
        .collect();
    let mut items = Vec::new();
    let mut held = Vec::new();
    let mut skip: HashSet<String> = HashSet::new();
    for a in &assets {
        let rel = s(a, "dest_rel");
        skip.insert(rel.clone());
        let id = i(a, "id").unwrap_or(0);
        let here = db::one(c, "SELECT status FROM asset_copies WHERE asset_id=? AND step=?", &[json!(id), json!(n)])?;
        if here.as_ref().map(|r| s(r, "status") == "verified").unwrap_or(false) {
            continue;
        }
        let Some(local) = storage::readable(c, a)? else {
            held.push(json!({"rel": rel, "why": "no copy of it can be read on this computer: bring it back first"}));
            continue;
        };
        let original = s(a, "kind") == "video";
        if original && mode == "proxies_only" {
            held.push(json!({"rel": rel, "why": if proxies.contains_key(&id) { "an original: this step is sent proxies only" } else { "an original with no proxy yet: this step is sent proxies only" }}));
            continue;
        }
        items.push(Item { local, rel, size: i(a, "size").unwrap_or(0) as u64, mtime: i(a, "mtime").unwrap_or(0), asset: Some(a.clone()), first: !original || mode == "all" });
    }
    if step_opt(step, "made").map(|v| v.as_bool() != Some(false)).unwrap_or(true) {
        if let Some(root) = work {
            // folders of clones of the recordings (the editor's folders, the one copy) and
            // updates for drives: sending them would send the originals again
            let mut apart: Vec<String> = Vec::new();
            for (sec, key, or) in [("handoff", "folder", "07_HANDOFF"), ("backup", "folder", "08_BACKUP"), ("deliver", "updates", "09_UPDATES")] {
                let v = s(&crate::finish::section(show, sec), key);
                let v = if v.trim().is_empty() { or.to_string() } else { v };
                if let Some(top) = v.split('/').find(|p| !p.is_empty() && !p.contains('{')) {
                    apart.push(format!("{top}/"));
                }
            }
            let sent: HashMap<String, (i64, i64)> = db::q(c, "SELECT rel, size, mtime FROM uploads WHERE show_id=? AND location_id=? AND status='verified'", &[show["id"].clone(), loc["id"].clone()])?
                .into_iter()
                .map(|r| (s(&r, "rel"), (i(&r, "size").unwrap_or(-1), i(&r, "mtime").unwrap_or(-1))))
                .collect();
            for (local, rel, size, mtime) in made_files(root, &skip, quiet) {
                if apart.iter().any(|a| rel.starts_with(a.as_str())) || sent.get(&rel) == Some(&(size as i64, mtime)) {
                    continue;
                }
                // made picture (a split piece, a render) weighs what an original does; a proxy does not
                let picture = !rel.contains("/Proxy/") && matches!(rel.rsplit('.').next().map(|e| e.to_ascii_lowercase()).as_deref(), Some("mov" | "mp4" | "mxf" | "mkv" | "m4v" | "braw" | "r3d"));
                if picture && mode == "proxies_only" {
                    held.push(json!({"rel": rel, "why": "picture made here: this step is sent proxies only"}));
                    continue;
                }
                items.push(Item { local, rel, size, mtime, asset: None, first: !picture || mode == "all" });
            }
        }
    }
    Ok((items, held))
}

/// Run rclone to send a pass: files under the show's folder here as one list, anything
/// else one by one. What a file replaces there is moved aside, never written over.
fn send(pass: &[Item], work: Option<&Path>, dest: &str, aside: &str, bwlimit: &str, say: &mut dyn FnMut(u64) -> bool) -> Result<()> {
    let (under, apart): (Vec<&Item>, Vec<&Item>) = pass.iter().partition(|x| work.map(|w| x.local == w.join(&x.rel)).unwrap_or(false));
    let mut common = vec!["--backup-dir".to_string(), aside.to_string(), "--use-json-log".into(), "--stats".into(), "1s".into(), "-v".into()];
    if !bwlimit.trim().is_empty() {
        common.extend(["--bwlimit".to_string(), bwlimit.trim().to_string()]);
    }
    if let (Some(w), false) = (work, under.is_empty()) {
        let list = std::env::temp_dir().join(format!("wyvern-send-{}-{}.txt", std::process::id(), rand_tag()));
        std::fs::write(&list, under.iter().map(|x| x.rel.as_str()).collect::<Vec<_>>().join("\n"))?;
        let mut args = vec!["copy".to_string(), w.to_string_lossy().to_string(), dest.to_string(), "--files-from-raw".into(), list.to_string_lossy().to_string()];
        args.extend(common.clone());
        let r = run_rclone(&args, say);
        let _ = std::fs::remove_file(&list);
        r?;
    }
    for x in apart {
        let mut args = vec!["copyto".to_string(), x.local.to_string_lossy().to_string(), format!("{dest}/{}", x.rel)];
        args.extend(common.clone());
        run_rclone(&args, say)?;
    }
    Ok(())
}

fn rand_tag() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

/// rclone, saying how far it has got from its own figures as it goes, and stopped if asked.
fn run_rclone(args: &[String], say: &mut dyn FnMut(u64) -> bool) -> Result<()> {
    let mut child = crate::tool_cmd("rclone")?.args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn()?;
    let err = child.stderr.take().ok_or_else(|| anyhow!("rclone gave no output"))?;
    let mut last_error = String::new();
    for line in BufReader::new(err).lines().map_while(Result::ok) {
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            if let Some(b) = v["stats"]["bytes"].as_u64() {
                if !say(b) {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("cancelled");
                }
            }
            if s(&v, "level") == "error" {
                last_error = s(&v, "msg");
            }
        } else if !line.trim().is_empty() {
            last_error = line;
        }
    }
    let st = child.wait()?;
    if !st.success() {
        bail!("rclone: {}", if last_error.is_empty() { "failed".to_string() } else { last_error });
    }
    Ok(())
}

/// Whether a recording's copy here is still the one the card gave: hashed again, from the
/// disk, with the card's own hash, before the remote is compared with it. Without a hash
/// from the card, its size. `None` when it is; why not, when it is not.
fn still_the_card(ctx: &Ctx, job: i64, x: &Item) -> Option<String> {
    let a = x.asset.as_ref()?;
    let (algo, card) = (s(a, "hash_algo"), s(a, "hash"));
    if card.is_empty() || algo.is_empty() {
        let size = std::fs::metadata(&x.local).map(|m| m.len()).ok();
        return (size != Some(i(a, "size").unwrap_or(-1) as u64)).then(|| "the copy here is no longer the size the card was".to_string());
    }
    match storage::stream(ctx, job, &x.local, None, &algo, &mut |_| {}) {
        Ok(h) if h == card => None,
        Ok(_) => Some(format!("the copy here no longer matches the card's {algo}")),
        Err(e) => Some(format!("the copy here could not be read to check it against the card: {e}")),
    }
}

/// List what was sent, with the remote's own hash, and compare each with the same hash
/// taken here; a recording is first hashed again with the card's hash.
#[allow(clippy::too_many_arguments)]
fn prove(ctx: &Ctx, job: i64, show: &Value, n: usize, loc: &Value, pass: &[Item], dest: &str, read_back: bool, detail: &mut Value) -> Result<()> {
    let list = std::env::temp_dir().join(format!("wyvern-prove-{}-{}.txt", std::process::id(), rand_tag()));
    std::fs::write(&list, pass.iter().map(|x| x.rel.as_str()).collect::<Vec<_>>().join("\n"))?;
    let listed: Result<Vec<Value>> = storage::rclone(&["lsjson", dest, "--files-from-raw", &list.to_string_lossy(), "--hash", "--files-only", "-R"]).and_then(|t| Ok(serde_json::from_str(&t)?));
    let listed = match listed {
        Ok(l) => l,
        Err(e) => {
            let _ = std::fs::remove_file(&list);
            return Err(e);
        }
    };
    let there: HashMap<String, &Value> = listed.iter().map(|v| (s(v, "Path"), v)).collect();
    let kind = listed.iter().find_map(|v| v["Hashes"].as_object().and_then(|h| HASHES.iter().find(|t| h.get(**t).and_then(|x| x.as_str()).map(|x| !x.is_empty()).unwrap_or(false)))).map(|t| t.to_string());
    // A remote that keeps no hash (an SMB share, an SFTP server without a shell, an
    // encrypted remote): every file is read back from it and hashed here, as a copy to
    // a drive is. It costs a second transfer; a step can turn it off and be checked by size.
    let read: Option<HashMap<String, String>> = if kind.is_none() && read_back && !there.is_empty() {
        jobs::progress(ctx, job, 1.0, &format!("reading {} file(s) back from {} to check them", there.len(), s(loc, "name")));
        let got = storage::rclone(&["hashsum", "sha1", "--download", dest, "--files-from-raw", &list.to_string_lossy()]);
        Some(got.map(|o| o.lines().filter_map(|l| l.split_once("  ").map(|(h, p)| (p.to_string(), h.trim().to_string()))).collect()).unwrap_or_default())
    } else {
        None
    };
    let _ = std::fs::remove_file(&list);
    for x in pass {
        let item = there.get(&x.rel);
        let size_ok = item.and_then(|v| v["Size"].as_u64()) == Some(x.size);
        // the same hash, taken here
        let mut words = String::new();
        let (status, method, hash) = match (item, size_ok, &kind) {
            (None, _, _) => ("failed", String::new(), String::new()),
            (Some(_), false, _) => ("failed", String::new(), String::new()),
            (Some(v), true, Some(t)) => {
                let remote = v["Hashes"][t.as_str()].as_str().unwrap_or("").to_string();
                if let Some(why) = still_the_card(ctx, job, x) {
                    words = why;
                    ("failed", String::new(), String::new())
                } else {
                    let here = storage::rclone(&["hashsum", t, &x.local.to_string_lossy()]).map(|o| o.split_whitespace().next().unwrap_or("").to_string()).unwrap_or_default();
                    if !here.is_empty() && here.eq_ignore_ascii_case(&remote) {
                        ("verified", format!("checksum:{t}"), format!("{t}:{remote}"))
                    } else {
                        words = format!("{t} there is not the {t} here");
                        ("failed", String::new(), String::new())
                    }
                }
            }
            (Some(_), true, None) => match read.as_ref().map(|r| r.get(&x.rel).cloned().unwrap_or_default()) {
                None => ("copied", "size".to_string(), String::new()),
                Some(back) => {
                    let held = still_the_card(ctx, job, x);
                    let here = storage::rclone(&["hashsum", "sha1", &x.local.to_string_lossy()]).map(|o| o.split_whitespace().next().unwrap_or("").to_string()).unwrap_or_default();
                    if let Some(why) = held {
                        words = why;
                        ("failed", String::new(), String::new())
                    } else if back.is_empty() {
                        words = "it could not be read back".into();
                        ("failed", String::new(), String::new())
                    } else if !here.is_empty() && here.eq_ignore_ascii_case(&back) {
                        ("verified", "checksum:sha1-read-back".to_string(), format!("sha1:{back}"))
                    } else {
                        words = "read back, it is not the file sent".into();
                        ("failed", String::new(), String::new())
                    }
                }
            },
        };
        let at = format!("{dest}/{}", x.rel);
        let c = ctx.db();
        match status {
            "verified" => detail["proved"] = json!(detail["proved"].as_u64().unwrap_or(0) + 1),
            "copied" => detail["by_size"] = json!(detail["by_size"].as_u64().unwrap_or(0) + 1),
            _ => detail["failed"].as_array_mut().unwrap().push(json!({"rel": x.rel, "why": if words.is_empty() { "not there at its size after sending".to_string() } else { words.clone() }})),
        }
        match &x.asset {
            Some(a) => {
                let id = i(a, "id").unwrap_or(0);
                db::exec(
                    &c,
                    "INSERT INTO asset_copies (asset_id, step, location_id, path, rel, status, method, hash, error, at) VALUES (?,?,?,?,?,?,?,?,?,?)
                     ON CONFLICT(asset_id, step) DO UPDATE SET location_id=excluded.location_id, path=excluded.path, rel=excluded.rel,
                       status=excluded.status, method=excluded.method, hash=excluded.hash, error=excluded.error, at=excluded.at",
                    &[json!(id), json!(n), loc["id"].clone(), json!(at), json!(x.rel), json!(status), json!(method), json!(hash), json!((status == "failed").then(|| words.clone())), json!(db::now())],
                )?;
                let (algo, h) = hash.split_once(':').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or_default();
                let event = match status {
                    "verified" if method.ends_with("read-back") => "sent up, read back, and its sha1 matched the copy that matched the card",
                    "verified" => "sent up; the remote's hash matched the copy that matched the card",
                    "copied" => "sent up; the remote keeps no hash, checked by size",
                    _ => "sent up and did not match",
                };
                log(&c, id, event, Some(n), i(loc, "id"), &at, &algo, &h, status != "failed", &words)?;
                if status == "verified" {
                    clear_if_safe(&c, id)?;
                }
            }
            None => {
                db::exec(
                    &c,
                    "INSERT INTO uploads (show_id, location_id, rel, size, mtime, algo, hash, status, at) VALUES (?,?,?,?,?,?,?,?,?)
                     ON CONFLICT(show_id, location_id, rel) DO UPDATE SET size=excluded.size, mtime=excluded.mtime, algo=excluded.algo, hash=excluded.hash, status=excluded.status, at=excluded.at",
                    &[show["id"].clone(), loc["id"].clone(), json!(x.rel), json!(x.size), json!(x.mtime), json!(hash.split(':').next().unwrap_or("")), json!(hash.split_once(':').map(|h| h.1).unwrap_or("")), json!(if status == "failed" { "failed" } else { "verified" }), json!(db::now())],
                )?;
            }
        }
    }
    Ok(())
}

/// Every few minutes, each show with a remote step is sent what it lacks (what Wyvern
/// makes turns up there without anyone asking), and each cache is looked at for clearing:
/// what has been kept long enough goes, and a cache that is filling is cleared.
pub fn start_sender(ctx: Arc<Ctx>) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(300));
        let _ = queue_all(&ctx.db());
        let _ = clear_every_show(&ctx.db());
    });
}

/// An upload queued for every remote step of every show that has one.
pub fn queue_all(c: &rusqlite::Connection) -> Result<usize> {
    let mut n = 0;
    for show in db::q(c, "SELECT * FROM shows WHERE cascade_id IS NOT NULL", &[])? {
        for (k, (_, loc)) in storage::cascade_steps(c, &show)?.iter().enumerate() {
            if let Some(l) = loc.as_ref().filter(|l| i(l, "enabled") != Some(0) && matches!(storage::root_of(l), Root::Rclone(_))) {
                jobs::enqueue(c, "upload", i(&show, "id").unwrap_or(0), None, None, Some(k as i64), &format!("send up to {}", s(l, "name")))?;
                n += 1;
            }
        }
    }
    Ok(n)
}

use crate::api::{R, S};

pub fn routes() -> Router<Arc<Ctx>> {
    Router::new()
        .route("/api/assets/{id}/custody", get(custody))
        .route("/api/assets/{id}/fetch", post(fetch_queue))
        .route("/api/shows/{id}/uploads", get(uploads).post(uploads_queue))
}

async fn custody(State(c): S, P(id): P<i64>) -> R {
    let conn = c.db();
    let rows = db::q(&conn, "SELECT k.*, l.name AS location FROM custody k LEFT JOIN storage_locations l ON l.id=k.location_id WHERE k.asset_id=? ORDER BY k.id", &[json!(id)])?;
    let copies = db::q(&conn, "SELECT k.*, l.name AS location FROM asset_copies k LEFT JOIN storage_locations l ON l.id=k.location_id WHERE k.asset_id=? ORDER BY k.step", &[json!(id)])?;
    Ok(Json(json!({"chain": rows, "copies": copies})))
}

async fn fetch_queue(State(c): S, P(id): P<i64>) -> R {
    let conn = c.db();
    let a = db::must(&conn, "SELECT * FROM assets WHERE id=?", &[json!(id)], "recording")?;
    let job = jobs::enqueue(&conn, "fetch", i(&a, "show_id").unwrap_or(0), Some(id), None, None, &format!("bring {} back into the cache", s(&a, "file_name")))?;
    Ok(Json(json!({"job": job})))
}

/// Each remote step of the show: what it has of the recordings, what was last sent, and
/// whether a send is under way.
async fn uploads(State(c): S, P(id): P<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let mut out = Vec::new();
    for (k, (step, loc)) in storage::cascade_steps(&conn, &show)?.iter().enumerate() {
        let Some(loc) = loc else { continue };
        let remote = matches!(storage::root_of(loc), Root::Rclone(_));
        let counts = db::one(&conn, "SELECT COUNT(*) n, COALESCE(SUM(k.status='verified'),0) proved, COALESCE(SUM(k.status='copied'),0) by_size, COALESCE(SUM(k.status='failed'),0) failed, COALESCE(SUM(k.status='waiting'),0) waiting, COALESCE(SUM(k.status='cleared'),0) cleared FROM asset_copies k JOIN assets a ON a.id=k.asset_id WHERE a.show_id=? AND k.step=?", &[json!(id), json!(k)])?;
        let made = db::one(&conn, "SELECT COUNT(*) n, COALESCE(SUM(size),0) bytes FROM uploads WHERE show_id=? AND location_id=? AND status='verified'", &[json!(id), loc["id"].clone()])?;
        let last = db::one(&conn, "SELECT status, error, detail, at FROM outputs WHERE show_id=? AND kind='upload' AND label LIKE ? ORDER BY id DESC", &[json!(id), json!(format!("step {} %", k + 1))])?;
        let running = db::one(&conn, "SELECT id, status, progress, message FROM jobs WHERE show_id=? AND kind IN ('upload','onward') AND ref_id=? AND status IN ('queued','running') ORDER BY status DESC LIMIT 1", &[json!(id), json!(k)])?;
        out.push(json!({"step": k, "location": loc, "remote": remote, "options": step, "recordings": counts, "made": made, "last": last, "job": running}));
    }
    Ok(Json(json!({"steps": out})))
}

async fn uploads_queue(State(c): S, P(id): P<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let mut n = 0;
    for (k, (_, loc)) in storage::cascade_steps(&conn, &show)?.iter().enumerate() {
        if let Some(l) = loc.as_ref().filter(|l| matches!(storage::root_of(l), Root::Rclone(_))) {
            jobs::enqueue(&conn, "upload", id, None, None, Some(k as i64), &format!("send up to {}", s(l, "name")))?;
            n += 1;
        }
    }
    Ok(Json(json!({"queued": n})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// rclone here reads a config of its own, empty: tests only ever use `:local:` remotes.
    fn own_rclone(dir: &Path) {
        let cfg = dir.join("rclone.conf");
        std::fs::write(&cfg, "").unwrap();
        std::env::set_var("RCLONE_CONFIG", &cfg);
    }

    struct Set {
        dir: PathBuf,
        ctx: Arc<Ctx>,
        cache: PathBuf,
        nas: PathBuf,
        cloud: PathBuf,
    }

    /// A show whose cascade is a cache here, a NAS, and a cloud service; two copies besides
    /// the cache, checked by checksum. One camera recording, one sound recording.
    fn set(name: &str, mode: &str, clear: bool, verify: &str) -> Set {
        let dir = std::env::temp_dir().join(format!("wyvern-offshoot-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        own_rclone(&dir.join("cfg").tap_mk());
        let (card, cache, nas, cloud) = (dir.join("card"), dir.join("cache"), dir.join("nas"), dir.join("cloud"));
        for d in [&card, &cache, &nas, &cloud] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(card.join("CAM_0001.mp4"), vec![3u8; 2 << 20]).unwrap();
        std::fs::write(card.join("DESK_0001.wav"), vec![5u8; 1 << 20]).unwrap();
        let conn = db::open(&dir.join("t.db")).unwrap();
        conn.execute("INSERT INTO storage_locations (id, name, kind, path, enabled) VALUES (1, 'Fast SSD', 'local', ?, 1)", [cache.to_string_lossy()]).unwrap();
        conn.execute("INSERT INTO storage_locations (id, name, kind, path, enabled) VALUES (2, 'NAS', 'nas', ?, 1)", [nas.to_string_lossy()]).unwrap();
        conn.execute("INSERT INTO storage_locations (id, name, kind, path, enabled) VALUES (3, 'Drive', 'cloud', ?, 1)", [format!(":local:{}", cloud.display())]).unwrap();
        let steps = json!([
            {"location_id": 1, "cache": true, "clear": clear},
            {"location_id": 2, "source": "previous"},
            {"location_id": 3, "mode": mode, "quiet_s": 0}
        ]);
        conn.execute("INSERT INTO cascades (id, name, steps) VALUES (1, 'Cache, NAS, cloud', ?)", [steps.to_string()]).unwrap();
        conn.execute("INSERT INTO storage_standards (id, name, copies, verify, algo) VALUES (9, 'Two besides', 2, ?, 'xxh64')", [verify]).unwrap();
        conn.execute("INSERT INTO shows (id, name, folder_name, cascade_id, standard_id, auto_inspect) VALUES (1, 'S', 'show', 1, 9, 0)", []).unwrap();
        for (id, f, kind, size) in [(1, "CAM_0001.mp4", "video", 2i64 << 20), (2, "DESK_0001.wav", "audio", 1 << 20)] {
            conn.execute(
                "INSERT INTO assets (id, show_id, source_path, rel_path, file_name, size, mtime, kind, status, dest_rel, created_at) VALUES (?, 1, ?, ?, ?, ?, 1765000000, ?, 'scanned', ?, '')",
                rusqlite::params![id, card.join(f).to_string_lossy(), f, f, size, kind, format!("01_INGEST/Day1/RoomA/{f}")],
            )
            .unwrap();
        }
        let ctx = Arc::new(Ctx { db: Mutex::new(conn), data_dir: dir.clone(), cancels: Mutex::new(Default::default()) });
        Set { dir, ctx, cache, nas, cloud }
    }

    trait Mk {
        fn tap_mk(self) -> Self;
    }
    impl Mk for PathBuf {
        fn tap_mk(self) -> Self {
            std::fs::create_dir_all(&self).unwrap();
            self
        }
    }

    fn run(x: &Set, kind: &str, asset: Option<i64>, step: Option<i64>) -> Result<()> {
        let id = jobs::enqueue(&x.ctx.db(), kind, 1, asset, None, step, kind).unwrap();
        x.ctx.db().execute("UPDATE jobs SET status='running' WHERE id=?", [id]).unwrap();
        let job = Job { id, kind: kind.into(), show_id: 1, asset_id: asset, offload_id: None, ref_id: step };
        let r = match kind {
            "copy" => storage::copy_asset(&x.ctx, &job),
            "onward" => onward(&x.ctx, &job),
            "upload" => upload(&x.ctx, &job),
            "fetch" => fetch(&x.ctx, &job),
            _ => unreachable!(),
        };
        x.ctx.db().execute("UPDATE jobs SET status='done' WHERE id=?", [id]).unwrap();
        r
    }

    fn copy(x: &Set, asset: i64, step: i64) -> Value {
        db::must(&x.ctx.db(), "SELECT * FROM asset_copies WHERE asset_id=? AND step=?", &[json!(asset), json!(step)], "copy").unwrap()
    }

    fn chain(x: &Set, asset: i64) -> Vec<String> {
        db::q(&x.ctx.db(), "SELECT event FROM custody WHERE asset_id=? ORDER BY id", &[json!(asset)]).unwrap().iter().map(|r| s(r, "event")).collect()
    }

    /// A proxy of the camera recording, made where the proxy preset puts it.
    fn proxy(x: &Set) -> PathBuf {
        let c = x.ctx.db();
        c.execute("INSERT INTO transcode_presets (id, show_id, name, args, ext, folder_template, name_template, proxy) VALUES (5, 1, 'Proxy', '', 'mov', '{filed}/Proxy', '{stem}', 1)", []).unwrap();
        let a = db::must(&c, "SELECT * FROM assets WHERE id=1", &[], "recording").unwrap();
        let show = db::must(&c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap();
        let preset = db::must(&c, "SELECT * FROM transcode_presets WHERE id=5", &[], "preset").unwrap();
        let rel = crate::scheme::transcode_rel(&c, &a, &show, &preset).unwrap();
        assert_eq!(rel, "01_INGEST/Day1/RoomA/Proxy/CAM_0001.mov", "a proxy goes in a Proxy folder beside its recording");
        let p = x.cache.join("show").join(&rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, vec![9u8; 64 << 10]).unwrap();
        c.execute("INSERT INTO transcodes (asset_id, preset_id, status, out_path) VALUES (1, 5, 'done', ?)", [p.to_string_lossy()]).unwrap();
        p
    }

    #[test]
    fn the_card_goes_to_the_cache_and_the_rest_follows_from_it() {
        let x = set("cascade", "proxies_first", true, "checksum");
        run(&x, "copy", Some(1), None).unwrap();
        run(&x, "copy", Some(2), None).unwrap();
        // the card job wrote only the cache, proved; the NAS and the cloud wait their turn
        assert_eq!(s(&copy(&x, 1, 0), "status"), "verified");
        assert_eq!(s(&copy(&x, 1, 1), "status"), "waiting");
        assert_eq!(s(&copy(&x, 1, 2), "status"), "waiting");
        assert!(!x.nas.join("show").exists(), "the NAS is not written while the card is read");
        let queued: Vec<String> = db::q(&x.ctx.db(), "SELECT kind FROM jobs WHERE status='queued' ORDER BY id", &[]).unwrap().iter().map(|r| s(r, "kind")).collect();
        assert_eq!(queued, ["onward", "upload", "onward"], "one onward copy a recording, one upload for the step");

        // the onward copy is made from the cache and held to the card's hash
        std::fs::remove_dir_all(x.dir.join("card")).unwrap();
        run(&x, "onward", Some(1), Some(1)).unwrap();
        run(&x, "onward", Some(2), Some(1)).unwrap();
        let card = s(&db::must(&x.ctx.db(), "SELECT hash FROM assets WHERE id=1", &[], "a").unwrap(), "hash");
        assert_eq!(s(&copy(&x, 1, 1), "hash"), card);
        assert_eq!(s(&copy(&x, 1, 1), "method"), "checksum");
        // one copy besides the cache is not two: the cache stays
        assert_eq!(s(&copy(&x, 1, 0), "status"), "verified");
        assert!(x.cache.join("show/01_INGEST/Day1/RoomA/CAM_0001.mp4").is_file());

        // proxies and what has no proxy go up first, the camera original after
        let px = proxy(&x);
        std::fs::write(x.cache.join("show/report.pdf"), b"a report").unwrap();
        run(&x, "upload", None, Some(2)).unwrap();
        let out = db::must(&x.ctx.db(), "SELECT * FROM outputs WHERE kind='upload'", &[], "output").unwrap();
        let passes = out["detail"]["passes"].clone();
        let first: Vec<&str> = passes[0].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert!(first.contains(&"01_INGEST/Day1/RoomA/DESK_0001.wav") && first.contains(&"01_INGEST/Day1/RoomA/Proxy/CAM_0001.mov") && first.contains(&"report.pdf"), "{passes}");
        assert_eq!(passes[1], json!(["01_INGEST/Day1/RoomA/CAM_0001.mp4"]), "{passes}");
        assert!(x.cloud.join("show/01_INGEST/Day1/RoomA/Proxy/CAM_0001.mov").is_file());
        assert_eq!(std::fs::read(x.cloud.join("show/01_INGEST/Day1/RoomA/CAM_0001.mp4")).unwrap().len(), 2 << 20);
        assert_eq!(s(&copy(&x, 1, 2), "method"), "checksum:sha1", "proved by the remote's own hash");

        // two proved copies besides the cache: now, and only now, the cache copy goes
        assert_eq!(s(&copy(&x, 1, 0), "status"), "cleared");
        assert!(!x.cache.join("show/01_INGEST/Day1/RoomA/CAM_0001.mp4").exists());
        assert!(px.is_file(), "what Wyvern made stays in the cache");
        let c1 = chain(&x, 1);
        assert_eq!(c1.first().map(String::as_str), Some("read from the card"), "{c1:?}");
        assert!(c1.iter().any(|e| e == "cleared from the cache"), "{c1:?}");
        assert_eq!(c1.last().map(String::as_str), Some("cleared from the cache"), "{c1:?}");

        // and it can be brought back, proved against the card
        run(&x, "fetch", Some(1), None).unwrap();
        assert_eq!(s(&copy(&x, 1, 0), "status"), "verified");
        assert_eq!(std::fs::read(x.cache.join("show/01_INGEST/Day1/RoomA/CAM_0001.mp4")).unwrap(), vec![3u8; 2 << 20]);
        assert_eq!(chain(&x, 1).last().map(String::as_str), Some("brought back into the cache, matched the card"));

        // a second send sends nothing it has already proved
        run(&x, "upload", None, Some(2)).unwrap();
        let out = db::must(&x.ctx.db(), "SELECT * FROM outputs WHERE kind='upload'", &[], "output").unwrap();
        assert_eq!(out["detail"]["sent"], json!(0), "{out}");
    }

    #[test]
    fn proxies_only_leaves_the_originals_here() {
        let x = set("proxies", "proxies_only", false, "checksum");
        run(&x, "copy", Some(1), None).unwrap();
        run(&x, "copy", Some(2), None).unwrap();
        proxy(&x);
        run(&x, "upload", None, Some(2)).unwrap();
        assert!(x.cloud.join("show/01_INGEST/Day1/RoomA/Proxy/CAM_0001.mov").is_file());
        assert!(x.cloud.join("show/01_INGEST/Day1/RoomA/DESK_0001.wav").is_file(), "sound has no proxy: it goes as it is");
        assert!(!x.cloud.join("show/01_INGEST/Day1/RoomA/CAM_0001.mp4").exists());
        let out = db::must(&x.ctx.db(), "SELECT * FROM outputs WHERE kind='upload'", &[], "output").unwrap();
        assert_eq!(out["detail"]["held"][0]["rel"], json!("01_INGEST/Day1/RoomA/CAM_0001.mp4"), "{out}");
        // not set to clear: nothing leaves the cache however many copies there are
        run(&x, "onward", Some(2), Some(1)).unwrap();
        assert_eq!(s(&copy(&x, 2, 0), "status"), "verified");
    }

    #[test]
    fn clones_of_the_recordings_are_not_sent_again() {
        let x = set("clones", "proxies_first", false, "checksum");
        for f in ["07_HANDOFF/Day1/RoomA/CAM_0001.mp4", "08_BACKUP/CAM_0001.mp4", "09_UPDATES/Drive/u.zip", "05_EDIT/Split/piece.mp4", "05_EDIT/sound.wav"] {
            let p = x.cache.join("show").join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, f.as_bytes()).unwrap();
        }
        run(&x, "upload", None, Some(2)).unwrap();
        let out = db::must(&x.ctx.db(), "SELECT * FROM outputs WHERE kind='upload'", &[], "output").unwrap();
        assert_eq!(out["detail"]["passes"], json!([["05_EDIT/sound.wav"], ["05_EDIT/Split/piece.mp4"]]), "{out}");
    }

    #[test]
    fn nothing_on_the_remote_is_written_over() {
        let x = set("over", "all", false, "checksum");
        let made = x.cache.join("show/notes.txt");
        std::fs::create_dir_all(made.parent().unwrap()).unwrap();
        std::fs::write(&made, b"first").unwrap();
        run(&x, "upload", None, Some(2)).unwrap();
        std::fs::write(&made, b"second, longer").unwrap();
        filetime::set_file_mtime(&made, filetime::FileTime::from_unix_time(1765000999, 0)).unwrap();
        run(&x, "upload", None, Some(2)).unwrap();
        assert_eq!(std::fs::read(x.cloud.join("show/notes.txt")).unwrap(), b"second, longer");
        let aside: Vec<_> = walk(&x.cloud.join(".wyvern-replaced"));
        assert_eq!(aside.len(), 1, "{aside:?}");
        assert_eq!(std::fs::read(&aside[0]).unwrap(), b"first");
    }

    #[test]
    fn the_cache_is_not_cleared_unless_copies_are_checked_by_checksum() {
        let x = set("size", "all", true, "size");
        run(&x, "copy", Some(2), None).unwrap();
        run(&x, "onward", Some(2), Some(1)).unwrap();
        run(&x, "upload", None, Some(2)).unwrap();
        let said = clear_if_safe(&x.ctx.db(), 2).unwrap().unwrap_or_default();
        assert!(said.contains("does not check copies by checksum"), "{said}");
        assert!(x.cache.join("show/01_INGEST/Day1/RoomA/DESK_0001.wav").is_file());
    }

    #[test]
    fn a_standard_changed_after_the_copies_were_proved_is_held_to_at_the_next_send() {
        let x = set("later", "all", true, "checksum");
        run(&x, "copy", Some(2), None).unwrap();
        run(&x, "onward", Some(2), Some(1)).unwrap();
        run(&x, "upload", None, Some(2)).unwrap();
        assert_eq!(s(&copy(&x, 2, 0), "status"), "cleared", "two proved besides the cache, as the standard asks");
        // three asked: a recording proved on only two stays, and is cleared once the standard is two again
        let y = set("later3", "all", true, "checksum");
        y.ctx.db().execute("UPDATE storage_standards SET copies=3 WHERE id=9", []).unwrap();
        run(&y, "copy", Some(2), None).unwrap();
        run(&y, "onward", Some(2), Some(1)).unwrap();
        run(&y, "upload", None, Some(2)).unwrap();
        assert_eq!(s(&copy(&y, 2, 0), "status"), "verified");
        y.ctx.db().execute("UPDATE storage_standards SET copies=2 WHERE id=9", []).unwrap();
        run(&y, "upload", None, Some(2)).unwrap();
        assert_eq!(s(&copy(&y, 2, 0), "status"), "cleared", "looked at again at the next send");
        assert!(!y.cache.join("show/01_INGEST/Day1/RoomA/DESK_0001.wav").exists());
    }

    /// The cloud step made a remote that keeps no hash: an encrypted remote over the
    /// scratch folder, as an SMB share is to rclone.
    fn hashless(x: &Set, read_back: bool) {
        let pass = String::from_utf8(std::process::Command::new("rclone").args(["obscure", "wyvern-test"]).output().unwrap().stdout).unwrap();
        let c = x.ctx.db();
        c.execute("UPDATE storage_locations SET path=? WHERE id=3", [format!(":crypt,remote='{}',password={}:", x.cloud.display(), pass.trim())]).unwrap();
        c.execute("UPDATE cascades SET steps=json_set(steps, '$[2].read_back', json(?)) WHERE id=1", [if read_back { "true" } else { "false" }]).unwrap();
    }

    #[test]
    fn a_remote_that_keeps_no_hash_is_read_back() {
        let x = set("readback", "all", true, "checksum");
        hashless(&x, true);
        run(&x, "copy", Some(2), None).unwrap();
        run(&x, "onward", Some(2), Some(1)).unwrap();
        run(&x, "upload", None, Some(2)).unwrap();
        let cp = copy(&x, 2, 2);
        assert_eq!(s(&cp, "status"), "verified", "{cp}");
        assert_eq!(s(&cp, "method"), "checksum:sha1-read-back", "{cp}");
        let sha = String::from_utf8(std::process::Command::new("rclone").args(["hashsum", "sha1"]).arg(x.dir.join("card/DESK_0001.wav")).output().unwrap().stdout).unwrap();
        assert_eq!(s(&cp, "hash"), format!("sha1:{}", sha.split_whitespace().next().unwrap()));
        assert!(chain(&x, 2).iter().any(|e| e == "sent up, read back, and its sha1 matched the copy that matched the card"), "{:?}", chain(&x, 2));
        assert_eq!(s(&copy(&x, 2, 0), "status"), "cleared", "read back counts as checked by checksum");
    }

    #[test]
    fn a_remote_not_read_back_is_checked_by_size_and_does_not_count() {
        let x = set("sizeonly", "all", true, "checksum");
        hashless(&x, false);
        run(&x, "copy", Some(2), None).unwrap();
        run(&x, "onward", Some(2), Some(1)).unwrap();
        run(&x, "upload", None, Some(2)).unwrap();
        let cp = copy(&x, 2, 2);
        assert_eq!((s(&cp, "status").as_str(), s(&cp, "method").as_str()), ("copied", "size"), "{cp}");
        assert_eq!(s(&copy(&x, 2, 0), "status"), "verified", "a copy checked by size does not clear the cache");
    }

    #[test]
    fn the_steps_say_how_far_each_has_got() {
        let x = set("status", "all", false, "checksum");
        run(&x, "copy", Some(2), None).unwrap();
        let r = tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(uploads(State(x.ctx.clone()), P(1))).map_err(|_| "the route failed").unwrap();
        assert_eq!(r.0["steps"][2]["recordings"]["waiting"], json!(1), "{}", r.0);
        assert_eq!(r.0["steps"][0]["recordings"]["proved"], json!(1), "{}", r.0);
    }

    fn walk(d: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                out.extend(walk(&e.path()));
            } else {
                out.push(e.path());
            }
        }
        out
    }

    /// The cache step given an option.
    fn cache_opt(x: &Set, key: &str, v: f64) {
        x.ctx.db().execute(&format!("UPDATE cascades SET steps=json_set(steps, '$[0].{key}', ?) WHERE id=1"), [v]).unwrap();
    }

    fn both_safe(x: &Set) {
        for a in [1, 2] {
            run(x, "copy", Some(a), None).unwrap();
            run(x, "onward", Some(a), Some(1)).unwrap();
        }
        run(x, "upload", None, Some(2)).unwrap();
    }

    #[test]
    fn a_cache_can_keep_what_is_safe_for_a_while() {
        let x = set("keep", "all", true, "checksum");
        cache_opt(&x, "keep_h", 2.0);
        both_safe(&x);
        assert_eq!(s(&copy(&x, 2, 2), "status"), "verified");
        assert_eq!(s(&copy(&x, 2, 0), "status"), "verified", "safe, but not kept two hours yet");
        let said = clear_if_safe(&x.ctx.db(), 2).unwrap().unwrap_or_default();
        assert!(said.contains("kept in the cache for 2 h"), "{said}");
        assert_eq!(clear_all(&x.ctx.db(), 1).unwrap(), 0);
        // three hours on, the next look clears them
        x.ctx.db().execute("UPDATE asset_copies SET at='2000-01-01T00:00:00' WHERE step=0", []).unwrap();
        assert_eq!(clear_every_show(&x.ctx.db()).unwrap(), 2);
        assert!(!x.cache.join("show/01_INGEST/Day1/RoomA/DESK_0001.wav").exists());
        let note = s(&db::must(&x.ctx.db(), "SELECT note FROM custody WHERE asset_id=2 AND event='cleared from the cache'", &[], "c").unwrap(), "note");
        assert!(note.contains("kept 2 h first"), "{note}");
    }

    #[test]
    fn a_cache_can_be_cleared_only_when_it_is_filling_oldest_first() {
        let x = set("floor", "all", true, "checksum");
        // a cache never this full: nothing goes, however long it has been safe
        cache_opt(&x, "free_gb", 0.000001);
        cache_opt(&x, "keep_h", 1.0);
        both_safe(&x);
        x.ctx.db().execute("UPDATE asset_copies SET at='2000-01-01T00:00:00' WHERE step=0", []).unwrap();
        assert_eq!(clear_all(&x.ctx.db(), 1).unwrap(), 0);
        assert_eq!(s(&copy(&x, 1, 0), "status"), "verified");
        // a cache always this full: everything safe goes, oldest first, the wait not kept
        cache_opt(&x, "free_gb", 1e12);
        x.ctx.db().execute("UPDATE asset_copies SET at=CASE asset_id WHEN 2 THEN '2026-01-01T00:00:00' ELSE '2026-01-02T00:00:00' END WHERE step=0", []).unwrap();
        assert_eq!(clear_all(&x.ctx.db(), 1).unwrap(), 2);
        let order: Vec<i64> = db::q(&x.ctx.db(), "SELECT asset_id FROM custody WHERE event='cleared from the cache' ORDER BY id", &[]).unwrap().iter().filter_map(|r| i(r, "asset_id")).collect();
        assert_eq!(order, [2, 1], "the older first");
        let note = s(&db::must(&x.ctx.db(), "SELECT note FROM custody WHERE asset_id=1 AND event='cleared from the cache'", &[], "c").unwrap(), "note");
        assert!(note.contains("GB free, under the"), "{note}");
    }

    #[test]
    fn a_cache_copy_that_no_longer_matches_the_card_proves_nothing_on_a_remote() {
        let x = set("rehash", "all", true, "checksum");
        run(&x, "copy", Some(2), None).unwrap();
        run(&x, "onward", Some(2), Some(1)).unwrap();
        // the cache copy goes bad after it was proved, keeping its size
        let cached = x.cache.join("show/01_INGEST/Day1/RoomA/DESK_0001.wav");
        std::fs::write(&cached, vec![6u8; 1 << 20]).unwrap();
        run(&x, "upload", None, Some(2)).unwrap();
        let cp = copy(&x, 2, 2);
        assert_eq!(s(&cp, "status"), "failed", "{cp}");
        assert!(s(&cp, "error").contains("no longer matches the card's xxh64"), "{cp}");
        assert_eq!(s(&copy(&x, 2, 0), "status"), "verified", "nothing is cleared on the word of a bad copy");
        assert!(cached.is_file());
    }

    #[test]
    fn nothing_is_cleared_from_under_work_that_reads_the_cache() {
        let x = set("busy", "all", true, "checksum");
        run(&x, "copy", Some(2), None).unwrap();
        run(&x, "onward", Some(2), Some(1)).unwrap();
        // an inspection of the recording is waiting to read the cache copy
        let inspect = jobs::enqueue(&x.ctx.db(), "inspect", 1, Some(2), None, None, "inspect").unwrap();
        run(&x, "upload", None, Some(2)).unwrap();
        assert_eq!(s(&copy(&x, 2, 2), "status"), "verified");
        assert_eq!(s(&copy(&x, 2, 0), "status"), "verified", "safe, but the inspection has not read it yet");
        let said = clear_if_safe(&x.ctx.db(), 2).unwrap().unwrap_or_default();
        assert!(said.contains("until the inspect work on this show is done"), "{said}");
        // the inspection ends: the next look clears it
        x.ctx.db().execute("UPDATE jobs SET status='done' WHERE id=?", [inspect]).unwrap();
        assert_eq!(clear_all(&x.ctx.db(), 1).unwrap(), 1);
        assert!(!x.cache.join("show/01_INGEST/Day1/RoomA/DESK_0001.wav").exists());
    }
}

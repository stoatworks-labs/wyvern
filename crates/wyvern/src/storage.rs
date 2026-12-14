//! Offload copies. A cascade is an ordered list of steps; each step writes the file to
//! one storage location, reading either from the recording media or from the copy the
//! step before it made. Filesystem locations (local, DAS, NAS mounts) are copied and
//! hashed here; cloud and rclone locations go through the rclone binary.

use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::Ctx;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use sha2::Digest;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub enum Root {
    Fs(PathBuf),
    Rclone(String),
    /// A Wyvern server holding the show: recordings are sent to it (see `station`).
    Wyvern(String),
}

pub fn root_of(loc: &Value) -> Root {
    match s(loc, "kind").as_str() {
        "cloud" | "rclone" => Root::Rclone(s(loc, "path").trim_end_matches('/').to_string()),
        "wyvern" => Root::Wyvern(s(loc, "path").trim().trim_end_matches('/').to_string()),
        _ => Root::Fs(PathBuf::from(s(loc, "path"))),
    }
}

pub(crate) enum Hasher {
    X(xxhash_rust::xxh64::Xxh64),
    S(sha2::Sha256),
}

impl Hasher {
    pub(crate) fn new(algo: &str) -> Self {
        if algo == "sha256" { Hasher::S(sha2::Sha256::new()) } else { Hasher::X(xxhash_rust::xxh64::Xxh64::new(0)) }
    }
    pub(crate) fn update(&mut self, b: &[u8]) {
        match self {
            Hasher::X(h) => h.update(b),
            Hasher::S(h) => h.update(b),
        }
    }
    pub(crate) fn hex(self) -> String {
        match self {
            Hasher::X(h) => format!("{:016x}", h.digest()),
            Hasher::S(h) => hex::encode(h.finalize()),
        }
    }
}

const CHUNK: usize = 4 << 20;

#[cfg(target_os = "macos")]
extern "C" {
    fn fcntl(fd: std::os::raw::c_int, cmd: std::os::raw::c_int, ...) -> std::os::raw::c_int;
}

/// Read or write this file past the system's cache. A copy that is read back to prove
/// it must come back from the disk: read through the cache, it comes back from memory,
/// and a write the drive never took in would pass. (macOS; elsewhere nothing is done.)
pub fn uncached(f: &File) {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        const F_NOCACHE: std::os::raw::c_int = 48;
        // SAFETY: fcntl on a descriptor this File owns, with an integer argument as F_NOCACHE takes.
        unsafe {
            fcntl(f.as_raw_fd(), F_NOCACHE, 1 as std::os::raw::c_int);
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = f;
    }
}

/// Where on the disk a file's bytes are: (place in the file, length, place on the
/// device) for each stretch. None where that cannot be asked (not macOS, or refused).
#[cfg(target_os = "macos")]
fn stretches(path: &Path) -> Option<Vec<(i64, i64, i64)>> {
    use std::os::fd::AsRawFd;
    #[repr(C, packed(4))]
    struct Log2Phys {
        flags: u32,
        contig: i64,
        dev: i64,
    }
    const F_LOG2PHYS_EXT: std::os::raw::c_int = 65;
    let f = File::open(path).ok()?;
    let size = f.metadata().ok()?.len() as i64;
    let (mut out, mut at) = (Vec::new(), 0i64);
    while at < size {
        let mut q = Log2Phys { flags: 0, contig: size - at, dev: at };
        // SAFETY: fcntl on a descriptor this File owns; F_LOG2PHYS_EXT reads and fills one log2phys, which q is.
        if unsafe { fcntl(f.as_raw_fd(), F_LOG2PHYS_EXT, &mut q as *mut Log2Phys) } != 0 {
            return None;
        }
        let (contig, dev) = (q.contig, q.dev);
        if contig <= 0 {
            return None;
        }
        out.push((at, contig, dev));
        at += contig;
    }
    Some(out)
}

/// Do two files share every one of their disk blocks: is one a clone of the other,
/// untouched since? Then they are the same byte for byte, and saying so takes no
/// reading. None if that cannot be told here; false if they are separate copies (which
/// may still hold the same thing).
pub fn same_blocks(a: &Path, b: &Path) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        let (ma, mb) = (std::fs::metadata(a).ok()?, std::fs::metadata(b).ok()?);
        if ma.dev() != mb.dev() || ma.len() != mb.len() {
            return Some(false);
        }
        if ma.len() == 0 {
            return Some(true);
        }
        if ma.ino() == mb.ino() {
            return Some(true);
        }
        Some(stretches(a)? == stretches(b)?)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (a, b);
        None
    }
}

/// Read `src` once, hashing it, and write it to `dst` if given.
pub(crate) fn stream(ctx: &Ctx, job: i64, src: &Path, dst: Option<&Path>, algo: &str, tick: &mut dyn FnMut(u64)) -> Result<String> {
    let mut f = File::open(src).map_err(|e| anyhow!("cannot read {}: {e}", src.display()))?;
    // from the disk, not from memory: this is how a copy is proved
    uncached(&f);
    let mut out = match dst {
        Some(d) => Some(File::create(d).map_err(|e| anyhow!("cannot write {}: {e}", d.display()))?),
        None => None,
    };
    if let Some(o) = &out {
        uncached(o);
    }
    let mut h = Hasher::new(algo);
    let mut buf = vec![0u8; CHUNK];
    loop {
        if ctx.cancelled(job) {
            bail!("cancelled");
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        if let Some(o) = out.as_mut() {
            o.write_all(&buf[..n])?;
        }
        tick(n as u64);
    }
    if let Some(o) = out {
        // all the way to the disk (on macOS a full flush, F_FULLFSYNC, not only to the drive's own cache)
        o.sync_all()?;
    }
    Ok(h.hex())
}

pub(crate) struct Outcome {
    pub status: &'static str,
    pub method: &'static str,
    pub hash: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fs_copy(ctx: &Ctx, job: i64, loc: &Value, src: &Path, dest: &Path, algo: &str, verify: &str, known: &mut Option<String>, mtime: i64, tick: &mut dyn FnMut(u64)) -> Result<Outcome> {
    let size = std::fs::metadata(src)?.len();
    let done = |method: &'static str, hash: Option<String>| Outcome {
        status: if method == "none" { "copied" } else { "verified" },
        method,
        hash,
    };
    if dest.exists() {
        // Already there from an earlier run: accept it only if it is the same file.
        if std::fs::metadata(dest)?.len() != size {
            bail!("a different file is already at {}", dest.display());
        }
        if verify == "checksum" {
            let hs = match known.clone() {
                Some(h) => h,
                None => stream(ctx, job, src, None, algo, tick)?,
            };
            *known = Some(hs.clone());
            if stream(ctx, job, dest, None, algo, tick)? != hs {
                bail!("a different file of the same size is already at {}", dest.display());
            }
            return Ok(done("checksum", Some(hs)));
        }
        return Ok(done(if verify == "size" { "size" } else { "none" }, known.clone()));
    }
    let dir = dest.parent().ok_or_else(|| anyhow!("bad destination"))?;
    std::fs::create_dir_all(dir).map_err(|e| anyhow!("cannot create {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{}.wyvern-part", dest.file_name().unwrap_or_default().to_string_lossy()));
    // A location kept where the footage already is: a clone on the source's own disk,
    // which takes no room. It is not a second copy, and is recorded as made by cloning,
    // which proves nothing about another disk. Every byte is still read for its hash.
    if clones(loc) && same_disk(src, dir) && clone(src, &tmp) {
        let h = match stream(ctx, job, &tmp, None, algo, tick) {
            Ok(h) => h,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        if known.as_ref().is_some_and(|k| *k != h) {
            let _ = std::fs::remove_file(&tmp);
            bail!("{} no longer matches the checksum taken when it was first read", src.display());
        }
        *known = Some(h.clone());
        let _ = filetime::set_file_mtime(&tmp, filetime::FileTime::from_unix_time(mtime, 0));
        std::fs::rename(&tmp, dest)?;
        return Ok(done("clone", Some(h)));
    }
    let copied = stream(ctx, job, src, Some(&tmp), algo, tick);
    let h = match copied {
        Ok(h) => h,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if let Some(k) = known {
        if *k != h {
            let _ = std::fs::remove_file(&tmp);
            bail!("{} no longer matches the checksum taken when it was first read", src.display());
        }
    }
    *known = Some(h.clone());
    let _ = filetime::set_file_mtime(&tmp, filetime::FileTime::from_unix_time(mtime, 0));
    std::fs::rename(&tmp, dest)?;
    match verify {
        "checksum" => {
            if stream(ctx, job, dest, None, algo, tick)? != h {
                let bad = dest.with_extension("wyvern-corrupt");
                let _ = std::fs::rename(dest, &bad);
                bail!("verification failed: the copy read back differently (kept as {})", bad.display());
            }
            Ok(done("checksum", Some(h)))
        }
        "size" => {
            if std::fs::metadata(dest)?.len() != size {
                bail!("verification failed: the copy is a different size");
            }
            Ok(done("size", Some(h)))
        }
        _ => Ok(done("none", Some(h))),
    }
}

pub(crate) fn rclone(args: &[&str]) -> Result<String> {
    let out = crate::tool_cmd("rclone")?.args(args).output()?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        bail!("rclone: {}", e.lines().last().unwrap_or("failed").trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn rclone_copy(src: &Path, dest: &str, verify: &str) -> Result<Outcome> {
    let srcs = src.to_string_lossy();
    rclone(&["copyto", &srcs, dest, "--no-traverse"])?;
    if verify == "none" {
        return Ok(Outcome { status: "copied", method: "none", hash: None });
    }
    let listed: Value = serde_json::from_str(&rclone(&["lsjson", "--hash", dest])?)?;
    let item = listed.get(0).ok_or_else(|| anyhow!("rclone: the copy is not at {dest}"))?;
    if item["Size"].as_u64() != Some(std::fs::metadata(src)?.len()) {
        bail!("verification failed: the copy at {dest} is a different size");
    }
    if verify == "checksum" {
        // Compare with whichever hash the remote keeps; a remote that keeps none can
        // only be checked by size, which is recorded as such.
        for (ty, cmd) in [("md5", "md5"), ("sha1", "sha1"), ("sha256", "sha256"), ("crc32", "crc32")] {
            let Some(remote) = item["Hashes"][ty].as_str().filter(|h| !h.is_empty()) else { continue };
            let local = rclone(&["hashsum", cmd, &srcs])?;
            let local = local.split_whitespace().next().unwrap_or("");
            if !local.eq_ignore_ascii_case(remote) {
                bail!("verification failed: {ty} of the copy at {dest} does not match");
            }
            return Ok(Outcome { status: "verified", method: "checksum", hash: Some(format!("{ty}:{remote}")) });
        }
        return Ok(Outcome { status: "copied", method: "size", hash: None });
    }
    Ok(Outcome { status: "verified", method: "size", hash: None })
}

/// A file that took the place of an earlier one under its name is filed where that one
/// is. The earlier one is kept beside it under a name that says so (`name OLD.ext`), and
/// its record follows it. What was said, if anything was moved.
pub fn make_way(c: &rusqlite::Connection, asset: &Value, dest: &Path) -> Result<Option<String>> {
    if !dest.is_file() || std::fs::metadata(dest)?.len() == i(asset, "size").unwrap_or(-1) as u64 {
        return Ok(None);
    }
    let at = dest.to_string_lossy().to_string();
    let Some(old) = db::one(c, "SELECT a.id, a.dest_rel, k.id copy_id, k.rel FROM assets a JOIN asset_copies k ON k.asset_id=a.id WHERE a.replaced_by=? AND k.path=?", &[asset["id"].clone(), json!(at)])? else { return Ok(None) };
    let Some(to) = crate::keep::aside(dest)? else { return Ok(None) };
    let name = to.file_name().unwrap_or_default().to_string_lossy().to_string();
    let renamed = |rel: &str| Path::new(rel).with_file_name(&name).to_string_lossy().replace('\\', "/");
    db::exec(c, "UPDATE asset_copies SET path=?, rel=? WHERE id=?", &[json!(to.to_string_lossy()), json!(renamed(&s(&old, "rel"))), old["copy_id"].clone()])?;
    db::exec(c, "UPDATE assets SET dest_rel=? WHERE id=?", &[json!(renamed(&s(&old, "dest_rel"))), old["id"].clone()])?;
    Ok(Some(format!("the file it replaced is kept beside it as {name}")))
}

/// The show's cascade steps, each joined to its storage location.
pub fn cascade_steps(c: &rusqlite::Connection, show: &Value) -> Result<Vec<(Value, Option<Value>)>> {
    let Some(cid) = i(show, "cascade_id") else { return Ok(vec![]) };
    let Some(cas) = db::one(c, "SELECT * FROM cascades WHERE id=?", &[json!(cid)])? else { return Ok(vec![]) };
    let mut out = Vec::new();
    for st in cas["steps"].as_array().cloned().unwrap_or_default() {
        let loc = match st["location_id"].as_i64() {
            Some(id) => db::one(c, "SELECT * FROM storage_locations WHERE id=?", &[json!(id)])?,
            None => None,
        };
        out.push((st, loc));
    }
    Ok(out)
}

/// A file on this machine to read a recording from: the first copy on a mounted
/// filesystem, or failing that the original on its media.
pub fn readable(c: &rusqlite::Connection, asset: &Value) -> Result<Option<PathBuf>> {
    for cp in db::q(
        c,
        "SELECT path FROM asset_copies WHERE asset_id=? AND status IN ('verified','copied') ORDER BY step",
        &[asset["id"].clone()],
    )? {
        let p = PathBuf::from(s(&cp, "path"));
        if p.is_file() {
            return Ok(Some(p));
        }
    }
    let p = PathBuf::from(s(asset, "source_path"));
    Ok(p.is_file().then_some(p))
}

pub fn copy_asset(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let (asset, show, steps, standard) = {
        let c = ctx.db();
        let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
        let sh = db::must(&c, "SELECT * FROM shows WHERE id=?", &[a["show_id"].clone()], "show")?;
        let st = cascade_steps(&c, &sh)?;
        let sd = match i(&sh, "standard_id") {
            Some(id) => db::one(&c, "SELECT * FROM storage_standards WHERE id=?", &[json!(id)])?,
            None => None,
        };
        db::exec(&c, "UPDATE assets SET status='copying', error=NULL WHERE id=?", &[json!(asset_id)])?;
        (a, sh, st, sd.unwrap_or(json!({"verify": "checksum", "algo": "xxh64", "copies": 1})))
    };
    let fail = |msg: String| -> Result<()> {
        db::exec(&ctx.db(), "UPDATE assets SET status='failed', error=? WHERE id=?", &[json!(msg), json!(asset_id)])?;
        Err(anyhow!(msg))
    };
    if steps.is_empty() {
        return fail("the show has no storage cascade: choose one under Storage".into());
    }
    let rel = s(&asset, "dest_rel");
    if rel.is_empty() {
        return fail("no destination worked out for this file".into());
    }
    let verify = s(&standard, "verify");
    let algo = s(&standard, "algo");
    // on a server, a recording sent from a station is read from the file as it arrived
    let received = Some(s(&asset, "received")).filter(|r| !r.is_empty()).map(PathBuf::from);
    let media = match &received {
        Some(r) if r.is_file() => r.clone(),
        // moved into place on an earlier try that did not finish: read from where it was put
        Some(r) => db::one(&ctx.db(), "SELECT path FROM asset_copies WHERE asset_id=? AND step=0 AND status='verified'", &[json!(asset_id)])?
            .map(|c| PathBuf::from(s(&c, "path")))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| r.clone()),
        None => PathBuf::from(s(&asset, "source_path")),
    };
    let size = i(&asset, "size").unwrap_or(0).max(1) as u64;
    let passes = steps.len() as u64 * if verify == "checksum" { 2 } else { 1 };
    let mut moved = 0u64;
    let mut last = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(1)).unwrap_or_else(std::time::Instant::now);
    let mut known = asset["hash"].as_str().filter(|_| s(&asset, "hash_algo") == algo).map(String::from);
    let mut prev: Option<PathBuf> = None;
    let mut problems = Vec::new();
    // the hash taken when the card was first read: every copy after is held to it
    let first_read = known.is_none();
    // steps that go on without the card: a later copy made from the cache, and anything sent up to a remote
    let mut later: Vec<(usize, &'static str, Value)> = Vec::new();

    for (n, (step, loc)) in steps.iter().enumerate() {
        let n1 = n + 1;
        let Some(loc) = loc.as_ref().filter(|l| i(l, "enabled") != Some(0)) else {
            problems.push(format!("step {n1}: storage location missing or disabled"));
            continue;
        };
        // after a cache step, everything else is copied on from the cache once the card is safe there
        let cached = steps.first().map(|(st, _)| st["cache"].as_bool() == Some(true)).unwrap_or(false);
        let server = matches!(root_of(loc), Root::Wyvern(_));
        if n == 0 && server {
            problems.push(format!("step 1 ({}): a Wyvern server cannot be the first step: the card is copied to this computer first, and sent on from there", s(loc, "name")));
            continue;
        }
        if (n > 0 && (server || matches!(root_of(loc), Root::Rclone(_)))) || (n > 0 && (cached || step["background"].as_bool() == Some(true))) {
            later.push((n, if server { "send" } else if matches!(root_of(loc), Root::Rclone(_)) { "upload" } else { "onward" }, loc.clone()));
            continue;
        }
        let name = s(loc, "name");
        let from_prev = n > 0 && step["source"].as_str() != Some("media");
        let src = match (&prev, from_prev) {
            (Some(p), true) if p.is_file() => p.clone(),
            _ if media.is_file() => media.clone(),
            _ => match prev.clone().filter(|p| p.is_file()) {
                Some(p) => p,
                None => {
                    problems.push(format!("step {n1} ({name}): nothing to copy from, the source is gone"));
                    continue;
                }
            },
        };
        let label = format!("{} → {name}", s(&asset, "file_name"));
        let mut tick = |b: u64| {
            moved += b;
            if last.elapsed().as_millis() > 400 {
                last = std::time::Instant::now();
                jobs::progress(ctx, job.id, moved as f64 / (size * passes) as f64, &label);
            }
        };
        let (path, res) = match root_of(loc) {
            Root::Fs(root) => {
                let dest = root.join(s(&show, "folder_name")).join(&rel);
                let res = if !root.is_dir() {
                    Err(anyhow!("{} is not mounted", root.display()))
                } else {
                    // The database is let go at the end of this statement, before the copy: the copy says how far it
                    // has gone, and saying so takes the database. (Held in an `if let`, it would last to the end.)
                    let way = make_way(&ctx.db(), &asset, &dest);
                    match way {
                        Err(e) => Err(anyhow!("the file this one replaced could not be set aside at {}: {e}", dest.display())),
                        Ok(_) => match received.as_ref().filter(|r| n == 0 && **r == src).and_then(|r| take_received(ctx, job.id, r, &dest, &algo, &known, i(&asset, "mtime").unwrap_or(0), &mut tick)) {
                            Some(res) => res,
                            None => fs_copy(ctx, job.id, loc, &src, &dest, &algo, &verify, &mut known, i(&asset, "mtime").unwrap_or(0), &mut tick),
                        },
                    }
                };
                if res.is_ok() {
                    prev = Some(dest.clone());
                }
                (dest.to_string_lossy().to_string(), res)
            }
            // a remote as the first step: straight from the card, as there is nowhere here to send it from
            Root::Rclone(remote) => {
                let dest = format!("{remote}/{}/{rel}", s(&show, "folder_name"));
                tick(0);
                let res = rclone_copy(&src, &dest, &verify);
                (dest, res)
            }
            Root::Wyvern(_) => unreachable!("a server step is sent later, or refused as the first"),
        };
        let c = ctx.db();
        let (status, method, hash, err) = match &res {
            Ok(o) => (o.status, Some(o.method), o.hash.clone(), None),
            Err(e) => ("failed", None, None, Some(e.to_string())),
        };
        db::exec(
            &c,
            "INSERT INTO asset_copies (asset_id, step, location_id, path, rel, status, method, hash, error, at) VALUES (?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(asset_id, step) DO UPDATE SET location_id=excluded.location_id, path=excluded.path, rel=excluded.rel,
               status=excluded.status, method=excluded.method, hash=excluded.hash, error=excluded.error, at=excluded.at",
            &[json!(asset_id), json!(n), loc["id"].clone(), json!(path), json!(rel), json!(status), json!(method), json!(hash), json!(err), json!(db::now())],
        )?;
        if let Some(h) = &known {
            db::exec(&c, "UPDATE assets SET hash=?, hash_algo=? WHERE id=?", &[json!(h), json!(algo), json!(asset_id)])?;
            if first_read && n == 0 && src == media {
                crate::offshoot::log(&c, asset_id, "read from the card", None, None, &media.to_string_lossy(), &algo, h, true, "")?;
            }
        }
        crate::offshoot::log_copy(&c, asset_id, n, loc, &path, &algo, &res)?;
        if let Err(e) = res {
            if e.to_string() == "cancelled" {
                db::exec(&c, "UPDATE assets SET status='scanned' WHERE id=?", &[json!(asset_id)])?;
                return Err(e);
            }
            problems.push(format!("step {n1} ({name}): {e}"));
        }
    }
    if !problems.is_empty() {
        return fail(problems.join("; "));
    }
    let c = ctx.db();
    db::exec(&c, "UPDATE assets SET status='copied', error=NULL WHERE id=?", &[json!(asset_id)])?;
    // the file as it arrived from a station has been moved into place, or copied from: it was only ever on its way
    if let Some(r) = &received {
        if r.is_file() {
            let _ = std::fs::remove_file(r);
        }
        // and the folder it arrived in, once nothing else is in it
        if let Some(d) = r.parent() {
            let _ = std::fs::remove_dir(d);
        }
        db::exec(&c, "UPDATE assets SET received=NULL WHERE id=?", &[json!(asset_id)])?;
    }
    // what the card job leaves to others: each waits, said, until it is done
    for (n, kind, loc) in &later {
        db::exec(&c, "INSERT OR IGNORE INTO asset_copies (asset_id, step, location_id, path, rel, status, at) VALUES (?,?,?,'',?,'waiting',?)",
                 &[json!(asset_id), json!(n), loc["id"].clone(), json!(rel), json!(db::now())])?;
        if *kind == "send" {
            jobs::enqueue(&c, "send", i(&show, "id").unwrap_or(0), Some(asset_id), None, Some(*n as i64), &format!("{} → {}", s(&asset, "file_name"), s(loc, "name")))?;
        } else if *kind == "onward" {
            jobs::enqueue(&c, "onward", i(&show, "id").unwrap_or(0), Some(asset_id), None, Some(*n as i64), &format!("{} → {}", s(&asset, "file_name"), s(loc, "name")))?;
        } else {
            jobs::enqueue(&c, "upload", i(&show, "id").unwrap_or(0), None, None, Some(*n as i64), &format!("send up to {}", s(loc, "name")))?;
        }
    }
    if s(&asset, "kind") != "other" {
        let show_id = i(&show, "id").unwrap_or(0);
        if i(&show, "auto_inspect") != Some(0) {
            jobs::enqueue(&c, "inspect", show_id, Some(asset_id), None, None, &s(&asset, "file_name"))?;
        }
        let type_id = db::one(&c, "SELECT type_id FROM assets WHERE id=?", &[json!(asset_id)])?.and_then(|a| i(&a, "type_id"));
        for p in db::q(&c, "SELECT * FROM transcode_presets WHERE show_id=? AND auto=1 AND enabled=1", &[json!(show_id)])? {
            let ids: Vec<i64> = p["type_ids"].as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default();
            if ids.is_empty() || type_id.map(|t| ids.contains(&t)).unwrap_or(false) {
                jobs::enqueue(&c, "transcode", show_id, Some(asset_id), None, i(&p, "id"), &format!("{} → {}", s(&asset, "file_name"), s(&p, "name")))?;
            }
        }
    }
    Ok(())
}

/// Move every copy of a recording to where the scheme now says it belongs.
pub fn refile(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let (asset, show, copies) = {
        let c = ctx.db();
        let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
        let sh = db::must(&c, "SELECT * FROM shows WHERE id=?", &[a["show_id"].clone()], "show")?;
        let cp = db::q(
            &c,
            "SELECT c.*, l.kind, l.path AS root FROM asset_copies c LEFT JOIN storage_locations l ON l.id=c.location_id
             WHERE c.asset_id=? AND c.status IN ('verified','copied')",
            &[json!(asset_id)],
        )?;
        (a, sh, cp)
    };
    let rel = s(&asset, "dest_rel");
    let mut problems = Vec::new();
    for cp in copies {
        if s(&cp, "rel") == rel {
            continue;
        }
        let old = s(&cp, "path");
        let loc = json!({"kind": cp["kind"], "path": cp["root"]});
        // a server files its own copy, by its own schedule
        if matches!(root_of(&loc), Root::Wyvern(_)) {
            continue;
        }
        let moved: Result<String> = match root_of(&loc) {
            Root::Fs(root) => (|| {
                let new = root.join(s(&show, "folder_name")).join(&rel);
                if new.exists() {
                    bail!("{} already exists", new.display());
                }
                std::fs::create_dir_all(new.parent().unwrap())?;
                std::fs::rename(&old, &new).map_err(|e| anyhow!("cannot move {old}: {e}"))?;
                // leave no empty folders behind, up to the show folder
                let top = root.join(s(&show, "folder_name"));
                let mut dir = Path::new(&old).parent();
                while let Some(d) = dir.filter(|d| d.starts_with(&top) && *d != top) {
                    if std::fs::remove_dir(d).is_err() {
                        break;
                    }
                    dir = d.parent();
                }
                Ok(new.to_string_lossy().to_string())
            })(),
            Root::Rclone(remote) => {
                let new = format!("{remote}/{}/{rel}", s(&show, "folder_name"));
                rclone(&["moveto", &old, &new]).map(|_| new)
            }
            Root::Wyvern(_) => continue,
        };
        match moved {
            Ok(new) => {
                db::exec(&ctx.db(), "UPDATE asset_copies SET path=?, rel=? WHERE id=?", &[json!(new), json!(rel), cp["id"].clone()])?;
            }
            Err(e) => problems.push(e.to_string()),
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(anyhow!(problems.join("; "))) }
}

/// Checksum of a file on this machine.
pub fn hash_file(path: &Path, algo: &str) -> Result<String> {
    let mut f = File::open(path).map_err(|e| anyhow!("cannot read {}: {e}", path.display()))?;
    uncached(&f);
    let mut h = Hasher::new(algo);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.hex())
}

/// A recording that arrived from a station, moved into its place in the show's first
/// storage rather than copied again, where the two are on one disk. It is then read back
/// from the disk and held to the card's hash, as a copy is. None where they are not on
/// one disk: it is then copied as a card is.
#[allow(clippy::too_many_arguments)]
fn take_received(ctx: &Ctx, job: i64, src: &Path, dest: &Path, algo: &str, known: &Option<String>, mtime: i64, tick: &mut dyn FnMut(u64)) -> Option<Result<Outcome>> {
    let dir = dest.parent()?;
    std::fs::create_dir_all(dir).ok()?;
    if dest.exists() || !same_disk(src, dir) {
        return None;
    }
    let tmp = dir.join(format!(".{}.wyvern-part", dest.file_name().unwrap_or_default().to_string_lossy()));
    std::fs::rename(src, &tmp).ok()?;
    Some((|| {
        let h = match stream(ctx, job, &tmp, None, algo, tick) {
            Ok(h) => h,
            Err(e) => {
                // stopped or unreadable: the file goes back to where it arrived, for another try
                let _ = std::fs::rename(&tmp, src);
                return Err(e);
            }
        };
        if known.as_ref().is_some_and(|k| *k != h) {
            let bad = dest.with_extension("wyvern-corrupt");
            let _ = std::fs::rename(&tmp, &bad);
            bail!("the file as it arrived no longer matches the card's checksum when read back (kept as {})", bad.display());
        }
        let _ = filetime::set_file_mtime(&tmp, filetime::FileTime::from_unix_time(mtime, 0));
        std::fs::rename(&tmp, dest)?;
        Ok(Outcome { status: "verified", method: "checksum", hash: Some(h) })
    })())
}

/// A location of the kind kept where the footage already is, which clones what is on
/// its own disk rather than copy it.
pub fn clones(loc: &Value) -> bool {
    s(loc, "kind") == "inplace"
}

/// Whether two places are on one disk, where a clone can be made.
fn same_disk(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((std::fs::metadata(a), std::fs::metadata(b)), (Ok(x), Ok(y)) if x.dev() == y.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

/// A clone of `src` at `dst` (APFS, or reflinks on Linux), or false where the disk
/// cannot make one: nothing is then copied in full here.
fn clone(src: &Path, dst: &Path) -> bool {
    let flag = if cfg!(target_os = "macos") { "-c" } else { "--reflink=always" };
    let ok = cfg!(unix) && crate::cmd("cp").arg(flag).arg(src).arg(dst).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false) && dst.is_file();
    if !ok {
        let _ = std::fs::remove_file(dst);
    }
    ok
}

/// Copy one file to `dest` on a filesystem and read it back; errors if it differs.
pub fn copy_verified(src: &Path, dest: &Path) -> Result<String> {
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d).map_err(|e| anyhow!("cannot create {}: {e}", d.display()))?;
    }
    let want = hash_file(src, "xxh64")?;
    let tmp = dest.with_file_name(format!(".{}.wyvern-part", dest.file_name().unwrap_or_default().to_string_lossy()));
    std::fs::copy(src, &tmp).map_err(|e| anyhow!("cannot write {}: {e}", dest.display()))?;
    // to the disk before it is read back from it
    File::open(&tmp).and_then(|f| f.sync_all()).map_err(|e| anyhow!("cannot write {}: {e}", dest.display()))?;
    if hash_file(&tmp, "xxh64")? != want {
        let _ = std::fs::remove_file(&tmp);
        bail!("verification failed writing {}", dest.display());
    }
    std::fs::rename(&tmp, dest)?;
    Ok(want)
}

/// Put a small file (a deck, not a recording) through the show's cascade under `rel`.
/// Returns one JSON object per step: location, path, status and any error.
pub fn store_file(ctx: &Ctx, show: &Value, src: &Path, rel: &str) -> Result<Vec<Value>> {
    let steps = cascade_steps(&ctx.db(), show)?;
    if steps.is_empty() {
        bail!("the show has no storage cascade: choose one under Storage");
    }
    let mut out = Vec::new();
    for (_, loc) in steps {
        let Some(loc) = loc.filter(|l| i(l, "enabled") != Some(0)) else {
            out.push(json!({"location": "missing location", "status": "failed", "error": "storage location missing or disabled"}));
            continue;
        };
        let (path, res) = match root_of(&loc) {
            Root::Fs(root) => {
                let dest = root.join(s(show, "folder_name")).join(rel);
                let res = if !root.is_dir() { Err(anyhow!("{} is not mounted", root.display())) } else { copy_verified(src, &dest).map(|_| ()) };
                (dest.to_string_lossy().to_string(), res)
            }
            Root::Rclone(remote) => {
                let dest = format!("{remote}/{}/{rel}", s(show, "folder_name"));
                let res = rclone_copy(src, &dest, "size").map(|_| ());
                (dest, res)
            }
            // decks reach a show held on a server through the server's own page
            Root::Wyvern(url) => (url, Err(anyhow!("decks for a show held on a server are brought in on the server's own page"))),
        };
        out.push(json!({"location_id": loc["id"], "location": loc["name"], "kind": loc["kind"], "root": loc["path"], "path": path,
                        "status": if res.is_ok() { "verified" } else { "failed" }, "error": res.err().map(|e| e.to_string())}));
    }
    Ok(out)
}

/// Run rclone for another module.
pub fn rclone_run(args: &[&str]) -> Result<String> {
    rclone(args)
}

/// The show folder on the first mounted filesystem location of the cascade: where
/// derived files (optimised decks, conversions, downloads) are written.
pub fn work_root(c: &rusqlite::Connection, show: &Value) -> Result<Option<PathBuf>> {
    for (_, loc) in cascade_steps(c, show)? {
        if let Some(Root::Fs(root)) = loc.as_ref().map(root_of) {
            if root.is_dir() {
                return Ok(Some(root.join(s(show, "folder_name"))));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{mpsc, Arc};

    /// Storage on the source's own disk gets a clone, read through for its hash, and says
    /// so; a file that has changed since its card was read is still refused.
    #[test]
    fn storage_on_the_sources_disk_gets_a_clone() {
        let dir = std::env::temp_dir().join(format!("wyvern-clone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (card, store) = (dir.join("card"), dir.join("store"));
        std::fs::create_dir_all(&card).unwrap();
        std::fs::create_dir_all(&store).unwrap();
        let clip = card.join("A001.mxf");
        std::fs::write(&clip, (0..(1u32 << 20)).map(|i| (i % 251) as u8).collect::<Vec<_>>()).unwrap();
        let ctx = Ctx { db: std::sync::Mutex::new(db::open(&dir.join("t.db")).unwrap()), data_dir: dir.clone(), cancels: std::sync::Mutex::new(Default::default()) };
        let want = hash_file(&clip, "xxh64").unwrap();
        let dest = store.join("show/A001.mxf");
        let mut known = Some(want.clone());
        let o = fs_copy(&ctx, 0, &json!({"kind": "inplace"}), &clip, &dest, "xxh64", "checksum", &mut known, 1765000000, &mut |_| {}).unwrap();
        // a disk that cannot clone (not APFS, no reflinks) copies as before
        let cloned = o.method == "clone";
        if !cloned {
            assert_eq!(o.method, "checksum");
        }
        assert_eq!((o.status, o.hash.as_deref()), ("verified", Some(want.as_str())));
        assert_eq!(std::fs::read(&dest).unwrap(), std::fs::read(&clip).unwrap());
        assert!(std::fs::read_dir(store.join("show")).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".wyvern-part")));
        // the card's checksum no longer matches: refused, nothing left behind
        let mut wrong = Some("0000000000000000".to_string());
        assert!(fs_copy(&ctx, 0, &json!({"kind": "inplace"}), &clip, &store.join("show/B.mxf"), "xxh64", "checksum", &mut wrong, 0, &mut |_| {}).is_err());
        assert!(!store.join("show/B.mxf").exists() && !store.join("show/.B.mxf.wyvern-part").exists());
        if cfg!(target_os = "macos") {
            assert!(cloned, "APFS clones");
        }
        // any other kind of location is a copy of its own, on whatever disk
        let o = fs_copy(&ctx, 0, &json!({"kind": "local"}), &clip, &store.join("show/C.mxf"), "xxh64", "checksum", &mut known, 0, &mut |_| {}).unwrap();
        assert_eq!(o.method, "checksum");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A recording copied into the show's storage the way the copy job does it, saying how far it has gone as it
    /// goes. Saying so takes the database, so the copy must not be holding it: on the reference job's footage it
    /// was, and every job and every page stopped. The copy runs on a thread of its own here, so that a lock held
    /// across it fails this test instead of hanging it.
    #[test]
    fn a_copy_lets_the_database_go_while_it_copies() {
        let dir = std::env::temp_dir().join(format!("wyvern-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (card, store) = (dir.join("card"), dir.join("store"));
        std::fs::create_dir_all(&card).unwrap();
        std::fs::create_dir_all(&store).unwrap();
        let clip = card.join("RoomA_.mp4");
        std::fs::write(&clip, vec![7u8; 3 << 20]).unwrap();
        let conn = db::open(&dir.join("t.db")).unwrap();
        conn.execute("INSERT INTO storage_locations (id, name, kind, path, enabled) VALUES (1, 'Here', 'local', ?, 1)", [store.to_string_lossy()]).unwrap();
        conn.execute("INSERT INTO cascades (id, name, steps) VALUES (1, 'One place', '[{\"location_id\": 1}]')", []).unwrap();
        conn.execute("INSERT INTO shows (id, name, folder_name, cascade_id, auto_inspect) VALUES (1, 'S', 'show', 1, 0)", []).unwrap();
        conn.execute(
            "INSERT INTO assets (id, show_id, source_path, rel_path, file_name, size, mtime, kind, status, dest_rel, created_at) VALUES (1, 1, ?, 'RoomA_.mp4', 'RoomA_.mp4', ?, 1765000000, 'other', 'scanned', '01_INGEST/RoomA_.mp4', '')",
            rusqlite::params![clip.to_string_lossy(), 3i64 << 20],
        )
        .unwrap();
        let job_id = jobs::enqueue(&conn, "copy", 1, Some(1), None, None, "RoomA_.mp4").unwrap();
        let ctx = Arc::new(Ctx { db: std::sync::Mutex::new(conn), data_dir: dir.clone(), cancels: std::sync::Mutex::new(Default::default()) });
        let job = Job { id: job_id, kind: "copy".into(), show_id: 1, asset_id: Some(1), offload_id: None, ref_id: None };
        let (tx, rx) = mpsc::channel();
        let on = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(copy_asset(&on, &job).map_err(|e| e.to_string()));
        });
        let done = rx.recv_timeout(std::time::Duration::from_secs(60)).expect("the copy did not finish: it holds the database while it says how far it has gone");
        assert_eq!(done, Ok(()));
        let c = ctx.db();
        let job_row = db::must(&c, "SELECT * FROM jobs WHERE id=?", &[json!(job_id)], "job").unwrap();
        assert!(s(&job_row, "said_at") != "", "the copy said how far it had gone: {job_row}");
        assert_eq!(s(&db::must(&c, "SELECT status FROM assets WHERE id=1", &[], "recording").unwrap(), "status"), "copied");
        assert_eq!(std::fs::read(store.join("show/01_INGEST/RoomA_.mp4")).unwrap().len(), 3 << 20);
    }
}

//! Copies out: a folder of the show sent to a drive, every file proved.
//!
//! This is the copy that leaves the building, so it is built on what went wrong on the
//! job Wyvern is modelled on:
//!
//! - Only what the drive lacks is sent. A file is there if it is at the same place
//!   with the same size; places are compared by `names::key`, because an exFAT drive
//!   hands accented names back in pieces, and the drive's own spelling of a folder is
//!   the one written into.
//! - Each file is written under a temporary name past the system's cache, flushed all
//!   the way to the disk, read back from the disk, compared, and only then given its
//!   name and its time. A copy read back through the cache proves nothing.
//! - A large file on the drive of another size is somebody's copy in progress, or
//!   somebody's file: it is left alone and said. A file that is there empty is
//!   replaced; so is a note, a list or a timeline that has changed, and the one that
//!   was on the drive is kept there under a name that says so (`name OLD.ext`).
//!   Nothing on a drive is deleted, and nothing with anything in it is written over.
//! - What was set aside here is set aside on the drive the same way. When a file is
//!   made again, the one before is kept beside it as `name OLD.ext`; the drive's file
//!   of that name is that same one before, so it takes its OLD name there (a rename,
//!   not a second copy) and the new one is then sent under the name.
//! - One writer a volume. Volumes side by side.
//! - It waits while another program has files open where it is going to write.
//! - A folder that is still being made is passed over, and whatever makes a folder
//!   waits for a copy to leave it: nothing is rewritten while it is being copied from.

use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::names::Listing;
use crate::{finish, probe, storage, Ctx};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What a file is called while it is being written.
pub const PART: &str = ".wyvern-part";
/// Left in a folder while it is being made: the process that is making it.
pub const MAKING: &str = ".wyvern-making";
const LOCK: &str = ".wyvern-copying";
/// Files at the top of a folder that are Wyvern's own working, and no part of what is
/// handed over: the book of the one-copy folder (which recording is where).
const OWN: &[&str] = &["backup.json"];

pub struct Opts {
    /// how long another program must have had nothing open in the destination, once it has been seen at work there
    pub quiet: Duration,
    /// a note, a list or a timeline up to this size that differs on the drive is replaced; anything else that differs is left alone
    pub small: u64,
    /// count what would be done, and do none of it
    pub dry: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { quiet: Duration::from_secs(120), small: 8 << 20, dry: false }
    }
}

/// What a copy out did (or, dry, would do).
#[derive(Default, Debug, Clone)]
pub struct Tally {
    /// files in the folder being sent
    pub files: usize,
    pub all_bytes: u64,
    /// written (dry: to write) and their bytes
    pub copied: usize,
    pub bytes: u64,
    /// already on the drive
    pub there: usize,
    /// small files that had changed, or were there empty, and were written again
    pub replaced: Vec<String>,
    /// on the drive at another size, left alone
    pub left: Vec<String>,
    /// renamed on the drive to the OLD name they were given here
    pub set_aside: Vec<String>,
    pub failed: Vec<(String, String)>,
    /// folders passed over because they were still being made
    pub being_made: Vec<String>,
    /// proxies and half-written files passed over
    pub passed: usize,
    /// folders that were not on the drive before (the topmost of each)
    pub new_folders: Vec<String>,
    pub seconds: f64,
}

impl Tally {
    pub fn json(&self) -> Value {
        json!({"files": self.files, "all_bytes": self.all_bytes, "copied": self.copied, "bytes": self.bytes, "there": self.there, "replaced": self.replaced, "left": self.left, "set_aside": self.set_aside,
               "failed": self.failed.iter().map(|(f, e)| json!({"file": f, "error": e})).collect::<Vec<_>>(), "being_made": self.being_made, "passed": self.passed,
               "new_folders": self.new_folders, "seconds": self.seconds, "rate": if self.seconds > 0.5 { self.bytes as f64 / self.seconds } else { 0.0 }})
    }
}

pub(crate) fn is_text(name: &str) -> bool {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    ["txt", "json", "xml", "fcpxml", "edl", "srt", "vtt", "csv", "md", "html", "otio", "drp", "xlsx", "pdf"].contains(&ext.as_str())
}

fn alive(pid: u32) -> bool {
    if cfg!(unix) {
        Command::new("kill").args(["-0", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
    } else {
        true
    }
}

fn pid_in(file: &Path) -> Option<u32> {
    std::fs::read_to_string(file).ok()?.split_whitespace().next()?.parse().ok()
}

// ---------------------------------------------------------------- made and copied, never both at once

static READING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// A folder a copy out is inside, for as long as this is kept.
struct Reading(PathBuf);

impl Reading {
    fn of(dir: &Path) -> Reading {
        READING.lock().unwrap_or_else(|p| p.into_inner()).push(dir.to_path_buf());
        Reading(dir.to_path_buf())
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        let mut r = READING.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(k) = r.iter().rposition(|p| *p == self.0) {
            r.remove(k);
        }
    }
}

/// Is a copy out inside this folder now?
pub fn being_read(dir: &Path) -> bool {
    READING.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|p| p.starts_with(dir))
}

pub(crate) fn being_made(dir: &Path) -> bool {
    let mark = dir.join(MAKING);
    match pid_in(&mark) {
        Some(pid) if alive(pid) => true,
        Some(_) => {
            // whatever was making it is gone
            let _ = std::fs::remove_file(&mark);
            false
        }
        None => false,
    }
}

/// A folder being made or changed, for as long as this is kept: a copy out passes it
/// over meanwhile.
pub struct Making(PathBuf);

impl Drop for Making {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join(MAKING));
    }
}

/// Say that `dir` is about to be made or changed, and wait until nothing is copying
/// out of it: neither a copy of Wyvern's, nor another program with files open in it.
/// `say` is told what is being waited for, and stops the wait by answering false.
pub fn making(dir: &Path, say: &mut dyn FnMut(&str) -> bool) -> Result<Making> {
    let existed = dir.is_dir();
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(MAKING), std::process::id().to_string())?;
    let guard = Making(dir.to_path_buf());
    while being_read(dir) {
        if !say(&format!("waiting: {} is being copied to a drive", dir.file_name().unwrap_or_default().to_string_lossy())) {
            bail!("cancelled");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if existed {
        wait_quiet(dir, Duration::from_secs(20), say)?;
    }
    Ok(guard)
}

// ---------------------------------------------------------------- other programs at work

/// Which other programs have files open under `dir`, and how many each. None if that
/// could not be found out in good time.
pub fn busy(dir: &Path) -> Option<Vec<(String, usize)>> {
    if !cfg!(unix) {
        return Some(Vec::new());
    }
    let root = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let (plain, real) = (dir.to_string_lossy().to_string(), root.to_string_lossy().to_string());
    // -b: never wait on a disk that has stopped answering; -w: no warnings; fields: process, command, name
    let mut child = Command::new("lsof").args(["-b", "-w", "-F", "pcn"]).stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null()).spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = out.read_to_string(&mut text);
        text
    });
    let began = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if began.elapsed() > Duration::from_secs(20) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return None,
        }
    }
    let text = reader.join().ok()?;
    let me = std::process::id().to_string();
    let (mut pid, mut cmd) = (String::new(), String::new());
    let mut found: Vec<(String, usize)> = Vec::new();
    for l in text.lines() {
        match l.split_at_checked(1) {
            Some(("p", v)) => pid = v.to_string(),
            Some(("c", v)) => cmd = v.to_string(),
            Some(("n", v)) if pid != me => {
                let inside = |root: &str| v.strip_prefix(root).map(|rest| rest.starts_with('/')).unwrap_or(false);
                if inside(&plain) || inside(&real) {
                    match found.iter_mut().find(|f| f.0 == cmd) {
                        Some(f) => f.1 += 1,
                        None => found.push((cmd.clone(), 1)),
                    }
                }
            }
            _ => {}
        }
    }
    Some(found)
}

fn busy_words(who: &[(String, usize)], dir: &Path) -> String {
    format!("waiting: {} in {}", who.iter().map(|(c, n)| format!("{c} has {n} file{} open", if *n == 1 { "" } else { "s" })).collect::<Vec<_>>().join(", "), dir.display())
}

/// Wait while another program has files open under `dir`. Nothing open at two looks a
/// second apart: go on at once. Something seen: wait until there has been nothing for
/// `quiet`.
pub fn wait_quiet(dir: &Path, quiet: Duration, say: &mut dyn FnMut(&str) -> bool) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut seen = false;
    let mut silent_since = Instant::now();
    let mut looks = 0;
    loop {
        match busy(dir) {
            // it cannot be found out: go on, as a copy with no such check would
            None => return Ok(()),
            Some(who) if who.is_empty() => {
                looks += 1;
                if (!seen && looks >= 2) || (seen && silent_since.elapsed() >= quiet) {
                    return Ok(());
                }
                if seen && !say(&format!("waiting: nothing open in {} for {:.0} s of the {:.0} s asked", dir.display(), silent_since.elapsed().as_secs_f64(), quiet.as_secs_f64())) {
                    bail!("cancelled");
                }
            }
            Some(who) => {
                seen = true;
                silent_since = Instant::now();
                if !say(&busy_words(&who, dir)) {
                    bail!("cancelled");
                }
            }
        }
        std::thread::sleep(Duration::from_millis(if seen { 2000 } else { 1000 }));
    }
}

// ---------------------------------------------------------------- one writer a volume

/// The volume a path is on, and where that volume starts.
pub(crate) fn volume(path: &Path) -> (u64, PathBuf) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mut at = path.to_path_buf();
        while !at.exists() {
            match at.parent() {
                Some(p) => at = p.to_path_buf(),
                None => break,
            }
        }
        let dev = std::fs::metadata(&at).map(|m| m.dev()).unwrap_or(0);
        let mut top = at.clone();
        while let Some(p) = top.parent() {
            if std::fs::metadata(p).map(|m| m.dev()).unwrap_or(u64::MAX) != dev {
                break;
            }
            top = p.to_path_buf();
        }
        (dev, top)
    }
    #[cfg(not(unix))]
    {
        (0, path.ancestors().last().unwrap_or(path).to_path_buf())
    }
}

static WRITING: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// The one writer of a volume, for as long as this is kept.
pub struct Writer {
    dev: u64,
    file: Option<PathBuf>,
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(f) = &self.file {
            let _ = std::fs::remove_file(f);
        }
        let mut w = WRITING.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(k) = w.iter().position(|d| *d == self.dev) {
            w.remove(k);
        }
    }
}

/// Become the one writer of the volume `dst` is on: wait for another copy of Wyvern's
/// to that volume, in this program or another on this computer, to finish.
pub fn writer(dst: &Path, say: &mut dyn FnMut(&str) -> bool) -> Result<Writer> {
    let (dev, top) = volume(dst);
    loop {
        {
            let mut w = WRITING.lock().unwrap_or_else(|p| p.into_inner());
            if !w.contains(&dev) {
                // a file on the volume itself keeps out another Wyvern; where one cannot be written, this program's own count still holds
                let lock = dst.ancestors().find(|p| p.is_dir()).map(|p| if p.starts_with(&top) { p.join(LOCK) } else { top.join(LOCK) });
                let other = lock.as_ref().and_then(|l| pid_in(l)).filter(|p| *p != std::process::id() && alive(*p));
                if other.is_none() {
                    w.push(dev);
                    let file = lock.filter(|l| std::fs::write(l, format!("{} wyvern", std::process::id())).is_ok());
                    return Ok(Writer { dev, file });
                }
            }
        }
        if !say("waiting: another copy is being written to this drive (one at a time to a drive)") {
            bail!("cancelled");
        }
        std::thread::sleep(Duration::from_millis(700));
    }
}

// ---------------------------------------------------------------- one file

/// Copy one file and prove it: written under a temporary name past the cache, flushed
/// to the disk, read back from the disk, compared, then named and given the source's
/// time. `tick` is told of bytes handled and stops the copy by answering false. If
/// something with anything in it is already at `dst`, it is set aside there first,
/// once the new file is proved (unless the same thing has been set aside already):
/// the answer says where.
pub fn copy_one(src: &Path, dst: &Path, tick: &mut dyn FnMut(u64) -> bool) -> Result<(u64, Option<PathBuf>)> {
    let dir = dst.parent().ok_or_else(|| anyhow!("nowhere to write"))?;
    std::fs::create_dir_all(dir).map_err(|e| anyhow!("cannot make {}: {e}", dir.display()))?;
    let md = std::fs::metadata(src)?;
    let tmp = dir.join(format!(".{}{PART}", dst.file_name().unwrap_or_default().to_string_lossy()));
    let res = (|| -> Result<(u64, Option<PathBuf>)> {
        let mut buf = vec![0u8; 4 << 20];
        let sent = {
            let mut f = File::open(src).map_err(|e| anyhow!("cannot read it: {e}"))?;
            storage::uncached(&f);
            let mut o = File::create(&tmp).map_err(|e| anyhow!("cannot write there: {e}"))?;
            storage::uncached(&o);
            let mut h = xxhash_rust::xxh64::Xxh64::new(0);
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                o.write_all(&buf[..n])?;
                if !tick(n as u64) {
                    bail!("cancelled");
                }
            }
            // all the way to the disk: on macOS a full flush, not only into the drive's own cache
            o.sync_all()?;
            h.digest()
        };
        let back = {
            let mut f = File::open(&tmp)?;
            storage::uncached(&f);
            let mut h = xxhash_rust::xxh64::Xxh64::new(0);
            let mut got = 0u64;
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                got += n as u64;
                if !tick(0) {
                    bail!("cancelled");
                }
            }
            if got != md.len() {
                bail!("the copy is {got} bytes and the file is {}", md.len());
            }
            h.digest()
        };
        if back != sent {
            bail!("the copy read back from the drive differently from what was sent");
        }
        let _ = filetime::set_file_mtime(&tmp, filetime::FileTime::from_last_modification_time(&md));
        // what is at the name now is not written over: it is kept beside the new one
        let old = if std::fs::metadata(dst).map(|m| m.len() > 0).unwrap_or(false) && !crate::keep::kept(dst) { crate::keep::aside(dst)? } else { None };
        std::fs::rename(&tmp, dst)?;
        Ok((md.len(), old))
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

// ---------------------------------------------------------------- a folder

struct Walk<'a> {
    opts: &'a Opts,
    t: Tally,
    /// told the file in hand and the bytes handled; answers false to stop
    tick: &'a mut dyn FnMut(&str, u64) -> bool,
}

fn size_words(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.2} GB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else {
        format!("{n} bytes")
    }
}

fn send_dir(w: &mut Walk, src: &Path, dst: &Path, rel: &str, under_new: bool) -> Result<()> {
    let _inside = Reading::of(src);
    if being_made(src) {
        w.t.being_made.push(rel.trim_end_matches('/').to_string());
        return Ok(());
    }
    let mut listing = Listing::read(dst);
    let mut entries: Vec<_> = std::fs::read_dir(src).map_err(|e| anyhow!("cannot read {}: {e}", src.display()))?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    // What was set aside here is set aside on the drive the same way: a file here under an OLD name that the
    // drive lacks, while the drive has the same file under the name it had before, is that file. It takes its
    // OLD name on the drive (nothing is copied twice, nothing is lost), and the name is free for the new one.
    for e in &entries {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || listing.get(&name).is_some() {
            continue;
        }
        let (Some(before), Ok(md)) = (crate::keep::plain_name(&name), e.metadata()) else { continue };
        let Some((actual, false, there)) = listing.get(&before).cloned() else { continue };
        if !md.is_file() || md.len() != there {
            continue;
        }
        let on_drive = dst.join(&actual);
        // a small file is read and compared; a large one is the same file if its size and its time are
        let same = if there <= w.opts.small {
            crate::keep::same(&e.path(), &on_drive)
        } else {
            std::fs::metadata(&on_drive).map(|m| (filetime::FileTime::from_last_modification_time(&m).unix_seconds() - filetime::FileTime::from_last_modification_time(&md).unix_seconds()).abs() <= 2).unwrap_or(false)
        };
        if !same || (!w.opts.dry && std::fs::rename(&on_drive, dst.join(&name)).is_err()) {
            continue;
        }
        listing.by_key.remove(&crate::names::key(&before));
        listing.by_key.insert(crate::names::key(&name), (name.clone(), false, there));
        w.t.set_aside.push(format!("{rel}{before} is now “{name}”, as it is here"));
    }
    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        let p = e.path();
        if name.starts_with('.') {
            // hidden files, marks of Wyvern's, anything half-written
            if name.ends_with(PART) || name.ends_with(".tmp") {
                w.t.passed += 1;
            }
            continue;
        }
        if rel.is_empty() && OWN.contains(&name.as_str()) {
            continue;
        }
        let rel_name = format!("{rel}{name}");
        if p.is_dir() {
            let to = listing.place(dst, &name);
            let new = !under_new && !to.is_dir();
            let made_before = w.t.being_made.len();
            send_dir(w, &p, &to, &format!("{rel_name}/"), under_new || new)?;
            if new && w.t.being_made.len() == made_before && (w.opts.dry || to.is_dir()) {
                w.t.new_folders.push(rel_name);
            }
            continue;
        }
        if probe::not_footage(&p) == Some("proxy") {
            w.t.passed += 1;
            continue;
        }
        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
        w.t.files += 1;
        w.t.all_bytes += size;
        let (to, replacing) = match listing.get(&name) {
            Some((_, true, _)) => {
                w.t.failed.push((rel_name, "a folder of that name is on the drive".into()));
                continue;
            }
            Some((actual, false, there)) => {
                let to = dst.join(actual);
                let small_text = size <= w.opts.small && *there <= w.opts.small && is_text(&name);
                if *there == size {
                    // a note, a list or a timeline of the same length may still have changed
                    if !(small_text && std::fs::read(&p).ok() != std::fs::read(&to).ok()) {
                        w.t.there += 1;
                        continue;
                    }
                } else if !(small_text || (*there == 0 && size > 0)) {
                    w.t.left.push(format!("{rel_name}: {} on the drive, {} here", size_words(*there), size_words(size)));
                    continue;
                }
                (to, true)
            }
            None => (dst.join(&name), false),
        };
        if w.opts.dry {
            if replacing {
                w.t.replaced.push(rel_name);
            } else {
                w.t.copied += 1;
                w.t.bytes += size;
            }
            continue;
        }
        let tick = &mut *w.tick;
        let began = Instant::now();
        match copy_one(&p, &to, &mut |n| tick(&rel_name, n)) {
            Ok((n, old)) => {
                w.t.seconds += began.elapsed().as_secs_f64();
                w.t.bytes += n;
                if replacing {
                    w.t.replaced.push(match old {
                        Some(o) => format!("{rel_name} (the one that was on the drive is kept as “{}”)", o.file_name().unwrap_or_default().to_string_lossy()),
                        None => rel_name,
                    });
                } else {
                    w.t.copied += 1;
                }
            }
            Err(e) if e.to_string() == "cancelled" => return Err(e),
            Err(e) => w.t.failed.push((rel_name, e.to_string())),
        }
    }
    Ok(())
}

/// Send what `dst` lacks of the folder `src`. Nothing at `dst` is removed, and nothing
/// there is overwritten but a file that is empty or a small note that has changed.
pub fn push(src: &Path, dst: &Path, opts: &Opts, tick: &mut dyn FnMut(&str, u64) -> bool) -> Result<Tally> {
    if !src.is_dir() {
        bail!("{} is not there to send", src.display());
    }
    let mut w = Walk { opts, t: Tally::default(), tick };
    send_dir(&mut w, src, dst, "", !dst.is_dir())?;
    Ok(w.t)
}

/// Where a copy out stands, without writing anything: for each folder at the top of
/// `src` (a day, usually), whether the drive has all of it, none of it, or how much is
/// still to go.
pub fn survey(src: &Path, dst: &Path, rate: f64) -> Result<Value> {
    let opts = Opts { dry: true, ..Default::default() };
    let mut parts = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(src).map_err(|e| anyhow!("cannot read {}: {e}", src.display()))?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    let listing = Listing::read(dst);
    let (mut loose, mut all) = (Tally::default(), Tally::default());
    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || OWN.contains(&name.as_str()) {
            continue;
        }
        let t = if e.path().is_dir() {
            push(&e.path(), &listing.place(dst, &name), &opts, &mut |_, _| true)?
        } else {
            // a file at the top: counted with the others at the top
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            let there = listing.get(&name).map(|x| x.2 == size).unwrap_or(false);
            loose.files += 1;
            loose.all_bytes += size;
            if there {
                loose.there += 1;
            } else {
                loose.copied += 1;
                loose.bytes += size;
            }
            continue;
        };
        all.files += t.files;
        all.all_bytes += t.all_bytes;
        all.there += t.there;
        all.copied += t.copied + t.replaced.len();
        all.bytes += t.bytes;
        all.left.extend(t.left.iter().map(|l| format!("{name}/{l}")));
        parts.push(part(&name, &t, rate));
    }
    if loose.files > 0 {
        all.files += loose.files;
        all.all_bytes += loose.all_bytes;
        all.there += loose.there;
        all.copied += loose.copied;
        all.bytes += loose.bytes;
        parts.push(part("(files at the top)", &loose, rate));
    }
    Ok(json!({"src": src.to_string_lossy(), "dst": dst.to_string_lossy(), "parts": parts, "files": all.files, "bytes": all.all_bytes, "to_go_files": all.copied, "to_go_bytes": all.bytes, "left": all.left,
              "state": state(&all), "eta_s": if rate > 0.0 { all.bytes as f64 / rate } else { 0.0 }}))
}

fn state(t: &Tally) -> &'static str {
    if t.files == 0 {
        "nothing to send"
    } else if t.copied == 0 && t.replaced.is_empty() {
        if t.left.is_empty() { "complete" } else { "complete, but for files of another size" }
    } else if t.there == 0 && t.left.is_empty() {
        "not started"
    } else {
        "part there"
    }
}

fn part(name: &str, t: &Tally, rate: f64) -> Value {
    json!({"name": name, "files": t.files, "bytes": t.all_bytes, "to_go_files": t.copied + t.replaced.len(), "to_go_bytes": t.bytes, "state": state(t), "left": t.left.len(), "being_made": t.being_made,
           "eta_s": if rate > 0.0 { t.bytes as f64 / rate } else { 0.0 }})
}

// ---------------------------------------------------------------- how the drive is plugged in

/// What `pmset -g batt` says: whether the computer is running on its battery, and how
/// full that is. None when it says nothing that can be read.
pub fn battery(text: &str) -> Option<(bool, Option<i64>)> {
    let first = text.lines().next()?;
    if !first.contains("drawing from") {
        return None;
    }
    let percent = text.lines().skip(1).find_map(|l| l.split('%').next().filter(|_| l.contains('%')).and_then(|b| b.rsplit(|c: char| !c.is_ascii_digit()).next()).and_then(|n| n.parse().ok()));
    Some((first.contains("Battery"), percent))
}

/// Whether this computer is on its battery: a long copy started on one can run it flat
/// part-way. Only a Mac is asked.
pub fn power() -> Option<Value> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = std::process::Command::new("pmset").args(["-g", "batt"]).output().ok()?;
    battery(&String::from_utf8_lossy(&out.stdout)).map(|(on, percent)| json!({"battery": on, "percent": percent}))
}

/// From what `ioreg -r -c IOUSBHostDevice -l` says: for each disk (by its BSD name),
/// the USB device it is in and the slowest link between it and the computer, in bits
/// a second.
pub fn usb_links(ioreg: &str) -> Vec<(String, String, u64)> {
    let mut stack: Vec<(usize, String, Option<u64>)> = Vec::new();
    let mut top_is_last = false;
    let mut out = Vec::new();
    for l in ioreg.lines() {
        if let Some(at) = l.find("+-o ") {
            while stack.last().map(|x| x.0 >= at).unwrap_or(false) {
                stack.pop();
            }
            top_is_last = l.contains("class IOUSBHostDevice");
            if top_is_last {
                let name = l[at + 4..].split("  <").next().unwrap_or("").split('@').next().unwrap_or("").trim().to_string();
                stack.push((at, name, None));
            }
            continue;
        }
        let Some((key, value)) = l.split_once(" = ") else { continue };
        let key = key.trim_start_matches([' ', '|']).trim().trim_matches('"');
        if key == "UsbLinkSpeed" && top_is_last {
            if let (Some(top), Ok(v)) = (stack.last_mut(), value.trim().parse::<u64>()) {
                top.2.get_or_insert(v);
            }
        } else if key == "BSD Name" {
            if let Some(top) = stack.last() {
                let slowest = stack.iter().filter_map(|x| x.2).min().unwrap_or(0);
                out.push((value.trim().trim_matches('"').to_string(), top.1.clone(), slowest));
            }
        }
    }
    out
}

fn run_briefly(cmd: &mut Command, limit: Duration) -> Option<String> {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null()).spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = out.read_to_string(&mut text);
        text
    });
    let began = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            // a command that touches a drive that has stopped answering can hang: it is not waited for
            Ok(None) if began.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(_) => return None,
        }
    }
    reader.join().ok()
}

/// How the drive `path` is on is plugged in, if it is on USB: the device, the slowest
/// link on the way to it in bits a second, and words for it if that is slow.
pub fn link_of(path: &Path) -> Option<Value> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let at = path.ancestors().find(|p| p.exists())?;
    let df = run_briefly(Command::new("df").arg("-P").arg(at), Duration::from_secs(8))?;
    let dev = df.lines().last()?.split_whitespace().next()?.strip_prefix("/dev/")?.to_string();
    let reg = run_briefly(Command::new("ioreg").args(["-r", "-c", "IOUSBHostDevice", "-l", "-w0"]), Duration::from_secs(8))?;
    let (_, device, bps) = usb_links(&reg).into_iter().find(|x| x.0 == dev)?;
    Some(json!({"device": device, "bps": bps, "words": link_words(&device, bps)}))
}

/// What to say of a USB link, if it is one to say something about.
pub fn link_words(device: &str, bps: u64) -> Option<String> {
    let speed = if bps >= 1_000_000_000 { format!("{} Gb/s", bps / 1_000_000_000) } else { format!("{} Mb/s", bps / 1_000_000) };
    match bps {
        0 => None,
        b if b <= 480_000_000 => Some(format!("{device} is on a USB 2 link ({speed}): about 40 MB/s at best, shared with anything else on the same hub. Plug it straight into a fast port, or into a hub that is itself on one, and a copy goes ten times faster or more.")),
        b if b < 10_000_000_000 => Some(format!("{device} is on a {speed} link: a 10 Gb/s port would be about twice as fast.")),
        _ => None,
    }
}

// ---------------------------------------------------------------- the job

/// Where a show sends what: its drives, from the finishing settings.
/// Room left on the drive that holds `path`, in bytes, as `df` gives it; None where it
/// cannot be told.
pub fn free_bytes(path: &Path) -> Option<u64> {
    let out = std::process::Command::new("df").arg("-k").arg(path).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().nth(1)?;
    // Filesystem 1024-blocks Used Available ...: the name of the filesystem can hold spaces, the numbers cannot
    let nums: Vec<u64> = line.split_whitespace().filter_map(|w| w.parse().ok()).collect();
    nums.get(2).map(|k| k * 1024)
}

/// What is said when what is to be sent does not fit on the drive: nothing is begun.
pub fn too_big(to_go: u64, free: u64, drive: &str) -> Option<String> {
    // a little left over for the folders and the record of what the drive holds
    (to_go + (64 << 20) > free).then(|| format!("{} to send and {} free on {drive}: it does not fit, and nothing was written.", size_words(to_go), size_words(free)))
}

pub fn drives(show: &Value) -> Vec<Value> {
    finish::section(show, "deliver")["drives"].as_array().cloned().unwrap_or_default()
}

/// The folder of the show that `what` names ("backup", "handoff"), if storage for the
/// show is here.
pub fn source(c: &rusqlite::Connection, show: &Value, what: &str) -> Result<PathBuf> {
    let root = storage::work_root(c, show)?.ok_or_else(|| anyhow!("no storage location of this show is mounted on this computer"))?;
    Ok(match what {
        "backup" => root.join(s(&finish::section(show, "backup"), "folder")),
        // the editor's folders: the part of their place that does not change from session to session
        "handoff" => {
            let tpl = s(&finish::section(show, "handoff"), "folder");
            let fixed: Vec<&str> = tpl.split('/').take_while(|p| !p.contains('{')).collect();
            if fixed.is_empty() {
                bail!("the editor's folders have no folder of their own to send (their place starts with a token)");
            }
            root.join(fixed.join("/"))
        }
        other => bail!("{other} is not something that is sent"),
    })
}

/// Queue a copy of `what` to the drive named `drive`. Gives the row of `outputs` that
/// holds what happened.
pub fn queue(c: &rusqlite::Connection, show: &Value, drive: &str, what: &str) -> Result<i64> {
    let show_id = i(show, "id").unwrap_or(0);
    let d = drives(show).into_iter().find(|d| s(d, "name") == drive).ok_or_else(|| anyhow!("there is no drive named {drive} in this show's copies out"))?;
    if s(&d, "path").trim().is_empty() {
        bail!("{drive} has no folder to copy into");
    }
    let label = format!("{what} > {drive}");
    if let Some(o) = db::one(c, "SELECT o.id FROM outputs o JOIN jobs j ON j.kind='push' AND j.ref_id=o.id AND j.status IN ('queued','running') WHERE o.kind='push' AND o.show_id=? AND o.label=?", &[json!(show_id), json!(label)])? {
        return Ok(i(&o, "id").unwrap_or(0));
    }
    let last = db::one(c, "SELECT detail FROM outputs WHERE kind='push' AND show_id=? AND label=?", &[json!(show_id), json!(label)])?.map(|o| o["detail"]["rate"].clone()).unwrap_or(Value::Null);
    let out = finish::put_output(c, show_id, None, None, "push", &label, None, "queued", None, json!({"what": what, "drive": drive, "rate": last}))?;
    jobs::enqueue(c, "push", show_id, None, None, Some(out), &format!("copy of {} to {drive}", if what == "backup" { "the one-copy folder" } else { "the editor's folders" }))?;
    Ok(out)
}

fn takes(drive: &Value, what: &str) -> bool {
    drive["what"].as_array().map(|a| a.iter().any(|w| w.as_str() == Some(what))).unwrap_or(true)
}

/// Something has just been made and proved: queue its copy to every drive that takes
/// it, if this show sends things as soon as they are ready. How many were queued.
pub fn queue_ready(c: &rusqlite::Connection, show: &Value, what: &str) -> Result<usize> {
    if finish::section(show, "deliver")["auto"] != json!(true) {
        return Ok(0);
    }
    let mut n = 0;
    for d in drives(show) {
        if takes(&d, what) && !s(&d, "path").trim().is_empty() {
            queue(c, show, &s(&d, "name"), what)?;
            n += 1;
        }
    }
    Ok(n)
}

impl Tally {
    /// Take in a later pass over the same folder.
    fn and(&mut self, t: Tally) {
        self.files = t.files;
        self.all_bytes = t.all_bytes;
        self.there = t.there;
        self.passed = t.passed;
        self.left = t.left;
        self.being_made = t.being_made;
        self.copied += t.copied;
        self.bytes += t.bytes;
        self.seconds += t.seconds;
        for (list, more) in [(&mut self.replaced, t.replaced), (&mut self.new_folders, t.new_folders), (&mut self.set_aside, t.set_aside)] {
            for m in more {
                if !list.contains(&m) {
                    list.push(m);
                }
            }
        }
        self.failed.extend(t.failed);
    }
}

/// Where on a drive a folder of the show goes: under the drive's folder, by its own name.
pub fn dest(drive: &Value, src: &Path) -> PathBuf {
    PathBuf::from(s(drive, "path").trim()).join(src.file_name().unwrap_or_default())
}

pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let out_id = job.ref_id.ok_or_else(|| anyhow!("nothing to send"))?;
    let set = |status: &str, path: Option<&str>, err: Option<&str>, detail: Option<Value>| {
        let c = ctx.db();
        let _ = db::exec(&c, "UPDATE outputs SET status=?, path=COALESCE(?, path), error=?, at=? WHERE id=?", &[json!(status), json!(path), json!(err), json!(db::now()), json!(out_id)]);
        if let Some(d) = detail {
            let _ = db::exec(&c, "UPDATE outputs SET detail=? WHERE id=?", &[d, json!(out_id)]);
        }
    };
    let res = (|| -> Result<(PathBuf, Value)> {
        let (src, dst, opts, what, drive) = {
            let c = ctx.db();
            let row = db::must(&c, "SELECT * FROM outputs WHERE id=?", &[json!(out_id)], "output")?;
            let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
            let (what, drive) = (s(&row["detail"], "what"), s(&row["detail"], "drive"));
            let d = drives(&show).into_iter().find(|d| s(d, "name") == drive).ok_or_else(|| anyhow!("there is no drive named {drive} in this show's copies out"))?;
            let src = source(&c, &show, &what)?;
            let opt = finish::section(&show, "deliver");
            let opts = Opts { quiet: Duration::from_secs_f64(db::f(&opt, "quiet_s").unwrap_or(120.0).clamp(0.0, 3600.0)), small: (db::f(&opt, "small_mb").unwrap_or(8.0).clamp(0.0, 1024.0) * 1048576.0) as u64, dry: false };
            (src.clone(), dest(&d, &src), opts, what, drive)
        };
        set("running", Some(&dst.to_string_lossy()), None, None);
        // the drive's folder must be there: a drive that is not plugged in is not a folder to be made on the system disk
        let home = dst.parent().unwrap_or(&dst);
        if !home.is_dir() {
            bail!("{} is not there. Is the drive plugged in?", home.display());
        }
        let mut say = |m: &str| {
            jobs::progress(ctx, job.id, 0.0, m);
            !ctx.cancelled(job.id)
        };
        let link = link_of(&dst);
        let _writer = writer(&dst, &mut say)?;
        wait_quiet(&dst, opts.quiet, &mut say)?;
        let look = Opts { dry: true, quiet: opts.quiet, small: opts.small };
        let mut t = Tally::default();
        // a drive that cannot take it all is said before anything is written, not found file by file
        let first = push(&src, &dst, &look, &mut |_, _| true)?;
        if let Some(words) = free_bytes(home).and_then(|f| too_big(first.bytes, f, &drive)) {
            bail!("{words} Use a bigger drive, or send less to this one.");
        }
        loop {
            // what there is to do, so that progress means something
            let plan = push(&src, &dst, &look, &mut |_, _| true)?;
            let total = plan.bytes.max(1);
            let mut sent = 0u64;
            let mut last = Instant::now();
            let began = Instant::now();
            t.and(push(&src, &dst, &opts, &mut |name, n| {
                sent += n;
                if last.elapsed() > Duration::from_millis(700) {
                    last = Instant::now();
                    let rate = sent as f64 / began.elapsed().as_secs_f64().max(0.5);
                    jobs::progress(ctx, job.id, sent as f64 / total as f64, &format!("{name} · {:.0} MB/s · {} to go", rate / 1e6, size_words(total.saturating_sub(sent))));
                }
                !ctx.cancelled(job.id)
            })?);
            if !t.failed.is_empty() {
                break;
            }
            // folders that were still being made when this pass went by are waited for and sent as each is
            // ready; so is anything that has turned up meanwhile. A batch goes as soon as it is whole.
            let more = push(&src, &dst, &look, &mut |_, _| true)?;
            if more.copied > 0 || !more.replaced.is_empty() {
                continue;
            }
            if more.being_made.is_empty() {
                t.being_made.clear();
                break;
            }
            if !say(&format!("waiting: {} still being made ({})", if more.being_made.len() == 1 { "a folder is".to_string() } else { format!("{} folders are", more.being_made.len()) }, more.being_made[0])) {
                bail!("cancelled");
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        let mut detail = t.json();
        detail["what"] = json!(what);
        detail["drive"] = json!(drive);
        detail["link"] = link.unwrap_or(Value::Null);
        detail["src"] = json!(src.to_string_lossy());
        if t.bytes < (64 << 20) || t.seconds < 1.0 {
            // too little was written to tell how fast the drive is: the rate measured before still stands
            detail["rate"] = db::one(&ctx.db(), "SELECT detail FROM outputs WHERE id=?", &[json!(out_id)])?.map(|o| o["detail"]["rate"].clone()).unwrap_or(Value::Null);
        }
        // The last act of a copy: exactly what the drive holds now, kept on this computer. The drive leaves
        // when its owner says so, and what is made after that can only be sent on if this is known.
        detail["held"] = match crate::held::record(&dst, opts.small).and_then(|r| crate::held::save(&ctx.data_dir, job.show_id, &drive, &what, &r).map(|p| json!({"at": r["at"], "count": r["count"], "bytes": r["bytes"], "file": p.to_string_lossy()}))) {
            Ok(v) => v,
            Err(e) => json!({"error": format!("what the drive holds could not be recorded: {e}")}),
        };
        if !t.failed.is_empty() {
            set("failed", None, Some(&format!("{} file{} could not be copied: {}", t.failed.len(), if t.failed.len() == 1 { "" } else { "s" }, t.failed.iter().take(3).map(|(f, e)| format!("{f} ({e})")).collect::<Vec<_>>().join("; "))), Some(detail));
            bail!("{} file(s) could not be copied to {drive}", t.failed.len());
        }
        Ok((dst, detail))
    })();
    match res {
        Ok((dst, detail)) => {
            let words = format!("{} copied, {} already there", detail["copied"], detail["there"]);
            set("done", Some(&dst.to_string_lossy()), None, Some(detail));
            jobs::progress(ctx, job.id, 1.0, &words);
            Ok(())
        }
        Err(e) => {
            // a run that already said which files failed keeps what it said
            let said = db::one(&ctx.db(), "SELECT status FROM outputs WHERE id=?", &[json!(out_id)]).ok().flatten().map(|o| s(&o, "status") == "failed").unwrap_or(false);
            if !said {
                set(if e.to_string() == "cancelled" { "cancelled" } else { "failed" }, None, Some(&e.to_string()), None);
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On the Example Show dry run 935 GB was sent to a drive with 20 GB free: it filled, and 932 files failed one by
    /// one. What does not fit is now said before anything is written.
    #[test]
    fn what_does_not_fit_is_said_first() {
        let free = free_bytes(&std::env::temp_dir()).expect("df answers for the temporary folder");
        assert!(free > 0);
        assert!(free_bytes(Path::new("/no/such/place/at/all")).is_none());
        let gb = 1u64 << 30;
        assert!(too_big(10 * gb, 20 * gb, "Editor A").is_none());
        let said = too_big(935 * gb, 20 * gb, "Editor A").unwrap();
        assert!(said.contains("does not fit") && said.contains("Editor A"), "{said}");
        // what only just fits leaves room for the folders and the record of what the drive holds
        assert!(too_big(20 * gb - (32 << 20), 20 * gb, "Editor A").is_some());
    }

    fn tree(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wyvern-push-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(root: &Path, rel: &str, bytes: &[u8]) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    fn files(root: &Path) -> Vec<String> {
        let mut out: Vec<String> = walkdir::WalkDir::new(root).into_iter().flatten().filter(|e| e.file_type().is_file()).map(|e| e.path().strip_prefix(root).unwrap().to_string_lossy().to_string()).collect();
        out.sort();
        out
    }

    #[test]
    fn only_what_the_drive_lacks_and_every_file_proved() {
        let dir = tree("lacks");
        let (src, dst) = (dir.join("here/08_BACKUP"), dir.join("drive/08_BACKUP"));
        let big = vec![7u8; 9 << 20];
        put(&src, "Day 1/Room A/10.20 Compose - Ada/programme/RoomA_.mp4", &big);
        put(&src, "Day 1/Room A/10.20 Compose - Ada/camera/C0001.MP4", b"camera");
        put(&src, "Day 1/Room A/10.20 Compose - Ada/camera/Proxy/C0001.mov", b"a proxy Resolve made");
        put(&src, "Day 1/CONTENTS.txt", b"one line");
        put(&src, "Day 1/Room A/.hidden", b"x");
        put(&src, "backup.json", b"{}");
        put(&src, "Day 1/Room A/10.20 Compose - Ada/.RoomA_.mp4.wyvern-part", b"half");
        let old = filetime::FileTime::from_unix_time(1_765_360_800, 0);
        filetime::set_file_mtime(src.join("Day 1/Room A/10.20 Compose - Ada/camera/C0001.MP4"), old).unwrap();
        let opts = Opts { quiet: Duration::ZERO, ..Default::default() };

        // a look first: everything to go, nothing written
        let dry = push(&src, &dst, &Opts { dry: true, ..Default::default() }, &mut |_, _| true).unwrap();
        assert_eq!((dry.files, dry.copied, dry.there, dry.passed, dst.exists()), (3, 3, 0, 2, false));
        assert_eq!(dry.new_folders, Vec::<String>::new(), "the whole folder is new: no one folder of it is named");

        let t = push(&src, &dst, &opts, &mut |_, _| true).unwrap();
        assert_eq!((t.files, t.copied, t.there, t.bytes, t.failed.len(), t.left.len()), (3, 3, 0, big.len() as u64 + 6 + 8, 0, 0));
        // what is on the drive: the three files and nothing else (no proxy, nothing hidden, nothing half-written), each the same, with its time
        assert_eq!(files(&dst), vec!["Day 1/CONTENTS.txt", "Day 1/Room A/10.20 Compose - Ada/camera/C0001.MP4", "Day 1/Room A/10.20 Compose - Ada/programme/RoomA_.mp4"]);
        assert_eq!(std::fs::read(dst.join("Day 1/Room A/10.20 Compose - Ada/programme/RoomA_.mp4")).unwrap(), big);
        assert_eq!(filetime::FileTime::from_last_modification_time(&std::fs::metadata(dst.join("Day 1/Room A/10.20 Compose - Ada/camera/C0001.MP4")).unwrap()), old);

        // again: nothing to do
        let t = push(&src, &dst, &opts, &mut |_, _| true).unwrap();
        assert_eq!((t.copied, t.there, t.bytes, t.replaced.len()), (0, 3, 0, 0));

        // a note that changed is sent again, at the same length or another; a new session's folder is named as new
        put(&src, "Day 1/CONTENTS.txt", b"ONE LINE");
        put(&src, "Day 1/Room A/11.15 Gradle - Walter/programme/RoomA_ (2).mp4", b"second");
        // a big file on the drive of another size is somebody's: left alone and said. One that is there empty is replaced.
        put(&dst, "Day 1/Room A/10.20 Compose - Ada/programme/RoomA_.mp4", &big[..big.len() - 1]);
        put(&dst, "Day 1/Room A/10.20 Compose - Ada/camera/C0001.MP4", b"");
        let t = push(&src, &dst, &opts, &mut |_, _| true).unwrap();
        // the note that was on the drive is kept there under a name that says so; the empty file had nothing to keep
        assert_eq!((t.copied, t.there, t.replaced.clone(), t.new_folders.clone()), (1, 0, vec!["Day 1/CONTENTS.txt (the one that was on the drive is kept as “CONTENTS OLD.txt”)".to_string(), "Day 1/Room A/10.20 Compose - Ada/camera/C0001.MP4".to_string()], vec!["Day 1/Room A/11.15 Gradle - Walter".to_string()]));
        assert_eq!(std::fs::read(dst.join("Day 1/CONTENTS OLD.txt")).unwrap(), b"one line");
        // the folder here keeps its own old versions, and they go to the drive as files like any other: a
        // version the drive already has under an OLD name is not kept there twice
        crate::keep::write(&src.join("Day 1/CONTENTS.txt"), b"line three").unwrap();
        let t = push(&src, &dst, &opts, &mut |_, _| true).unwrap();
        assert_eq!((t.copied, t.replaced.clone()), (0, vec!["Day 1/CONTENTS OLD.txt (the one that was on the drive is kept as “CONTENTS OLD 2.txt”)".to_string(), "Day 1/CONTENTS.txt".to_string()]));
        assert_eq!((std::fs::read(dst.join("Day 1/CONTENTS OLD 2.txt")).unwrap(), std::fs::read(dst.join("Day 1/CONTENTS OLD.txt")).unwrap(), std::fs::read(dst.join("Day 1/CONTENTS.txt")).unwrap()), (b"one line".to_vec(), b"ONE LINE".to_vec(), b"line three".to_vec()));
        assert_eq!(t.left, vec!["Day 1/Room A/10.20 Compose - Ada/programme/RoomA_.mp4: 9.0 MB on the drive, 9.0 MB here".to_string()]);
        assert_eq!(std::fs::read(dst.join("Day 1/Room A/10.20 Compose - Ada/camera/C0001.MP4")).unwrap(), b"camera".to_vec());
        assert_eq!(std::fs::metadata(dst.join("Day 1/Room A/10.20 Compose - Ada/programme/RoomA_.mp4")).unwrap().len(), big.len() as u64 - 1);
        // nothing half-written is left behind
        assert!(!files(&dst).iter().any(|f| f.ends_with(PART)));

        // where it stands, read only
        let sv = survey(&src, &dst, 100e6).unwrap();
        assert_eq!((sv["parts"][0]["name"].as_str(), sv["parts"][0]["state"].as_str(), sv["to_go_files"].as_i64(), sv["left"].as_array().map(|a| a.len())), (Some("Day 1"), Some("complete, but for files of another size"), Some(0), Some(1)));
        put(&src, "Day 2/Room A/09.00 Keynote/programme/RoomA_ (5).mp4", &big);
        let sv = survey(&src, &dst, 3e6).unwrap();
        assert_eq!((sv["parts"][1]["name"].as_str(), sv["parts"][1]["state"].as_str(), sv["parts"][1]["to_go_bytes"].as_u64(), sv["parts"][1]["eta_s"].as_f64().map(|x| x.round())), (Some("Day 2"), Some("not started"), Some(big.len() as u64), Some(3.0)));
        // one day there and one not: the whole is part there, not "not started"
        assert_eq!((sv["state"].as_str(), sv["to_go_files"].as_i64()), (Some("part there"), Some(1)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_is_set_aside_here_is_set_aside_on_the_drive() {
        let dir = tree("aside");
        let (src, dst) = (dir.join("here"), dir.join("drive"));
        let opts = Opts { quiet: Duration::ZERO, ..Default::default() };
        let first = vec![1u8; 9 << 20];
        put(&src, "7 FINISHED/programme.mp4", &first);
        put(&src, "READ ME - this session changed.txt", b"look elsewhere");
        let when = filetime::FileTime::from_unix_time(1_765_360_800, 0);
        filetime::set_file_mtime(src.join("7 FINISHED/programme.mp4"), when).unwrap();
        assert_eq!(push(&src, &dst, &opts, &mut |_, _| true).unwrap().copied, 2);
        // the programme is made again and comes out differently: here, the one before is kept as OLD. And a
        // note that no longer holds is set aside without another taking its place.
        let second = vec![2u8; 10 << 20];
        std::fs::write(src.join("7 FINISHED/.programme.part.mp4"), &second).unwrap();
        assert_eq!(crate::keep::replace(&src.join("7 FINISHED/.programme.part.mp4"), &src.join("7 FINISHED/programme.mp4")).unwrap(), crate::keep::Put::Replaced(src.join("7 FINISHED/programme OLD.mp4")));
        crate::keep::aside(&src.join("READ ME - this session changed.txt")).unwrap();
        // a look first says one file to go, and renames nothing
        let dry = push(&src, &dst, &Opts { dry: true, ..Default::default() }, &mut |_, _| true).unwrap();
        assert_eq!((dry.copied, dry.left.len(), dry.set_aside.len(), dst.join("7 FINISHED/programme OLD.mp4").exists()), (1, 0, 2, false));
        // on the drive the one before takes its OLD name (it is not sent again), and the new one arrives under
        // the name: the drive is not left holding the old programme as if it were the new
        let t = push(&src, &dst, &opts, &mut |_, _| true).unwrap();
        assert_eq!((t.copied, t.bytes, t.left.len(), t.replaced.len()), (1, second.len() as u64, 0, 0));
        assert_eq!(t.set_aside, vec!["READ ME - this session changed.txt is now “READ ME - this session changed OLD.txt”, as it is here".to_string(), "7 FINISHED/programme.mp4 is now “programme OLD.mp4”, as it is here".to_string()]);
        assert_eq!((std::fs::read(dst.join("7 FINISHED/programme OLD.mp4")).unwrap(), std::fs::read(dst.join("7 FINISHED/programme.mp4")).unwrap()), (first, second));
        assert_eq!(files(&dst), vec!["7 FINISHED/programme OLD.mp4", "7 FINISHED/programme.mp4", "READ ME - this session changed OLD.txt"]);
        // a file on the drive under the name that is not the one set aside here is left as it is
        put(&src, "notes OLD.txt", b"an old note");
        put(&dst, "notes.txt", b"somebody's!!");
        let t = push(&src, &dst, &opts, &mut |_, _| true).unwrap();
        assert_eq!((t.copied, t.set_aside.len(), std::fs::read(dst.join("notes.txt")).unwrap()), (1, 0, b"somebody's!!".to_vec()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_drive_spells_a_name_its_own_way() {
        let dir = tree("names");
        let (src, dst) = (dir.join("here"), dir.join("drive"));
        // the drive already has the session's folder, with its accent in pieces and in capitals
        put(&src, "Day 1/11.50 Kotlin - Paco Mart\u{ED}nez/programme/a.mp4", b"picture");
        put(&src, "Day 1/11.50 Kotlin - Paco Mart\u{ED}nez/notes.txt", b"note");
        put(&dst, "DAY 1/11.50 Kotlin - Paco Marti\u{301}nez/programme/a.mp4", b"picture");
        let t = push(&src, &dst, &Opts { quiet: Duration::ZERO, ..Default::default() }, &mut |_, _| true).unwrap();
        // one file was missing; it went into the folder the drive has, not into a second one beside it
        assert_eq!((t.copied, t.there, t.new_folders.len()), (1, 1, 0));
        assert_eq!(std::fs::read_dir(&dst).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(std::fs::read_dir(&dst).unwrap().next().unwrap().unwrap().path()).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_is_not_copied_while_it_is_made_nor_made_while_it_is_copied() {
        let dir = tree("making");
        let (src, dst) = (dir.join("here"), dir.join("drive"));
        put(&src, "Day 1/done/a.mp4", b"a");
        put(&src, "Day 1/half/b.mp4", b"b");
        let opts = Opts { quiet: Duration::ZERO, ..Default::default() };
        {
            let _making = making(&src.join("Day 1/half"), &mut |_| true).unwrap();
            let t = push(&src, &dst, &opts, &mut |_, _| true).unwrap();
            assert_eq!((t.copied, t.being_made.clone()), (1, vec!["Day 1/half".to_string()]));
            assert!(!dst.join("Day 1/half").exists());
        }
        // made: it goes, and is named as new
        let t = push(&src, &dst, &opts, &mut |_, _| true).unwrap();
        assert_eq!((t.copied, t.being_made.len(), t.new_folders.clone()), (1, 0, vec!["Day 1/half".to_string()]));
        // a mark left by a program that is gone does not hold a folder back
        std::fs::write(src.join("Day 1/done").join(MAKING), "999999").unwrap();
        put(&src, "Day 1/done/c.mp4", b"c");
        assert_eq!(push(&src, &dst, &opts, &mut |_, _| true).unwrap().copied, 1);
        // while a copy is inside a folder, whatever would make it waits
        let inside = Reading::of(&src.join("Day 1/done"));
        let mut asked = 0;
        let held = making(&src.join("Day 1"), &mut |_| {
            asked += 1;
            asked < 3
        });
        assert!(held.is_err() && asked == 3);
        drop(inside);
        assert!(making(&src.join("Day 1"), &mut |_| true).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_program_at_work_is_waited_for() {
        let dir = tree("busy");
        std::fs::create_dir_all(dir.join("drive/in use")).unwrap();
        put(&dir, "drive/in use/big.mov", b"being written by something else");
        // nothing open: no wait
        let mut said = Vec::new();
        wait_quiet(&dir.join("drive"), Duration::from_secs(60), &mut |m| {
            said.push(m.to_string());
            true
        }).unwrap();
        assert!(said.is_empty(), "{said:?}");
        // another program holds a file open there for a few seconds
        let mut other = Command::new("tail").arg("-f").arg(dir.join("drive/in use/big.mov")).stdout(Stdio::null()).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(600));
        let who = busy(&dir.join("drive")).unwrap();
        assert_eq!(who, vec![("tail".to_string(), 1)]);
        let began = Instant::now();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            let _ = other.kill();
            let _ = other.wait();
        });
        let mut said = Vec::new();
        wait_quiet(&dir.join("drive"), Duration::from_secs(2), &mut |m| {
            said.push(m.to_string());
            true
        }).unwrap();
        stopper.join().unwrap();
        // it waited for the other program to finish, and then for the quiet asked
        assert!(began.elapsed() >= Duration::from_secs(4), "{:?}", began.elapsed());
        assert!(said[0].starts_with("waiting: tail has 1 file open in "), "{said:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_writer_a_volume() {
        let dir = tree("writer");
        std::fs::create_dir_all(dir.join("drive")).unwrap();
        let first = writer(&dir.join("drive/a"), &mut |_| true).unwrap();
        let mut asked = 0;
        let second = writer(&dir.join("drive/b"), &mut |_| {
            asked += 1;
            asked < 2
        });
        assert!(second.is_err() && asked == 2);
        drop(first);
        assert!(writer(&dir.join("drive/b"), &mut |_| true).is_ok());
        assert!(!dir.join("drive").join(LOCK).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_computer_on_its_battery_is_said() {
        assert_eq!(battery("Now drawing from 'Battery Power'\n -InternalBattery-0 (id=23265379)\t86%; discharging; 1:18 remaining present: true\n"), Some((true, Some(86))));
        assert_eq!(battery("Now drawing from 'AC Power'\n -InternalBattery-0 (id=23265379)\t100%; charged; 0:00 remaining present: true\n"), Some((false, Some(100))));
        // a desktop has no battery to be on, and nothing to say
        assert_eq!((battery("Now drawing from 'AC Power'\n"), battery("")), (Some((false, None)), None));
    }

    #[test]
    fn a_slow_link_is_said() {
        let reg = r#"+-o USB2.0 Hub@00100000  <class IOUSBHostDevice, id 0x10012497e, registered, matched, active, busy 0 (31 ms), retain 38>
  |   "USBSpeed" = 3
  |   "UsbLinkSpeed" = 480000000
  |   "USB Product Name" = "USB2.0 Hub"
  | +-o Extreme Pro 55AF@00110000  <class IOUSBHostDevice, id 0x100124a33, registered, matched, active, busy 0 (1471 ms), retain 126>
  |   |   "UsbLinkSpeed" = 480000000
  |   |   "USB Product Name" = "Extreme Pro 55AF"
  |   |         |       +-o SanDisk Extreme Pro 55AF Media  <class IOMedia, id 0x100124aa9, registered, matched, active, busy 0 (7 ms), retain 12>
  |   |         |         |   "BSD Name" = "disk30"
  |   |         |           +-o Extreme Pro@1  <class IOMedia, id 0x100124ab3, registered, matched, active, busy 0 (3 ms), retain 11>
  |   |         |             |   "BSD Name" = "disk30s1"
+-o USB3.0 Hub@00200000  <class IOUSBHostDevice, id 0x1001249ed, registered, matched, active, busy 0 (2120 ms), retain 37>
  |   "UsbLinkSpeed" = 10000000000
  | | +-o T7 Shield@00210000  <class IOUSBHostDevice, id 0x100124a3f, registered, matched, active, busy 0 (2093 ms), retain 128>
  | |   |   "USBSpeed" = 5
  | |   |   "UsbLinkSpeed" = 10000000000
  | |   |         |       +-o Samsung T7 Media  <class IOMedia, id 0x100124ab7, registered, matched, active, busy 0 (8 ms), retain 12>
  | |   |         |         |   "BSD Name" = "disk31"
  | |   |         |           +-o AppleAPFSMedia  <class AppleAPFSMedia, id 0x100124ac1, registered, matched, active, busy 0 (3 ms), retain 11>
  | |   |         |             |   "BSD Name" = "disk32"
  | |   |         |               +-o Media@1  <class AppleAPFSVolume, id 0x100124ac9>
  | |   |         |                 |   "BSD Name" = "disk32s1"
"#;
        let links = usb_links(reg);
        let of = |d: &str| links.iter().find(|x| x.0 == d).map(|x| (x.1.as_str(), x.2));
        assert_eq!((of("disk30s1"), of("disk32s1"), of("disk3s5")), (Some(("Extreme Pro 55AF", 480_000_000)), Some(("T7 Shield", 10_000_000_000)), None));
        assert!(link_words("Extreme Pro 55AF", 480_000_000).unwrap().starts_with("Extreme Pro 55AF is on a USB 2 link (480 Mb/s)"));
        assert_eq!((link_words("T7 Shield", 10_000_000_000), link_words("x", 0)), (None, None));
        assert!(link_words("T7", 5_000_000_000).unwrap().contains("5 Gb/s"));
    }
}

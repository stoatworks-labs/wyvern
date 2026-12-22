//! Cards made ready at the station: what format each kind of recorder wants its card in,
//! and formatting one here, with macOS's own `diskutil`, so that it can be marked with
//! whose it is and handed out.
//!
//! Formatting takes everything off a card, so it is only ever done to one that is known
//! to be a card or a drive plugged in to this computer, that is still the one the person
//! was shown, and whose recordings are all proved safe in Wyvern, or were given up by a
//! person who was told how many there are.

use crate::db::{self, s};
use crate::{probe, Ctx};
use anyhow::{anyhow, bail, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::Digest;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;

/// What a recorder's maker says of its cards.
pub struct Wants {
    /// `sd`: what the SD standard says for the card's size. `sd32`: the same, and not
    /// known above 32 GB. `hfs`, `exfat`: that. Empty: not known.
    pub format: &'static str,
    /// The maker says that a card formatted on a computer will do.
    pub here: bool,
    /// Folders the recorder makes when it formats a card itself.
    pub folders: &'static [&'static str],
    pub says: &'static str,
    pub source: &'static str,
}

const NONE: Wants = Wants { format: "", here: false, folders: &[], says: "Not known: choose the format its maker asks for.", source: "" };

/// The formats, each from its maker's own words where those were found.
pub fn wants(kind: &str) -> &'static Wants {
    match kind {
        "hyperdeck" | "atem" => &Wants {
            format: "hfs", here: true, folders: &[],
            says: "Blackmagic takes disks formatted on a computer, as Mac OS Extended (Journaled), which it recommends, or exFAT, which Windows can read too.",
            source: "ATEM Mini manual, Preparing Media on a Computer; HyperDeck Ethernet Protocol, disk formats",
        },
        "tascam" => &Wants {
            format: "sd", here: false, folders: &["MUSIC", "UTILITY"],
            says: "The DR-40X reads FAT16, FAT32 and exFAT, to 128 GB. Tascam says always to format in the recorder, and that it may refuse a card formatted on a computer. It asks to make its own system file on a card that has none.",
            source: "DR-40X data sheet; DR-40X reference manual, formatting and messages",
        },
        "zoom" => &Wants {
            format: "sd32", here: false, folders: &[],
            says: "Zoom says that a card formatted on a computer must be formatted again in the recorder, and does not say which format it uses.",
            source: "H6 operation manual, Formatting SD cards",
        },
        "sony" => &Wants {
            format: "sd", here: false, folders: &[],
            says: "FAT32 to 32 GB; exFAT above that and on CFexpress Type A. Sony says to format in the camera, and that a card formatted elsewhere may not be usable.",
            source: "FX3 help guide, memory cards and Format",
        },
        "canon" => &Wants {
            format: "sd", here: false, folders: &[],
            says: "FAT32 to 32 GB; exFAT above that and on CFexpress. Canon says to format in the camera a card that a computer has formatted.",
            source: "EOS R5 user guide, Formatting",
        },
        "atomos" => &Wants {
            format: "exfat", here: false, folders: &[],
            says: "exFAT. Atomos recommends formatting in the recorder.",
            source: "Atomos support, Ninja V media",
        },
        _ => &NONE,
    }
}

pub const CHOICES: &[(&str, &str)] = &[("exfat", "exFAT"), ("fat32", "FAT32"), ("hfs", "Mac OS Extended (Journaled)")];

/// How one card is to be formatted.
#[derive(Debug, PartialEq, Clone)]
pub struct Plan {
    /// diskutil's name for it.
    pub personality: &'static str,
    pub words: &'static str,
    fs: &'static str,
    pub map: &'static str,
    longest: usize,
}

pub fn plan(kind: &str, chosen: &str, size: u64) -> Result<Plan> {
    let small = size <= 34_000_000_000;
    let f = if !chosen.is_empty() { chosen } else { wants(kind).format };
    let f = match f {
        "sd" | "sd32" if size <= 2_100_000_000 => "fat16",
        "sd" | "sd32" if small => "fat32",
        "sd" => "exfat",
        "sd32" => bail!("which format this recorder wants above 32 GB is not known: choose it in the recorder's settings"),
        "" => bail!("which format this recorder wants is not known: choose it in the recorder's settings"),
        f => f,
    };
    // a partition table of the older kind, as cards come with, cannot describe more than 2 TB
    let map = if size > 2_000_000_000_000 { "GPT" } else { "MBR" };
    Ok(match f {
        "fat16" => Plan { personality: "MS-DOS FAT16", words: "FAT16", fs: "msdos", map, longest: 11 },
        "fat32" if size > 2_000_000_000_000 => bail!("FAT32 does not go above 2 TB"),
        "fat32" => Plan { personality: "MS-DOS FAT32", words: "FAT32", fs: "msdos", map, longest: 11 },
        "exfat" => Plan { personality: "ExFAT", words: "exFAT", fs: "exfat", map, longest: 11 },
        "hfs" => Plan { personality: "JHFS+", words: "Mac OS Extended (Journaled)", fs: "hfs", map: "GPT", longest: 27 },
        f => bail!("{f} is not a format Wyvern makes"),
    })
}

/// A disk's name, as every one of the formats takes it.
fn label(name: &str, longest: usize) -> String {
    let v: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    let v: String = v.trim_matches('_').chars().take(longest).collect();
    let v = v.trim_matches('_').to_string();
    if v.is_empty() { "CARD".into() } else { v }
}

// ---------------------------------------------------------------- the disks here

pub fn supported() -> bool {
    cfg!(target_os = "macos")
}

/// Disk images are formatted only by tests: a person has no card that is one.
fn images() -> bool {
    std::env::var("WYVERN_FORMAT_IMAGES").is_ok_and(|v| v == "1")
}

fn diskutil(args: &[&str]) -> Result<Vec<u8>> {
    let o = std::process::Command::new("/usr/sbin/diskutil").args(args).stdin(Stdio::null()).output()?;
    if !o.status.success() {
        let why = [String::from_utf8_lossy(&o.stderr), String::from_utf8_lossy(&o.stdout)].join("\n");
        bail!("{}", why.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("diskutil failed"));
    }
    Ok(o.stdout)
}

fn plist(args: &[&str]) -> Result<Value> {
    let xml = diskutil(args)?;
    let mut p = std::process::Command::new("/usr/bin/plutil").args(["-convert", "json", "-o", "-", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let mut stdin = p.stdin.take().ok_or_else(|| anyhow!("plutil"))?;
    // written from a thread of its own, so that neither waits on the other
    let w = std::thread::spawn(move || stdin.write_all(&xml));
    let o = p.wait_with_output()?;
    let _ = w.join();
    serde_json::from_slice(&o.stdout).map_err(|e| anyhow!("what diskutil said could not be read: {e}"))
}

/// Why a disk is not one to format, by what the system says of it. Anything not said
/// outright counts against it.
fn refusal(info: &Value, parts: &[Value], images: bool) -> Option<String> {
    let yes = |k: &str| info[k] == json!(true);
    let no = |k: &str| info[k] == json!(false);
    let id = s(info, "DeviceIdentifier");
    if !yes("WholeDisk") || !id.strip_prefix("disk").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return Some("it is not a whole disk".into());
    }
    // a card in a built-in reader is internal, and removable; a drive that is part of the computer is only internal
    if !yes("RemovableMediaOrExternalDevice") || !(no("Internal") || yes("RemovableMedia")) || yes("OSInternalMedia") || yes("SystemImage") {
        return Some("it is part of this computer".into());
    }
    if s(info, "VirtualOrPhysical") == "Virtual" || s(info, "BusProtocol") == "Disk Image" {
        if !images {
            return Some("it is a disk image, not a card".into());
        }
    }
    if parts.iter().chain([info]).any(|p| ["Apple_APFS", "Apple_CoreStorage", "Apple_RAID", "Apple_Boot"].iter().any(|t| s(p, "Content").starts_with(t))) {
        return Some("it is formatted as a Mac's own disk, which no recorder uses".into());
    }
    if !yes("WritableMedia") {
        return Some("it is locked: slide the switch on its side".into());
    }
    None
}

struct Disk {
    id: String,
    size: u64,
    name: String,
    mounts: Vec<PathBuf>,
    refused: Option<String>,
    print: String,
}

fn disk(row: &Value) -> Result<Disk> {
    let id = s(row, "DeviceIdentifier");
    let info = plist(&["info", "-plist", &id])?;
    let mut parts = row["Partitions"].as_array().cloned().unwrap_or_default();
    // a disk with no partitions is itself the volume
    if parts.is_empty() {
        parts.push(row.clone());
    }
    let mut print = vec![id.clone(), info["IOKitSize"].to_string(), s(&info, "MediaName"), s(&info, "IORegistryEntryName")];
    let mut named = Vec::new();
    for p in &parts {
        let v = plist(&["info", "-plist", &s(p, "DeviceIdentifier")]).unwrap_or(Value::Null);
        print.extend([s(p, "DeviceIdentifier"), p["Size"].to_string(), s(p, "Content"), s(&v, "VolumeName"), s(&v, "VolumeUUID"), s(&v, "DiskUUID")]);
        named.extend(Some(s(&v, "VolumeName")).filter(|n| !n.is_empty() && s(p, "Content") != "EFI"));
    }
    Ok(Disk {
        refused: if s(&info, "DeviceIdentifier") == id { refusal(&info, &parts, images()) } else { Some("the system does not say what it is".into()) },
        size: info["IOKitSize"].as_u64().unwrap_or(0),
        name: Some(named.join(", ")).filter(|n| !n.is_empty()).unwrap_or_else(|| s(&info, "MediaName")),
        mounts: parts.iter().map(|p| s(p, "MountPoint")).filter(|m| !m.is_empty()).map(PathBuf::from).collect(),
        print: hex::encode(sha2::Sha256::digest(print.join("\n").as_bytes())),
        id,
    })
}

fn rows() -> Result<Vec<Value>> {
    Ok(plist(&["list", "-plist"])?["AllDisksAndPartitions"].as_array().cloned().unwrap_or_default())
}

// ---------------------------------------------------------------- what is on one

#[derive(Default)]
struct Held {
    files: Vec<(PathBuf, String, u64, i64)>,
    /// Part of it could not be read, so what it holds is not known.
    unknown: bool,
    backup: bool,
}

/// Everything a person might miss from a card: not what systems and recorders keep there
/// for themselves, nor proxies of recordings.
fn held(mounts: &[PathBuf]) -> Held {
    let mut h = Held { unknown: mounts.is_empty(), ..Default::default() };
    for m in mounts {
        h.backup |= m.join("Backups.backupdb").exists() || m.join(".timemachine").exists();
        let mut it = walkdir::WalkDir::new(m).into_iter();
        while let Some(e) = it.next() {
            let Ok(e) = e else {
                h.unknown = true;
                continue;
            };
            let n = e.file_name().to_string_lossy().to_string();
            if e.depth() > 0 && (n.starts_with('.') || ["System Volume Information", "$RECYCLE.BIN", "lost+found"].contains(&n.as_str())) {
                if e.file_type().is_dir() {
                    it.skip_current_dir();
                }
                continue;
            }
            if !e.file_type().is_file() || n.eq_ignore_ascii_case("dr-1.sys") || crate::recorders::is_mark(e.path()) || probe::not_footage(e.path()).is_some() {
                continue;
            }
            match e.metadata() {
                Ok(md) => h.files.push((e.path().into(), n, md.len(), filetime::FileTime::from_last_modification_time(&md).unix_seconds())),
                Err(_) => h.unknown = true,
            }
        }
    }
    h
}

/// Those of a card's files that Wyvern does not have as many proved copies of as their
/// show's standard asks for, and never fewer than one.
fn unsaved(c: &Connection, h: &Held) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for (path, name, size, mtime) in &h.files {
        let safe = db::one(
            c,
            "SELECT 1 x FROM assets a JOIN shows w ON w.id=a.show_id LEFT JOIN storage_standards t ON t.id=w.standard_id
             WHERE a.file_name=? AND a.size=? AND a.mtime=? AND a.status NOT IN ('duplicate','excluded','replaced')
               AND (SELECT COUNT(*) FROM asset_copies k WHERE k.asset_id=a.id AND k.status='verified') >= MAX(1, COALESCE(t.copies, 1)) LIMIT 1",
            &[json!(name), json!(size), json!(mtime)],
        )?;
        if safe.is_none() {
            out.push(path.to_string_lossy().to_string());
        }
    }
    Ok(out)
}

/// Is a disk one that Wyvern itself is using?
pub fn in_use(c: &Connection, data: &Path, mounts: &[PathBuf]) -> Result<Option<String>> {
    // a folder not made yet is where the nearest one above it that is there would have it
    let real = |p: &Path| p.ancestors().find_map(|a| Some(std::fs::canonicalize(a).ok()?.join(p.strip_prefix(a).ok()?))).unwrap_or_else(|| p.into());
    let on = |p: &Path| mounts.iter().any(|m| real(p).starts_with(real(m)));
    if on(data) {
        return Ok(Some("Wyvern keeps its own records on it".into()));
    }
    for l in db::q(c, "SELECT * FROM storage_locations", &[])? {
        if let crate::storage::Root::Fs(p) = crate::storage::root_of(&l) {
            if !p.as_os_str().is_empty() && on(&p) {
                return Ok(Some(format!("the storage location {} is on it", s(&l, "name"))));
            }
        }
    }
    let busy = db::q(
        c,
        "SELECT o.source_path p FROM offloads o JOIN jobs j ON j.offload_id=o.id WHERE j.status IN ('queued','running')
         UNION SELECT a.source_path FROM assets a JOIN jobs j ON j.asset_id=a.id WHERE j.status IN ('queued','running')",
        &[],
    )?;
    Ok(busy.iter().any(|r| on(Path::new(&s(r, "p")))).then(|| "Wyvern is still reading from it".into()))
}

fn looked_at(ctx: &Ctx, d: &Disk) -> Result<(Held, Vec<String>, Option<String>)> {
    if d.refused.is_some() {
        return Ok((Held::default(), Vec::new(), d.refused.clone()));
    }
    let h = held(&d.mounts);
    let c = ctx.db();
    let why = if h.backup { Some("it is a Time Machine backup".into()) } else { in_use(&c, &ctx.data_dir, &d.mounts)? };
    let lost = unsaved(&c, &h)?;
    Ok((h, lost, why))
}

/// The cards and drives plugged in to this computer, and what formatting each would lose.
pub fn list(ctx: &Ctx) -> Result<Value> {
    if !supported() {
        return Ok(json!({"supported": false, "disks": []}));
    }
    let mut out = Vec::new();
    for r in rows()? {
        let Ok(d) = disk(&r) else { continue };
        if d.refused.as_deref().is_some_and(|w| w.starts_with("it is part of") || w.starts_with("it is a disk image")) {
            continue;
        }
        let (h, lost, why) = looked_at(ctx, &d)?;
        let whose = d.mounts.iter().find_map(|m| crate::recorders::read_mark(&m.join(crate::recorders::MARK))).and_then(|m| m.get("recorder").cloned());
        out.push(json!({
            "disk": d.id, "name": d.name, "size": d.size, "print": d.print, "refused": why, "files": h.files.len(),
            "unsaved": lost.len(), "unknown": h.unknown, "recorder": whose, "mounts": d.mounts,
            "examples": lost.iter().take(5).filter_map(|p| Path::new(p).file_name()).map(|n| n.to_string_lossy()).collect::<Vec<_>>(),
        }));
    }
    Ok(json!({"supported": true, "disks": out}))
}

/// What a person agreed to: the disk they were shown, as it was then, and how many files
/// that are not safe would go with it.
pub struct Agreed {
    pub disk: String,
    pub print: String,
    pub lose: i64,
    pub unknown: bool,
}

/// Format a disk, and give back where it is then mounted.
pub fn format(ctx: &Ctx, a: &Agreed, p: &Plan, name: &str) -> Result<PathBuf> {
    if !supported() {
        bail!("cards are formatted by Wyvern on a Mac only");
    }
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let again = "the disk is not as it was when you were shown it: look at the list again";
    // looked at afresh: a card may have been changed for another, or recorded to, since
    let row = rows()?.into_iter().find(|r| !a.disk.is_empty() && s(r, "DeviceIdentifier") == a.disk).ok_or_else(|| anyhow!("{again}"))?;
    let d = disk(&row)?;
    let (h, lost, why) = looked_at(ctx, &d)?;
    if let Some(why) = why {
        bail!("{} is not formatted: {why}", d.name);
    }
    if d.print != a.print || a.print.is_empty() {
        bail!("{again}");
    }
    if lost.len() as i64 != a.lose || h.unknown != a.unknown {
        bail!("{} of the files on it are not proved safe: {again}", lost.len());
    }
    let label = label(name, p.longest);
    let dev = format!("/dev/{}", d.id);
    // the last look, as near to the erasing as it can be
    if disk(&row)?.print != d.print {
        bail!("{again}");
    }
    diskutil(&["eraseDisk", p.personality, &label, p.map, &dev]).map_err(|e| anyhow!("the card was not formatted: {e}"))?;
    let made = rows()?.into_iter().find(|r| s(r, "DeviceIdentifier") == d.id).ok_or_else(|| anyhow!("the card went away while it was being formatted"))?;
    for part in made["Partitions"].as_array().into_iter().flatten().filter(|x| s(x, "Content") != "EFI") {
        let v = plist(&["info", "-plist", &s(part, "DeviceIdentifier")])?;
        let at = s(&v, "MountPoint");
        if s(&v, "FilesystemType") == p.fs && !at.is_empty() {
            return Ok(at.into());
        }
    }
    bail!("the card was erased, but did not come back as {}: format it again before it is used", p.words)
}

pub fn eject(disk: &str) -> Result<()> {
    diskutil(&["eject", &format!("/dev/{disk}")]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_recorder_gets_the_format_its_maker_says() {
        const GB: u64 = 1_000_000_000;
        let p = |k: &str, chosen: &str, gb: u64| plan(k, chosen, gb * GB).map(|p| (p.words, p.map)).map_err(|e| e.to_string());
        assert_eq!(p("tascam", "", 2).unwrap(), ("FAT16", "MBR"));
        assert_eq!(p("tascam", "", 32).unwrap(), ("FAT32", "MBR"));
        assert_eq!(p("sony", "", 128).unwrap(), ("exFAT", "MBR"));
        assert_eq!(p("hyperdeck", "", 480).unwrap(), ("Mac OS Extended (Journaled)", "GPT"));
        assert_eq!(p("atem", "exfat", 4000).unwrap(), ("exFAT", "GPT"));
        assert_eq!(p("zoom", "", 32).unwrap().0, "FAT32");
        assert!(p("zoom", "", 64).unwrap_err().contains("not known"));
        assert_eq!(p("zoom", "fat32", 64).unwrap().0, "FAT32");
        assert!(p("other", "", 32).unwrap_err().contains("not known"));
        assert!(p("other", "ntfs", 32).is_err());
        assert_eq!((label("Main Hall: HyperDeck 1", 11), label("--", 11), label("Zoom 1", 27)), ("MAIN_HALL".into(), "CARD".into(), "ZOOM_1".into()));
    }

    #[test]
    fn only_a_card_or_a_drive_plugged_in_is_formatted() {
        let card = json!({"DeviceIdentifier": "disk4", "WholeDisk": true, "RemovableMediaOrExternalDevice": true, "Internal": false, "RemovableMedia": true,
                          "WritableMedia": true, "VirtualOrPhysical": "Physical", "BusProtocol": "USB", "Content": "FDisk_partition_scheme", "OSInternalMedia": false, "SystemImage": false});
        let with = |k: &str, v: Value| { let mut c = card.clone(); c[k] = v; refusal(&c, &[json!({"Content": "Windows_NTFS"})], false) };
        assert_eq!(refusal(&card, &[], false), None);
        // the reader built in to a MacBook
        assert_eq!(with("Internal", json!(true)), None);
        let mut own = card.clone();
        own["Internal"] = json!(true);
        own["RemovableMedia"] = json!(false);
        assert!(refusal(&own, &[], false).unwrap().contains("part of this computer"));
        for (k, v) in [("WholeDisk", json!(false)), ("DeviceIdentifier", json!("disk4s1")), ("DeviceIdentifier", json!("disk")), ("RemovableMediaOrExternalDevice", json!(false)), ("RemovableMediaOrExternalDevice", Value::Null),
                       ("OSInternalMedia", json!(true)), ("WritableMedia", json!(false)), ("WritableMedia", Value::Null), ("BusProtocol", json!("Disk Image")), ("Content", json!("Apple_APFS_Container"))] {
            assert!(with(k, v.clone()).is_some(), "{k} {v}");
        }
        assert!(refusal(&card, &[json!({"Content": "Apple_APFS"})], false).unwrap().contains("Mac's own disk"));
        assert!(refusal(&Value::Null, &[], false).is_some());
    }

    #[test]
    fn a_file_is_safe_only_with_the_copies_its_show_asks_for() {
        let d = std::env::temp_dir().join(format!("wyvern-cards-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("CARD/.Trashes")).unwrap();
        for f in ["A.WAV", "B.BRAW", ".Trashes/C.WAV", "dr-1.sys"] {
            std::fs::write(d.join("CARD").join(f), "x").unwrap();
        }
        let c = db::open_memory().unwrap();
        let std2 = db::insert(&c, "INSERT INTO storage_standards (name, copies) VALUES ('two', 2)", &[]).unwrap();
        let sh = db::insert(&c, "INSERT INTO shows (name, folder_name, standard_id) VALUES ('S','S',?)", &[json!(std2)]).unwrap();
        let h = held(&[d.join("CARD")]);
        // what kind of recording it is does not matter: anything unknown is counted
        assert_eq!((h.files.len(), h.unknown, unsaved(&c, &h).unwrap().len()), (2, false, 2));
        let (_, n, size, mtime) = h.files.iter().find(|f| f.1 == "A.WAV").unwrap().clone();
        let a = db::insert(&c, "INSERT INTO assets (show_id, source_path, rel_path, file_name, size, mtime, status, created_at) VALUES (?,'x','x',?,?,?,'copied','now')", &[json!(sh), json!(n), json!(size), json!(mtime)]).unwrap();
        let copy = |step: i64, st: &str| db::exec(&c, "INSERT INTO asset_copies (asset_id, step, path, rel, status, at) VALUES (?,?,'p','p',?,'now')", &[json!(a), json!(step), json!(st)]).map(|_| ()).unwrap();
        copy(0, "verified");
        copy(1, "copied");
        assert_eq!(unsaved(&c, &h).unwrap().len(), 2, "one proved copy is not two");
        copy(2, "verified");
        let left = unsaved(&c, &h).unwrap();
        assert!(left.len() == 1 && left[0].ends_with("B.BRAW"));
        assert!(held(&[]).unknown);
        // storage and Wyvern's own folder are never formatted
        assert!(in_use(&c, &d.join("CARD/data"), &[d.join("CARD")]).unwrap().is_some());
        assert!(in_use(&c, Path::new("/nowhere"), &[d.join("CARD")]).unwrap().is_none());
        db::exec(&c, "INSERT INTO storage_locations (name, kind, path) VALUES ('RAID','local',?)", &[json!(d.join("CARD").to_string_lossy())]).unwrap();
        assert!(in_use(&c, Path::new("/nowhere"), &[d.join("CARD")]).unwrap().unwrap().contains("RAID"));
        let _ = std::fs::remove_dir_all(&d);
    }
}

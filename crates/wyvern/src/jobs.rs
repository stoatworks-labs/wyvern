//! The work queue. Jobs are rows, so a queue survives a restart; a few worker threads
//! claim them. Copies and scans share the "io" workers, inspection and transcode the
//! "cpu" workers, so a long transcode never holds up getting footage off a card.

use crate::db::{self, i, s};
use crate::{colourscan, deckcheck, deckmedia, decks, handoff, inspect, onecopy, probe, push, render, resolve, scheme, sort, soundfix, storage, sync, talks, transcode, Ctx};
use anyhow::{anyhow, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

pub struct Job {
    pub id: i64,
    pub kind: String,
    pub show_id: i64,
    pub asset_id: Option<i64>,
    pub offload_id: Option<i64>,
    pub ref_id: Option<i64>,
}

pub fn enqueue(c: &Connection, kind: &str, show_id: i64, asset_id: Option<i64>, offload_id: Option<i64>, ref_id: Option<i64>, label: &str) -> Result<i64> {
    if let Some(j) = db::one(
        c,
        "SELECT id FROM jobs WHERE kind=? AND show_id=? AND asset_id IS ? AND offload_id IS ? AND ref_id IS ? AND status IN ('queued','running')",
        &[json!(kind), json!(show_id), json!(asset_id), json!(offload_id), json!(ref_id)],
    )? {
        return Ok(i(&j, "id").unwrap_or(0));
    }
    db::insert(
        c,
        "INSERT INTO jobs (kind, show_id, asset_id, offload_id, ref_id, label, created_at) VALUES (?,?,?,?,?,?,?)",
        &[json!(kind), json!(show_id), json!(asset_id), json!(offload_id), json!(ref_id), json!(label), json!(db::now())],
    )
}

pub fn progress(ctx: &Ctx, job: i64, frac: f64, msg: &str) {
    let _ = db::exec(
        &ctx.db(),
        "UPDATE jobs SET progress=?, message=?, said_at=? WHERE id=?",
        &[json!(frac.clamp(0.0, 1.0)), json!(msg), json!(db::now()), json!(job)],
    );
}

pub fn start_workers(ctx: Arc<Ctx>) {
    let cpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let pools: [(&'static [&'static str], usize); 16] = [
        (&["scan", "copy", "refile"], 2),
        (&["inspect", "transcode"], (cpu / 4).clamp(1, 3)),
        // A colour investigation reads a couple of dozen frames: it never waits for a transcode.
        (&["colour"], 1),
        // Finishing reads sound and compares it: steady work that waits for nothing else.
        (&["sync", "soundfix", "voice", "talks", "split", "split_make"], 2),
        (&["render"], 1),
        // Folders for the editor and the one copy of everything: clones and short patch clips.
        (&["handoff", "backup", "backup_add", "backup_verify"], 1),
        // After the card: copies on from the cache to a NAS or a second drive, and bringing back what was cleared.
        (&["onward", "fetch"], 2),
        // Sending up to cloud services: one at a time a remote, in the background.
        (&["upload"], 2),
        // Sending to the Wyvern server that holds the show, from a station: one at a time, in the order read.
        (&["send"], 1),
        // Copies out to drives: drives side by side, and one writer to a drive (a second waits its turn).
        (&["push"], 4),
        // An update for a drive that has left: one at a time, it reads what the copies read.
        (&["update"], 1),
        // A report reads a few frames of each recording: it waits for nothing.
        (&["report"], 1),
        // Resolve does one thing at a time.
        (&["resolve"], 1),
        // Final Cut takes one file at a time.
        (&["finalcut", "finalcut_changes"], 1),
        // Decks are small and wanted quickly: they never queue behind footage.
        (&["intake", "deck_deliver", "deck_web"], 2),
        (&["deck_inspect", "deck_optimise", "deck_convert"], 2),
    ];
    for (kinds, n) in pools {
        for _ in 0..n {
            let ctx = ctx.clone();
            std::thread::spawn(move || worker(ctx, kinds));
        }
    }
}

fn claim(ctx: &Ctx, kinds: &[&str]) -> Result<Option<Job>> {
    let list = kinds.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(",");
    let row = db::one(
        &ctx.db(),
        &format!(
            "UPDATE jobs SET status='running', started_at=?, progress=0 WHERE id=(SELECT id FROM jobs WHERE status='queued' AND kind IN ({list}) ORDER BY id LIMIT 1) RETURNING *"
        ),
        &[json!(db::now())],
    )?;
    Ok(row.map(|r| Job {
        id: i(&r, "id").unwrap_or(0),
        kind: s(&r, "kind"),
        show_id: i(&r, "show_id").unwrap_or(0),
        asset_id: i(&r, "asset_id"),
        offload_id: i(&r, "offload_id"),
        ref_id: i(&r, "ref_id"),
    }))
}

fn worker(ctx: Arc<Ctx>, kinds: &'static [&'static str]) {
    loop {
        let job = match claim(&ctx, kinds) {
            Ok(Some(j)) => j,
            _ => {
                std::thread::sleep(std::time::Duration::from_millis(400));
                continue;
            }
        };
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job.kind.as_str() {
            "scan" => scan(&ctx, &job),
            "copy" => storage::copy_asset(&ctx, &job),
            "refile" => storage::refile(&ctx, &job),
            "inspect" => inspect::run(&ctx, &job),
            "transcode" => transcode::run(&ctx, &job),
            "colour" => colourscan::run(&ctx, &job),
            "sync" => sync::run(&ctx, &job),
            "soundfix" => soundfix::run_fix(&ctx, &job),
            "voice" => soundfix::run_voice(&ctx, &job),
            "talks" => talks::run(&ctx, &job),
            "split" => crate::split::run(&ctx, &job),
            "split_make" => crate::split::make(&ctx, &job),
            "render" => render::run(&ctx, &job),
            "handoff" => handoff::run(&ctx, &job),
            "backup" => onecopy::run(&ctx, &job),
            "backup_add" => onecopy::add(&ctx, &job),
            "backup_verify" => onecopy::check(&ctx, &job),
            "push" => push::run(&ctx, &job),
            "onward" => crate::offshoot::onward(&ctx, &job),
            "send" => crate::station::send(&ctx, &job),
            "fetch" => crate::offshoot::fetch(&ctx, &job),
            "upload" => crate::offshoot::upload(&ctx, &job),
            "update" => crate::held::run(&ctx, &job),
            "report" => crate::report::run(&ctx, &job),
            "resolve" => resolve::run(&ctx, &job),
            "finalcut" | "finalcut_changes" => crate::finalcut::run(&ctx, &job),
            "intake" => decks::scan_intake(&ctx, &job),
            "deck_inspect" => deckcheck::run(&ctx, &job),
            "deck_optimise" => deckmedia::optimise(&ctx, &job),
            "deck_web" => deckmedia::web(&ctx, &job),
            "deck_convert" => deckmedia::convert(&ctx, &job),
            "deck_deliver" => decks::deliver(&ctx, &job),
            k => Err(anyhow!("unknown job kind {k}")),
        }))
        .unwrap_or_else(|_| Err(anyhow!("internal error: the job crashed")));
        let cancelled = ctx.cancels.lock().unwrap().remove(&job.id);
        let (status, msg) = match &res {
            Ok(()) => ("done", String::new()),
            Err(_) if cancelled => ("cancelled", "stopped".to_string()),
            Err(e) => ("failed", e.to_string()),
        };
        let _ = db::exec(
            &ctx.db(),
            "UPDATE jobs SET status=?, message=?, progress=CASE WHEN ?='done' THEN 1 ELSE progress END, finished_at=? WHERE id=?",
            &[json!(status), json!(msg), json!(status), json!(db::now()), json!(job.id)],
        );
        // work that may have been reading from a cache has ended: what it held back may go
        if !crate::offshoot::NOT_READING.contains(&job.kind.as_str()) {
            let _ = crate::offshoot::clear_all(&ctx.db(), job.show_id);
        }
        // a recording filed, filed again or inspected: Final Cut is told, where the show sends it
        if status == "done" && matches!(job.kind.as_str(), "copy" | "refile" | "inspect" | "fetch") {
            let _ = crate::finalcut::queue(&ctx.db(), job.show_id);
        }
    }
}

const SKIP_DIRS: &[&str] = &["System Volume Information", "$RECYCLE.BIN", "lost+found"];

/// Walk an offload source, record every file with its metadata, and sort it.
/// What a file is, read from the file itself: its kind, what ffprobe says of it, why it
/// could not be read, and what the file and its camera say about its colour.
pub struct Seen {
    pub kind: &'static str,
    pub sum: Option<probe::Summary>,
    pub err: Option<String>,
    pub colour: Option<Value>,
}

/// Read a file as an offload reads it, whether it is on a card here or arrived from a
/// station. Takes no database, so it is never held while ffprobe runs.
pub fn look_at(path: &Path, name: &str, mtime: i64, time_source: &str) -> Seen {
    let mut kind = probe::kind_of(name);
    let (mut sum, mut err, mut colour) = (None, None, None);
    if kind != "other" {
        match probe::ffprobe(path) {
            Ok(raw) => {
                let sm = probe::summarise(&raw, mtime, time_source);
                if sm.kind != "other" {
                    kind = sm.kind;
                }
                if sm.kind == "video" {
                    // what the file and the camera say; the picture is measured later
                    colour = colourscan::describe(&raw, colourscan::camera_of(path));
                }
                sum = Some(sm);
            }
            Err(e) => err = Some(format!("unreadable: {e}")),
        }
    }
    Seen { kind, sum, err, colour }
}

/// A recording already brought in with the same name, size and time: the same card read twice.
pub fn duplicate_of(c: &Connection, show_id: i64, name: &str, size: u64, mtime: i64) -> Result<Option<i64>> {
    Ok(db::one(
        c,
        "SELECT id FROM assets WHERE show_id=? AND file_name=? AND size=? AND mtime=? AND status NOT IN ('duplicate','excluded')",
        &[json!(show_id), json!(name), json!(size), json!(mtime)],
    )?
    .and_then(|d| i(&d, "id")))
}

/// A recording as it is first known: where it was read from, and what it is.
#[allow(clippy::too_many_arguments)]
pub fn record(c: &Connection, show_id: i64, off_id: i64, source: &str, rel: &str, name: &str, size: u64, mtime: i64, seen: &Seen, dup: Option<i64>) -> Result<i64> {
    let z = seen.sum.as_ref();
    let id = db::insert(
        c,
        "INSERT INTO assets (show_id, offload_id, source_path, rel_path, file_name, size, mtime, kind, probe, duration,
           width, height, fps, vcodec, acodec, channels, timecode, rec_start, rec_end, status, duplicate_of, error, created_at, colour)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        &[
            json!(show_id), json!(off_id), json!(source), json!(rel), json!(name), json!(size), json!(mtime),
            json!(seen.kind), z.map(|x| x.kept.clone()).unwrap_or(Value::Null), json!(z.and_then(|x| x.duration)),
            json!(z.and_then(|x| x.width)), json!(z.and_then(|x| x.height)), json!(z.and_then(|x| x.fps)),
            json!(z.and_then(|x| x.vcodec.clone())), json!(z.and_then(|x| x.acodec.clone())),
            json!(z.and_then(|x| x.channels)), json!(z.and_then(|x| x.timecode.clone())),
            json!(z.and_then(|x| x.rec_start.clone())), json!(z.and_then(|x| x.rec_end.clone())),
            json!(if dup.is_some() { "duplicate" } else { "scanned" }), json!(dup), json!(seen.err), json!(db::now()),
            seen.colour.clone().unwrap_or(Value::Null),
        ],
    )?;
    if seen.err.is_some() {
        db::exec(c, "UPDATE assets SET verdict='ERROR' WHERE id=?", &[json!(id)])?;
    }
    Ok(id)
}

fn scan(ctx: &Ctx, job: &Job) -> Result<()> {
    let off_id = job.offload_id.ok_or_else(|| anyhow!("no offload"))?;
    let (off, show) = {
        let c = ctx.db();
        (
            db::must(&c, "SELECT * FROM offloads WHERE id=?", &[json!(off_id)], "offload")?,
            db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?,
        )
    };
    let res = scan_inner(ctx, job, &off, &show);
    let c = ctx.db();
    match &res {
        Ok(()) => db::exec(&c, "UPDATE offloads SET status='scanned' WHERE id=?", &[json!(off_id)])?,
        Err(e) => db::exec(&c, "UPDATE offloads SET status='error', note=? WHERE id=?", &[json!(e.to_string()), json!(off_id)])?,
    };
    res
}

/// The footage under a folder (or the one file), in order of name, and how much of what is
/// there was passed over, by what it is.
pub fn footage_in(root: &Path) -> Result<(Vec<std::path::PathBuf>, std::collections::BTreeMap<&'static str, usize>)> {
    if !root.exists() {
        return Err(anyhow!("{} is not there", root.display()));
    }
    let mut files = Vec::new();
    for e in walkdir::WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let n = e.file_name().to_string_lossy();
            e.depth() == 0 || !(n.starts_with('.') || SKIP_DIRS.contains(&n.as_ref()))
        })
        .flatten()
    {
        if e.file_type().is_file() {
            files.push(e.into_path());
        }
    }
    // proxies Resolve or a camera made, and a copying tool's own records, are not footage: passed over, and said
    // nor is the mark Wyvern puts on a card to say whose it is
    files.retain(|f| !crate::recorders::is_mark(f));
    let mut passed: std::collections::BTreeMap<&'static str, usize> = Default::default();
    files.retain(|f| match probe::not_footage(f) {
        Some(what) => {
            *passed.entry(what).or_default() += 1;
            false
        }
        None => true,
    });
    Ok((files, passed))
}

fn scan_inner(ctx: &Ctx, job: &Job, off: &Value, show: &Value) -> Result<()> {
    let off_id = i(off, "id").unwrap_or(0);
    let root = std::path::PathBuf::from(s(off, "source_path"));
    if !root.exists() {
        return Err(anyhow!("{} is not there", root.display()));
    }
    let base: &Path = if root.is_file() { root.parent().unwrap_or(&root) } else { &root };
    let (files, passed) = footage_in(&root)?;
    if !passed.is_empty() {
        let words = passed.iter().map(|(what, n)| format!("{n} {what}{}", if *n == 1 { "" } else if what.ends_with('y') { "" } else { "s" }).replace("proxy", if *n == 1 { "proxy" } else { "proxies" })).collect::<Vec<_>>().join(", ");
        db::exec(&ctx.db(), "UPDATE offloads SET note=? WHERE id=?", &[json!(format!("Passed over, not footage: {words}")), json!(off_id)])?;
    }
    let total = files.len().max(1);
    let time_source = s(show, "time_source");
    let mut new_ids = Vec::new();
    for (n, path) in files.iter().enumerate() {
        if ctx.cancelled(job.id) {
            return Err(anyhow!("cancelled"));
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        progress(ctx, job.id, n as f64 / total as f64, &format!("reading {name}"));
        let md = std::fs::metadata(path)?;
        let mtime = filetime::FileTime::from_last_modification_time(&md).unix_seconds();
        let rel = path.strip_prefix(base).unwrap_or(path).to_string_lossy().replace('\\', "/");
        let srcs = path.to_string_lossy().to_string();
        {
            let c = ctx.db();
            // The same file from the same place: already known to this offload or an earlier one.
            if db::one(&c, "SELECT id FROM assets WHERE show_id=? AND source_path=? AND size=? AND mtime=?",
                       &[json!(job.show_id), json!(srcs), json!(md.len()), json!(mtime)])?.is_some() {
                continue;
            }
        }
        let seen = look_at(path, &name, mtime, &time_source);
        let c = ctx.db();
        // Same name, size and time as something already brought in: a card seen twice.
        let dup = duplicate_of(&c, job.show_id, &name, md.len(), mtime)?;
        let id = record(&c, job.show_id, off_id, &srcs, &rel, &name, md.len(), mtime, &seen, dup)?;
        // The file at this place is not the one read before (another size, another time): it was replaced under
        // its name, as a copy taken while a recorder ran is by the whole recording. Everything measured of the
        // earlier one describes a file that is no longer there, so that one is marked and left out of the work;
        // it is kept, and so is its copy. What was set for it by hand goes to the one that took its place.
        if dup.is_none() {
            for old in db::q(&c, "SELECT * FROM assets WHERE show_id=? AND source_path=? AND id<>? AND status NOT IN ('duplicate','excluded','replaced')", &[json!(job.show_id), json!(srcs), json!(id)])? {
                db::exec(&c, "UPDATE assets SET status='replaced', replaced_by=? WHERE id=?", &[json!(id), old["id"].clone()])?;
                let fixed = sort::fixed_of(&old);
                if !fixed.is_empty() {
                    db::exec(&c, "UPDATE assets SET fixed=? WHERE id=?", &[Value::Object(fixed.clone()), json!(id)])?;
                    for k in ["space_id", "type_id", "session_id", "input_id"] {
                        if let Some(v) = fixed.get(k) {
                            db::exec(&c, &format!("UPDATE assets SET {k}=?, sort_status='manual' WHERE id=?"), &[v.clone(), json!(id)])?;
                        }
                    }
                }
            }
        }
        sort::derive(&c, id)?;
        if dup.is_none() {
            new_ids.push((id, name));
        }
    }
    sort::link_companions(&ctx.db(), off_id)?;
    if i(off, "auto_copy") == Some(1) {
        let c = ctx.db();
        for (id, name) in new_ids {
            // not what a filter left out, nor the sidecars of a recording it left out
            let left_out = db::one(&c, "SELECT 1 x FROM assets a LEFT JOIN assets l ON l.id=a.companion_of WHERE a.id=? AND (a.status='excluded' OR l.status='excluded')", &[json!(id)])?.is_some();
            if !left_out {
                enqueue(&c, "copy", job.show_id, Some(id), Some(off_id), None, &name)?;
            }
        }
    }
    let _ = scheme::TOKENS;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recording that is read while its recorder is still running, and then again whole under the same name:
    /// the whole one takes the place of the first, which is kept and marked, with everything measured of it left
    /// out of the work. What was set by hand for the first goes to the second, and in the show's folder the first
    /// is kept beside the second under a name that says so.
    #[test]
    fn a_file_replaced_under_its_name_takes_the_place_of_the_one_before() {
        let dir = std::env::temp_dir().join(format!("wyvern-replaced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (card, store) = (dir.join("card"), dir.join("store/show/01_INGEST"));
        std::fs::create_dir_all(&card).unwrap();
        std::fs::create_dir_all(&store).unwrap();
        let conn = db::open(&dir.join("t.db")).unwrap();
        conn.execute("INSERT INTO shows (id, name, folder_name) VALUES (1, 'S', 'show')", []).unwrap();
        conn.execute("INSERT INTO spaces (id, show_id, name) VALUES (3, 1, 'Gallery Hall')", []).unwrap();
        conn.execute("INSERT INTO offloads (id, show_id, source_path, created_at) VALUES (1, 1, ?, '')", [card.to_string_lossy()]).unwrap();
        let ctx = Ctx { db: std::sync::Mutex::new(conn), data_dir: dir.clone(), cancels: std::sync::Mutex::new(Default::default()) };
        let clip = card.join("GalleryHall_ (14).mp4");
        let make = |seconds: &str| {
            let ok = crate::tool_cmd("ffmpeg").unwrap().args(["-hide_banner", "-nostdin", "-v", "error", "-f", "lavfi", "-i", &format!("testsrc=d={seconds}:s=160x90:r=25"), "-pix_fmt", "yuv420p", "-c:v", "mpeg4", "-y"]).arg(&clip).status().unwrap();
            assert!(ok.success());
        };
        let job = Job { id: 0, kind: "scan".into(), show_id: 1, asset_id: None, offload_id: Some(1), ref_id: None };
        let read = || {
            let (off, show) = {
                let c = ctx.db();
                (db::must(&c, "SELECT * FROM offloads WHERE id=1", &[], "offload").unwrap(), db::must(&c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap())
            };
            scan_inner(&ctx, &job, &off, &show).unwrap();
            db::q(&ctx.db(), "SELECT id, status, replaced_by, duration, space_id, sort_status, size FROM assets ORDER BY id", &[]).unwrap()
        };
        // the copy taken while the recorder ran: two seconds of it
        make("2");
        let rows = read();
        assert_eq!(rows.len(), 1);
        let first = i(&rows[0], "id").unwrap();
        // it is put in a space by hand, inspected, and copied into the show's folder
        let filed = store.join("GalleryHall_ (14).mp4");
        std::fs::copy(&clip, &filed).unwrap();
        {
            let c = ctx.db();
            c.execute("UPDATE assets SET space_id=3, sort_status='manual', dest_rel='01_INGEST/GalleryHall_ (14).mp4', status='verified' WHERE id=?", [first]).unwrap();
            c.execute("INSERT INTO events (asset_id, check_id, start, end, confidence, detail) VALUES (?, 'black', 1, 2, 'high', '{}')", [first]).unwrap();
            c.execute("INSERT INTO asset_copies (asset_id, step, path, rel, status) VALUES (?, 0, ?, '01_INGEST/GalleryHall_ (14).mp4', 'verified')", rusqlite::params![first, filed.to_string_lossy()]).unwrap();
        }
        // read again with nothing changed: nothing new
        assert_eq!(read().len(), 1);
        // the whole recording arrives under the same name
        make("5");
        let rows = read();
        assert_eq!(rows.len(), 2);
        let second = i(&rows[1], "id").unwrap();
        assert_eq!((s(&rows[0], "status"), i(&rows[0], "replaced_by")), ("replaced".to_string(), Some(second)));
        assert_eq!((s(&rows[1], "status"), i(&rows[1], "replaced_by"), i(&rows[1], "space_id"), s(&rows[1], "sort_status")), ("scanned".to_string(), None, Some(3), "manual".to_string()));
        assert!(db::f(&rows[1], "duration").unwrap() > db::f(&rows[0], "duration").unwrap() + 2.0);
        // what was found in the first is no longer among the show's findings, and the first is not on the board
        let c = ctx.db();
        let live = db::q(&c, "SELECT e.id FROM events e JOIN assets a ON a.id=e.asset_id WHERE a.status NOT IN ('duplicate','excluded','replaced')", &[]).unwrap();
        assert!(live.is_empty());
        assert_eq!(crate::board::recordings(&c, 1).unwrap().len(), 0, "neither has a time and a type here; the first must not come back");
        // filed where the first is: the first is kept beside it as OLD and its record follows it
        let second_row = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(second)], "recording").unwrap();
        let said = crate::storage::make_way(&c, &second_row, &filed).unwrap();
        assert_eq!(said.as_deref(), Some("the file it replaced is kept beside it as GalleryHall_ (14) OLD.mp4"));
        assert!(!filed.exists() && store.join("GalleryHall_ (14) OLD.mp4").is_file());
        let kept = db::must(&c, "SELECT a.dest_rel, k.path, k.rel FROM assets a JOIN asset_copies k ON k.asset_id=a.id WHERE a.id=?", &[json!(first)], "recording").unwrap();
        assert_eq!((s(&kept, "dest_rel"), s(&kept, "rel")), ("01_INGEST/GalleryHall_ (14) OLD.mp4".to_string(), "01_INGEST/GalleryHall_ (14) OLD.mp4".to_string()));
        assert!(s(&kept, "path").ends_with("GalleryHall_ (14) OLD.mp4"));
        // nothing is in the way now, and nothing more is moved
        assert_eq!(crate::storage::make_way(&c, &second_row, &filed).unwrap(), None);
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

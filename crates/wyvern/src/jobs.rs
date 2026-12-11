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
        "UPDATE jobs SET progress=?, message=? WHERE id=?",
        &[json!(frac.clamp(0.0, 1.0)), json!(msg), json!(job)],
    );
}

pub fn start_workers(ctx: Arc<Ctx>) {
    let cpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let pools: [(&'static [&'static str], usize); 11] = [
        (&["scan", "copy", "refile"], 2),
        (&["inspect", "transcode"], (cpu / 4).clamp(1, 3)),
        // A colour investigation reads a couple of dozen frames: it never waits for a transcode.
        (&["colour"], 1),
        // Finishing reads sound and compares it: steady work that waits for nothing else.
        (&["sync", "soundfix", "voice", "talks"], 2),
        (&["render"], 1),
        // Folders for the editor and the one copy of everything: clones and short patch clips.
        (&["handoff", "backup", "backup_add", "backup_verify"], 1),
        // Copies out to drives: drives side by side, and one writer to a drive (a second waits its turn).
        (&["push"], 4),
        // A report reads a few frames of each recording: it waits for nothing.
        (&["report"], 1),
        // Resolve does one thing at a time.
        (&["resolve"], 1),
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
            "render" => render::run(&ctx, &job),
            "handoff" => handoff::run(&ctx, &job),
            "backup" => onecopy::run(&ctx, &job),
            "backup_add" => onecopy::add(&ctx, &job),
            "backup_verify" => onecopy::check(&ctx, &job),
            "push" => push::run(&ctx, &job),
            "report" => crate::report::run(&ctx, &job),
            "resolve" => resolve::run(&ctx, &job),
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
    }
}

const SKIP_DIRS: &[&str] = &["System Volume Information", "$RECYCLE.BIN", "lost+found"];

/// Walk an offload source, record every file with its metadata, and sort it.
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

fn scan_inner(ctx: &Ctx, job: &Job, off: &Value, show: &Value) -> Result<()> {
    let off_id = i(off, "id").unwrap_or(0);
    let root = std::path::PathBuf::from(s(off, "source_path"));
    if !root.exists() {
        return Err(anyhow!("{} is not there", root.display()));
    }
    let base: &Path = if root.is_file() { root.parent().unwrap_or(&root) } else { &root };
    let mut files = Vec::new();
    for e in walkdir::WalkDir::new(&root)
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
    let mut passed: std::collections::BTreeMap<&'static str, usize> = Default::default();
    files.retain(|f| match probe::not_footage(f) {
        Some(what) => {
            *passed.entry(what).or_default() += 1;
            false
        }
        None => true,
    });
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
        let mut kind = probe::kind_of(&name);
        let mut sum = None;
        let mut err = None;
        let mut colour = None;
        if kind != "other" {
            match probe::ffprobe(path) {
                Ok(raw) => {
                    let sm = probe::summarise(&raw, mtime, &time_source);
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
        let c = ctx.db();
        // Same name, size and time as something already brought in: a card seen twice.
        let dup = db::one(
            &c,
            "SELECT id FROM assets WHERE show_id=? AND file_name=? AND size=? AND mtime=? AND status NOT IN ('duplicate','excluded')",
            &[json!(job.show_id), json!(name), json!(md.len()), json!(mtime)],
        )?
        .and_then(|d| i(&d, "id"));
        let z = sum.as_ref();
        let id = db::insert(
            &c,
            "INSERT INTO assets (show_id, offload_id, source_path, rel_path, file_name, size, mtime, kind, probe, duration,
               width, height, fps, vcodec, acodec, channels, timecode, rec_start, rec_end, status, duplicate_of, error, created_at, colour)
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            &[
                json!(job.show_id), json!(off_id), json!(srcs), json!(rel), json!(name), json!(md.len()), json!(mtime),
                json!(kind), z.map(|x| x.kept.clone()).unwrap_or(Value::Null), json!(z.and_then(|x| x.duration)),
                json!(z.and_then(|x| x.width)), json!(z.and_then(|x| x.height)), json!(z.and_then(|x| x.fps)),
                json!(z.and_then(|x| x.vcodec.clone())), json!(z.and_then(|x| x.acodec.clone())),
                json!(z.and_then(|x| x.channels)), json!(z.and_then(|x| x.timecode.clone())),
                json!(z.and_then(|x| x.rec_start.clone())), json!(z.and_then(|x| x.rec_end.clone())),
                json!(if dup.is_some() { "duplicate" } else { "scanned" }), json!(dup), json!(err), json!(db::now()),
                colour.unwrap_or(Value::Null),
            ],
        )?;
        if err.is_some() {
            db::exec(&c, "UPDATE assets SET verdict='ERROR' WHERE id=?", &[json!(id)])?;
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

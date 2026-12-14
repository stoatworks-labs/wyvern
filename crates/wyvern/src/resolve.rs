//! The link to DaVinci Resolve.
//!
//! Wyvern does not drive Resolve's windows and nothing here decides anything as it
//! goes: a session's timeline is worked out by Wyvern, written down as a request, and a
//! fixed script (`static/resolve_link.py`, kept inside the program) carries it out
//! through Resolve's own scripting API and says what happened. The project can be in
//! the project library Resolve has open, in another local library, on a project server
//! or in Blackmagic Cloud; a new project can start from a project file, and a project
//! file can be written afterwards for a machine that is not on the same library.

use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::{finish, scheme, storage, timeline, Ctx};
use anyhow::{anyhow, bail, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

const SCRIPT: &str = include_str!("../static/resolve_link.py");

/// Resolve gave no answer in the time allowed. That is not a failure: a call Resolve
/// swallows never returns, and what it did before that is not known until it is
/// looked at.
#[derive(Debug)]
pub struct NoAnswer(pub String);

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoAnswer {}

static TALKING: Mutex<()> = Mutex::new(());

/// A turn at Resolve. One request at a time reaches it: two scripts at once lock a
/// cloud project up. Kept within this program by a mutex, and between programs on this
/// computer by a file that names the one whose turn it is.
pub struct Turn {
    file: PathBuf,
    _guard: MutexGuard<'static, ()>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

fn alive(pid: u32) -> bool {
    if cfg!(unix) {
        crate::cmd("kill").args(["-0", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
    } else {
        true
    }
}

/// Wait for a turn, for as long as `patience`.
pub fn turn(patience: Duration, stop: &dyn Fn() -> bool) -> Result<Turn> {
    let file = std::env::temp_dir().join("wyvern-resolve.lock");
    let began = Instant::now();
    loop {
        let guard = match TALKING.try_lock() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        };
        let mut who = "Wyvern is".to_string();
        if let Some(guard) = guard {
            let other = std::fs::read_to_string(&file).ok().and_then(|t| t.trim().parse::<u32>().ok()).filter(|p| *p != std::process::id() && alive(*p));
            match other {
                None => {
                    std::fs::write(&file, std::process::id().to_string())?;
                    return Ok(Turn { file, _guard: guard });
                }
                Some(pid) => who = format!("another Wyvern on this computer (process {pid}) is"),
            }
        }
        if began.elapsed() > patience {
            bail!("{who} already talking to Resolve. Two requests at once can lock Resolve up: try again when that one is done.");
        }
        if stop() {
            bail!("cancelled");
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// How long Resolve has been running on this computer, in seconds; None if it is not,
/// or that cannot be told here.
pub fn resolve_age() -> Option<u64> {
    if !cfg!(unix) {
        return None;
    }
    let out = crate::cmd("ps").args(["-axo", "etime=,comm="]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| {
        let l = l.trim();
        let (age, comm) = l.split_once(char::is_whitespace)?;
        let name = Path::new(comm.trim()).file_name()?.to_string_lossy().to_string();
        if !name.eq_ignore_ascii_case("resolve") {
            return None;
        }
        etime(age)
    })
}

/// `ps`'s elapsed time, [[dd-]hh:]mm:ss, as seconds.
fn etime(t: &str) -> Option<u64> {
    let (days, rest) = match t.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, t),
    };
    let mut secs = 0u64;
    for part in rest.split(':') {
        secs = secs * 60 + part.parse::<u64>().ok()?;
    }
    Some(days * 86400 + secs)
}

/// A Resolve asked for a project in its first seconds can stall for good, with no
/// window and no answer even to being told to quit. So it is given a minute and a half
/// from its launch before anything is asked of it.
const WARM: u64 = 95;

fn warm(ctx: &Ctx, job: i64) -> Result<()> {
    while let Some(age) = resolve_age().filter(|a| *a < WARM) {
        jobs::progress(ctx, job, 0.05, &format!("Resolve has only just started: waiting {} s before asking anything of it", WARM - age));
        if ctx.cancelled(job) {
            bail!("cancelled");
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    Ok(())
}

/// Running on its battery: sleep or low power stops a long run, and a cloud project
/// that loses its connection hangs Resolve.
pub fn on_battery() -> bool {
    cfg!(target_os = "macos") && crate::cmd("pmset").args(["-g", "batt"]).output().map(|o| String::from_utf8_lossy(&o.stdout).contains("Battery Power")).unwrap_or(false)
}

/// The Python to run the link with, and what it must be told.
#[derive(Clone, Debug)]
pub struct Python {
    pub program: PathBuf,
    pub env: Vec<(String, String)>,
    /// Resolve's own Python, which finds Resolve's scripting module by itself
    pub own: bool,
}

/// Where Resolve keeps its own Python, its scripting folder and its scripting library.
fn places() -> (Vec<PathBuf>, PathBuf, PathBuf) {
    if cfg!(target_os = "macos") {
        let app = "/Applications/DaVinci Resolve/DaVinci Resolve.app/Contents";
        (vec![PathBuf::from(format!("{app}/Applications/ResolvePython"))], PathBuf::from("/Library/Application Support/Blackmagic Design/DaVinci Resolve/Developer/Scripting"), PathBuf::from(format!("{app}/Libraries/Fusion/fusionscript.so")))
    } else if cfg!(windows) {
        let data = std::env::var("PROGRAMDATA").unwrap_or_else(|_| "C:\\ProgramData".into());
        let prog = std::env::var("PROGRAMFILES").unwrap_or_else(|_| "C:\\Program Files".into());
        let home = format!("{prog}\\Blackmagic Design\\DaVinci Resolve");
        (vec![PathBuf::from(format!("{home}\\ResolvePython.exe")), PathBuf::from(format!("{home}\\ResolvePython\\ResolvePython.exe"))], PathBuf::from(format!("{data}\\Blackmagic Design\\DaVinci Resolve\\Support\\Developer\\Scripting")), PathBuf::from(format!("{home}\\fusionscript.dll")))
    } else {
        (vec![PathBuf::from("/opt/resolve/bin/ResolvePython"), PathBuf::from("/opt/resolve/ResolvePython")], PathBuf::from("/opt/resolve/Developer/Scripting"), PathBuf::from("/opt/resolve/libs/Fusion/fusionscript.so"))
    }
}

/// Which Python: the one named in the settings, else Resolve's own, else the
/// machine's, told where Resolve's scripting module is.
pub fn python(opt: &Value) -> Option<Python> {
    let (own, api, lib) = places();
    let named = s(opt, "python");
    if named.trim().is_empty() {
        if let Some(p) = own.iter().find(|p| p.is_file()) {
            return Some(Python { program: p.clone(), env: Vec::new(), own: true });
        }
    }
    let program = if named.trim().is_empty() { crate::tool("python3").or_else(|| crate::tool("python"))? } else { PathBuf::from(named.trim()) };
    if own.contains(&program) {
        return Some(Python { program, env: Vec::new(), own: true });
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    let modules = api.join("Modules");
    let path = match std::env::var("PYTHONPATH") {
        Ok(p) if !p.is_empty() => format!("{p}{sep}{}", modules.display()),
        _ => modules.display().to_string(),
    };
    let mut env = vec![("PYTHONPATH".to_string(), path)];
    for (k, v) in [("RESOLVE_SCRIPT_API", &api), ("RESOLVE_SCRIPT_LIB", &lib)] {
        if std::env::var(k).is_err() {
            env.push((k.to_string(), v.display().to_string()));
        }
    }
    Some(Python { program, env, own: false })
}

/// Run one request through the link and give back what it said. It waits its turn
/// (for as long as `patience`), and gives Resolve `limit` to answer; no answer by then
/// is a `NoAnswer`, not a failure.
pub fn ask(py: &Python, work: &Path, tag: &str, req: &Value, limit: Duration, patience: Duration, stop: &dyn Fn() -> bool) -> Result<Value> {
    let _turn = turn(patience, stop)?;
    std::fs::create_dir_all(work)?;
    let script = work.join("resolve_link.py");
    if std::fs::read_to_string(&script).map(|t| t != SCRIPT).unwrap_or(true) {
        std::fs::write(&script, SCRIPT)?;
    }
    let file = work.join(format!("request-{tag}.json"));
    std::fs::write(&file, serde_json::to_vec_pretty(req)?)?;
    let mut cmd = crate::cmd(&py.program);
    cmd.arg(&script).arg(&file).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // Text is UTF-8 whatever locale Wyvern was started in: a Python started by a program does not get the mode one
    // started from a shell may, and Resolve's library changes the locale under it.
    cmd.env("PYTHONUTF8", "1").env("PYTHONIOENCODING", "utf-8");
    for (k, v) in &py.env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| anyhow!("{} could not be started: {e}", py.program.display()))?;
    let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let read_out = std::thread::spawn(move || {
        let mut t = String::new();
        let _ = out.read_to_string(&mut t);
        t
    });
    let read_err = std::thread::spawn(move || {
        let mut t = String::new();
        let _ = err.read_to_string(&mut t);
        t
    });
    let began = Instant::now();
    let ended = loop {
        if let Some(st) = child.try_wait()? {
            break Ok(st);
        }
        if stop() {
            let _ = child.kill();
            let _ = child.wait();
            break Err(anyhow!("cancelled"));
        }
        if began.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            break Err(anyhow::Error::new(NoAnswer(format!("Resolve did not answer in {} s. Is it busy with another script, or showing a question on screen?", limit.as_secs()))));
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    let (out, err) = (read_out.join().unwrap_or_default(), read_err.join().unwrap_or_default());
    let _ = std::fs::remove_file(&file);
    ended?;
    match out.lines().rev().find_map(|l| l.strip_prefix("WYVERN-RESULT ")) {
        Some(line) => Ok(serde_json::from_str(line)?),
        None => bail!("the link said nothing it could be understood by: {}", err.lines().last().or(out.lines().last()).unwrap_or("no output").trim()),
    }
}

/// What Resolve says of itself: which it is, the project library it has open, the
/// libraries it knows, the project that is open. Changes nothing in Resolve.
pub fn status(ctx: &Ctx, show: &Value) -> Result<Value> {
    let opt = finish::section(show, "resolve");
    let py = python(&opt).ok_or_else(|| anyhow!("no Python was found to run the link with: Resolve's own is not installed here and there is no python3"))?;
    let mut out = ask(&py, &ctx.data_dir.join("resolve"), "status", &json!({"do": "status"}), Duration::from_secs(40), Duration::from_secs(3), &|| false)?;
    out["python"] = json!(py.program.to_string_lossy());
    out["own_python"] = json!(py.own);
    out["on_battery"] = json!(on_battery());
    out["running_for"] = json!(resolve_age());
    Ok(out)
}

/// Read a session's timeline back from Resolve against what Wyvern would ask for.
/// Opens nothing, builds nothing, saves nothing; the project must be the open one.
pub fn check(ctx: &Ctx, show: &Value, session: &Value) -> Result<Value> {
    let (mut req, py) = {
        let c = ctx.db();
        (request(&c, &crate::convert::luts_dir(ctx), show, session)?, python(&finish::section(show, "resolve")).ok_or_else(|| anyhow!("no Python was found to run the link with"))?)
    };
    req["do"] = json!("check");
    let got = ask(&py, &ctx.data_dir.join("resolve"), &format!("check{}", i(session, "id").unwrap_or(0)), &req, Duration::from_secs(120), Duration::from_secs(3), &|| false)?;
    if got["ok"] != json!(true) {
        bail!("{}", s(&got, "error"));
    }
    Ok(got)
}

/// Put the In and Out marks back on every timeline of this show that Wyvern built and
/// that has lost them (a restart of Resolve was seen to clear them from 78 of 80).
/// What they were is kept here with what was sent; a timeline whose marks are there,
/// moved or not, is left alone. Only the project open in Resolve is touched.
pub fn marks(ctx: &Ctx, show: &Value) -> Result<Value> {
    let (list, py) = {
        let c = ctx.db();
        let outs = db::q(&c, "SELECT o.session_id, o.detail FROM outputs o JOIN sessions s ON s.id=o.session_id WHERE o.show_id=? AND o.kind='resolve' AND o.status='done' ORDER BY s.date, s.start_time, o.id", &[show["id"].clone()])?;
        let list: Vec<Value> = outs.iter().filter_map(|o| {
            let d = &o["detail"];
            let asked = d["timeline"]["marks"]["asked"].as_array()?;
            Some(json!({"session": o["session_id"], "project": d["project"], "name": d["timeline"]["name"], "in": asked.first()?, "out": asked.get(1)?}))
        }).collect();
        (list, python(&finish::section(show, "resolve")).ok_or_else(|| anyhow!("no Python was found to run the link with"))?)
    };
    if list.is_empty() {
        bail!("no timeline of this show has been sent to Resolve with In and Out marks: send the sessions first");
    }
    let n = list.len() as u64;
    let got = ask(&py, &ctx.data_dir.join("resolve"), "marks", &json!({"do": "marks", "timelines": list}), Duration::from_secs(60 + 4 * n), Duration::from_secs(3), &|| false)?;
    if got["ok"] != json!(true) {
        bail!("{}", s(&got, "error"));
    }
    Ok(got)
}

/// Set the camera grades again on every timeline of this show that Wyvern built, as
/// the show's grades are now: after a grade is changed, without building the timelines
/// again. Only the project open in Resolve is touched, and only clips Wyvern laid; the
/// project is written to a file first. A grade changed by hand on a clip's first node is
/// written over (a LUT put there by hand is not: that clip is left alone).
pub fn regrade(ctx: &Ctx, show: &Value) -> Result<Value> {
    let (list, py) = {
        let c = ctx.db();
        let luts = crate::convert::luts_dir(ctx);
        let outs = db::q(&c, "SELECT o.session_id, o.detail FROM outputs o JOIN sessions s ON s.id=o.session_id WHERE o.show_id=? AND o.kind='resolve' AND o.status='done' ORDER BY s.date, s.start_time, o.id", &[show["id"].clone()])?;
        let mut list = Vec::new();
        for o in &outs {
            let session = db::must(&c, "SELECT * FROM sessions WHERE id=?", &[o["session_id"].clone()], "session")?;
            let Ok(req) = request(&c, &luts, show, &session) else { continue };
            list.push(json!({"session": o["session_id"], "project": o["detail"]["project"], "name": o["detail"]["timeline"]["name"], "grades": req["grades"], "was": o["detail"]["grades"]}));
        }
        (list, python(&finish::section(show, "resolve")).ok_or_else(|| anyhow!("no Python was found to run the link with"))?)
    };
    if list.is_empty() {
        bail!("no timeline of this show has been sent to Resolve: send the sessions first");
    }
    let n = list.len() as u64;
    let backup = ctx.data_dir.join("resolve").join("backups").join(format!("before the grades {}.drp", db::now().replace(':', "").replace('T', " ")));
    let got = ask(&py, &ctx.data_dir.join("resolve"), "grade", &json!({"do": "grade", "timelines": list, "backup": backup.to_string_lossy()}), Duration::from_secs(60 + 6 * n), Duration::from_secs(3), &|| false)?;
    if got["ok"] != json!(true) {
        bail!("{}", s(&got, "error"));
    }
    // what each timeline's clips now carry, so that the next time a LUT found there is known as Wyvern's own
    let c = ctx.db();
    for t in got["timelines"].as_array().into_iter().flatten().filter(|t| t["state"] == json!("graded")) {
        if let Some(sent) = list.iter().find(|l| l["session"] == t["session"]) {
            let _ = db::exec(&c, "UPDATE outputs SET detail=json_set(detail, '$.grades', json(?)) WHERE kind='resolve' AND status='done' AND session_id=?", &[json!(sent["grades"].to_string()), t["session"].clone()]);
        }
    }
    Ok(got)
}

/// The request that builds a session's timeline: where the project is, and the
/// timeline. Where the session's editor's folder has been made the timeline is that
/// folder's, so Resolve points at the same files the editor was given.
/// Whether a timeline, as the link reads it, has anything on any of its tracks.
fn has_clips(tl: &Value) -> bool {
    ["video", "audio"].iter().any(|k| tl[k].as_array().is_some_and(|ts| ts.iter().any(|t| t["clips"].as_array().is_some_and(|c| !c.is_empty()))))
}

pub fn request(c: &Connection, luts: &std::path::Path, show: &Value, session: &Value) -> Result<Value> {
    let opt = finish::section(show, "resolve");
    let tok = scheme::tokens(c, &json!({"show_id": show["id"], "session_id": session["id"], "space_id": session["space_id"], "file_name": "", "rel_path": ""}), show)?;
    let fill = |key: &str| scheme::render(s(&opt, key).trim(), &tok);
    let made = db::one(c, "SELECT path, detail FROM outputs WHERE kind='handoff' AND session_id IS ? AND status='done' ORDER BY id DESC", &[session["id"].clone()])?;
    // source "storage": Resolve is never pointed into the editor's folders (on a cloud
    // project it writes a Proxy folder beside every file it is shown)
    let from_folder = made.as_ref().filter(|_| s(&opt, "source") != "storage").and_then(|o| {
        let file = PathBuf::from(s(o, "path")).join(s(&o["detail"], "timeline"));
        serde_json::from_slice::<Value>(&std::fs::read(file).ok()?).ok()
    });
    // what the timeline is made from: what its folder was, or the recordings as they stand
    let made_from = match (&from_folder, &made) {
        (Some(_), Some(o)) => o["detail"]["made_from"].clone(),
        _ => crate::handoff::made_from(c, show, session).unwrap_or(Value::Null),
    };
    let (tl, source) = match from_folder {
        Some(t) => (t, "the editor's folder"),
        None => (timeline::for_session(c, show, session)?.to_json(), "the recordings where they are"),
    };
    // as the editor's folders: a session nothing was recorded of is said, not sent as an empty timeline
    if !has_clips(&tl) {
        bail!("there is no recording for this session");
    }
    let project = Some(fill("project")).filter(|p| !p.is_empty()).unwrap_or_else(|| s(show, "name"));
    let mut export = fill("export");
    if !export.is_empty() {
        let mut p = PathBuf::from(&export);
        if p.is_relative() {
            p = storage::work_root(c, show)?.ok_or_else(|| anyhow!("no storage location of this show is mounted on this machine to write the project file to"))?.join(p);
        }
        if p.extension().map(|e| !e.eq_ignore_ascii_case("drp")).unwrap_or(true) {
            p = p.join(format!("{}.drp", scheme::clean(&project)));
        }
        export = p.to_string_lossy().to_string();
    }
    let day = format!("Day {} {}", tok.get("daynum").cloned().unwrap_or_default(), s(session, "date"));
    let grades = crate::grade::for_request(c, luts, show, session, &tl)?;
    Ok(json!({
        "grades": grades,
        "do": "build", "library": s(&opt, "library"), "library_name": s(&opt, "library_name"), "server": s(&opt, "server"), "project": project, "folder": fill("folder"),
        "cloud_media": fill("cloud_media"), "cloud_collab": opt["cloud_collab"], "cloud_sync": s(&opt, "cloud_sync"), "template": s(&opt, "template").trim(), "export": export,
        "replace": opt["replace"], "take_over": opt["take_over"], "bin": ["Wyvern", day.trim(), tok.get("space").cloned().unwrap_or_default(), tl["name"]], "source": source, "made_from": made_from, "timeline": tl,
    }))
}

/// Build a session's timeline in Resolve. The job's reference is the row of `outputs`
/// it fills.
pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let out_id = job.ref_id.ok_or_else(|| anyhow!("nothing to send"))?;
    let set = |status: &str, err: Option<&str>, detail: Option<Value>| {
        let c = ctx.db();
        let _ = db::exec(&c, "UPDATE outputs SET status=?, error=?, at=? WHERE id=?", &[json!(status), json!(err), json!(db::now()), json!(out_id)]);
        if let Some(d) = detail {
            let _ = db::exec(&c, "UPDATE outputs SET detail=? WHERE id=?", &[d, json!(out_id)]);
        }
    };
    let res = (|| -> Result<Value> {
        let (mut req, py, before, limit_min) = {
            let c = ctx.db();
            let row = db::must(&c, "SELECT * FROM outputs WHERE id=?", &[json!(out_id)], "output")?;
            let session = db::must(&c, "SELECT * FROM sessions WHERE id=?", &[row["session_id"].clone()], "session")?;
            let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
            let opt = finish::section(&show, "resolve");
            let py = python(&opt).ok_or_else(|| anyhow!("no Python was found to run the link with"))?;
            (request(&c, &crate::convert::luts_dir(ctx), &show, &session)?, py, row["detail"]["shown"].clone(), db::f(&opt, "limit_min").unwrap_or(30.0).clamp(0.05, 600.0))
        };
        // what Resolve is shown, as each file is now; and what it was shown before under the same name and is no longer the same
        let (shown, changed) = shown(&req["timeline"], &before);
        // before a timeline is replaced the project is written to a file: whatever was done to it by hand is in there
        req["backup"] = json!(ctx.data_dir.join("resolve").join("backups").join(format!("{} {}.drp", scheme::clean(&s(&req, "project")), db::now().replace(':', "").replace('T', " "))).to_string_lossy());
        set("running", None, None);
        warm(ctx, job.id)?;
        let work = ctx.data_dir.join("resolve");
        // is it answering at all? Asked first, and briefly, so that a Resolve that is busy or stuck is not left a half-built timeline
        jobs::progress(ctx, job.id, 0.08, "asking Resolve whether it is answering");
        let there = match ask(&py, &work, &format!("probe{}", job.id), &json!({"do": "status"}), Duration::from_secs(40), Duration::from_secs(600), &|| ctx.cancelled(job.id)) {
            Ok(v) => v,
            Err(e) if e.downcast_ref::<NoAnswer>().is_some() => bail!("{e} Nothing was asked of it."),
            Err(e) => return Err(e),
        };
        if there["ok"] != json!(true) {
            bail!("{}", s(&there, "error"));
        }
        // A Resolve that has lost its project library goes on answering and does less than it is asked: nothing is sent
        // to one. Every send asks this first, so a run of sessions stops here and not one timeline later.
        if there["library_ok"] == json!(false) {
            bail!("Resolve is running and has no project library it can reach: the network, the project server or the sign-in to Blackmagic Cloud has gone. Nothing was asked of it. Look at Resolve, then send again.");
        }
        jobs::progress(ctx, job.id, 0.1, &format!("{}: in Resolve", s(&req["timeline"], "name")));
        let got = ask(&py, &work, &format!("job{}", job.id), &req, Duration::from_secs_f64(limit_min * 60.0), Duration::from_secs(600), &|| ctx.cancelled(job.id))?;
        if got["ok"] != json!(true) {
            bail!("{}", s(&got, "error"));
        }
        let mut notes = got["notes"].as_array().cloned().unwrap_or_default();
        for name in &changed {
            notes.push(json!(format!("{name} has been made again since Resolve was first shown it. Resolve goes on reading what it took in then, whatever is in the file now. Make the editor's folder again and send this session again: a file made again goes into the folder under a new name, which Resolve takes in afresh.")));
        }
        if on_battery() {
            notes.push(json!("This computer was on its battery. Sleep or low power stops a long run, and a cloud project that loses its connection hangs Resolve: plug it in before sending many."));
        }
        Ok(json!({"library": got["library"], "library_kind": req["library"], "project": got["project"], "project_was": got["project_was"], "timeline": got["timeline"], "notes": notes, "grades": req["grades"],
                  "saved": got["saved"], "exported": got["exported"], "version": got["version"], "source": req["source"], "shown": shown, "made_from": req["made_from"]}))
    })();
    match res {
        Ok(detail) => {
            let words = format!("{}: {}", s(&detail, "project"), s(&detail["timeline"], "status"));
            set("done", None, Some(detail));
            jobs::progress(ctx, job.id, 1.0, &words);
            Ok(())
        }
        Err(e) if e.downcast_ref::<NoAnswer>().is_some() => {
            // not a failure: what Resolve did before it stopped answering is not known. The timeline carries Wyvern's
            // mark that it was not finished, so sending it again clears it and builds it afresh.
            let words = format!("{e} What it built is not known. Look at Resolve; once it answers, send this session again: a half-built timeline is cleared and built afresh.");
            set("unknown", Some(&words), None);
            Err(anyhow!(words))
        }
        Err(e) => {
            set(if e.to_string() == "cancelled" { "cancelled" } else { "failed" }, Some(&e.to_string()), None);
            Err(e)
        }
    }
}

/// Each file of a timeline as it is on disk now (path, size, time), to be kept with what
/// was sent; and the names of those Resolve was shown before that have changed since.
/// A file that has changed keeps the record of when it was first shown, so that it goes
/// on being said.
fn shown(tl: &Value, before: &Value) -> (Value, Vec<String>) {
    let mut out = serde_json::Map::new();
    let mut changed = Vec::new();
    for m in tl["media"].as_array().into_iter().flatten() {
        let path = s(m, "path");
        let Ok(md) = std::fs::metadata(&path) else { continue };
        let now = json!([md.len(), filetime::FileTime::from_last_modification_time(&md).unix_seconds()]);
        match before.get(&path) {
            Some(was) if *was != now => {
                changed.push(Path::new(&path).file_name().unwrap_or_default().to_string_lossy().to_string());
                out.insert(path, was.clone());
            }
            _ => {
                out.insert(path, now);
            }
        }
    }
    (Value::Object(out), changed)
}

/// Queue a session's timeline to be built in Resolve.
pub fn queue(c: &Connection, show_id: i64, session: &Value) -> Result<i64> {
    if let Some(o) = db::one(c, "SELECT o.id FROM outputs o JOIN jobs j ON j.kind='resolve' AND j.ref_id=o.id AND j.status IN ('queued','running') WHERE o.kind='resolve' AND o.session_id IS ?", &[session["id"].clone()])? {
        return Ok(i(&o, "id").unwrap_or(0));
    }
    // what Resolve was shown the last time goes with the request: a file made again since is found by it
    let shown = db::one(c, "SELECT detail FROM outputs WHERE kind='resolve' AND session_id IS ?", &[session["id"].clone()])?.map(|o| o["detail"]["shown"].clone()).unwrap_or(Value::Null);
    let out = finish::put_output(c, show_id, None, i(session, "id"), "resolve", "", None, "queued", None, json!({"shown": shown}))?;
    jobs::enqueue(c, "resolve", show_id, None, None, Some(out), &format!("Resolve timeline for {}", s(session, "title")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for Resolve, in a known state, and the Python that will find it.
    fn stand_in(name: &str, state: Value) -> Option<(Python, PathBuf, PathBuf)> {
        let program = crate::tool("python3")?;
        let dir = std::env::temp_dir().join(format!("wyvern-resolve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("resolve.json");
        std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_resolve");
        // the stand-in's own LUT folder: the link never writes into a real Resolve's from a test
        let luts = dir.join("Resolve LUT");
        std::fs::create_dir_all(&luts).unwrap();
        Some((Python { program, env: vec![("PYTHONPATH".into(), fake.display().to_string()), ("WYVERN_FAKE_RESOLVE".into(), file.display().to_string()), ("WYVERN_RESOLVE_LUTS".into(), luts.display().to_string())], own: false }, dir, file))
    }

    fn libraries() -> Value {
        json!([{"DbType": "Disk", "DbName": "Local Database"}, {"DbType": "Disk", "DbName": "Events"}, {"DbType": "PostgreSQL", "DbName": "showserver", "IpAddress": "10.0.0.20"}])
    }

    /// The sample timeline, with its files really there.
    fn request_for(dir: &Path, extra: Value) -> Value {
        let mut tl = crate::timeline::tests::sample();
        for m in tl.media.iter_mut() {
            m.path = dir.join(m.folder).join(&m.name);
            std::fs::create_dir_all(m.path.parent().unwrap()).unwrap();
            std::fs::write(&m.path, b"x").unwrap();
        }
        let mut req = json!({"do": "build", "library": "current", "project": "Example Show 2026", "bin": ["Wyvern", "Day 1 2026-12-10", "Room BC", tl.name], "timeline": tl.to_json()});
        for (k, v) in extra.as_object().unwrap() {
            req[k] = v.clone();
        }
        req
    }

    fn go(py: &Python, dir: &Path, req: &Value) -> Value {
        ask(py, &dir.join("work"), "t", req, Duration::from_secs(60), Duration::from_secs(300), &|| false).unwrap()
    }

    /// Names with accents get through in a Python started with no UTF-8 about it at all, as one started by another
    /// program can be: the request is read as UTF-8 because it says so, not because the locale happens to.
    #[test]
    fn an_accented_name_gets_through_whatever_the_locale() {
        let Some((mut py, dir, file)) = stand_in("accents", json!({"libraries": libraries(), "current": 0, "projects": {}, "open": null, "page": "edit"})) else { return };
        for (k, v) in [("LC_ALL", "C"), ("LANG", "C"), ("PYTHONUTF8", "0"), ("PYTHONCOERCECLOCALE", "0")] {
            py.env.push((k.into(), v.into()));
        }
        let mut req = request_for(&dir, json!({"project": "Jörg Müller's show"}));
        req["timeline"]["name"] = json!("1120 A Müller – Shaders");
        req["bin"][3] = json!("1120 A Müller – Shaders");
        let got = go(&py, &dir, &req);
        assert_eq!(got["ok"], json!(true), "{got}");
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let t = &state["projects"]["Disk:Local Database:"][""]["Jörg Müller's show"]["timelines"][0];
        assert_eq!((t["name"].as_str(), t["bin"][3].as_str()), (Some("1120 A Müller – Shaders"), Some("1120 A Müller – Shaders")), "{state}");
    }

    #[test]
    fn a_timeline_is_built_in_the_open_library() {
        let Some((py, dir, file)) = stand_in("local", json!({"libraries": libraries(), "current": 0, "projects": {}, "open": null, "fps": {"ROOMBC0001.MP4": 50}, "page": "deliver"})) else { return };
        let st = go(&py, &dir, &json!({"do": "status"}));
        assert_eq!((st["ok"].as_bool(), st["library"]["DbName"].as_str(), st["libraries"].as_array().map(|a| a.len()), st["project"].is_null()), (Some(true), Some("Local Database"), Some(3), true));
        let got = go(&py, &dir, &request_for(&dir, json!({})));
        assert_eq!(got["ok"], json!(true), "{got}");
        assert_eq!((got["project_was"].as_str(), got["timeline"]["status"].as_str(), got["timeline"]["clips"].as_i64(), got["timeline"]["markers"].as_i64(), got["saved"].as_bool()), (Some("created"), Some("built"), Some(5), Some(2), Some(true)));
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let p = &state["projects"]["Disk:Local Database:"][""]["Example Show 2026"];
        // a new project takes the session's frame rate
        assert_eq!(p["settings"]["timelineFrameRate"], json!("25"));
        let t = &p["timelines"][0];
        assert_eq!((t["name"].as_str(), t["start_tc"].as_str(), t["start_frame"].as_i64()), (Some("1020 BC Gil <Tarrant>"), Some("10:20:15:00"), Some(930375)));
        assert_eq!(t["bin"], json!(["Wyvern", "Day 1 2026-12-10", "Room BC", "1020 BC Gil <Tarrant>"]));
        // the programme with its sound on V1, the camera and the overlay above it switched off, the voice under the programme's own sound
        let names = |kind: &str| t["tracks"][kind].as_array().unwrap().iter().map(|x| (s(x, "name"), x["enabled"].as_bool().unwrap())).collect::<Vec<_>>();
        assert_eq!(names("video"), vec![("Programme".to_string(), true), ("Camera".to_string(), false), ("Overlay".to_string(), false)]);
        assert_eq!(names("audio"), vec![("Programme".to_string(), true), ("Voice".to_string(), true)]);
        let items = t["items"].as_array().unwrap();
        let of = |name: &str| items.iter().filter(|x| s(x, "path").ends_with(name)).collect::<Vec<_>>();
        // the programme's picture on V1 and its sound on A1, two seconds after the first recording ends
        let second = of("RoomBC_ (2).mp4");
        assert_eq!(second.len(), 2);
        for (it, kind) in second.iter().zip(["video", "audio"]) {
            assert_eq!((it["kind"].as_str(), it["track"].as_i64(), it["record"].as_i64(), it["start"].as_i64(), it["frames"].as_i64()), (Some(kind), Some(1), Some(930375 + 10050), Some(0), Some(4950)));
        }
        // the camera runs at 50 frames a second: its place in its own file is counted in its own frames, and it
        // fills the same ten minutes; its sound is not laid
        let cam = of("ROOMBC0001.MP4");
        assert_eq!(cam.len(), 1);
        assert_eq!((cam[0]["kind"].as_str(), cam[0]["track"].as_i64(), cam[0]["record"].as_i64(), cam[0]["start"].as_i64(), cam[0]["end"].as_i64(), cam[0]["frames"].as_i64()), (Some("video"), Some(2), Some(930375), Some(10502), Some(40502), Some(15000)));
        // Resolve lays a still five seconds long: the overlay is laid end to end and folded into one clip
        let over = of("overlay.png");
        assert_eq!(over.len(), 1);
        assert_eq!((over[0]["track"].as_i64(), over[0]["record"].as_i64(), over[0]["frames"].as_i64(), over[0]["pieces"].as_i64(), over[0]["compound"].as_str()), (Some(3), Some(930375), Some(15000), Some(120), Some("overlay")));
        let voice = of("RoomBC_ voice.wav")[0];
        assert_eq!((voice["kind"].as_str(), voice["track"].as_i64(), voice["start"].as_i64(), voice["frames"].as_i64()), (Some("audio"), Some(2), Some(80000), Some(10000)));
        // markers are counted from the start of the timeline, each with a tag of Wyvern's; the one on the first frame says the build finished
        let marks = t["markers"].as_array().unwrap();
        assert_eq!(marks.iter().find(|m| m["frame"] == json!(3012)).unwrap(), &json!({"frame": 3012, "colour": "Red", "name": "A box of the programme drops to black", "note": "0.12 s, in the slides box", "frames": 3, "custom": "wyvern:m:1"}));
        assert_eq!((marks.len(), marks.iter().find(|m| m["frame"] == json!(0)).unwrap()["custom"].as_str()), (3, Some("wyvern:built")));
        // the switches were set on the Edit page, and everything read back as asked
        assert!(state["calls"].as_array().unwrap().contains(&json!(["OpenPage", "edit"])));
        let back = &got["timeline"]["read_back"];
        assert_eq!((back["asked"].as_i64(), back["as_asked"].as_i64(), back["wrong"].as_array().map(|w| w.len())), (Some(7), Some(7), Some(0)), "{got}");
        assert_eq!((got["timeline"]["switches"]["off"].clone(), got["timeline"]["switches"]["not_as_asked"].clone(), got["timeline"]["overhangs"].clone()), (json!(["Camera", "Overlay"]), json!([]), json!([])));
        // the folded overlay is in the session's bin, not wherever Resolve was left
        assert_eq!(over[0]["bin"], json!(["Wyvern", "Day 1 2026-12-10", "Room BC", "1020 BC Gil <Tarrant>"]));
        // each track's clips went to Resolve in one call: the programme's picture, its sound, the camera, the overlay's first piece and the rest, the voice
        assert_eq!(state["appends"], json!(6));
        // each file is in a bin of its own kind under the session's
        let mut node = &p["bins"];
        for part in ["Wyvern", "Day 1 2026-12-10", "Room BC", "1020 BC Gil <Tarrant>"] {
            node = node["bins"].as_array().unwrap().iter().find(|b| b["name"] == json!(part)).unwrap();
        }
        let bins: Vec<(String, usize)> = node["bins"].as_array().unwrap().iter().map(|b| (s(b, "name"), b["clips"].as_array().unwrap().len())).collect();
        assert_eq!(bins, vec![("1 PROGRAMME".to_string(), 2), ("2 CAMERA".to_string(), 1), ("4 SOUND".to_string(), 1), ("5 GRAPHICS".to_string(), 1)]);
        // asked again: it is left as it is, and nothing is brought in twice
        let again = go(&py, &dir, &request_for(&dir, json!({})));
        assert_eq!((again["project_was"].as_str(), again["timeline"]["status"].as_str()), (Some("open"), Some("there already")));
        // read back on its own: nothing opened, built or saved
        let mut look = request_for(&dir, json!({}));
        look["do"] = json!("check");
        let seen = go(&py, &dir, &look);
        assert_eq!((seen["timeline"]["status"].as_str(), seen["timeline"]["built_by"].as_str(), seen["timeline"]["markers"].as_i64()), (Some("as asked"), Some("built"), Some(3)), "{seen}");
        // asked to replace it: the project is written to a file first, then one timeline still, the files used where they are
        let keep = dir.join("backups/before.drp");
        let over = go(&py, &dir, &request_for(&dir, json!({"replace": true, "backup": keep.to_string_lossy()})));
        assert_eq!(over["timeline"]["status"], json!("built"), "{over}");
        assert!(keep.is_file() && over["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().starts_with("Before the timeline was replaced the project was written to")), "{over}");
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let p = &state["projects"]["Disk:Local Database:"][""]["Example Show 2026"];
        assert_eq!((p["timelines"].as_array().unwrap().len(), p["timelines"][0]["items"].as_array().unwrap().len()), (1, 7));
        assert_eq!(state["calls"].as_array().unwrap().iter().filter(|x| x[0] == json!("ImportMedia")).count(), 4);
        // a clip that has gone from the timeline is found by reading it back
        let mut state = state;
        let items = state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["timelines"][0]["items"].as_array_mut().unwrap();
        items.retain(|x| !s(x, "path").ends_with("RoomBC_ voice.wav"));
        std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        let seen = go(&py, &dir, &look);
        assert_eq!((seen["timeline"]["status"].as_str(), seen["timeline"]["read_back"]["wrong"][0].as_str()), (Some("not as asked"), Some("A2: RoomBC_ voice.wav is not at its place")), "{seen}");
        // a timeline of that name with no mark of Wyvern's is somebody's own: left alone unless replacing is asked for
        state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["timelines"][0]["markers"] = json!([]);
        std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        let mine = go(&py, &dir, &request_for(&dir, json!({})));
        assert_eq!(mine["timeline"]["status"], json!("there already, and not built by Wyvern: left alone"), "{mine}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_build_cut_short_is_not_a_failure_and_is_built_again() {
        // Resolve swallows the third call that lays clips, and never answers
        let Some((py, dir, file)) = stand_in("cut", json!({"libraries": libraries(), "current": 0, "projects": {}, "open": null, "hang_after_appends": 2})) else { return };
        let req = request_for(&dir, json!({}));
        let err = ask(&py, &dir.join("work"), "t", &req, Duration::from_secs(4), Duration::from_secs(300), &|| false).unwrap_err();
        assert!(err.downcast_ref::<NoAnswer>().is_some(), "{err}");
        let mut state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        // what was left: a timeline with the programme's picture and the camera on it and nothing else, carrying the mark that it was not finished
        let t = &state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["timelines"][0];
        assert_eq!((t["items"].as_array().unwrap().len(), t["markers"][0]["custom"].as_str()), (3, Some("wyvern:building")));
        // Resolve answers again: the same request clears the wreck and builds the whole timeline
        state.as_object_mut().unwrap().remove("hang_after_appends");
        std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        let got = go(&py, &dir, &req);
        assert_eq!((got["timeline"]["status"].as_str(), got["timeline"]["clips"].as_i64()), (Some("built"), Some(5)), "{got}");
        assert!(got["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().starts_with("A build of this timeline that had stopped half-way was cleared")), "{got}");
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let p = &state["projects"]["Disk:Local Database:"][""]["Example Show 2026"];
        assert_eq!((p["timelines"].as_array().unwrap().len(), p["timelines"][0]["items"].as_array().unwrap().len()), (1, 7));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The venue's network goes while a cloud project is open. Resolve gives no error: it saves nothing and writes
    /// half a project file. The link asks for the library before and after each step, so the send stops at the
    /// first step that ran without one and says so; and the next send asks nothing of a Resolve in that state.
    /// A session nothing was recorded of (on the dry run, the last talk of a day after the room's
    /// recorder had stopped) is not sent: Resolve built it as an empty timeline and called it built.
    #[test]
    fn a_timeline_with_nothing_on_it_is_not_sent() {
        let full = crate::timeline::tests::sample().to_json();
        assert!(has_clips(&full));
        let mut empty = full.clone();
        for k in ["video", "audio"] {
            for t in empty[k].as_array_mut().unwrap() {
                t["clips"] = json!([]);
            }
        }
        assert!(!has_clips(&empty) && !has_clips(&json!({})));
    }

    /// A project made in Resolve and not yet saved is open but not in the library's list (so the real Resolve 21.1
    /// was found on the dry run): it is the show's own, not somebody else's, and the session is built in it.
    #[test]
    fn a_project_just_made_and_not_saved_is_the_shows_own() {
        let Some((py, dir, file)) = stand_in("unsaved", json!({"libraries": libraries(), "current": 0, "projects": {}, "open": null})) else { return };
        // made by hand in Resolve: open, never saved
        let mut state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        state["projects"] = json!({"Disk:Local Database:": {"": {"Example Show 2026": {"name": "Example Show 2026", "settings": {"timelineFrameRate": "25", "timelineResolutionWidth": "1920", "timelineResolutionHeight": "1080"}, "bins": {"name": "Master", "clips": [], "bins": []}, "timelines": [], "current": null, "saved": 0, "unlisted": true}}}});
        state["open"] = json!(["Disk:Local Database:", "", "Example Show 2026"]);
        std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        let got = go(&py, &dir, &request_for(&dir, json!({})));
        assert_eq!((got["ok"].as_bool(), got["project_was"].as_str(), got["timeline"]["status"].as_str()), (Some(true), Some("open"), Some("built")), "{got}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_library_that_goes_stops_the_send() {
        let Some((py, dir, file)) = stand_in("gone", json!({"libraries": libraries(), "current": 0, "projects": {}, "open": null, "lose_library_after_appends": 2})) else { return };
        let export = dir.join("out/project.drp");
        let req = request_for(&dir, json!({"export": export.to_string_lossy()}));
        let got = go(&py, &dir, &req);
        assert_eq!(got["ok"], json!(false), "{got}");
        let said = got["error"].as_str().unwrap();
        assert!(said.starts_with("Resolve has lost its project library (asked after the timeline was built and before the project was saved"), "{said}");
        // nothing after it: the project was not saved and no project file was written
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["saved"], json!(0));
        assert!(!export.exists());
        // asked how it is, it says the library is not there: what a send asks first
        let st = go(&py, &dir, &json!({"do": "status"}));
        assert_eq!((st["ok"].clone(), st["library_ok"].clone()), (json!(true), json!(false)), "{st}");
        // gone before anything was asked: nothing is opened or made
        let Some((py, dir2, file)) = stand_in("gone2", json!({"libraries": libraries(), "current": 0, "projects": {}, "open": null, "library_lost": true})) else { return };
        let got = go(&py, &dir2, &request_for(&dir2, json!({})));
        assert!(got["error"].as_str().unwrap().starts_with("Resolve has lost its project library (asked before anything was done"), "{got}");
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(state["projects"], json!({}));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    /// The In and Out marks go round what was asked for. A restart of Resolve clears them: they are put back on the
    /// timelines that have none, one call each, and marks somebody has moved are left where they are.
    #[test]
    fn marks_that_went_are_put_back_and_moved_ones_left() {
        let Some((py, dir, file)) = stand_in("marks", json!({"libraries": libraries(), "current": 0, "projects": {}, "open": null})) else { return };
        let mut req = request_for(&dir, json!({}));
        let got = go(&py, &dir, &req);
        let frames = req["timeline"]["frames"].as_i64().unwrap();
        assert_eq!(got["timeline"]["marks"], json!({"asked": [0, frames - 1], "set": true}), "{got}");
        let name = req["timeline"]["name"].as_str().unwrap().to_string();
        // a second timeline, whose marks the editor then moves
        req["timeline"]["name"] = json!(format!("{name} B"));
        go(&py, &dir, &req);
        let read = || -> Value { serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap() };
        let mut state = read();
        {
            let tls = state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["timelines"].as_array_mut().unwrap();
            assert_eq!((tls[0]["marks"].clone(), tls[1]["marks"].clone()), (json!([0, frames - 1]), json!([0, frames - 1])));
            tls[0]["marks"] = Value::Null; // Resolve was restarted
            tls[1]["marks"] = json!([250, 9000]); // moved by hand
        }
        std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        // read back, the first says its marks have gone
        let mut look = request_for(&dir, json!({}));
        look["do"] = json!("check");
        assert_eq!(go(&py, &dir, &look)["timeline"]["marks"], json!({"asked": [0, frames - 1], "have": null, "state": "gone"}));
        let list = json!([
            {"session": 1, "project": "Example Show 2026", "name": name, "in": 0, "out": frames - 1},
            {"session": 2, "project": "Example Show 2026", "name": format!("{name} B"), "in": 0, "out": frames - 1},
            {"session": 3, "project": "Example Show 2026", "name": "never sent", "in": 0, "out": 10},
            {"session": 4, "project": "Another show", "name": "elsewhere", "in": 0, "out": 10}]);
        let got = go(&py, &dir, &json!({"do": "marks", "settle": 0, "timelines": list}));
        assert_eq!(got["timelines"].as_array().unwrap().iter().map(|t| t["state"].as_str().unwrap()).collect::<Vec<_>>(), vec!["put back", "moved by hand: left alone", "not there", "in another project"], "{got}");
        assert_eq!((got["put_back"].clone(), got["saved"].clone()), (json!(1), json!(true)));
        let state = read();
        let tls = state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["timelines"].as_array().unwrap();
        assert_eq!((tls[0]["marks"].clone(), tls[1]["marks"].clone()), (json!([0, frames - 1]), json!([250, 9000])));
        // asked again: nothing to do, nothing saved
        let saved = state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["saved"].clone();
        let got = go(&py, &dir, &json!({"do": "marks", "settle": 0, "timelines": list}));
        assert_eq!((got["put_back"].clone(), got["saved"].clone(), got["timelines"][0]["state"].clone()), (json!(0), Value::Null, json!("there")));
        assert_eq!(read()["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["saved"], saved);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn camera_clips_are_graded_in_resolve_and_a_lut_put_on_by_hand_is_left() {
        let Some((py, dir, file)) = stand_in("grades", json!({"libraries": libraries(), "current": 0, "projects": {}, "open": null})) else { return };
        let mut req = request_for(&dir, json!({}));
        let cam = req["timeline"]["media"].as_array().unwrap().iter().find(|m| m["folder"] == json!("2 CAMERA")).map(|m| s(m, "path")).unwrap();
        // a LUT of Wyvern's library, kept under a number, outside Resolve's LUT folders: Resolve will not take it from
        // there, so it is copied among them under its own name. A different LUT already there by that name is kept.
        let lut = dir.join("7.cube");
        std::fs::write(&lut, b"LUT_3D_SIZE 2").unwrap();
        let ours = dir.join("Resolve LUT/Wyvern");
        std::fs::create_dir_all(&ours).unwrap();
        std::fs::write(ours.join("SLog3SGamut3.CineToLC-709TypeA.cube"), b"somebody else's").unwrap();
        let g = |off: &str| json!({cam.clone(): {"lut": lut.to_string_lossy(), "lut_name": "SLog3SGamut3.CineToLC-709TypeA.cube", "slope": "1 1 1", "offset": off, "power": "1 1 1", "saturation": "1"}});
        req["grades"] = g("-0.02 -0.02 -0.02");
        let got = go(&py, &dir, &req);
        assert_eq!(got["timeline"]["graded"], json!({"graded": 1, "left": [], "failed": []}), "{got}");
        assert_eq!(std::fs::read(ours.join("SLog3SGamut3.CineToLC-709TypeA.cube")).unwrap(), b"somebody else's");
        assert_eq!(std::fs::read(ours.join("SLog3SGamut3.CineToLC-709TypeA (2).cube")).unwrap(), b"LUT_3D_SIZE 2");
        let read = || -> Value { serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap() };
        let items = || read()["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["timelines"][0]["items"].as_array().unwrap().clone();
        let cam_items: Vec<Value> = items().into_iter().filter(|x| s(x, "path") == cam && x["kind"] == json!("video")).collect();
        assert_eq!(cam_items.len(), 1);
        assert_eq!((s(&cam_items[0], "lut"), cam_items[0]["cdl"]["Offset"].as_str()), ("Wyvern/SLog3SGamut3.CineToLC-709TypeA (2).cube".to_string(), Some("-0.02 -0.02 -0.02")));
        // the programme, which has no grade, is not touched
        assert!(items().iter().filter(|x| s(x, "path") != cam).all(|x| x.get("cdl").is_none() && x.get("lut").is_none()));
        // the grade is changed and sent again: the clip takes it
        let name = s(&req["timeline"], "name");
        let send = |grades: Value, was: Value| go(&py, &dir, &json!({"do": "grade", "settle": 0, "backup": dir.join("before.drp").to_string_lossy(),
            "timelines": [{"session": 1, "project": "Example Show 2026", "name": name, "grades": grades, "was": was}, {"session": 2, "project": "Another show", "name": "x", "grades": {}}]}));
        let got = send(g("0.01 0 -0.01"), g("-0.02 -0.02 -0.02"));
        assert_eq!((got["clips"].clone(), got["saved"].clone(), got["timelines"][0]["state"].clone(), got["timelines"][1]["state"].clone()), (json!(1), json!(true), json!("graded"), json!("in another project")), "{got}");
        assert!(dir.join("before.drp").exists() || got["notes"].to_string().contains("before.drp"), "the project is written to a file first: {got}");
        let cdl = |items: Vec<Value>| items.into_iter().find(|x| s(x, "path") == cam && x["kind"] == json!("video")).unwrap()["cdl"]["Offset"].clone();
        assert_eq!(cdl(items()), json!("0.01 0 -0.01"));
        // an editor puts a LUT of their own on the clip: Wyvern leaves that clip alone
        let mut state = read();
        for it in state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["timelines"][0]["items"].as_array_mut().unwrap() {
            if s(it, "path") == cam {
                it["lut"] = json!("Film Looks/Rec709 Kodak 2383 D65.cube");
            }
        }
        std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        let got = send(g("0.05 0.05 0.05"), g("0.01 0 -0.01"));
        assert_eq!((got["clips"].clone(), got["timelines"][0]["left"].as_array().map(|a| a.len()), got["timelines"][0]["state"].clone()), (json!(0), Some(1), json!("left alone")), "{got}");
        assert_eq!(cdl(items()), json!("0.01 0 -0.01"));
        // a LUT Resolve cannot find is said, not passed over
        let mut state = read();
        state["lut_refused"] = json!(true);
        for it in state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["timelines"][0]["items"].as_array_mut().unwrap() {
            it.as_object_mut().unwrap().remove("lut");
        }
        std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        let got = send(g("0 0 0"), Value::Null);
        assert!(got["timelines"][0]["failed"][0].as_str().unwrap_or("").contains("did not take the LUT") && got["timelines"][0]["state"] == json!("not graded"), "{got}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_resolve_does_its_own_way_is_said() {
        // a standard still of 9.6 s: the overlay's last piece runs on past its end, and that is said, not hidden.
        // A Resolve that will not go to the Edit page: the switches do not take, and reading them back finds it.
        let Some((py, dir, file)) = stand_in("own", json!({"libraries": libraries(), "current": 0, "projects": {}, "open": null, "still_frames": 240, "page": "deliver", "page_stuck": true, "no_marker_on_empty": true})) else { return };
        let got = go(&py, &dir, &request_for(&dir, json!({})));
        assert_eq!(got["timeline"]["status"], json!("built, but not all as asked"), "{got}");
        assert_eq!(got["timeline"]["overhangs"], json!([{"name": "overlay.png", "track": "V3", "frames": 120}]));
        assert_eq!(got["timeline"]["switches"]["not_as_asked"], json!(["Camera", "Overlay"]));
        let notes: Vec<String> = got["notes"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_string()).collect();
        assert!(notes.iter().any(|n| n.starts_with("1 still runs on past the end by up to 4.8 s")) && notes.iter().any(|n| n.starts_with("These tracks would not switch as asked: Camera, Overlay.")), "{notes:?}");
        // a marker was refused while the timeline was empty: the mark that it is finished is there all the same
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let marks = state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["timelines"][0]["markers"].as_array().unwrap().clone();
        assert!(marks.iter().any(|m| m["custom"] == json!("wyvern:built")) && !marks.iter().any(|m| m["custom"] == json!("wyvern:building")), "{marks:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_changed_since_it_was_shown_is_said() {
        let dir = std::env::temp_dir().join(format!("wyvern-shown-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("voice.wav"), dir.join("programme.mp4"));
        std::fs::write(&a, b"one").unwrap();
        std::fs::write(&b, b"picture").unwrap();
        let tl = json!({"media": [{"path": a.to_string_lossy()}, {"path": b.to_string_lossy()}, {"path": dir.join("gone.wav").to_string_lossy()}]});
        let (first, changed) = shown(&tl, &Value::Null);
        assert_eq!((first.as_object().unwrap().len(), changed.len()), (2, 0));
        let (again, changed) = shown(&tl, &first);
        assert_eq!((again == first, changed.len()), (true, 0));
        // made again under its name: said this time, and every time after
        std::fs::write(&a, b"another making").unwrap();
        let (third, changed) = shown(&tl, &first);
        assert_eq!((third == first, changed.clone()), (true, vec!["voice.wav".to_string()]));
        assert_eq!(shown(&tl, &third).1, changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_at_a_time() {
        let mine = turn(Duration::from_secs(300), &|| false).unwrap();
        let other = std::thread::spawn(|| turn(Duration::from_millis(400), &|| false).map(|_| ()).map_err(|e| e.to_string())).join().unwrap();
        assert!(other.unwrap_err().starts_with("Wyvern is already talking to Resolve."));
        drop(mine);
        assert!(turn(Duration::from_secs(300), &|| false).is_ok());
        assert_eq!((etime("03:56"), etime("01:02:03"), etime("2-00:00:05"), etime("soon")), (Some(236), Some(3723), Some(172805), None));
    }

    #[test]
    fn a_project_server_is_switched_to_and_a_project_file_started_from() {
        let Some((py, dir, file)) = stand_in("server", json!({"libraries": libraries(), "current": 0, "projects": {"Disk:Local Database:": {"": {"Something else": {"name": "Something else", "settings": {"timelineFrameRate": "24"}, "bins": {"name": "Master", "clips": [], "bins": []}, "timelines": [], "current": null, "saved": 0}}}}, "open": ["Disk:Local Database:", "", "Something else"]})) else { return };
        let template = dir.join("house style.drp");
        std::fs::write(&template, br#"{"fps": "25"}"#).unwrap();
        let export = dir.join("out/ExampleShow.drp");
        let mut req = request_for(&dir, json!({"library": "server", "library_name": "showserver", "server": "10.0.0.20", "folder": "2026/ExampleShow", "template": template.to_string_lossy(), "export": export.to_string_lossy()}));
        // somebody's project is open: nothing is closed, switched or saved unless Wyvern has been told it may
        let no = go(&py, &dir, &req);
        assert!(s(&no, "error").starts_with("Resolve has the project 'Something else' open, and switching to the project server 'showserver' at 10.0.0.20 would close it. Nothing was changed."), "{no}");
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!((state["current"].as_i64(), state["open"][2].as_str(), state["projects"]["Disk:Local Database:"][""]["Something else"]["saved"].as_i64()), (Some(0), Some("Something else"), Some(0)));
        let same = go(&py, &dir, &request_for(&dir, json!({})));
        assert!(s(&same, "error").starts_with("Resolve has the project 'Something else' open, and opening 'Example Show 2026' would close it."), "{same}");
        req["take_over"] = json!(true);
        let got = go(&py, &dir, &req);
        assert_eq!(got["ok"], json!(true), "{got}");
        assert_eq!((got["library"]["DbType"].as_str(), got["library"]["IpAddress"].as_str(), got["project_was"].as_str(), got["exported"].as_str()), (Some("PostgreSQL"), Some("10.0.0.20"), Some("from a project file"), export.to_str()));
        assert!(got["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().starts_with("Switched Resolve from the local library 'Local Database' to the project server 'showserver' at 10.0.0.20")), "{got}");
        assert!(export.is_file());
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        // the project that was open was saved before the switch, and the new one is in its folder on the server
        assert_eq!(state["projects"]["Disk:Local Database:"][""]["Something else"]["saved"], json!(1));
        assert_eq!(state["projects"]["PostgreSQL:showserver:10.0.0.20"]["2026/ExampleShow"]["Example Show 2026"]["timelines"][0]["items"].as_array().unwrap().len(), 7);
        // a library Resolve has never been connected to is not guessed at
        let lost = go(&py, &dir, &request_for(&dir, json!({"library": "server", "library_name": "elsewhere", "server": "10.9.9.9", "take_over": true})));
        assert_eq!(lost["ok"], json!(false));
        assert!(s(&lost, "error").starts_with("Resolve does not know the project server 'elsewhere' at 10.9.9.9."), "{lost}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Resolve starts with an "Untitled Project" open. Saving it brings up Resolve's save dialog, which waits for
    /// somebody at Resolve: an empty one is let go unsaved, with no leave asked, and one with work in it is refused.
    #[test]
    fn resolves_untitled_project_is_never_saved() {
        let untitled = |timelines: Value| json!({"libraries": libraries(), "current": 0, "projects": {"Disk:Local Database:": {"": {"Untitled Project": {"name": "Untitled Project", "untitled": true, "settings": {"timelineFrameRate": "24"}, "bins": {"name": "Master", "clips": [], "bins": []}, "timelines": timelines, "current": null, "saved": 0}}}}, "open": ["Disk:Local Database:", "", "Untitled Project"]});
        let Some((py, dir, file)) = stand_in("untitled", untitled(json!([]))) else { return };
        let got = go(&py, &dir, &request_for(&dir, json!({})));
        assert_eq!((got["ok"].as_bool(), got["project_was"].as_str()), (Some(true), Some("created")), "{got}");
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!((state["save_dialog"].as_bool(), state["open"][2].as_str()), (None, Some("Example Show 2026")));
        // with a timeline in it, it is somebody's work: nothing is closed, even when Wyvern may take over
        std::fs::write(&file, serde_json::to_vec(&untitled(json!([{"name": "rough cut", "items": [], "markers": [], "marks": null}]))).unwrap()).unwrap();
        let no = go(&py, &dir, &request_for(&dir, json!({"take_over": true})));
        assert!(s(&no, "error").starts_with("Resolve has 'Untitled Project' open, never saved, with work in it, and opening 'Example Show 2026' would close it. Nothing was changed."), "{no}");
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!((state["save_dialog"].as_bool(), state["open"][2].as_str()), (None, Some("Untitled Project")));
        // "Untitled Project 2" is somebody's saved project: saved before it is closed, as any other
        let saved = json!({"libraries": libraries(), "current": 0, "projects": {"Disk:Local Database:": {"": {"Untitled Project 2": {"name": "Untitled Project 2", "settings": {"timelineFrameRate": "24"}, "bins": {"name": "Master", "clips": [], "bins": []}, "timelines": [], "current": null, "saved": 0}}}}, "open": ["Disk:Local Database:", "", "Untitled Project 2"]});
        std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
        let no = go(&py, &dir, &request_for(&dir, json!({})));
        assert!(s(&no, "error").starts_with("Resolve has the project 'Untitled Project 2' open"), "{no}");
        assert_eq!(go(&py, &dir, &request_for(&dir, json!({"take_over": true})))["ok"], json!(true));
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(state["projects"]["Disk:Local Database:"][""]["Untitled Project 2"]["saved"], json!(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cloud_project_is_opened_or_made() {
        let Some((py, dir, file)) = stand_in("cloud", json!({"libraries": [{"DbType": "PostgreSQL", "DbName": "Blackmagic Cloud"}], "current": 0, "cloud": true, "projects": {}, "open": null})) else { return };
        // without a folder for its media Resolve cannot open one: said before anything is asked
        let none = go(&py, &dir, &request_for(&dir, json!({"library": "cloud"})));
        assert_eq!(s(&none, "error"), "A Blackmagic Cloud project needs a folder on this computer for its media.");
        let req = request_for(&dir, json!({"library": "cloud", "cloud_media": dir.join("cloud media").to_string_lossy(), "cloud_collab": true, "cloud_sync": "proxy"}));
        let got = go(&py, &dir, &req);
        assert_eq!((got["ok"].as_bool(), got["project_was"].as_str(), got["timeline"]["clips"].as_i64()), (Some(true), Some("created"), Some(5)), "{got}");
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let p = &state["projects"]["PostgreSQL:Blackmagic Cloud:"][""]["Example Show 2026"];
        assert_eq!((p["cloud"]["isCollab"].as_bool(), p["cloud"]["syncMode"].as_i64(), p["cloud"]["projectName"].as_str()), (Some(true), Some(1), Some("Example Show 2026")));
        // not signed in: Resolve refuses, and the reason is passed on
        std::fs::write(&file, serde_json::to_vec(&json!({"libraries": [{"DbType": "Disk", "DbName": "Local Database"}], "current": 0, "cloud": false, "projects": {}, "open": null})).unwrap()).unwrap();
        let refused = go(&py, &dir, &req);
        assert!(s(&refused, "error").starts_with("Resolve could not open or create the Blackmagic Cloud project"), "{refused}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_cannot_be_done_is_said() {
        // a Resolve that counts a clip's last frame in: each clip is put back a frame shorter
        let Some((py, dir, file)) = stand_in("odd", json!({"libraries": libraries(), "current": 0, "end_frame_counts": true, "projects": {}, "open": null})) else { return };
        let mut req = request_for(&dir, json!({}));
        let got = go(&py, &dir, &req);
        assert_eq!(got["timeline"]["status"], json!("built"), "{got}");
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let items = state["projects"]["Disk:Local Database:"][""]["Example Show 2026"]["timelines"][0]["items"].as_array().unwrap().clone();
        assert_eq!(items.len(), 7);
        assert!(items.iter().filter(|x| x["compound"].is_null()).all(|x| x["frames"] == json!(x["end"].as_i64().unwrap() - x["start"].as_i64().unwrap() + 1)));
        assert_eq!(items.iter().find(|x| s(x, "path").ends_with("ROOMBC0001.MP4")).unwrap()["frames"], json!(15000));
        // a file that has gone, and a project at another frame rate that already has timelines
        std::fs::remove_file(dir.join("2 CAMERA/ROOMBC0001.MP4")).unwrap();
        req["replace"] = json!(true);
        let got = go(&py, &dir, &req);
        assert_eq!((got["timeline"]["status"].as_str(), got["timeline"]["clips"].as_i64()), (Some("built, with pieces missing"), Some(4)), "{got}");
        assert_eq!(got["timeline"]["not_placed"], json!(["ROOMBC0001.MP4"]));
        req["timeline"]["fps"] = json!(50.0);
        let got = go(&py, &dir, &req);
        assert!(s(&got, "error").starts_with("The project 'Example Show 2026' runs at 25 frames a second and this session is 50"), "{got}");
        // Resolve not running
        std::fs::write(&file, br#"{"not_running": true}"#).unwrap();
        let got = go(&py, &dir, &json!({"do": "status"}));
        assert!(s(&got, "error").starts_with("DaVinci Resolve is not answering."), "{got}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

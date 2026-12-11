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
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SCRIPT: &str = include_str!("../static/resolve_link.py");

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

/// Run one request through the link and give back what it said.
pub fn ask(py: &Python, work: &Path, tag: &str, req: &Value, limit: Duration, stop: &dyn Fn() -> bool) -> Result<Value> {
    std::fs::create_dir_all(work)?;
    let script = work.join("resolve_link.py");
    if std::fs::read_to_string(&script).map(|t| t != SCRIPT).unwrap_or(true) {
        std::fs::write(&script, SCRIPT)?;
    }
    let file = work.join(format!("request-{tag}.json"));
    std::fs::write(&file, serde_json::to_vec_pretty(req)?)?;
    let mut cmd = Command::new(&py.program);
    cmd.arg(&script).arg(&file).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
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
            break Err(anyhow!("Resolve did not answer in {} s. Is it showing a question on screen?", limit.as_secs()));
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
    let mut out = ask(&py, &ctx.data_dir.join("resolve"), "status", &json!({"do": "status"}), Duration::from_secs(40), &|| false)?;
    out["python"] = json!(py.program.to_string_lossy());
    out["own_python"] = json!(py.own);
    Ok(out)
}

/// The request that builds a session's timeline: where the project is, and the
/// timeline. Where the session's editor's folder has been made the timeline is that
/// folder's, so Resolve points at the same files the editor was given.
pub fn request(c: &Connection, show: &Value, session: &Value) -> Result<Value> {
    let opt = finish::section(show, "resolve");
    let tok = scheme::tokens(c, &json!({"show_id": show["id"], "session_id": session["id"], "space_id": session["space_id"], "file_name": "", "rel_path": ""}), show)?;
    let fill = |key: &str| scheme::render(s(&opt, key).trim(), &tok);
    let made = db::one(c, "SELECT path, detail FROM outputs WHERE kind='handoff' AND session_id IS ? AND status='done' ORDER BY id DESC", &[session["id"].clone()])?;
    let from_folder = made.as_ref().and_then(|o| {
        let file = PathBuf::from(s(o, "path")).join(s(&o["detail"], "timeline"));
        serde_json::from_slice::<Value>(&std::fs::read(file).ok()?).ok()
    });
    let (tl, source) = match from_folder {
        Some(t) => (t, "the editor's folder"),
        None => (timeline::for_session(c, show, session)?.to_json(), "the recordings where they are"),
    };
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
    Ok(json!({
        "do": "build", "library": s(&opt, "library"), "library_name": s(&opt, "library_name"), "server": s(&opt, "server"), "project": project, "folder": fill("folder"),
        "cloud_media": fill("cloud_media"), "cloud_collab": opt["cloud_collab"], "cloud_sync": s(&opt, "cloud_sync"), "template": s(&opt, "template").trim(), "export": export,
        "replace": opt["replace"], "bin": ["Wyvern", day.trim(), tok.get("space").cloned().unwrap_or_default(), tl["name"]], "source": source, "timeline": tl,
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
        let (req, py) = {
            let c = ctx.db();
            let row = db::must(&c, "SELECT * FROM outputs WHERE id=?", &[json!(out_id)], "output")?;
            let session = db::must(&c, "SELECT * FROM sessions WHERE id=?", &[row["session_id"].clone()], "session")?;
            let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
            let py = python(&finish::section(&show, "resolve")).ok_or_else(|| anyhow!("no Python was found to run the link with"))?;
            (request(&c, &show, &session)?, py)
        };
        set("running", None, None);
        jobs::progress(ctx, job.id, 0.1, &format!("{}: in Resolve", s(&req["timeline"], "name")));
        let got = ask(&py, &ctx.data_dir.join("resolve"), &format!("job{}", job.id), &req, Duration::from_secs(1800), &|| ctx.cancelled(job.id))?;
        if got["ok"] != json!(true) {
            bail!("{}", s(&got, "error"));
        }
        Ok(json!({"library": got["library"], "library_kind": req["library"], "project": got["project"], "project_was": got["project_was"], "timeline": got["timeline"], "notes": got["notes"],
                  "saved": got["saved"], "exported": got["exported"], "version": got["version"], "source": req["source"]}))
    })();
    match res {
        Ok(detail) => {
            let words = format!("{}: {}", s(&detail, "project"), s(&detail["timeline"], "status"));
            set("done", None, Some(detail));
            jobs::progress(ctx, job.id, 1.0, &words);
            Ok(())
        }
        Err(e) => {
            set(if e.to_string() == "cancelled" { "cancelled" } else { "failed" }, Some(&e.to_string()), None);
            Err(e)
        }
    }
}

/// Queue a session's timeline to be built in Resolve.
pub fn queue(c: &Connection, show_id: i64, session: &Value) -> Result<i64> {
    if let Some(o) = db::one(c, "SELECT o.id FROM outputs o JOIN jobs j ON j.kind='resolve' AND j.ref_id=o.id AND j.status IN ('queued','running') WHERE o.kind='resolve' AND o.session_id IS ?", &[session["id"].clone()])? {
        return Ok(i(&o, "id").unwrap_or(0));
    }
    let out = finish::put_output(c, show_id, None, i(session, "id"), "resolve", "", None, "queued", None, json!({}))?;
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
        Some((Python { program, env: vec![("PYTHONPATH".into(), fake.display().to_string()), ("WYVERN_FAKE_RESOLVE".into(), file.display().to_string())], own: false }, dir, file))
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
        ask(py, &dir.join("work"), "t", req, Duration::from_secs(60), &|| false).unwrap()
    }

    #[test]
    fn a_timeline_is_built_in_the_open_library() {
        let Some((py, dir, file)) = stand_in("local", json!({"libraries": libraries(), "current": 0, "projects": {}, "open": null, "fps": {"ROOMBC0001.MP4": 50}})) else { return };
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
        assert_eq!(t["markers"][1], json!({"frame": 3012, "colour": "Red", "name": "A box of the programme drops to black", "note": "0.12 s, in the slides box", "frames": 3}));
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
        // asked to replace it: one timeline still, the files used where they are
        let over = go(&py, &dir, &request_for(&dir, json!({"replace": true})));
        assert_eq!(over["timeline"]["status"], json!("built"), "{over}");
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let p = &state["projects"]["Disk:Local Database:"][""]["Example Show 2026"];
        assert_eq!((p["timelines"].as_array().unwrap().len(), p["timelines"][0]["items"].as_array().unwrap().len()), (1, 7));
        assert_eq!(state["calls"].as_array().unwrap().iter().filter(|x| x[0] == json!("ImportMedia")).count(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_project_server_is_switched_to_and_a_project_file_started_from() {
        let Some((py, dir, file)) = stand_in("server", json!({"libraries": libraries(), "current": 0, "projects": {"Disk:Local Database:": {"": {"Something else": {"name": "Something else", "settings": {"timelineFrameRate": "24"}, "bins": {"name": "Master", "clips": [], "bins": []}, "timelines": [], "current": null, "saved": 0}}}}, "open": ["Disk:Local Database:", "", "Something else"]})) else { return };
        let template = dir.join("house style.drp");
        std::fs::write(&template, br#"{"fps": "25"}"#).unwrap();
        let export = dir.join("out/Example Show.drp");
        let req = request_for(&dir, json!({"library": "server", "library_name": "showserver", "server": "10.0.0.20", "folder": "2026/Example Show", "template": template.to_string_lossy(), "export": export.to_string_lossy()}));
        let got = go(&py, &dir, &req);
        assert_eq!(got["ok"], json!(true), "{got}");
        assert_eq!((got["library"]["DbType"].as_str(), got["library"]["IpAddress"].as_str(), got["project_was"].as_str(), got["exported"].as_str()), (Some("PostgreSQL"), Some("10.0.0.20"), Some("from a project file"), export.to_str()));
        assert!(got["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().starts_with("Switched Resolve from the local library 'Local Database' to the project server 'showserver' at 10.0.0.20")), "{got}");
        assert!(export.is_file());
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        // the project that was open was saved before the switch, and the new one is in its folder on the server
        assert_eq!(state["projects"]["Disk:Local Database:"][""]["Something else"]["saved"], json!(1));
        assert_eq!(state["projects"]["PostgreSQL:showserver:10.0.0.20"]["2026/Example Show"]["Example Show 2026"]["timelines"][0]["items"].as_array().unwrap().len(), 7);
        // a library Resolve has never been connected to is not guessed at
        let lost = go(&py, &dir, &request_for(&dir, json!({"library": "server", "library_name": "elsewhere", "server": "10.9.9.9"})));
        assert_eq!(lost["ok"], json!(false));
        assert!(s(&lost, "error").starts_with("Resolve does not know the project server 'elsewhere' at 10.9.9.9."), "{lost}");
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

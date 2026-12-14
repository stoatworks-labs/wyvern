//! The link to Final Cut Pro.
//!
//! Final Cut lets nothing outside it change a library: what goes in goes in as FCPXML,
//! and an import only ever adds. So Wyvern keeps a show's event in a Final Cut library
//! up to date by sending, each time something changes, only what is new: the recordings
//! filed since the last time, or filed again under another session or type, as whole
//! clips of the event, with keywords for their session and type and markers where
//! inspection found something; and each session's timeline, when its editor's folder is
//! made, as a project of its own with a version in its name. Final Cut merges the clips
//! into the event it has (a recording it already holds is not taken in twice) and puts
//! a project beside the ones before it. What an editor has done is never touched.
//!
//! Each update is a file of its own in the show's folder, kept: on a computer without
//! Final Cut (Wyvern in a container) the files are written and opened by hand.

use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::timeline::{self, Marker, Media, Timeline, Whole};
use crate::{board, finish, storage, Ctx};
use anyhow::{anyhow, bail, Result};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// Final Cut's own name, for opening a file with it whichever edition is installed.
const BUNDLE: &str = "com.apple.FinalCutApp";

pub fn on(show: &Value) -> bool {
    finish::section(show, "finalcut")["on"] == json!(true)
}

/// What Final Cut is told about every import: which library (it creates one there if
/// there is none), that recordings are linked where they are and never copied into the
/// library, and that it asks nothing.
pub fn options(opt: &Value) -> Vec<(&'static str, String)> {
    let mut o = Vec::new();
    let lib = s(opt, "library");
    if !lib.trim().is_empty() {
        let url = timeline::file_url(Path::new(lib.trim()), "");
        o.push(("library location", if url.ends_with('/') { url } else { format!("{url}/") }));
    }
    o.push(("copy assets", "0".into()));
    o.push(("suppress warnings", "1".into()));
    o
}

/// What a recording is, as Final Cut was last told: where its file is, its session and
/// type, and the findings already marked on it.
fn sign(path: &Path, asset: &Value, findings: &[i64]) -> Value {
    json!({"path": path.to_string_lossy(), "session": asset["session_id"], "type": asset["type_id"], "findings": findings})
}

/// What Final Cut holds of a show's recordings as Wyvern last sent them, by recording.
pub fn sent(c: &Connection, show_id: i64) -> Result<Map<String, Value>> {
    let row = db::one(c, "SELECT detail FROM outputs WHERE show_id=? AND kind='finalcut' AND session_id IS NULL AND status='done' ORDER BY id DESC", &[json!(show_id)])?;
    Ok(row.and_then(|r| r["detail"]["state"].as_object().cloned()).unwrap_or_default())
}

/// An update of a show's recordings for Final Cut: the file, what it says each
/// recording now is, what is in it, and what is held back.
pub struct Update {
    /// None: nothing to send
    pub xml: Option<String>,
    pub state: Map<String, Value>,
    pub new: Vec<String>,
    pub changed: Vec<String>,
    /// recordings Final Cut has that have changed since (filed again, something new
    /// found), not sent: Final Cut asks before it takes in a clip it already has
    pub held: Vec<String>,
    /// recordings not sent yet because their inspection is still to come
    pub inspecting: usize,
}

/// The recordings new to Final Cut, as clips of the show's event; and, with `changes`,
/// the ones it has that have changed since it was sent them.
///
/// A recording goes once its inspection is done, with what was found marked on it, so
/// that it seldom needs sending again: Final Cut asks before it takes in a clip it
/// already has (whether to replace it, which loses what an editor added to that clip,
/// or keep both), so a change is only sent when asked for.
pub fn clips_update(c: &Connection, show: &Value, changes: bool) -> Result<Update> {
    let show_id = i(show, "id").unwrap_or(0);
    let before = sent(c, show_id)?;
    let st = finish::settings(show);
    let opt = finish::section(show, "finalcut");
    let types: std::collections::HashMap<i64, String> = db::q(c, "SELECT id, name FROM recording_types WHERE show_id=?", &[json!(show_id)])?.iter().filter_map(|t| Some((i(t, "id")?, s(t, "name")))).collect();
    let names: std::collections::HashMap<String, String> = crate::inspect::catalogue().as_array().into_iter().flatten().map(|ch| (s(ch, "id"), s(ch, "name"))).collect();
    let mut tl = Timeline { name: s(show, "name"), fps: 25.0, w: st["frame"][0].as_i64().unwrap_or(1920), h: st["frame"][1].as_i64().unwrap_or(1080), start: 0.0, seconds: 0.0, media: Vec::new(), tracks: Vec::new(), markers: Vec::new() };
    let mut whole = Vec::new();
    let mut state = before.clone();
    let (mut new, mut changed, mut held, mut inspecting) = (Vec::new(), Vec::new(), Vec::new(), 0);
    for r in board::recordings(c, show_id)? {
        let Some(path) = storage::readable(c, &r.asset)? else { continue };
        let id = i(&r.asset, "id").unwrap_or(0);
        if db::one(c, "SELECT id FROM jobs WHERE kind='inspect' AND asset_id=? AND status IN ('queued','running')", &[json!(id)])?.is_some() {
            inspecting += 1;
            continue;
        }
        let events = db::q(c, "SELECT id, check_id, start, end, confidence, detail FROM events WHERE asset_id=? AND confidence<>'low' ORDER BY start", &[json!(id)])?;
        let found: Vec<i64> = events.iter().filter_map(|e| i(e, "id")).collect();
        let now = sign(&path, &r.asset, &found);
        let was = before.get(&id.to_string());
        if was == Some(&now) {
            continue;
        }
        if was.is_some() && !changes {
            held.push(s(&r.asset, "file_name"));
            continue;
        }
        let mut keywords = Vec::new();
        if let Some(t) = i(&r.asset, "type_id").and_then(|t| types.get(&t)) {
            keywords.push(t.clone());
        }
        match i(&r.asset, "session_id").and_then(|sid| db::one(c, "SELECT * FROM sessions WHERE id=?", &[json!(sid)]).ok().flatten()) {
            Some(se) => keywords.push(timeline::name_of(c, &se)),
            None => keywords.push("No session".into()),
        }
        let markers = events
            .iter()
            .map(|e| {
                let (a, b) = (db::f(e, "start").unwrap_or(0.0), db::f(e, "end").unwrap_or(0.0));
                let check = s(e, "check_id");
                let win = s(&e["detail"], "window");
                Marker { at: a, len: (b - a).max(0.0), name: names.get(&check).cloned().unwrap_or(check), colour: "Red",
                         note: format!("{:.2} s{}; {} confidence", b - a, if win.is_empty() { String::new() } else { format!(", in the {win} box") }, s(e, "confidence")) }
            })
            .collect();
        let m: Media = timeline::media_of(&r.asset, &path, "");
        if was.is_some() { changed.push(m.name.clone()) } else { new.push(m.name.clone()) }
        tl.media.push(m);
        whole.push(Whole { media: tl.media.len() - 1, keywords, markers });
        state.insert(id.to_string(), now);
    }
    let xml = (!whole.is_empty()).then(|| tl.fcpxml_with(&s(show, "name"), None, &whole, &options(&opt)));
    Ok(Update { xml, state, new, changed, held, inspecting })
}

/// Where a show's updates for Final Cut are written: in the show folder, else beside
/// Wyvern's own data.
fn folder(c: &Connection, show: &Value, data_dir: &Path) -> Result<PathBuf> {
    let opt = finish::section(show, "finalcut");
    let dir = match storage::work_root(c, show)? {
        Some(root) => root.join(s(&opt, "folder").trim()),
        None => data_dir.join("finalcut").join(i(show, "id").unwrap_or(0).to_string()),
    };
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// A name for a new file that is not taken: nothing is written over.
fn fresh(dir: &Path, stem: &str) -> PathBuf {
    let stem = crate::scheme::clean(stem);
    let mut p = dir.join(format!("{stem}.fcpxml"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem} ({n}).fcpxml"));
        n += 1;
    }
    p
}

fn stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H%M%S").to_string()
}

/// Open a file in Final Cut, in the background. Final Cut need not be running.
fn send(file: &Path) -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("Final Cut Pro runs on a Mac: the update is written for one to open (File > Import > XML)");
    }
    let out = crate::cmd("open").args(["-g", "-b", BUNDLE]).arg(file).output()?;
    if !out.status.success() {
        bail!("Final Cut Pro could not be asked to open it: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Queue an update of a show's recordings for Final Cut, if the show sends them and one
/// is not already waiting. One that is running does not count: what changed after it
/// started goes in the next.
pub fn queue(c: &Connection, show_id: i64) -> Result<()> {
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    if !on(&show) {
        return Ok(());
    }
    queue_now(c, show_id, false).map(|_| ())
}

/// Queue an update whether or not the show sends them by itself (asked for by hand);
/// `changes`: the recordings Final Cut has that have changed go too.
pub fn queue_now(c: &Connection, show_id: i64, changes: bool) -> Result<i64> {
    let kind = if changes { "finalcut_changes" } else { "finalcut" };
    if let Some(j) = db::one(c, "SELECT id FROM jobs WHERE kind=? AND show_id=? AND ref_id IS NULL AND status='queued'", &[json!(kind), json!(show_id)])? {
        return Ok(i(&j, "id").unwrap_or(0));
    }
    db::insert(c, "INSERT INTO jobs (kind, show_id, label, created_at) VALUES (?,?,?,?)", &[json!(kind), json!(show_id), json!(if changes { "changed recordings to Final Cut Pro" } else { "recordings to Final Cut Pro" }), json!(db::now())])
}

/// A name for a show's next update in `outputs`, numbered, so that none replaces another.
fn next(c: &Connection, show_id: i64, what: &str) -> Result<String> {
    let n = db::one(c, "SELECT COUNT(*) AS n FROM outputs WHERE show_id=? AND kind='finalcut' AND session_id IS NULL", &[json!(show_id)])?.and_then(|r| i(&r, "n")).unwrap_or(0);
    Ok(format!("{what} {}", n + 1))
}

/// Everything is sent again at the next update, as if Final Cut had been told nothing:
/// for a library made afresh. What was sent before is kept.
pub fn forget(c: &Connection, show_id: i64) -> Result<()> {
    finish::put_output(c, show_id, None, None, "finalcut", &next(c, show_id, "forgotten")?, None, "done", None, json!({"state": {}, "forgotten": true}))?;
    Ok(())
}

/// A session's timeline, from its editor's folder just made, as a project of its own
/// with a version in its name; written now, sent by a job.
pub fn queue_timeline(c: &Connection, data_dir: &Path, show: &Value, session_id: i64, tl: &Timeline) -> Result<()> {
    let opt = finish::section(show, "finalcut");
    if !on(show) || opt["timelines"] == json!(false) {
        return Ok(());
    }
    let show_id = i(show, "id").unwrap_or(0);
    let n = db::q(c, "SELECT id FROM outputs WHERE kind='finalcut' AND session_id=? AND label LIKE 'timeline %'", &[json!(session_id)])?.len() + 1;
    let project = format!("{} v{n}", tl.name);
    let file = fresh(&folder(c, show, data_dir)?, &format!("{} {project}", stamp()));
    std::fs::write(&file, tl.fcpxml_with(&s(show, "name"), Some(&project), &[], &options(&opt)))?;
    let out = finish::put_output(c, show_id, None, Some(session_id), "finalcut", &format!("timeline v{n}"), Some(file.to_string_lossy().to_string()), "queued", None, json!({"project": project}))?;
    jobs::enqueue(c, "finalcut", show_id, None, None, Some(out), &format!("{project} to Final Cut Pro"))?;
    Ok(())
}

/// Where a hand-off folder's timeline is kept, by its row of `outputs`.
fn kept_at(data_dir: &Path, handoff: i64) -> PathBuf {
    data_dir.join("handoff").join(format!("{handoff}.timeline.json"))
}

/// Keep the timeline a hand-off folder was made with, whole: if the show does not send to
/// Final Cut now and is turned to later, it is sent from this.
pub fn keep_timeline(data_dir: &Path, handoff: i64, tl: &Timeline) -> Result<()> {
    let file = kept_at(data_dir, handoff);
    std::fs::create_dir_all(file.parent().unwrap_or(data_dir))?;
    std::fs::write(&file, serde_json::to_vec(&tl.kept())?)?;
    Ok(())
}

/// The timelines of hand-off folders made while the show did not send them to Final Cut,
/// sent now that it does. A session Final Cut has had a timeline for, or was sent one that
/// failed, is left: that is for the folder to be made again, or a send by hand. Those made
/// before Wyvern kept their timelines are counted in `waiting` and not sent.
pub fn catch_up(c: &Connection, data_dir: &Path, show: &Value) -> Result<Value> {
    let opt = finish::section(show, "finalcut");
    if !on(show) || opt["timelines"] == json!(false) {
        return Ok(json!({"sent": 0, "waiting": 0}));
    }
    let made = db::q(c, "SELECT o.id, o.session_id FROM outputs o WHERE o.show_id=? AND o.kind='handoff' AND o.status='done' AND o.session_id IS NOT NULL
                         AND NOT EXISTS (SELECT 1 FROM outputs f WHERE f.kind='finalcut' AND f.session_id=o.session_id AND f.label LIKE 'timeline %') ORDER BY o.id DESC", &[show["id"].clone()])?;
    let (mut sent, mut waiting) = (0, 0);
    let mut seen = std::collections::HashSet::new();
    for o in made {
        let sid = i(&o, "session_id").unwrap_or(0);
        if !seen.insert(sid) {
            continue;
        }
        let tl = std::fs::read(kept_at(data_dir, i(&o, "id").unwrap_or(0))).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| Timeline::from_kept(&v));
        match tl {
            Some(tl) => {
                queue_timeline(c, data_dir, show, sid, &tl)?;
                sent += 1;
            }
            None => waiting += 1,
        }
    }
    Ok(json!({"sent": sent, "waiting": waiting}))
}

/// Has Final Cut been sent a session's timeline (or is one on its way)?
pub fn has_timeline(c: &Connection, session_id: i64) -> Result<bool> {
    Ok(db::one(c, "SELECT id FROM outputs WHERE kind='finalcut' AND session_id=? AND label LIKE 'timeline %' AND status<>'failed'", &[json!(session_id)])?.is_some())
}

/// Send what is waiting: a session's timeline (the job's reference is its row of
/// `outputs`), or the show's recordings that are new or changed.
pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let show = db::must(&ctx.db(), "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?;
    let opt = finish::section(&show, "finalcut");
    // a computer without Final Cut (Wyvern in a container) writes the files for one to open
    let opening = opt["send"] != json!(false) && cfg!(target_os = "macos");
    if let Some(out) = job.ref_id {
        let row = db::must(&ctx.db(), "SELECT * FROM outputs WHERE id=?", &[json!(out)], "output")?;
        let file = PathBuf::from(s(&row, "path"));
        let res = if opening { send(&file) } else { Ok(()) };
        let mut detail = row["detail"].clone();
        detail["opened"] = json!(opening && res.is_ok());
        let err = res.as_ref().err().map(|e| e.to_string());
        db::exec(&ctx.db(), "UPDATE outputs SET status=?, error=?, detail=?, at=? WHERE id=?", &[json!(if res.is_ok() { "done" } else { "failed" }), json!(err), detail, json!(db::now()), json!(out)])?;
        return res;
    }
    jobs::progress(ctx, job.id, 0.1, "what Final Cut has not been told");
    let up = clips_update(&ctx.db(), &show, job.kind == "finalcut_changes")?;
    let Some(xml) = &up.xml else {
        jobs::progress(ctx, job.id, 1.0, "nothing new for Final Cut");
        return Ok(());
    };
    let file = fresh(&folder(&ctx.db(), &show, &ctx.data_dir)?, &format!("{} recordings{}", stamp(), if up.changed.is_empty() { "" } else { " changed" }));
    std::fs::write(&file, xml)?;
    let res = if opening { send(&file) } else { Ok(()) };
    let detail = json!({"new": up.new, "changed": up.changed, "opened": opening && res.is_ok(), "state": if res.is_ok() { Value::Object(up.state) } else { Value::Null }});
    let label = next(&ctx.db(), job.show_id, "recordings")?;
    match &res {
        // what Final Cut was not given is in the next update again
        Err(e) => finish::put_output(&ctx.db(), job.show_id, None, None, "finalcut", &label, Some(file.to_string_lossy().to_string()), "failed", Some(&e.to_string()), detail)?,
        Ok(()) => finish::put_output(&ctx.db(), job.show_id, None, None, "finalcut", &label, Some(file.to_string_lossy().to_string()), "done", None, detail)?,
    };
    res.map_err(|e| anyhow!("{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the job does when Final Cut has taken an update in.
    fn took(c: &Connection, up: &Update) {
        finish::put_output(c, 1, None, None, "finalcut", &next(c, 1, "recordings").unwrap(), None, "done", None, json!({"state": Value::Object(up.state.clone())})).unwrap();
    }

    /// Final Cut turned on after editors' folders were made: their timelines go then, once each, exactly as made.
    #[test]
    fn folders_made_before_final_cut_was_on_send_their_timelines() {
        let dir = std::env::temp_dir().join(format!("wyvern-finalcut-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = db::open(&dir.join("t.db")).unwrap();
        c.execute("INSERT INTO shows (id, name, folder_name, finish) VALUES (1, 'Harbour Summit', 's', ?)", [json!({"finalcut": {"on": false}}).to_string()]).unwrap();
        c.execute("INSERT INTO spaces (id, show_id, name, code) VALUES (1, 1, 'Main Stage', 'MS')", []).unwrap();
        for sid in [1, 2] {
            c.execute("INSERT INTO sessions (id, show_id, space_id, title, date, start_time, end_time, speakers) VALUES (?, 1, 1, 'Talk', '2026-12-12', '09:00', '10:00', '')", [sid]).unwrap();
        }
        let tl = crate::timeline::tests::sample();
        // the whole of it comes back as it went
        let back = Timeline::from_kept(&tl.kept()).unwrap();
        assert_eq!(back.fcpxml("Harbour Summit"), tl.fcpxml("Harbour Summit"));
        assert_eq!(back.to_json(), tl.to_json());
        // two folders made while Final Cut was off: one kept its timeline, the other was made before Wyvern kept them
        let kept = finish::put_output(&c, 1, None, Some(1), "handoff", "", Some(dir.join("folder 1").to_string_lossy().to_string()), "done", None, json!({})).unwrap();
        keep_timeline(&dir, kept, &tl).unwrap();
        finish::put_output(&c, 1, None, Some(2), "handoff", "", Some(dir.join("folder 2").to_string_lossy().to_string()), "done", None, json!({})).unwrap();
        let show = |c: &Connection| db::must(c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap();
        assert_eq!(catch_up(&c, &dir, &show(&c)).unwrap(), json!({"sent": 0, "waiting": 0}));
        finish::save(&c, 1, &json!({"finalcut": {"on": true}})).unwrap();
        assert_eq!(catch_up(&c, &dir, &show(&c)).unwrap(), json!({"sent": 1, "waiting": 1}));
        let sent = db::q(&c, "SELECT session_id, label, path FROM outputs WHERE kind='finalcut'", &[]).unwrap();
        assert_eq!((sent.len(), sent[0]["session_id"].as_i64(), s(&sent[0], "label")), (1, Some(1), "timeline v1".to_string()));
        let project = format!("{} v1", tl.name);
        assert_eq!(std::fs::read_to_string(s(&sent[0], "path")).unwrap(), tl.fcpxml_with("Harbour Summit", Some(&project), &[], &options(&json!({"on": true}))));
        assert_eq!(db::q(&c, "SELECT id FROM jobs WHERE kind='finalcut' AND ref_id IS NOT NULL", &[]).unwrap().len(), 1);
        // saved again, or sent by hand: nothing is sent twice
        assert_eq!(catch_up(&c, &dir, &show(&c)).unwrap(), json!({"sent": 0, "waiting": 1}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_what_is_new_is_sent() {
        let dir = std::env::temp_dir().join(format!("wyvern-finalcut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = db::open(&dir.join("t.db")).unwrap();
        c.execute("INSERT INTO shows (id, name, folder_name, finish) VALUES (1, 'Harbour <Summit>', 's', ?)", [json!({"finalcut": {"on": true, "library": "/Users/me/Movies/Harbour Summit.fcpbundle"}}).to_string()]).unwrap();
        c.execute("INSERT INTO spaces (id, show_id, name, code) VALUES (1, 1, 'Main Stage', 'MS')", []).unwrap();
        c.execute("INSERT INTO sessions (id, show_id, space_id, title, date, start_time, end_time, speakers) VALUES (1, 1, 1, 'Opening', '2026-12-12', '09:00', '10:00', 'Dana Hollis')", []).unwrap();
        c.execute("INSERT INTO recording_types (id, show_id, code, name, content, folder_template) VALUES (1, 1, 'CAM-ISO', 'Camera ISO', 'camera', ''), (2, 1, 'AUDIO', 'Audio', 'audio', '')", []).unwrap();
        let file = |name: &str| {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            p.to_string_lossy().to_string()
        };
        let (cam, wav) = (file("A001_C001.mp4"), file("MAIN_0001.wav"));
        let add = |path: &str, name: &str, kind: &str, fps: Option<f64>, typ: i64| {
            db::insert(&c, "INSERT INTO assets (show_id, source_path, rel_path, file_name, size, mtime, kind, duration, width, height, fps, acodec, channels, rec_start, space_id, type_id, session_id, created_at)
                            VALUES (1,?,?,?,1,1,?,100,1920,1080,?,'aac',2,'2026-12-12T09:05:00',1,?,1,'now')",
                       &[json!(path), json!(name), json!(name), json!(kind), json!(fps), json!(typ)]).unwrap()
        };
        let a = add(&cam, "A001_C001.mp4", "video", Some(50.0), 1);
        let w = add(&wav, "MAIN_0001.wav", "audio", None, 2);
        // one that is nowhere this computer can read is not sent
        add("/nowhere/B001_C001.mp4", "B001_C001.mp4", "video", Some(25.0), 1);
        let show = || db::must(&c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap();

        // the camera recording is still to be inspected: it waits, the sound goes
        let insp = jobs::enqueue(&c, "inspect", 1, Some(a), None, None, "inspect").unwrap();
        let up = clips_update(&c, &show(), false).unwrap();
        assert_eq!((up.new.clone(), up.inspecting), (vec!["MAIN_0001.wav".to_string()], 1));
        took(&c, &up);
        // inspected, with something found: it goes, with what was found marked on it
        c.execute("INSERT INTO events (asset_id, check_id, start, end, confidence, detail) VALUES (?, 'black', 30, 32, 'high', '{}')", [a]).unwrap();
        c.execute("UPDATE jobs SET status='done' WHERE id=?", [insp]).unwrap();
        let up = clips_update(&c, &show(), false).unwrap();
        assert_eq!((up.new.clone(), up.changed.len(), up.inspecting), (vec!["A001_C001.mp4".to_string()], 0, 0));
        let x = up.xml.clone().unwrap();
        assert!(x.contains("<option key=\"library location\" value=\"file:///Users/me/Movies/Harbour%20Summit.fcpbundle/\"/>"), "{x}");
        assert!(x.contains("<option key=\"copy assets\" value=\"0\"/>") && x.contains("<option key=\"suppress warnings\" value=\"1\"/>"));
        assert!(x.contains("<event name=\"Harbour &lt;Summit&gt;\">") && !x.contains("<project") && !x.contains("MAIN_0001"), "{x}");
        assert!(x.contains("value=\"Camera ISO, 0900 MS Dana Hollis\""), "{x}");
        assert!(x.contains("<asset-clip ref=\"r4\" name=\"A001_C001.mp4\" start=\"0s\" duration=\"100s\">") && x.contains("<marker start=\"30s\" duration=\"1/25s\""), "{x}");
        valid(&x);
        took(&c, &up);
        // nothing has changed: nothing to send
        assert!(clips_update(&c, &show(), false).unwrap().xml.is_none());

        // something more is found, and the sound is filed under no session: Final Cut has
        // both, so they are held back until asked for
        c.execute("INSERT INTO events (asset_id, check_id, start, end, confidence, detail) VALUES (?, 'black', 60, 61, 'high', '{}')", [a]).unwrap();
        c.execute("UPDATE assets SET session_id=NULL WHERE id=?", [w]).unwrap();
        let up = clips_update(&c, &show(), false).unwrap();
        assert!(up.xml.is_none());
        assert_eq!(up.held, vec!["A001_C001.mp4".to_string(), "MAIN_0001.wav".to_string()]);
        // asked for: each goes whole, every finding marked (it replaces the clip Final Cut has)
        let up = clips_update(&c, &show(), true).unwrap();
        assert_eq!((up.changed.len(), up.held.len()), (2, 0));
        let x = up.xml.clone().unwrap();
        assert_eq!(x.matches("<marker ").count(), 2, "{x}");
        assert!(x.contains("value=\"Audio, No session\"") && x.contains("audioRole=\"dialogue\""), "{x}");
        took(&c, &up);
        assert!(clips_update(&c, &show(), true).unwrap().xml.is_none());

        // two findings at the same place are a frame apart: Final Cut keeps one marker a frame
        let tl = Timeline { name: "t".into(), fps: 25.0, w: 1920, h: 1080, start: 0.0, seconds: 0.0, media: vec![timeline::media_of(&json!({"file_name": "x.mp4", "duration": 10.0, "fps": 25.0, "kind": "video"}), Path::new("/x.mp4"), "")], tracks: Vec::new(), markers: Vec::new() };
        let mk = |name: &str| Marker { at: 0.0, len: 0.0, name: name.into(), note: String::new(), colour: "Red" };
        let x = tl.fcpxml_with("e", None, &[Whole { media: 0, keywords: Vec::new(), markers: vec![mk("one"), mk("two")] }], &[]);
        assert!(x.contains("<marker start=\"0s\" duration=\"1/25s\" value=\"one\"/>") && x.contains("<marker start=\"1/25s\" duration=\"1/25s\" value=\"two\"/>"), "{x}");

        // a library made afresh: everything again, and what went before is kept
        forget(&c, 1).unwrap();
        assert_eq!(clips_update(&c, &show(), false).unwrap().new.len(), 2);
        assert_eq!(db::q(&c, "SELECT id FROM outputs WHERE kind='finalcut'", &[]).unwrap().len(), 4);

        // a show that does not send queues nothing by itself, but can be sent by hand
        c.execute("UPDATE shows SET finish='{}' WHERE id=1", []).unwrap();
        queue(&c, 1).unwrap();
        assert!(db::one(&c, "SELECT id FROM jobs WHERE kind='finalcut'", &[]).unwrap().is_none());
        let j = queue_now(&c, 1, false).unwrap();
        assert_eq!(queue_now(&c, 1, false).unwrap(), j, "one waiting is enough");
        assert_ne!(queue_now(&c, 1, true).unwrap(), j);
        // and with no library, Final Cut is left to ask
        assert_eq!(options(&finish::section(&show(), "finalcut")).iter().map(|o| o.0).collect::<Vec<_>>(), vec!["copy assets", "suppress warnings"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Against Final Cut Pro's own description of the format, where it is installed.
    fn valid(x: &str) {
        let dtd = std::fs::read_dir("/Applications").ok().into_iter().flatten().flatten().map(|e| e.path().join("Contents/Frameworks/Interchange.framework/Versions/A/Resources/FCPXMLv1_10.dtd")).find(|p| p.is_file());
        let (Some(dtd), Some(lint)) = (dtd, crate::tool("xmllint")) else { return };
        let file = std::env::temp_dir().join(format!("wyvern-finalcut-{}.fcpxml", std::process::id()));
        std::fs::write(&file, x).unwrap();
        let out = crate::cmd(lint).arg("--noout").arg("--dtdvalid").arg(&dtd).arg(&file).output().unwrap();
        let _ = std::fs::remove_file(&file);
        assert!(out.status.success(), "{}\n{x}", String::from_utf8_lossy(&out.stderr));
    }
}

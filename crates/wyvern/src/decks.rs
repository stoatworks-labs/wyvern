//! Presentation management: bringing decks in, matching them to sessions, keeping
//! every version, and delivering the right one to each space's show machine.
//!
//! A deck belongs to a session (or sits unsorted); each file that arrives for it is a
//! version, stored through the show's cascade under `<deck folder>/vN/`. Derived files
//! (optimised copy, PDF, notes, downloaded web content) live beside the version they
//! were made from.

use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::{probe, scheme, storage, Ctx};
use anyhow::{anyhow, bail, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn format_of(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    Some(match ext.as_str() {
        "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" => "pptx",
        "ppt" | "pps" => "ppt",
        "key" => "keynote",
        "pdf" => "pdf",
        "odp" => "odp",
        _ if probe::kind_of(name) != "other" => "media",
        _ => return None,
    })
}

/// Per-show presentation options over their defaults.
pub fn opt(show: &Value, key: &str) -> Value {
    let v = &show["deck_options"][key];
    if !v.is_null() {
        return v.clone();
    }
    match key {
        "auto_inspect" | "deliver_optimised" | "deliver_web" | "deliver_fonts" => json!(true),
        "auto_web" | "auto_optimise" | "auto_pdf" | "deliver_pdf" => json!(false),
        "video_max_height" => json!(1080),
        "video_max_mbps" => json!(20),
        "video_crf" => json!(20),
        "image_max_px" => json!(4096),
        "converter_cmd" => json!("presentation-converter convert {in} -o {outdir}"),
        _ => Value::Null,
    }
}

pub fn opt_on(show: &Value, key: &str) -> bool {
    let v = opt(show, key);
    v.as_bool().unwrap_or(v.as_i64().unwrap_or(0) != 0)
}

fn words(v: &str) -> Vec<String> {
    v.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
}

fn norm(v: &str) -> String {
    v.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// A file name without the noise people add between versions ("v3", "FINAL", "(2)",
/// dates), so "Talk v2 FINAL.pptx" is recognised as a new version of "Talk.pptx".
/// Returns (display name, comparison key).
pub fn name_key(file_name: &str) -> (String, String) {
    let stem = scheme::split_ext(file_name).0;
    const NOISE: &[&str] = &["final", "finalfinal", "draft", "copy", "updated", "update", "new", "latest", "edit", "edited", "revised", "version"];
    let keep: Vec<&str> = stem
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .filter(|w| {
            let l = w.to_lowercase();
            let digits = l.chars().all(|c| c.is_ascii_digit());
            let ver = l.len() >= 2 && (l.starts_with('v') || l.starts_with("rev")) && l.trim_start_matches("rev").trim_start_matches('v').chars().all(|c| c.is_ascii_digit());
            !(NOISE.contains(&l.as_str()) || ver || (digits && (l.len() <= 2 || l.len() >= 6)))
        })
        .collect();
    let name = if keep.is_empty() { stem.clone() } else { keep.join(" ") };
    let key = norm(&name);
    (name, if key.is_empty() { norm(&stem) } else { key })
}

/// The folders a file sat in and its own name without the extension. Only the file
/// loses an extension: a folder called "09.30 - Ada Lovelace" keeps all of its name.
pub fn path_parts(rel: &str) -> Vec<String> {
    let mut parts: Vec<String> = rel.split('/').filter(|p| !p.is_empty()).map(|p| p.to_string()).collect();
    if let Some(last) = parts.last_mut() {
        *last = scheme::split_ext(last).0;
    }
    parts
}

const STOP: &[&str] = &["with", "from", "this", "that", "your", "what", "when", "have", "into", "about", "their", "talk", "session", "presentation", "slides", "deck", "keynote"];

/// Find the session a file belongs to from the words in its path. Returns the session
/// and a note saying why, or why not.
pub fn match_session(c: &Connection, show_id: i64, parts: &[String], default_space: Option<i64>) -> Result<(Option<Value>, String)> {
    let all: Vec<String> = parts.iter().flat_map(|p| words(p)).collect();
    let joined: Vec<String> = parts.iter().map(|p| norm(p)).collect();
    let has = |w: &str| all.iter().any(|x| x == w);
    let spaces = db::q(c, "SELECT * FROM spaces WHERE show_id=?", &[json!(show_id)])?;
    let mut scored: Vec<(f64, Value, Vec<&str>)> = Vec::new();
    for sess in db::q(c, "SELECT * FROM sessions WHERE show_id=?", &[json!(show_id)])? {
        let mut sc = 0.0;
        let mut why = Vec::new();
        let ext = s(&sess, "external_id").to_lowercase();
        if ext.len() >= 3 && has(&ext) {
            sc += 6.0;
            why.push("session ID");
        }
        let mut sp_score = 0.0;
        for sp in s(&sess, "speakers").split(';') {
            let w: Vec<String> = words(sp).into_iter().filter(|x| x.len() >= 2).collect();
            if w.is_empty() {
                continue;
            }
            if w.iter().all(|x| has(x)) {
                sp_score += 5.0;
            } else if w.last().map(|l| l.len() >= 4 && has(l)).unwrap_or(false) {
                sp_score += 2.5;
            }
        }
        if sp_score > 0.0 {
            sc += sp_score;
            why.push("speaker name");
        }
        let tw: Vec<String> = words(&s(&sess, "title")).into_iter().filter(|x| x.len() >= 4 && !STOP.contains(&x.as_str())).collect();
        if !tw.is_empty() {
            let frac = tw.iter().filter(|x| has(x)).count() as f64 / tw.len() as f64;
            if frac >= 0.5 {
                sc += 4.0 * frac + if frac == 1.0 && tw.len() >= 2 { 1.0 } else { 0.0 };
                why.push("title");
            }
        }
        let content = sc > 0.0;
        let space = spaces.iter().find(|x| x["id"] == sess["space_id"]);
        let in_space = space
            .map(|x| [s(x, "name"), s(x, "code")].iter().any(|n| {
                let n = norm(n);
                (n.len() >= 3 && joined.iter().any(|j| j.contains(&n))) || (!n.is_empty() && has(&n))
            }))
            .unwrap_or(false)
            || (default_space.is_some() && sess["space_id"].as_i64() == default_space);
        let date = s(&sess, "date");
        let dparts: Vec<&str> = date.split('-').collect();
        let on_date = dparts.len() == 3
            && [date.replace('-', ""), format!("{}{}{}", dparts[2], dparts[1], dparts[0])].iter().any(|d| joined.iter().any(|j| j.contains(d.as_str())));
        let hhmm: String = s(&sess, "start_time").chars().filter(|c| c.is_ascii_digit()).take(4).collect();
        let at_time = hhmm.len() == 4 && (has(&hhmm) || all.windows(2).any(|w| w[0] == hhmm[..2] && w[1] == hhmm[2..]));
        if in_space {
            sc += 2.0;
        }
        if on_date {
            sc += 1.0;
        }
        if at_time && (in_space || on_date || content) {
            sc += 2.0;
            why.push("start time");
        }
        // A space or a date alone says nothing about which session; a time in a space does.
        if content || (in_space && at_time) {
            scored.push((sc, sess, why));
        }
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    match scored.as_slice() {
        [] => Ok((None, "nothing in the file or folder name matches a session".into())),
        [a, rest @ ..] => {
            let second = rest.first().map(|x| x.0).unwrap_or(0.0);
            if a.0 >= 4.0 && a.0 - second >= 1.0 {
                Ok((Some(a.1.clone()), format!("matched by {}", a.2.join(", "))))
            } else {
                let names: Vec<String> = scored.iter().take(3).map(|x| s(&x.1, "title")).collect();
                Ok((None, format!("not sure which session: could be {}", names.join(" / "))))
            }
        }
    }
}

fn session_tokens(c: &Connection, show: &Value, session: &Value) -> Result<std::collections::HashMap<String, String>> {
    scheme::tokens(c, &json!({"show_id": show["id"], "session_id": session["id"], "space_id": session["space_id"], "file_name": "", "rel_path": ""}), show)
}

/// Folder of a deck relative to the show folder.
fn deck_dir(c: &Connection, show: &Value, session: Option<&Value>, name: &str, deck_id: i64) -> Result<String> {
    let tpl = s(show, "deck_template");
    let base = match session {
        Some(se) => scheme::render(&tpl, &session_tokens(c, show, se)?),
        None => format!("{}/_UNSORTED", tpl.split('/').next().filter(|p| !p.contains('{') && !p.is_empty()).unwrap_or("03_PRESENTATIONS")),
    };
    let want = format!("{base}/{}", scheme::slug(name));
    let mut dir = want.clone();
    let mut n = 1;
    while db::one(c, "SELECT id FROM decks WHERE show_id=? AND dir_rel=? AND id!=?", &[show["id"].clone(), json!(dir), json!(deck_id)])?.is_some() {
        n += 1;
        dir = format!("{want}_{n}");
    }
    Ok(dir)
}

pub enum Target {
    Auto,
    Session(i64),
    Deck(i64),
}

/// The copy of a version to read from: the first one on a mounted filesystem.
pub fn version_file(v: &Value) -> Option<PathBuf> {
    v["copies"].as_array()?.iter().filter(|c| c["status"] == "verified").map(|c| PathBuf::from(s(c, "path"))).find(|p| p.is_file())
}

/// Bring one file in as a new deck or a new version. Returns the version id, or None
/// when this exact file is already in the show.
pub fn ingest_file(ctx: &Ctx, show: &Value, path: &Path, origin: &str, intake: Option<&Value>, rel: &str, target: Target) -> Result<Option<i64>> {
    let show_id = i(show, "id").unwrap_or(0);
    let file_name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    let format = format_of(&file_name).ok_or_else(|| anyhow!("{file_name} is not a presentation or media file"))?;
    let md = std::fs::metadata(path)?;
    let mtime = filetime::FileTime::from_last_modification_time(&md).unix_seconds();
    let hash = storage::hash_file(path, "xxh64")?;
    let (deck_id, version) = {
        let c = ctx.db();
        if db::one(&c, "SELECT id FROM deck_versions WHERE show_id=? AND hash=? AND size=?", &[json!(show_id), json!(hash), json!(md.len())])?.is_some() {
            return Ok(None);
        }
        let kind = if format == "media" { "media" } else { "deck" };
        let (name, key) = name_key(&file_name);
        let deck = match target {
            Target::Deck(id) => Some(db::must(&c, "SELECT * FROM decks WHERE id=?", &[json!(id)], "deck")?),
            _ => None,
        };
        let deck_id = match deck {
            Some(d) => i(&d, "id").unwrap_or(0),
            None => {
                let (session, note, status) = match target {
                    Target::Session(id) => (db::one(&c, "SELECT * FROM sessions WHERE id=?", &[json!(id)])?, "placed by hand".to_string(), "manual"),
                    _ => {
                        let mut parts = path_parts(rel);
                        if let Some(it) = intake {
                            parts.push(s(it, "label"));
                        }
                        let (se, note) = match_session(&c, show_id, &parts, intake.and_then(|x| i(x, "space_id")))?;
                        let st = if se.is_some() { "auto" } else { "unsorted" };
                        (se, note, st)
                    }
                };
                let sid = session.as_ref().and_then(|x| i(x, "id"));
                // The session's deck gets a new version; a media file is its own item by name.
                let existing = match (sid, kind) {
                    (Some(sid), "deck") => db::one(&c, "SELECT id FROM decks WHERE show_id=? AND session_id=? AND kind='deck' ORDER BY id LIMIT 1", &[json!(show_id), json!(sid)])?,
                    (Some(sid), _) => db::one(&c, "SELECT id FROM decks WHERE show_id=? AND session_id=? AND kind=? AND key=?", &[json!(show_id), json!(sid), json!(kind), json!(key)])?,
                    (None, _) => db::one(&c, "SELECT id FROM decks WHERE show_id=? AND session_id IS NULL AND kind=? AND key=?", &[json!(show_id), json!(kind), json!(key)])?,
                };
                match existing.and_then(|e| i(&e, "id")) {
                    Some(id) => id,
                    None => {
                        let space_id = session.as_ref().and_then(|x| i(x, "space_id")).or(intake.and_then(|x| i(x, "space_id")));
                        let id = db::insert(
                            &c,
                            "INSERT INTO decks (show_id, session_id, space_id, kind, name, key, dir_rel, sort_status, sort_note, created_at) VALUES (?,?,?,?,?,?,'',?,?,?)",
                            &[json!(show_id), json!(sid), json!(space_id), json!(kind), json!(name), json!(key), json!(status), json!(note), json!(db::now())],
                        )?;
                        let dir = deck_dir(&c, show, session.as_ref(), &name, id)?;
                        db::exec(&c, "UPDATE decks SET dir_rel=? WHERE id=?", &[json!(dir), json!(id)])?;
                        id
                    }
                }
            }
        };
        let version = db::must(&c, "SELECT COALESCE(MAX(version),0)+1 n FROM deck_versions WHERE deck_id=?", &[json!(deck_id)], "version")?["n"].as_i64().unwrap_or(1);
        (deck_id, version)
    };
    let deck = db::must(&ctx.db(), "SELECT * FROM decks WHERE id=?", &[json!(deck_id)], "deck")?;
    let stored_rel = format!("{}/v{version}/{}", s(&deck, "dir_rel"), scheme::clean(&file_name));
    let (copies, status, error) = match storage::store_file(ctx, show, path, &stored_rel) {
        Ok(cp) => {
            let ok = cp.iter().any(|x| x["status"] == "verified");
            let errs: Vec<String> = cp.iter().filter_map(|x| x["error"].as_str().map(|e| format!("{}: {e}", s(x, "location")))).collect();
            (json!(cp), if ok { "stored" } else { "failed" }, if errs.is_empty() { None } else { Some(errs.join("; ")) })
        }
        Err(e) => (json!([]), "failed", Some(e.to_string())),
    };
    let c = ctx.db();
    let vid = db::insert(
        &c,
        "INSERT INTO deck_versions (deck_id, show_id, intake_id, version, origin, source_path, file_name, format, size, mtime, hash, stored_rel, copies, status, error, created_at)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        &[json!(deck_id), json!(show_id), json!(intake.and_then(|x| i(x, "id"))), json!(version), json!(origin), json!(path.to_string_lossy()),
          json!(file_name), json!(format), json!(md.len()), json!(mtime), json!(hash), json!(stored_rel), copies, json!(status), json!(error), json!(db::now())],
    )?;
    // A new version after sign-off needs looking at again.
    db::exec(&c, "UPDATE decks SET status=CASE WHEN status IN ('approved','delivered','updated') AND ?>1 THEN 'updated' ELSE 'received' END WHERE id=?", &[json!(version), json!(deck_id)])?;
    if status == "stored" && opt_on(show, "auto_inspect") {
        jobs::enqueue(&c, "deck_inspect", show_id, None, None, Some(vid), &file_name)?;
    }
    Ok(Some(vid))
}

fn is_remote(src: &str) -> bool {
    match src.split_once(':') {
        Some((a, _)) => a.len() > 1 && !a.contains('/') && !src.starts_with("http"),
        None => false,
    }
}

/// Turn a share link into one that returns the file itself.
fn download_url(url: &str) -> Result<String> {
    let between = |a: &str, b: char| url.split_once(a).map(|x| x.1.split(b).next().unwrap_or("").to_string());
    if url.contains("docs.google.com/presentation") {
        let id = between("/d/", '/').ok_or_else(|| anyhow!("that Google Slides link has no file ID"))?;
        return Ok(format!("https://docs.google.com/presentation/d/{id}/export/pptx"));
    }
    if url.contains("drive.google.com/file/d/") {
        return Ok(format!("https://drive.google.com/uc?export=download&id={}", between("/d/", '/').unwrap_or_default()));
    }
    if url.contains("canva.com") {
        bail!("Canva links cannot be fetched directly: ask for a PowerPoint or PDF export, or use presentation-converter with a Canva account");
    }
    let add = |k: &str| format!("{url}{}{k}", if url.contains('?') { "&" } else { "?" });
    if url.contains("dropbox.com") {
        return Ok(if url.contains("dl=0") { url.replace("dl=0", "dl=1") } else if url.contains("dl=1") { url.to_string() } else { add("dl=1") });
    }
    if url.contains("sharepoint.com") || url.contains("1drv.ms") || url.contains("onedrive.live.com") {
        return Ok(if url.contains("download=1") { url.to_string() } else { add("download=1") });
    }
    Ok(url.to_string())
}

/// Download a link into `dir`, keeping the name the server gives the file.
pub fn fetch(url: &str, dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let body = dir.join(".download");
    let head = dir.join(".headers");
    let out = crate::tool_cmd("curl")?
        .args(["-sSL", "-f", "--max-time", "900", "-o"])
        .arg(&body)
        .arg("-D")
        .arg(&head)
        .arg(download_url(url)?)
        .output()?;
    if !out.status.success() {
        bail!("download failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let headers = String::from_utf8_lossy(&std::fs::read(&head).unwrap_or_default()).to_string();
    let _ = std::fs::remove_file(&head);
    // Redirects leave several header blocks; the last one describes the file.
    let last = |key: &str| {
        headers.lines().rev().find(|l| l.len() >= key.len() && l.is_char_boundary(key.len()) && l[..key.len()].eq_ignore_ascii_case(key)).map(|l| l[key.len()..].trim().to_string())
    };
    if last("content-type:").map(|t| t.to_lowercase().starts_with("text/html")).unwrap_or(false) {
        let _ = std::fs::remove_file(&body);
        bail!("the link returned a web page, not a file: it probably needs signing in, or is not shared with anyone who has the link");
    }
    let raw = last("content-disposition:").unwrap_or_default();
    let field = |key: &str| {
        raw.split(';').map(|p| p.trim()).find(|p| p.len() > key.len() && p.is_char_boundary(key.len()) && p[..key.len()].eq_ignore_ascii_case(key)).map(|p| p[key.len()..].trim_matches('"').to_string())
    };
    let mut name = field("filename*=utf-8''").map(|n| percent_decode(&n)).or_else(|| field("filename=")).unwrap_or_default();
    if name.is_empty() {
        name = percent_decode(url.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or(""));
    }
    if format_of(&name).is_none() {
        name = format!("{}.pptx", if name.is_empty() { "download" } else { &name });
        if !url.contains("docs.google.com/presentation") {
            let _ = std::fs::remove_file(&body);
            bail!("the link did not return a presentation or media file");
        }
    }
    let dest = dir.join(scheme::clean(&name));
    std::fs::rename(&body, &dest)?;
    Ok(dest)
}

fn percent_decode(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::new();
    let mut k = 0;
    while k < b.len() {
        if b[k] == b'%' && k + 2 < b.len() {
            if let Some(x) = std::str::from_utf8(&b[k + 1..k + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(x);
                k += 3;
                continue;
            }
        }
        out.push(b[k]);
        k += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Read an intake: a folder (once, or again and again when watched), an rclone remote
/// pulled down first, or a link.
pub fn scan_intake(ctx: &Ctx, job: &Job) -> Result<()> {
    let id = job.ref_id.ok_or_else(|| anyhow!("no intake"))?;
    let (intake, show) = {
        let c = ctx.db();
        (
            db::must(&c, "SELECT * FROM intakes WHERE id=?", &[json!(id)], "intake")?,
            db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(job.show_id)], "show")?,
        )
    };
    let res = scan_inner(ctx, job, &intake, &show);
    let (status, note) = match &res {
        Ok(n) => ("ok", n.clone()),
        Err(e) => ("error", e.to_string()),
    };
    db::exec(&ctx.db(), "UPDATE intakes SET status=?, note=?, last_scan=? WHERE id=?", &[json!(status), json!(note), json!(db::now()), json!(id)])?;
    res.map(|_| ())
}

fn scan_inner(ctx: &Ctx, job: &Job, intake: &Value, show: &Value) -> Result<String> {
    let id = i(intake, "id").unwrap_or(0);
    let src = s(intake, "source");
    let inbox = ctx.data_dir.join("inbox").join(id.to_string());
    let forced = i(intake, "session_id");
    let root = if s(intake, "kind") == "url" {
        jobs::progress(ctx, job.id, 0.1, "downloading");
        let _ = std::fs::remove_dir_all(&inbox);
        fetch(&src, &inbox)?;
        inbox
    } else if is_remote(&src) {
        jobs::progress(ctx, job.id, 0.1, "fetching from the remote");
        std::fs::create_dir_all(&inbox)?;
        storage::rclone_run(&["copy", &src, &inbox.to_string_lossy()])?;
        inbox
    } else {
        PathBuf::from(&src)
    };
    if !root.exists() {
        bail!("{} is not there", root.display());
    }
    let (mut new, mut unsorted, mut waiting, mut failed, mut same, mut left_out) = (0, 0, 0, 0, 0, 0);
    let mut first_error: Option<String> = None;
    let (files, bundles) = candidates(&root);
    let filters = crate::rules::load(&ctx.db(), job.show_id, "presentation")?;
    for (n, path) in files.iter().enumerate() {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        match file_state(&ctx.db(), job.show_id, path)? {
            FileState::Known => continue,
            // Still being written (an upload in progress): leave it for the next pass.
            FileState::Arriving if s(intake, "kind") != "url" => {
                waiting += 1;
                continue;
            }
            _ => {}
        }
        jobs::progress(ctx, job.id, n as f64 / files.len().max(1) as f64, &format!("bringing in {name}"));
        let rel = path.strip_prefix(&root).unwrap_or(path).to_string_lossy().replace('\\', "/");
        let origin = if s(intake, "kind") == "url" { "link" } else { "intake" };
        // the show's filters: leave it out, or say which space or session it is for
        let size = std::fs::metadata(path).map(|m| m.len() as i64).unwrap_or(0);
        let ruled = crate::rules::apply(&filters, &crate::rules::of_file(&rel, &path.to_string_lossy(), &s(intake, "label"), size, format_of(&name).unwrap_or("")));
        if ruled["exclude"] == json!(true) {
            left_out += 1;
            gave_up().lock().unwrap().insert(path.to_string_lossy().to_string(), format!("left out by the filter \u{201c}{}\u{201d}", s(&ruled["by"], "exclude")));
            continue;
        }
        let mut from = intake.clone();
        if let Some(sp) = i(&ruled, "space_id") {
            from["space_id"] = json!(sp);
        }
        let target = forced.or(i(&ruled, "session_id")).map(Target::Session).unwrap_or(Target::Auto);
        let by_filter = forced.is_none() && i(&ruled, "session_id").is_some();
        match ingest_file(ctx, show, path, origin, Some(&from), &rel, target) {
            Ok(Some(vid)) => {
                new += 1;
                if by_filter {
                    // placed by a filter, not by a person: it can be matched again
                    db::exec(&ctx.db(), "UPDATE decks SET sort_status='auto', sort_note=? WHERE id=(SELECT deck_id FROM deck_versions WHERE id=?) AND sort_note='placed by hand'",
                             &[json!(format!("session by the filter \u{201c}{}\u{201d}", s(&ruled["by"], "session_id"))), json!(vid)])?;
                }
                let st = db::one(&ctx.db(), "SELECT d.session_id FROM deck_versions v JOIN decks d ON d.id=v.deck_id WHERE v.id=?", &[json!(vid)])?;
                if st.map(|x| x["session_id"].is_null()).unwrap_or(false) {
                    unsorted += 1;
                }
            }
            Ok(None) => {
                same += 1;
                gave_up().lock().unwrap().insert(path.to_string_lossy().to_string(), "already in the show".into());
            }
            Err(e) => {
                failed += 1;
                first_error.get_or_insert(format!("{name}: {e}"));
                gave_up().lock().unwrap().insert(path.to_string_lossy().to_string(), e.to_string());
            }
        }
    }
    let mut note = format!("{new} new");
    for (n, what) in [(unsorted, "unsorted"), (same, "already in the show"), (left_out, "left out by a filter"), (waiting, "still arriving"), (failed, "failed"), (bundles, "Keynote package folder(s) skipped: zip them, or save as a single file")] {
        if n > 0 {
            note.push_str(&format!(", {n} {what}"));
        }
    }
    if let Some(e) = first_error {
        note.push_str(&format!(" ({e})"));
    }
    Ok(note)
}

/// Files a watch pass tried and could not bring in, so it does not try every 30 seconds.
fn gave_up() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static G: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> = std::sync::OnceLock::new();
    G.get_or_init(Default::default)
}

/// Deck and media files under a folder, and how many Keynote package folders were
/// passed over (a package is a folder of parts, not one file that can be versioned).
fn candidates(root: &Path) -> (Vec<PathBuf>, usize) {
    let mut bundles = 0;
    let files = walkdir::WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            if e.depth() > 0 && e.file_type().is_dir() && n.ends_with(".key") {
                bundles += 1;
                return false;
            }
            e.depth() == 0 || !n.starts_with('.')
        })
        .flatten()
        .filter(|e| e.file_type().is_file())
        // Office lock files and anything that is not a deck or media are not ours.
        .filter(|e| {
            let n = e.file_name().to_string_lossy();
            !n.starts_with("~$") && format_of(&n).is_some()
        })
        .map(|e| e.into_path())
        .collect();
    (files, bundles)
}

enum FileState {
    New,
    Arriving,
    Known,
}

fn file_state(c: &Connection, show_id: i64, path: &Path) -> Result<FileState> {
    let md = std::fs::metadata(path)?;
    let mtime = filetime::FileTime::from_last_modification_time(&md).unix_seconds();
    if db::one(c, "SELECT id FROM deck_versions WHERE show_id=? AND source_path=? AND size=? AND mtime=?", &[json!(show_id), json!(path.to_string_lossy()), json!(md.len()), json!(mtime)])?.is_some() {
        return Ok(FileState::Known);
    }
    let fresh = md.modified().ok().and_then(|m| std::time::SystemTime::now().duration_since(m).ok()).map(|d| d.as_secs() < 8).unwrap_or(false);
    Ok(if fresh { FileState::Arriving } else { FileState::New })
}

/// Every 30 seconds look at each watched intake, and queue a pass over any that has
/// something new in it. A watched remote is pulled down every fourth look.
pub fn start_watcher(ctx: std::sync::Arc<Ctx>) {
    std::thread::spawn(move || {
        let mut tick = 0u64;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            tick += 1;
            let rows = db::q(&ctx.db(), "SELECT * FROM intakes WHERE watch=1 AND kind!='url'", &[]).unwrap_or_default();
            for r in rows {
                let (id, show_id, src) = (i(&r, "id").unwrap_or(0), i(&r, "show_id").unwrap_or(0), s(&r, "source"));
                let root = if is_remote(&src) {
                    let inbox = ctx.data_dir.join("inbox").join(id.to_string());
                    if tick % 4 == 0 && std::fs::create_dir_all(&inbox).is_ok() {
                        let _ = storage::rclone_run(&["copy", &src, &inbox.to_string_lossy()]);
                    }
                    inbox
                } else {
                    PathBuf::from(&src)
                };
                let new = candidates(&root).0.iter().any(|p| {
                    !gave_up().lock().unwrap().contains_key(&p.to_string_lossy().to_string()) && matches!(file_state(&ctx.db(), show_id, p), Ok(FileState::New))
                });
                if new {
                    let _ = jobs::enqueue(&ctx.db(), "intake", show_id, None, None, Some(id), &format!("watch {}", s(&r, "label")));
                }
            }
        }
    });
}

/// Move a deck to another session (or to none) and re-file its folder on storage.
pub fn place_deck(ctx: &Ctx, deck_id: i64, session_id: Option<i64>, manual: bool) -> Result<()> {
    let (show, deck, new_dir, versions) = {
        let c = ctx.db();
        let deck = db::must(&c, "SELECT * FROM decks WHERE id=?", &[json!(deck_id)], "deck")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[deck["show_id"].clone()], "show")?;
        let session = match session_id {
            Some(id) => Some(db::must(&c, "SELECT * FROM sessions WHERE id=?", &[json!(id)], "session")?),
            None => None,
        };
        let dir = deck_dir(&c, &show, session.as_ref(), &s(&deck, "name"), deck_id)?;
        let space = session.as_ref().and_then(|x| i(x, "space_id")).or(i(&deck, "space_id"));
        db::exec(
            &c,
            "UPDATE decks SET session_id=?, space_id=?, sort_status=CASE WHEN ? THEN 'manual' ELSE sort_status END, sort_note=CASE WHEN ? THEN 'placed by hand' ELSE sort_note END WHERE id=?",
            &[json!(session_id), json!(space), json!(manual), json!(manual), json!(deck_id)],
        )?;
        let versions = db::q(&c, "SELECT * FROM deck_versions WHERE deck_id=?", &[json!(deck_id)])?;
        (show, deck, dir, versions)
    };
    let old_dir = s(&deck, "dir_rel");
    if old_dir == new_dir {
        return Ok(());
    }
    // Move the folder once on each location that holds it.
    let mut roots: Vec<(String, String)> = Vec::new();
    for v in &versions {
        for cp in v["copies"].as_array().cloned().unwrap_or_default() {
            let pair = (s(&cp, "kind"), s(&cp, "root"));
            if cp["status"] == "verified" && !pair.1.is_empty() && !roots.contains(&pair) {
                roots.push(pair);
            }
        }
    }
    let folder = s(&show, "folder_name");
    for (kind, root) in &roots {
        match storage::root_of(&json!({"kind": kind, "path": root})) {
            storage::Root::Fs(r) => {
                let (from, to) = (r.join(&folder).join(&old_dir), r.join(&folder).join(&new_dir));
                if from.is_dir() {
                    if to.exists() {
                        bail!("{} already exists", to.display());
                    }
                    std::fs::create_dir_all(to.parent().unwrap())?;
                    std::fs::rename(&from, &to).map_err(|e| anyhow!("cannot move {}: {e}", from.display()))?;
                    let mut up = from.parent();
                    while let Some(d) = up.filter(|d| *d != r.join(&folder)) {
                        if std::fs::remove_dir(d).is_err() {
                            break;
                        }
                        up = d.parent();
                    }
                }
            }
            storage::Root::Rclone(r) => {
                storage::rclone_run(&["move", &format!("{r}/{folder}/{old_dir}"), &format!("{r}/{folder}/{new_dir}")])?;
            }
            // decks are never sent to a server this way (see storage::store_file)
            storage::Root::Wyvern(_) => {}
        }
    }
    let c = ctx.db();
    let (a, b) = (format!("/{old_dir}/"), format!("/{new_dir}/"));
    db::exec(&c, "UPDATE decks SET dir_rel=? WHERE id=?", &[json!(new_dir), json!(deck_id)])?;
    db::exec(&c, "UPDATE deck_versions SET stored_rel=replace('/'||stored_rel, ?, ?), copies=replace(copies, ?, ?) WHERE deck_id=?", &[json!(a), json!(b), json!(a), json!(b), json!(deck_id)])?;
    db::exec(&c, "UPDATE deck_versions SET stored_rel=substr(stored_rel, 2) WHERE deck_id=? AND stored_rel LIKE '/%'", &[json!(deck_id)])?;
    db::exec(&c, "UPDATE deck_outputs SET path=replace(path, ?, ?), detail=replace(detail, ?, ?) WHERE version_id IN (SELECT id FROM deck_versions WHERE deck_id=?)", &[json!(a), json!(b), json!(a), json!(b), json!(deck_id)])?;
    Ok(())
}

/// The version a deck would deliver: the approved one, else the newest stored.
pub fn current_version(c: &Connection, deck: &Value) -> Result<Option<Value>> {
    if let Some(id) = i(deck, "approved_version_id") {
        if let Some(v) = db::one(c, "SELECT * FROM deck_versions WHERE id=?", &[json!(id)])? {
            return Ok(Some(v));
        }
    }
    db::one(c, "SELECT * FROM deck_versions WHERE deck_id=? AND status='stored' ORDER BY version DESC LIMIT 1", &[deck["id"].clone()])
}

/// The version number on the show machine when it is later than the one that would be
/// delivered: the deck was edited there and came back. Delivering would undo that edit.
pub fn ahead(c: &Connection, deck: &Value, current: Option<&Value>) -> Result<Option<i64>> {
    let (Some(there), Some(cur)) = (i(deck, "delivered_version_id"), current) else { return Ok(None) };
    let v = db::one(c, "SELECT version FROM deck_versions WHERE id=?", &[json!(there)])?.and_then(|v| i(&v, "version"));
    Ok(v.filter(|n| *n > i(cur, "version").unwrap_or(0)))
}

/// Where a space's show machine takes its decks from.
pub fn delivery_root(c: &Connection, space_id: Option<i64>) -> Result<(Value, storage::Root, String)> {
    let space = match space_id {
        Some(id) => db::one(c, "SELECT * FROM spaces WHERE id=?", &[json!(id)])?,
        None => None,
    }
    .ok_or_else(|| anyhow!("the deck is not in a space, so there is nowhere to deliver it"))?;
    let loc = match i(&space, "delivery_location_id") {
        Some(id) => db::one(c, "SELECT * FROM storage_locations WHERE id=?", &[json!(id)])?,
        None => None,
    }
    .ok_or_else(|| anyhow!("{} has no delivery target: set one on the Delivery page", s(&space, "name")))?;
    let sub = s(&space, "delivery_path").trim_matches('/').to_string();
    Ok((space, storage::root_of(&loc), sub))
}

/// Push a deck's current version, and what it needs, to its space's show machine.
pub fn deliver(ctx: &Ctx, job: &Job) -> Result<()> {
    let deck_id = job.ref_id.ok_or_else(|| anyhow!("no deck"))?;
    let (show, deck, version, root, sub, dir, outputs) = {
        let c = ctx.db();
        let deck = db::must(&c, "SELECT * FROM decks WHERE id=?", &[json!(deck_id)], "deck")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[deck["show_id"].clone()], "show")?;
        let version = current_version(&c, &deck)?.ok_or_else(|| anyhow!("no stored version to deliver"))?;
        let session = match i(&deck, "session_id") {
            Some(id) => db::one(&c, "SELECT * FROM sessions WHERE id=?", &[json!(id)])?,
            None => None,
        }
        .ok_or_else(|| anyhow!("match the deck to a session before delivering it"))?;
        let (_, root, sub) = delivery_root(&c, i(&session, "space_id").or(i(&deck, "space_id")))?;
        let dir = scheme::render(&s(&show, "delivery_template"), &session_tokens(&c, &show, &session)?);
        let outputs = db::q(&c, "SELECT * FROM deck_outputs WHERE version_id=? AND status='done'", &[version["id"].clone()])?;
        (show, deck, version, root, sub, dir, outputs)
    };
    let original = version_file(&version).ok_or_else(|| anyhow!("no copy of this version can be read from this machine"))?;
    let out_file = |kind: &str| outputs.iter().find(|o| s(o, "kind") == kind).map(|o| PathBuf::from(s(o, "path"))).filter(|p| p.is_file());
    let main = if opt_on(&show, "deliver_optimised") { out_file("optimised").unwrap_or(original.clone()) } else { original.clone() };
    let name = s(&version, "file_name");
    let mut extras: Vec<(PathBuf, String)> = Vec::new();
    if opt_on(&show, "deliver_web") {
        for o in outputs.iter().filter(|o| s(o, "kind") == "web") {
            let p = PathBuf::from(s(o, "path"));
            if p.is_file() {
                extras.push((p.clone(), format!("{dir}/web/{}", p.file_name().unwrap_or_default().to_string_lossy())));
            }
        }
    }
    if opt_on(&show, "deliver_pdf") {
        for kind in ["pdf", "notes"] {
            if let Some(p) = out_file(kind) {
                extras.push((p.clone(), format!("{dir}/{}", p.file_name().unwrap_or_default().to_string_lossy())));
            }
        }
    }
    if opt_on(&show, "deliver_fonts") {
        let c = ctx.db();
        for f in version["meta"]["fonts"].as_array().cloned().unwrap_or_default() {
            for row in db::q(&c, "SELECT DISTINCT path, file_name FROM fonts WHERE show_id=? AND key=?", &[show["id"].clone(), json!(crate::fonts::norm(&s(&f, "name")))])? {
                let item = (PathBuf::from(s(&row, "path")), format!("_Fonts/{}", s(&row, "file_name")));
                if item.0.is_file() && !extras.contains(&item) {
                    extras.push(item);
                }
            }
        }
    }
    jobs::progress(ctx, job.id, 0.2, &format!("delivering {name}"));
    let (dest, hash) = match root {
        storage::Root::Fs(r) => {
            if !r.is_dir() {
                bail!("{} is not available", r.display());
            }
            let base = if sub.is_empty() { r.clone() } else { r.join(&sub) };
            let dest = base.join(&dir).join(&name);
            // Something else there under this name was changed on the show machine: bring it home first.
            if dest.is_file() {
                let there = storage::hash_file(&dest, "xxh64")?;
                if Some(there.as_str()) != deck["delivered_hash"].as_str() && there != storage::hash_file(&main, "xxh64")? {
                    let got = ingest_file(ctx, &show, &dest, "show machine", None, "", Target::Deck(deck_id))?;
                    if let Some(vid) = got {
                        db::exec(&ctx.db(), "UPDATE decks SET delivered_hash=?, delivered_version_id=? WHERE id=?", &[json!(there), json!(vid), json!(deck_id)])?;
                        bail!("the deck on the show machine had been edited there; it has been brought back as a new version and left in place. Approve that version, or deliver again to replace it");
                    }
                }
            }
            let old = s(&deck, "delivered_path");
            if !old.is_empty() && Path::new(&old) != dest && Path::new(&old).is_file()
                && Some(storage::hash_file(Path::new(&old), "xxh64")?.as_str()) == deck["delivered_hash"].as_str() {
                let _ = std::fs::remove_file(&old);
                if let Some(d) = Path::new(&old).parent() {
                    let _ = std::fs::remove_dir(d);
                }
            }
            let hash = storage::copy_verified(&main, &dest)?;
            for (src, rel) in &extras {
                storage::copy_verified(src, &base.join(rel))?;
            }
            (dest.to_string_lossy().to_string(), hash)
        }
        storage::Root::Wyvern(_) => bail!("a show machine is reached through a folder or an rclone remote, not a Wyvern server"),
        storage::Root::Rclone(r) => {
            let base = if sub.is_empty() { r } else { format!("{r}/{sub}") };
            let dest = format!("{base}/{dir}/{name}");
            storage::rclone_run(&["copyto", &main.to_string_lossy(), &dest])?;
            for (src, rel) in &extras {
                storage::rclone_run(&["copyto", &src.to_string_lossy(), &format!("{base}/{rel}")])?;
            }
            (dest, storage::hash_file(&main, "xxh64")?)
        }
    };
    db::exec(
        &ctx.db(),
        "UPDATE decks SET status='delivered', delivered_version_id=?, delivered_hash=?, delivered_path=?, delivered_at=? WHERE id=?",
        &[version["id"].clone(), json!(hash), json!(dest), json!(db::now()), json!(deck_id)],
    )?;
    Ok(())
}

/// Look at every delivered deck on its show machine; one that has changed there comes
/// back as a new version. Returns how many did.
pub fn collect_edits(ctx: &Ctx, show_id: i64) -> Result<usize> {
    let (show, decks) = {
        let c = ctx.db();
        (
            db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?,
            db::q(&c, "SELECT * FROM decks WHERE show_id=? AND delivered_path IS NOT NULL", &[json!(show_id)])?,
        )
    };
    let mut n = 0;
    for d in decks {
        let p = PathBuf::from(s(&d, "delivered_path"));
        if !p.is_file() {
            continue;
        }
        let there = storage::hash_file(&p, "xxh64")?;
        if Some(there.as_str()) == d["delivered_hash"].as_str() {
            continue;
        }
        let deck_id = i(&d, "id").unwrap_or(0);
        if let Some(vid) = ingest_file(ctx, &show, &p, "show machine", None, "", Target::Deck(deck_id))? {
            // What is on the machine now *is* this new version.
            db::exec(&ctx.db(), "UPDATE decks SET delivered_hash=?, delivered_version_id=? WHERE id=?", &[json!(there), json!(vid), json!(deck_id)])?;
            n += 1;
        } else {
            // Already known. If it is another version of this same deck, that is what is there now.
            let c = ctx.db();
            let known = db::one(&c, "SELECT id FROM deck_versions WHERE deck_id=? AND hash=?", &[json!(deck_id), json!(there)])?.and_then(|v| i(&v, "id"));
            db::exec(&c, "UPDATE decks SET delivered_hash=?, delivered_version_id=COALESCE(?, delivered_version_id) WHERE id=?", &[json!(there), json!(known), json!(deck_id)])?;
        }
    }
    Ok(n)
}

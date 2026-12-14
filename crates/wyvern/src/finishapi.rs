//! HTTP API for finishing.

use crate::api::{R, S};
use crate::db::{self, i, s};
use crate::{finish, graphics, handoff, jobs, onecopy, push, render, report, resolve, storage, sync, talks, timeline, Ctx};
use anyhow::anyhow;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

pub fn routes() -> Router<Arc<Ctx>> {
    Router::new()
        .route("/api/shows/{id}/finish", get(settings).put(save))
        .route("/api/shows/{id}/finish/boxes", post(boxes))
        .route("/api/shows/{id}/finish/sync", get(sync_list).post(sync_all))
        .route("/api/shows/{id}/finish/sound", get(sound_list).post(sound_all))
        .route("/api/shows/{id}/finish/talks", get(talks_list).post(talks_find))
        .route("/api/shows/{id}/graphics", get(graphics_list))
        .route("/api/shows/{id}/graphics/scan", post(graphics_scan))
        .route("/api/graphics/{id}", axum::routing::put(graphics_set))
        .route("/api/graphics/{id}/again", post(graphics_again))
        .route("/api/graphics/{id}/image", get(graphics_image))
        .route("/api/shows/{id}/layouts", get(layouts_list))
        .route("/api/shows/{id}/layouts/start", post(layout_start))
        .route("/api/layouts/{id}/plan", get(layout_plan))
        .route("/api/layouts/{id}/preview", get(layout_preview))
        .route("/api/shows/{id}/render", post(render_queue))
        .route("/api/outputs/{id}/file", get(output_file))
        .route("/api/outputs/{id}", axum::routing::delete(output_forget))
        .route("/api/assets/{id}/file", get(asset_file))
        .route("/api/shows/{id}/deliverables", get(deliverables))
        .route("/api/shows/{id}/deliverables.xlsx", get(status_sheet))
        .route("/api/shows/{id}/handoff", get(handoff_list).post(handoff_queue))
        .route("/api/shows/{id}/backup", post(backup_queue))
        .route("/api/shows/{id}/backup/waiting", get(backup_waiting))
        .route("/api/shows/{id}/backup/add", post(backup_add))
        .route("/api/shows/{id}/backup/verify", post(backup_verify))
        .route("/api/shows/{id}/backup/final", post(backup_final))
        .route("/api/shows/{id}/deliver", get(deliver_state))
        .route("/api/shows/{id}/deliver/send", post(deliver_send))
        .route("/api/shows/{id}/deliver/check", post(deliver_check))
        .route("/api/shows/{id}/deliver/update", post(deliver_update))
        .route("/api/outputs/{id}/sent", post(output_sent))
        .route("/api/shows/{id}/deliver/tonight", post(deliver_tonight))
        .route("/api/shows/{id}/finalcut", post(finalcut_queue))
        .route("/api/shows/{id}/premiere", get(premiere_wanted))
        .route("/api/shows/{id}/premiere/timeline", get(premiere_timeline))
        .route("/premiere/wyvern.ccx", get(premiere_panel))
        .route("/api/shows/{id}/resolve", post(resolve_queue))
        .route("/api/shows/{id}/resolve/status", get(resolve_status))
        .route("/api/sessions/{id}/resolve/check", post(resolve_check))
        .route("/api/shows/{id}/resolve/marks", post(resolve_marks))
        .route("/api/shows/{id}/resolve/grades", post(resolve_grades))
        .route("/api/outputs/{id}/text", get(output_text))
        .route("/api/shows/{id}/reports", get(reports_list).post(reports_make))
        .route("/api/shows/{id}/reports/outline", post(reports_outline))
        .route("/api/reports/{id}", axum::routing::delete(report_remove))
        .route("/api/reports/{id}/{what}", get(report_file))
}

/// A file, or the part of it a player asked for.
pub async fn serve(path: PathBuf, headers: &HeaderMap) -> Response {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let Ok(mut file) = tokio::fs::File::open(&path).await else { return StatusCode::NOT_FOUND.into_response() };
    let size = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let mime = match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "edl" | "txt" | "csv" => "text/plain; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    };
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("bytes=")).and_then(|v| {
        let (a, b) = v.split_once('-')?;
        match (a.trim().parse::<u64>().ok(), b.trim().parse::<u64>().ok()) {
            (Some(a), b) => Some((a, b.unwrap_or(u64::MAX))),
            // the last so many bytes
            (None, Some(n)) => Some((size.saturating_sub(n), u64::MAX)),
            _ => None,
        }
    });
    let (from, len, part) = match range {
        Some((a, b)) if a < size && b >= a => (a, b.min(size - 1) - a + 1, true),
        Some(_) => return (StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, format!("bytes */{size}"))]).into_response(),
        None => (0, size, false),
    };
    if file.seek(std::io::SeekFrom::Start(from)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    // read a little at a time, as fast as it is taken
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<axum::body::Bytes>>(4);
    tokio::spawn(async move {
        let mut left = len;
        while left > 0 {
            let mut buf = vec![0u8; left.min(256 << 10) as usize];
            match file.read_exact(&mut buf).await {
                Ok(_) => {
                    left -= buf.len() as u64;
                    if tx.send(Ok(buf.into())).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            }
        }
    });
    let mut res = Response::new(axum::body::Body::from_stream(Chunks(rx)));
    let hd = res.headers_mut();
    let val = |v: String| header::HeaderValue::from_str(&v).unwrap_or(header::HeaderValue::from_static(""));
    hd.insert(header::ACCEPT_RANGES, val("bytes".into()));
    hd.insert(header::CONTENT_TYPE, val(mime.into()));
    hd.insert(header::CONTENT_LENGTH, val(len.to_string()));
    if part {
        hd.insert(header::CONTENT_RANGE, val(format!("bytes {from}-{}/{size}", from + len - 1)));
        *res.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    res
}

/// Pieces of a file as they are read.
struct Chunks(tokio::sync::mpsc::Receiver<std::io::Result<axum::body::Bytes>>);

impl futures_core::Stream for Chunks {
    type Item = std::io::Result<axum::body::Bytes>;
    fn poll_next(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

async fn output_file(State(c): S, Path(id): Path<i64>, headers: HeaderMap) -> Response {
    let path = match db::one(&c.db(), "SELECT path FROM outputs WHERE id=? AND status='done'", &[json!(id)]) {
        Ok(Some(o)) => PathBuf::from(s(&o, "path")),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    serve(path, &headers).await
}

/// Forget something that was made. Its file stays where it is.
async fn output_forget(State(c): S, Path(id): Path<i64>) -> R {
    db::exec(&c.db(), "DELETE FROM outputs WHERE id=?", &[json!(id)])?;
    Ok(Json(json!({"ok": true})))
}

async fn asset_file(State(c): S, Path(id): Path<i64>, headers: HeaderMap) -> Response {
    let path = {
        let conn = c.db();
        match db::one(&conn, "SELECT * FROM assets WHERE id=?", &[json!(id)]) {
            Ok(Some(a)) => storage::readable(&conn, &a).ok().flatten(),
            _ => None,
        }
    };
    match path {
        Some(p) => serve(p, &headers).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// What there is for each session: the table behind the Deliverables page.
async fn deliverables(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let mut board = crate::board::build(&conn, id)?;
    crate::board::mark_behind(&conn, id, &mut board)?;
    Ok(Json(board))
}

/// The show's layouts, each with its options filled in, and what has been built.
async fn layouts_list(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let mut rows = db::q(&conn, "SELECT * FROM layouts WHERE show_id=? ORDER BY id", &[json!(id)])?;
    for r in rows.iter_mut() {
        r["all_options"] = render::options(r);
    }
    let built = db::q(&conn, "SELECT id, session_id, label, path, status, error, detail, at FROM outputs WHERE show_id=? AND kind='render' ORDER BY id", &[json!(id)])?;
    let sessions = db::q(&conn, "SELECT id, space_id, title, speakers, date, start_time, end_time, bounds, cut_start, cut_end FROM sessions WHERE show_id=? AND space_id IS NOT NULL AND IFNULL(date,'')<>'' ORDER BY date, start_time, space_id, id", &[json!(id)])?;
    let sessions: Vec<Value> = sessions.into_iter().map(|mut se| {
        se["cut"] = match talks::cut_of(&se) { Some((a, b, _, _)) => json!({"start": a, "end": b}), None => Value::Null };
        se.as_object_mut().map(|m| m.remove("bounds"));
        se
    }).collect();
    Ok(Json(json!({"layouts": rows, "built": built, "sessions": sessions, "defaults": render::default_options()})))
}

/// A new layout made from the show's boxes: the camera and the slides in theirs, under
/// the show's artwork.
async fn layout_start(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let st = finish::settings(&show);
    let name = Some(s(&body, "name")).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "Finished session".into());
    let new = db::insert(&conn, "INSERT INTO layouts (show_id, name, width, height, fps, layers, options) VALUES (?,?,?,?,?,?,?)",
                         &[json!(id), json!(name), st["frame"][0].clone(), st["frame"][1].clone(), json!(25), render::starting_layers(&show), json!({})])?;
    Ok(Json(db::must(&conn, "SELECT * FROM layouts WHERE id=?", &[json!(new)], "layout")?))
}

fn layout_and(c: &Ctx, layout_id: i64, q: &HashMap<String, String>) -> anyhow::Result<(Value, Value, Value)> {
    let conn = c.db();
    let layout = db::must(&conn, "SELECT * FROM layouts WHERE id=?", &[json!(layout_id)], "layout")?;
    let session = db::must(&conn, "SELECT * FROM sessions WHERE id=?", &[json!(q.get("session").and_then(|v| v.parse::<i64>().ok()))], "session")?;
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[layout["show_id"].clone()], "show")?;
    Ok((show, session, layout))
}

/// What a session would be built from in a layout, without building it.
async fn layout_plan(State(c): S, Path(id): Path<i64>, Query(q): Query<HashMap<String, String>>) -> R {
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let (show, session, layout) = layout_and(&c, id, &q)?;
        let p = render::plan(&c, &show, &session, &layout, None)?;
        Ok(json!({"seconds": p.spec.seconds, "from": talks::hms(p.t0.round() as i64), "card": p.spec.card.as_ref().map(|c| c.1), "parts": p.parts, "notes": p.notes}))
    })
    .await??;
    Ok(Json(res))
}

/// One frame of a session in a layout.
async fn layout_preview(State(c): S, Path(id): Path<i64>, Query(q): Query<HashMap<String, String>>) -> Response {
    let at = q.get("at").and_then(|v| v.parse::<f64>().ok()).unwrap_or(60.0);
    let Some(session) = q.get("session").and_then(|v| v.parse::<i64>().ok()) else { return StatusCode::BAD_REQUEST.into_response() };
    match tokio::task::spawn_blocking(move || render::preview(&c, id, session, at)).await {
        Ok(Ok(b)) => ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "no-cache")], b).into_response(),
        Ok(Err(e)) => (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Queue sessions to be built to a layout: those named, or every session whose talk
/// has a start and an end and that has not been built to it yet.
async fn render_queue(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let layout = db::must(&conn, "SELECT * FROM layouts WHERE id=? AND show_id=?", &[body["layout_id"].clone(), json!(id)], "layout")?;
    let named: Option<Vec<i64>> = body["session_ids"].as_array().map(|a| a.iter().filter_map(|v| v.as_i64()).collect());
    let again = body["again"].as_bool().unwrap_or(false);
    // what has been built to this layout, whatever the layout was called at the time
    let built: Vec<Value> = db::q(&conn, "SELECT session_id, status, detail FROM outputs WHERE show_id=? AND kind='render'", &[json!(id)])?.into_iter().filter(|o| o["detail"]["layout_id"] == layout["id"]).collect();
    let mut n = 0;
    for se in db::q(&conn, "SELECT * FROM sessions WHERE show_id=? AND space_id IS NOT NULL ORDER BY date, start_time, id", &[json!(id)])? {
        let sid = i(&se, "id").unwrap_or(0);
        match &named {
            Some(ids) => {
                if !ids.contains(&sid) {
                    continue;
                }
            }
            None => {
                let done = built.iter().any(|b| b["session_id"].as_i64() == Some(sid) && matches!(s(b, "status").as_str(), "done" | "queued" | "running"));
                if talks::cut_of(&se).is_none() || (done && !again) {
                    continue;
                }
            }
        }
        render::queue(&conn, id, &se, &layout)?;
        n += 1;
    }
    Ok(Json(json!({"queued": n})))
}

/// What has been made from recordings and for sessions, keyed by "kind:asset" or
/// "kind:session:label".
pub fn outputs_of(conn: &rusqlite::Connection, show_id: i64) -> anyhow::Result<Vec<Value>> {
    db::q(conn, "SELECT * FROM outputs WHERE show_id=? ORDER BY id", &[json!(show_id)])
}

async fn settings(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    Ok(Json(json!({"settings": finish::settings(&show), "defaults": finish::defaults()})))
}

async fn save(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let settings = finish::save(&conn, id, &body)?;
    // turned to Final Cut after hand-off folders were made: their timelines go now
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let finalcut = crate::finalcut::catch_up(&conn, &c.data_dir, &show)?;
    Ok(Json(json!({"settings": settings, "finalcut": finalcut})))
}

/// The boxes of a piece of foreground art, for the page to offer: nothing is saved.
async fn boxes(Json(body): Json<Value>) -> R {
    let path = PathBuf::from(s(&body, "path"));
    if !path.is_file() {
        return Err(anyhow!("{} is not there", path.display()).into());
    }
    let (w, h, found) = tokio::task::spawn_blocking(move || finish::windows_in_art(&path)).await??;
    if found.is_empty() {
        return Err(anyhow!("no fully transparent boxes in that picture").into());
    }
    // the widest box is the slides, the others are cameras
    let widest = found.iter().map(|b| b[2]).max().unwrap_or(0);
    let mut cams = 0;
    let windows: Vec<Value> = found
        .iter()
        .map(|b| {
            let slides = b[2] == widest && found.len() > 1;
            if !slides {
                cams += 1;
            }
            let name = if slides { "slides".to_string() } else if cams > 1 { format!("camera {cams}") } else { "camera".to_string() };
            json!({"name": name, "content": if slides { "slides" } else { "camera" }, "x": b[0], "y": b[1], "w": b[2], "h": b[3]})
        })
        .collect();
    Ok(Json(json!({"frame": [w, h], "windows": windows})))
}

/// The recordings that are placed by their sound, and where each was found.
async fn sync_list(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let rows = db::q(
        &conn,
        "SELECT a.id, a.file_name, a.sync, a.rec_start, a.duration, a.space_id, a.session_id, t.code AS type FROM assets a JOIN recording_types t ON t.id=a.type_id
         WHERE a.show_id=? AND t.content IN ('camera','slides') AND a.kind IN ('video','audio') AND a.status NOT IN ('duplicate','excluded','replaced') ORDER BY a.rec_start, a.id",
        &[json!(id)],
    )?;
    Ok(Json(json!({"recordings": rows, "confident": sync::CONFIDENT})))
}

/// The recordings whose sound is worked on: the programme and any sound recorded apart.
fn sound_recordings(conn: &rusqlite::Connection, show_id: i64) -> anyhow::Result<Vec<Value>> {
    db::q(
        conn,
        "SELECT a.id, a.file_name, a.rec_start, a.duration, a.space_id, a.session_id, a.inspect_summary, t.code AS type FROM assets a JOIN recording_types t ON t.id=a.type_id
         WHERE a.show_id=? AND t.content IN ('programme','audio') AND a.kind IN ('video','audio') AND IFNULL(a.acodec,'')<>'' AND a.status NOT IN ('duplicate','excluded','replaced') ORDER BY a.rec_start, a.id",
        &[json!(show_id)],
    )
}

/// Each of them with its repaired sound and its voice track, where they have been made.
async fn sound_list(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let outs = outputs_of(&conn, id)?;
    let mut rows = sound_recordings(&conn, id)?;
    for r in rows.iter_mut() {
        for kind in ["soundfix", "voice"] {
            let o = outs.iter().find(|o| s(o, "kind") == kind && o["asset_id"] == r["id"]).cloned().unwrap_or(Value::Null);
            r[kind] = o;
        }
        r["loudness"] = r["inspect_summary"]["lufs"].clone();
        r.as_object_mut().map(|m| m.remove("inspect_summary"));
    }
    let mut keys = std::collections::HashMap::new();
    for r in rows.iter_mut() {
        let sp = i(r, "space_id");
        let key = match keys.get(&sp) {
            Some(k) => k,
            None => keys.entry(sp).or_insert(crate::chains::for_space(&conn, &show, sp)?.key()),
        };
        r["chain_changed"] = json!(r["voice"]["status"] == json!("done") && s(&r["voice"]["detail"]["chain"], "key") != *key);
    }
    Ok(Json(json!({"recordings": rows, "settings": finish::settings(&show)})))
}

/// Queue the repair, or the voice track, of every recording without one (`again`: all;
/// `chain_changed`: the voice tracks made through another chain than the one their
/// space would use now, and those not made).
async fn sound_all(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let what = if s(&body, "what") == "voice" { "voice" } else { "soundfix" };
    let again = body["again"].as_bool().unwrap_or(false);
    let changed = what == "voice" && body["chain_changed"].as_bool().unwrap_or(false);
    let outs = outputs_of(&conn, id)?;
    let mut n = 0;
    for a in sound_recordings(&conn, id)? {
        let had = outs.iter().find(|o| s(o, "kind") == what && o["asset_id"] == a["id"] && s(o, "status") != "failed");
        let stale = changed && had.is_some_and(|o| s(&o["detail"]["chain"], "key") != crate::chains::for_space(&conn, &show, i(&a, "space_id")).map(|ch| ch.key()).unwrap_or_default());
        if had.is_some() && !again && !stale {
            continue;
        }
        let label = if what == "voice" { format!("voice track of {}", s(&a, "file_name")) } else { format!("repair the sound of {}", s(&a, "file_name")) };
        jobs::enqueue(&conn, what, id, i(&a, "id"), None, None, &label)?;
        n += 1;
    }
    Ok(Json(json!({"queued": n})))
}

/// Every session with a space and a time, with where its talk was found and what has
/// been set by hand.
async fn talks_list(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let mut rows = db::q(
        &conn,
        "SELECT id, space_id, external_id, title, speakers, date, start_time, end_time, bounds, cut_start, cut_end, cut_note, slide_blacks, slide_blacks_why FROM sessions
         WHERE show_id=? AND space_id IS NOT NULL AND IFNULL(date,'')<>'' ORDER BY date, start_time, space_id, id",
        &[json!(id)],
    )?;
    for r in rows.iter_mut() {
        r["cut"] = match talks::cut_of(r) {
            Some((a, b, how_a, how_b)) => json!({"start": a, "end": b, "start_edge": how_a, "end_edge": how_b}),
            None => Value::Null,
        };
    }
    let holding = db::q(&conn, "SELECT id FROM graphics WHERE show_id=? AND role='holding'", &[json!(id)])?.len();
    Ok(Json(json!({"sessions": rows, "settings": finish::settings(&show)["talks"], "holding_slides": holding})))
}

async fn talks_find(State(c): S, Path(id): Path<i64>) -> R {
    let job = jobs::enqueue(&c.db(), "talks", id, None, None, Some(id), "find where each talk starts and ends")?;
    Ok(Json(json!({"job": job})))
}

async fn graphics_list(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let rows = db::q(&conn, "SELECT * FROM graphics WHERE show_id=? ORDER BY role, space_id, name, id", &[json!(id)])?;
    Ok(Json(json!({"graphics": rows, "roles": graphics::ROLES.iter().map(|r| json!([r.0, r.1])).collect::<Vec<_>>()})))
}

/// Read a folder of artwork into the show, or a pack of it that came as one .zip file.
async fn graphics_scan(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let given = PathBuf::from(s(&body, "path").trim());
    let role = Some(s(&body, "role")).filter(|r| !r.is_empty());
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let zipped = given.is_file() && given.extension().map(|e| e.to_string_lossy().to_lowercase() == "zip").unwrap_or(false);
        if given.is_file() && !zipped {
            anyhow::bail!("{} is not a folder or a .zip file", given.display());
        }
        let folder = if zipped { graphics::unpacked(&given, &c.data_dir.join("packs").join(id.to_string()))? } else { given.clone() };
        let mut res = graphics::scan(&c.db(), id, &folder, role.as_deref())?;
        if zipped {
            res["unpacked_to"] = json!(folder.to_string_lossy());
        }
        Ok(res)
    })
    .await??;
    Ok(Json(res))
}

/// Put a piece of artwork that another took the place of back into use.
async fn graphics_again(State(c): S, Path(id): Path<i64>) -> R {
    Ok(Json(graphics::again(&c.db(), id)?))
}

/// Set a piece of artwork's role, space or session by hand: it then keeps them when its
/// folder is read again.
async fn graphics_set(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let g = db::must(&conn, "SELECT * FROM graphics WHERE id=?", &[json!(id)], "artwork")?;
    let pick = |k: &str| if body.get(k).is_some() { body[k].clone() } else { g[k].clone() };
    let role = pick("role");
    if !graphics::ROLES.iter().any(|r| Some(r.0) == role.as_str()) {
        return Err(anyhow!("{role} is not a role").into());
    }
    // filed by a person: it is for the session as the session now is
    let (for_title, for_speakers) = match pick("session_id").as_i64().and_then(|sid| db::one(&conn, "SELECT title, speakers FROM sessions WHERE id=?", &[json!(sid)]).ok().flatten()) {
        Some(se) => (se["title"].clone(), se["speakers"].clone()),
        None => (Value::Null, Value::Null),
    };
    db::exec(&conn, "UPDATE graphics SET role=?, space_id=?, session_id=?, note='set by hand', for_title=?, for_speakers=? WHERE id=?", &[role, pick("space_id"), pick("session_id"), for_title, for_speakers, json!(id)])?;
    Ok(Json(db::must(&conn, "SELECT * FROM graphics WHERE id=?", &[json!(id)], "artwork")?))
}

/// A piece of artwork as a picture the page can show: a still as it is, the first frame
/// of a moving one.
async fn graphics_image(State(c): S, Path(id): Path<i64>) -> Response {
    let path = match db::one(&c.db(), "SELECT path FROM graphics WHERE id=?", &[json!(id)]) {
        Ok(Some(g)) => PathBuf::from(s(&g, "path")),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "",
    };
    if !mime.is_empty() {
        return match tokio::fs::read(&path).await {
            Ok(b) => ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "max-age=60")], b).into_response(),
            Err(_) => StatusCode::NOT_FOUND.into_response(),
        };
    }
    let shot = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        let out = crate::tool_cmd("ffmpeg")?.args(["-v", "error", "-i"]).arg(&path).args(["-frames:v", "1", "-vf", "scale=960:-2", "-f", "image2pipe", "-c:v", "mjpeg", "-"]).output()?;
        Ok(out.stdout)
    })
    .await;
    match shot {
        Ok(Ok(b)) if !b.is_empty() => ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "max-age=60")], b).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Queue every recording that has not been placed yet (`again`: all of them).
async fn sync_all(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let again = body["again"].as_bool().unwrap_or(false);
    let mut n = 0;
    for a in sync::candidates(&conn, id)? {
        if !again && a["sync"]["confident"] == json!(true) {
            continue;
        }
        jobs::enqueue(&conn, "sync", id, i(&a, "id"), None, None, &format!("place {} by its sound", s(&a, "file_name")))?;
        n += 1;
    }
    Ok(Json(json!({"queued": n})))
}

// ---------------------------------------------------------------- what is handed on

/// The Deliverables table as a spreadsheet.
async fn status_sheet(State(c): S, Path(id): Path<i64>) -> Result<Response, crate::api::E> {
    let (bytes, name) = {
        let conn = c.db();
        let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
        (handoff::status_sheet(&conn, id)?, format!("{} status {}.xlsx", crate::scheme::slug(&s(&show, "name")), chrono::Local::now().format("%Y-%m-%d")))
    };
    Ok(([(header::CONTENT_TYPE, "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))], bytes).into_response())
}

/// Every session with its editor's folder and its Resolve timeline, and the settings
/// behind them.
async fn handoff_list(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let outs = db::q(&conn, "SELECT * FROM outputs WHERE show_id=? AND kind IN ('handoff','resolve','backup') ORDER BY id", &[json!(id)])?;
    let recs = crate::board::recordings(&conn, id)?;
    let mut sessions = Vec::new();
    for se in db::q(&conn, "SELECT * FROM sessions WHERE show_id=? AND space_id IS NOT NULL AND date<>'' ORDER BY date, start_time, space_id, id", &[json!(id)])? {
        let of = |kind: &str| outs.iter().rev().find(|o| s(o, "kind") == kind && o["session_id"] == se["id"]).cloned().unwrap_or(Value::Null);
        sessions.push(json!({"id": se["id"], "title": se["title"], "speakers": se["speakers"], "date": se["date"], "start_time": se["start_time"], "end_time": se["end_time"], "space_id": se["space_id"],
                             "name": timeline::name_of(&conn, &se), "talk": talks::cut_of(&se).is_some(), "programme": !crate::board::of_session(&recs, &se, "programme").is_empty(),
                             "handoff": of("handoff"), "resolve": of("resolve")}));
    }
    let opt = finish::section(&show, "resolve");
    let py = resolve::python(&opt);
    // what the detectors found on this job, by kind, and whether a person has looked at one of each
    let seen = finish::section(&show, "handoff")["seen"].clone();
    let kinds: Vec<Value> = db::q(&conn, "SELECT e.check_id, COUNT(*) AS n, COUNT(DISTINCT e.asset_id) AS files FROM events e JOIN assets a ON a.id=e.asset_id WHERE a.show_id=? AND e.confidence<>'low' AND a.status NOT IN ('duplicate','excluded','replaced') GROUP BY e.check_id ORDER BY n DESC", &[json!(id)])?
        .into_iter()
        .map(|k| {
            let check = s(&k, "check_id");
            let known = crate::inspect::CHECKS.iter().find(|c| c.id == check);
            json!({"id": check, "name": known.map(|c| c.name).unwrap_or(check.as_str()), "help": known.map(|c| c.help).unwrap_or(""), "n": k["n"], "files": k["files"],
                   "seen": seen.as_array().into_iter().flatten().any(|v| v.as_str() == Some(check.as_str()))})
        })
        .collect();
    Ok(Json(json!({
        "sessions": sessions,
        "kinds": kinds,
        "backup": outs.iter().rev().find(|o| s(o, "kind") == "backup").cloned().unwrap_or(Value::Null),
        "settings": {"handoff": finish::section(&show, "handoff"), "backup": finish::section(&show, "backup"), "resolve": opt, "deliver": finish::section(&show, "deliver"), "finalcut": finish::section(&show, "finalcut")},
        "defaults": {"handoff": finish::defaults()["handoff"], "backup": finish::defaults()["backup"], "resolve": finish::defaults()["resolve"], "deliver": finish::defaults()["deliver"], "finalcut": finish::defaults()["finalcut"]},
        // what went to Final Cut last, newest first (without what each recording was then)
        "finalcut": db::q(&conn, "SELECT id, session_id, label, path, status, error, detail, at FROM outputs WHERE show_id=? AND kind='finalcut' ORDER BY id DESC LIMIT 12", &[json!(id)])?
            .into_iter().map(|mut o| { if let Some(d) = o["detail"].as_object_mut() { d.remove("state"); } o }).collect::<Vec<_>>(),
        "finalcut_waiting": db::one(&conn, "SELECT COUNT(*) AS n FROM jobs WHERE show_id=? AND kind LIKE 'finalcut%' AND status IN ('queued','running')", &[json!(id)])?.and_then(|r| i(&r, "n")).unwrap_or(0),
        // what Final Cut has not been sent: new recordings, and ones it has that have changed since
        "finalcut_todo": crate::finalcut::clips_update(&conn, &show, false).map(|u| json!({"new": u.new, "held": u.held, "inspecting": u.inspecting})).unwrap_or(Value::Null),
        "python": py.as_ref().map(|p| json!({"path": p.program.to_string_lossy(), "own": p.own})),
        "days": db::show_dates(&show).iter().enumerate().map(|(k, d)| json!({"day": format!("Day {}", k + 1), "date": d})).collect::<Vec<_>>(),
        "work_root": storage::work_root(&conn, &show)?.map(|p| p.to_string_lossy().to_string()),
    })))
}

/// The sessions a request names, or every one with a programme recording that has not
/// had this made yet.
fn sessions_for(conn: &rusqlite::Connection, show_id: i64, body: &Value, kind: &str) -> anyhow::Result<Vec<Value>> {
    let named: Option<Vec<i64>> = body["session_ids"].as_array().map(|a| a.iter().filter_map(|v| v.as_i64()).collect());
    let again = body["again"].as_bool().unwrap_or(false);
    let made = db::q(conn, "SELECT session_id, status FROM outputs WHERE show_id=? AND kind=?", &[json!(show_id), json!(kind)])?;
    let recs = crate::board::recordings(conn, show_id)?;
    let mut out = Vec::new();
    for se in db::q(conn, "SELECT * FROM sessions WHERE show_id=? AND space_id IS NOT NULL AND date<>'' ORDER BY date, start_time, id", &[json!(show_id)])? {
        let sid = i(&se, "id").unwrap_or(0);
        match &named {
            Some(ids) => {
                if !ids.contains(&sid) {
                    continue;
                }
            }
            None => {
                let done = made.iter().any(|m| m["session_id"].as_i64() == Some(sid) && matches!(s(m, "status").as_str(), "done" | "queued" | "running"));
                // "every session" leaves out one that was cancelled or not to be recorded: it can still be asked for by name
                if crate::board::of_session(&recs, &se, "programme").is_empty() || (done && !again) || crate::changes::off(&se).is_some() {
                    continue;
                }
            }
        }
        out.push(se);
    }
    Ok(out)
}

async fn handoff_queue(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let list = sessions_for(&conn, id, &body, "handoff")?;
    for se in &list {
        handoff::queue(&conn, id, se)?;
    }
    Ok(Json(json!({"queued": list.len()})))
}

/// Send Final Cut what it has not been told now; `changes`: and the recordings it has
/// that have changed since (it asks whether to replace them); `again`: everything, as to
/// a library made afresh.
/// What a project of the show should hold, for Wyvern's panel in Premiere Pro.
async fn premiere_wanted(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    Ok(Json(crate::premiere::wanted(&conn, &show)?))
}

#[derive(serde::Deserialize)]
struct Seen {
    session: i64,
    from: String,
    to: String,
}

/// A session's Premiere XML as the editor's computer sees the storage.
async fn premiere_timeline(State(c): S, Path(id): Path<i64>, axum::extract::Query(q): axum::extract::Query<Seen>) -> Result<Response, crate::api::E> {
    let (_, text) = crate::premiere::timeline_as_seen(&c.db(), id, q.session, &q.from, &q.to)?;
    Ok(([(header::CONTENT_TYPE, "application/xml; charset=utf-8")], text).into_response())
}

/// The panel itself, to be opened on the computer with Premiere (it installs it).
async fn premiere_panel() -> Result<Response, crate::api::E> {
    let bytes = crate::premiere::ccx()?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream"), (header::CONTENT_DISPOSITION, "attachment; filename=\"wyvern.ccx\"")], bytes).into_response())
}

async fn finalcut_queue(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    db::must(&conn, "SELECT id FROM shows WHERE id=?", &[json!(id)], "show")?;
    if body["again"] == json!(true) {
        crate::finalcut::forget(&conn, id)?;
    }
    let job = crate::finalcut::queue_now(&conn, id, body["changes"] == json!(true))?;
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let timelines = crate::finalcut::catch_up(&conn, &c.data_dir, &show)?;
    Ok(Json(json!({"queued": 1, "job": job, "timelines": timelines})))
}

async fn resolve_queue(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let list = sessions_for(&conn, id, &body, "resolve")?;
    for se in &list {
        resolve::queue(&conn, id, se)?;
    }
    Ok(Json(json!({"queued": list.len()})))
}

async fn backup_queue(State(c): S, Path(id): Path<i64>) -> R {
    let job = jobs::enqueue(&c.db(), "backup", id, None, None, None, "one copy of every recording, by session")?;
    Ok(Json(json!({"job": job})))
}

/// What waits for each final day of the one-copy folder: the dry run. Changes nothing.
async fn backup_waiting(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    Ok(Json(onecopy::waiting(&conn, &show)?))
}

fn day_index(conn: &rusqlite::Connection, show: &Value, day: &str) -> anyhow::Result<i64> {
    onecopy::day_names(conn, show)?.iter().position(|d| d == day).map(|k| k as i64).ok_or_else(|| anyhow!("{day} is not a day of this show's one-copy folder"))
}

/// Add to a final day what has come in since. This is the person's say-so, and it is
/// for what they were shown: the request names how many files the dry run gave.
async fn backup_add(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let day = s(&body, "day");
    let wait = onecopy::waiting(&conn, &show)?;
    let n = wait["days"].as_array().into_iter().flatten().find(|d| s(d, "day") == day).and_then(|d| d["files"].as_i64()).unwrap_or(0);
    if n == 0 {
        return Err(anyhow!("nothing waits to be added to {day}").into());
    }
    if body["files"].as_i64() != Some(n) {
        return Err(anyhow!("{n} files wait for {day} now, which is not what was shown: look again before adding").into());
    }
    let job = jobs::enqueue(&conn, "backup_add", id, None, None, Some(day_index(&conn, &show, &day)?), &format!("{n} late file{} added to {day}", if n == 1 { "" } else { "s" }))?;
    Ok(Json(json!({"job": job, "files": n})))
}

/// Prove a day of the one-copy folder, or all of it. Changes nothing in it.
async fn backup_verify(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let day = s(&body, "day");
    let idx = if day.is_empty() { None } else { Some(day_index(&conn, &show, &day)?) };
    let job = jobs::enqueue(&conn, "backup_verify", id, None, None, idx, &if day.is_empty() { "the one-copy folder proved".to_string() } else { format!("{day} of the one-copy folder proved") })?;
    Ok(Json(json!({"job": job})))
}

/// Mark a day of the one-copy folder final, or no longer final. Only a day that has
/// been proved can be marked final.
async fn backup_final(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let (day, on) = (s(&body, "day"), body["final"] != json!(false));
    let opt = finish::section(&show, "backup");
    let mut finals: Vec<String> = opt["final_days"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(String::from)).collect();
    if on {
        let proved = db::one(&conn, "SELECT detail FROM outputs WHERE show_id=? AND kind='backup' AND label=''", &[json!(id)])?.map(|o| o["detail"]["days"][&day].clone()).unwrap_or(Value::Null);
        if proved["ok"] != json!(true) {
            return Err(anyhow!("{day} has not been proved{}. Prove it first: a day is handed over as final only when everything matches.", if proved.is_null() { String::new() } else { format!(" ({})", s(&proved, "words")) }).into());
        }
        if !finals.contains(&day) {
            finals.push(day.clone());
            finals.sort();
        }
    } else {
        finals.retain(|d| *d != day);
    }
    finish::save(&conn, id, &json!({"backup": {"folder": s(&opt, "folder"), "final_days": finals}}))?;
    Ok(Json(json!({"final_days": finals})))
}

/// The drives a show's copies go out to: whether each is there, how it is plugged in,
/// and what was last sent to it. Reads nothing from the drives but whether their
/// folder is there.
async fn deliver_state(State(c): S, Path(id): Path<i64>) -> R {
    let (show, outs, ups) = {
        let conn = c.db();
        let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
        let outs = db::q(&conn, "SELECT o.*, j.status AS job_status, j.progress AS job_progress, j.message AS job_message FROM outputs o LEFT JOIN jobs j ON j.kind='push' AND j.ref_id=o.id AND j.status IN ('queued','running') WHERE o.show_id=? AND o.kind='push' ORDER BY o.id", &[json!(id)])?;
        // updates made for drives that have left: what each carried is a count here, the list stays in the row
        let mut ups = db::q(&conn, "SELECT o.*, j.status AS job_status, j.progress AS job_progress, j.message AS job_message FROM outputs o LEFT JOIN jobs j ON j.kind='update' AND j.ref_id=o.id AND j.status IN ('queued','running') WHERE o.show_id=? AND o.kind='update' ORDER BY o.id", &[json!(id)])?;
        for u in ups.iter_mut() {
            if let Some(d) = u["detail"].as_object_mut() {
                d.remove("files");
            }
        }
        (show, outs, ups)
    };
    Ok(Json(tokio::task::spawn_blocking(move || {
        let drives: Vec<Value> = push::drives(&show)
            .iter()
            .map(|d| {
                let (name, path) = (s(d, "name"), s(d, "path").trim().to_string());
                let there = !path.is_empty() && PathBuf::from(&path).is_dir();
                json!({"name": name, "path": path, "what": d["what"], "there": there, "link": if there { push::link_of(std::path::Path::new(&path)) } else { None },
                       "sent": outs.iter().filter(|o| s(&o["detail"], "drive") == name).cloned().collect::<Vec<_>>(),
                       "updates": ups.iter().filter(|o| s(&o["detail"], "drive") == name).cloned().collect::<Vec<_>>()})
            })
            .collect();
        json!({"drives": drives, "settings": finish::section(&show, "deliver"), "power": push::power()})
    })
    .await?))
}

fn whats(drive: &Value, body: &Value) -> Vec<String> {
    match body["what"].as_str() {
        Some(w) => vec![w.to_string()],
        None => drive["what"].as_array().map(|a| a.iter().filter_map(|w| w.as_str().map(String::from)).collect()).unwrap_or_else(|| vec!["backup".into(), "handoff".into()]),
    }
}

/// Queue a copy out to one drive: what it lacks of the one-copy folder, of the editor's
/// folders, or of both.
async fn deliver_send(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let name = s(&body, "drive");
    let drive = push::drives(&show).into_iter().find(|d| s(d, "name") == name).ok_or_else(|| anyhow!("there is no drive named {name} in this show's copies out"))?;
    let mut queued = Vec::new();
    for w in whats(&drive, &body) {
        // what has not been made yet is not something to send
        if push::source(&conn, &show, &w).map(|p| p.is_dir()).unwrap_or(false) {
            queued.push(push::queue(&conn, &show, &name, &w)?);
        }
    }
    Ok(Json(json!({"queued": queued.len()})))
}

/// Queue an update for a drive that has left: a zip of everything made or changed since
/// the last copy to it ended, for each thing the drive takes that has such a record.
async fn deliver_update(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let name = s(&body, "drive");
    let drive = push::drives(&show).into_iter().find(|d| s(d, "name") == name).ok_or_else(|| anyhow!("there is no drive named {name} in this show's copies out"))?;
    let mut queued = Vec::new();
    let mut why = Vec::new();
    for w in whats(&drive, &body) {
        if !push::source(&conn, &show, &w).map(|p| p.is_dir()).unwrap_or(false) {
            continue;
        }
        match crate::held::queue(&conn, &c.data_dir, &show, &name, &w) {
            Ok(o) => queued.push(o),
            Err(e) => why.push(e.to_string()),
        }
    }
    if queued.is_empty() {
        return Err(anyhow!("{}", why.first().cloned().unwrap_or_else(|| "nothing has been made that this drive takes".into())).into());
    }
    Ok(Json(json!({"queued": queued.len()})))
}

/// Note where an update went and by what route: kept with what it carried.
async fn output_sent(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    Ok(Json(crate::held::sent(&c.db(), id, &body)?))
}

/// Where the copies on one drive stand, day by day: complete, not started, or how much
/// is still to go and about how long that takes. Writes nothing anywhere.
async fn deliver_check(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let plans = {
        let conn = c.db();
        let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
        let name = s(&body, "drive");
        let drive = push::drives(&show).into_iter().find(|d| s(d, "name") == name).ok_or_else(|| anyhow!("there is no drive named {name} in this show's copies out"))?;
        let mut plans = Vec::new();
        for w in whats(&drive, &body) {
            let src = push::source(&conn, &show, &w)?;
            let rate = db::one(&conn, "SELECT detail FROM outputs WHERE show_id=? AND kind='push' AND label=?", &[json!(id), json!(format!("{w} > {name}"))])?.and_then(|o| o["detail"]["rate"].as_f64()).unwrap_or(0.0);
            plans.push((w, push::dest(&drive, &src), src, rate));
        }
        plans
    };
    Ok(Json(tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let mut out = Vec::new();
        for (what, dst, src, measured) in plans {
            let home = dst.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            let mut v = if !home.is_dir() {
                json!({"state": "the drive is not there", "dst": dst.to_string_lossy()})
            } else if !src.is_dir() {
                json!({"state": "nothing made yet", "dst": dst.to_string_lossy()})
            } else {
                // a rate measured on this drive, or what its link allows at best if that is slow
                let link = push::link_of(&home);
                let rate = if measured > 0.0 { measured } else { link.as_ref().and_then(|l| l["bps"].as_f64()).filter(|b| *b > 0.0 && *b <= 480e6).map(|_| 35e6).unwrap_or(0.0) };
                let mut v = push::survey(&src, &dst, rate)?;
                v["rate"] = json!(rate);
                v["rate_measured"] = json!(measured > 0.0);
                v["link"] = link.unwrap_or(Value::Null);
                if let Some(free) = push::free_bytes(&home) {
                    v["free"] = json!(free);
                    v["fits"] = json!(push::too_big(v["to_go_bytes"].as_u64().unwrap_or(0), free, "the drive").is_none());
                }
                v
            };
            v["what"] = json!(what);
            out.push(v);
        }
        Ok(json!({"checks": out}))
    })
    .await??))
}

/// What has to leave tonight, in the order it has to be ready: the one copy of every
/// recording first, then the editor's folders. Each goes to the drives as it is ready,
/// if copies start by themselves. Nothing else is started: the rest can wait.
async fn deliver_tonight(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let job = jobs::enqueue(&conn, "backup", id, None, None, None, "one copy of every recording, by session")?;
    let list = sessions_for(&conn, id, &json!({}), "handoff")?;
    for se in &list {
        handoff::queue(&conn, id, se)?;
    }
    let waiting: i64 = onecopy::waiting(&conn, &show).ok().map(|w| w["days"].as_array().into_iter().flatten().filter_map(|d| d["files"].as_i64()).sum()).unwrap_or(0);
    Ok(Json(json!({"backup_job": job, "folders": list.len(), "waiting": waiting, "auto": finish::section(&show, "deliver")["auto"] == json!(true), "drives": push::drives(&show).len()})))
}

/// Ask Resolve what it is and what it has open. Changes nothing in Resolve.
/// Read one session's timeline back from Resolve against what would be asked for.
async fn resolve_check(State(c): S, Path(id): Path<i64>) -> R {
    let (show, session) = {
        let conn = c.db();
        let session = db::must(&conn, "SELECT * FROM sessions WHERE id=?", &[json!(id)], "session")?;
        (db::must(&conn, "SELECT * FROM shows WHERE id=?", &[session["show_id"].clone()], "show")?, session)
    };
    let ctx = c.clone();
    Ok(Json(tokio::task::spawn_blocking(move || resolve::check(&ctx, &show, &session)).await??))
}

async fn resolve_marks(State(c): S, Path(id): Path<i64>) -> R {
    let show = db::must(&c.db(), "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let ctx = c.clone();
    Ok(Json(tokio::task::spawn_blocking(move || resolve::marks(&ctx, &show)).await??))
}

async fn resolve_grades(State(c): S, Path(id): Path<i64>) -> R {
    let show = db::must(&c.db(), "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let ctx = c.clone();
    Ok(Json(tokio::task::spawn_blocking(move || resolve::regrade(&ctx, &show)).await??))
}

async fn resolve_status(State(c): S, Path(id): Path<i64>) -> R {
    let show = db::must(&c.db(), "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let ctx = c.clone();
    Ok(Json(tokio::task::spawn_blocking(move || resolve::status(&ctx, &show)).await??))
}

/// A text file of a folder that was made: its notes, or one of its timelines.
async fn output_text(State(c): S, Path(id): Path<i64>, Query(q): Query<HashMap<String, String>>) -> Result<Response, crate::api::E> {
    let row = db::must(&c.db(), "SELECT * FROM outputs WHERE id=?", &[json!(id)], "output")?;
    let name = q.get("name").cloned().unwrap_or_default();
    let listed = row["detail"]["files"].as_array().map(|a| a.iter().any(|f| f.as_str() == Some(name.as_str()))).unwrap_or(false);
    if !listed {
        return Err(anyhow!("{name} is not one of this folder's files").into());
    }
    let text = std::fs::read_to_string(PathBuf::from(s(&row, "path")).join(&name)).map_err(|e| anyhow!("{name}: {e}"))?;
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response())
}

// ---------------------------------------------------------------- reports

/// The reports made for a show, the days there is something for, and whether this
/// computer can print one to a PDF.
async fn reports_list(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let set = finish::section(&show, "reports");
    let made = db::q(
        &conn,
        "SELECT o.id, o.label, o.status, o.error, o.detail, o.at, j.progress, j.message, j.status job_status FROM outputs o
         LEFT JOIN jobs j ON j.id=(SELECT MAX(id) FROM jobs WHERE kind='report' AND ref_id=o.id AND status IN ('queued','running'))
         WHERE o.show_id=? AND o.kind='report' ORDER BY o.id DESC",
        &[json!(id)],
    )?;
    // the show's own days, and any other on which something was recorded
    let mut days = db::show_dates(&show);
    for r in db::q(&conn, "SELECT DISTINCT substr(rec_start,1,10) d FROM assets WHERE show_id=? AND rec_start IS NOT NULL AND kind IN ('video','audio') AND status NOT IN ('duplicate','replaced')", &[json!(id)])? {
        let d = s(&r, "d");
        if d.len() == 10 && !days.contains(&d) {
            days.push(d);
        }
    }
    days.sort();
    let with = report::browser(&s(&set, "browser"));
    let folder = storage::work_root(&conn, &show)?.map(|r| r.join(s(&set, "folder")).to_string_lossy().to_string());
    Ok(Json(json!({
        "reports": made, "settings": set, "days": days, "folder": folder,
        "pdf_with": with.map(|b| b.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
        "kinds": report::KINDS.iter().map(|k| json!({"id": k.0, "name": k.1})).collect::<Vec<_>>(),
        "levels": report::LEVELS.iter().map(|k| json!({"id": k.0, "name": k.1})).collect::<Vec<_>>(),
    })))
}

/// Make a report: what it holds and the order it is in are in the body.
async fn reports_make(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let o = report::opts(&body)?;
    let out = report::queue(&c.db(), id, &o)?;
    Ok(Json(json!({"id": out, "title": o.title})))
}

/// The headings and counts a report would have, without making it.
async fn reports_outline(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let o = report::opts(&body)?;
    let r = report::collect(&c.db(), id, &o)?;
    Ok(Json(report::outline(&r)))
}

async fn report_remove(State(c): S, Path(id): Path<i64>) -> R {
    report::remove(&c.db(), id)?;
    Ok(Json(json!({"ok": true})))
}

/// A report's page, its PDF, or its table.
async fn report_file(State(c): S, Path((id, what)): Path<(i64, String)>, headers: HeaderMap) -> Response {
    if !matches!(what.as_str(), "html" | "pdf" | "csv") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = match db::one(&c.db(), "SELECT detail FROM outputs WHERE id=? AND kind='report' AND status='done'", &[json!(id)]) {
        Ok(Some(o)) => PathBuf::from(s(&o["detail"]["files"], &what)),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    if path.as_os_str().is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut res = serve(path.clone(), &headers).await;
    if what == "csv" && res.status().is_success() {
        let name: String = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default().chars().map(|ch| if ch.is_ascii() && ch != '"' && ch != '\\' { ch } else { '_' }).collect();
        res.headers_mut().insert(header::CONTENT_TYPE, header::HeaderValue::from_static("text/csv; charset=utf-8"));
        if let Ok(v) = header::HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
            res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
        }
    }
    res
}

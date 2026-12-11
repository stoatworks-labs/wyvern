//! HTTP API for finishing.

use crate::api::{R, S};
use crate::db::{self, i, s};
use crate::{finish, jobs, sync, Ctx};
use anyhow::anyhow;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

pub fn routes() -> Router<Arc<Ctx>> {
    Router::new()
        .route("/api/shows/{id}/finish", get(settings).put(save))
        .route("/api/shows/{id}/finish/boxes", post(boxes))
        .route("/api/shows/{id}/finish/sync", get(sync_list).post(sync_all))
        .route("/api/shows/{id}/finish/sound", get(sound_list).post(sound_all))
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
    Ok(Json(json!({"settings": finish::save(&c.db(), id, &body)?})))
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
         WHERE a.show_id=? AND t.content IN ('camera','slides') AND a.kind IN ('video','audio') AND a.status NOT IN ('duplicate','excluded') ORDER BY a.rec_start, a.id",
        &[json!(id)],
    )?;
    Ok(Json(json!({"recordings": rows, "confident": sync::CONFIDENT})))
}

/// The recordings whose sound is worked on: the programme and any sound recorded apart.
fn sound_recordings(conn: &rusqlite::Connection, show_id: i64) -> anyhow::Result<Vec<Value>> {
    db::q(
        conn,
        "SELECT a.id, a.file_name, a.rec_start, a.duration, a.space_id, a.session_id, a.inspect_summary, t.code AS type FROM assets a JOIN recording_types t ON t.id=a.type_id
         WHERE a.show_id=? AND t.content IN ('programme','audio') AND a.kind IN ('video','audio') AND IFNULL(a.acodec,'')<>'' AND a.status NOT IN ('duplicate','excluded') ORDER BY a.rec_start, a.id",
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
    Ok(Json(json!({"recordings": rows, "settings": finish::settings(&show)})))
}

/// Queue the repair, or the voice track, of every recording without one (`again`: all).
async fn sound_all(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let what = if s(&body, "what") == "voice" { "voice" } else { "soundfix" };
    let again = body["again"].as_bool().unwrap_or(false);
    let outs = outputs_of(&conn, id)?;
    let mut n = 0;
    for a in sound_recordings(&conn, id)? {
        let have = outs.iter().any(|o| s(o, "kind") == what && o["asset_id"] == a["id"] && s(o, "status") != "failed");
        if have && !again {
            continue;
        }
        let label = if what == "voice" { format!("voice track of {}", s(&a, "file_name")) } else { format!("repair the sound of {}", s(&a, "file_name")) };
        jobs::enqueue(&conn, what, id, i(&a, "id"), None, None, &label)?;
        n += 1;
    }
    Ok(Json(json!({"queued": n})))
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

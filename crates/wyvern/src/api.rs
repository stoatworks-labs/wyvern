//! HTTP API and the embedded browser UI.

use crate::db::{self, i, s};
use crate::{csvimport, inspect, jobs, scheme, sort, storage, Ctx};
use anyhow::anyhow;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

pub type S = State<Arc<Ctx>>;
pub type R = Result<Json<Value>, E>;

pub struct E(anyhow::Error);

impl IntoResponse for E {
    fn into_response(self) -> Response {
        (StatusCode::BAD_REQUEST, Json(json!({"error": self.0.to_string()}))).into_response()
    }
}

impl<T: Into<anyhow::Error>> From<T> for E {
    fn from(e: T) -> Self {
        E(e.into())
    }
}

pub fn router(ctx: Arc<Ctx>) -> Router {
    // The UI is compiled in; WYVERN_STATIC=<dir> serves it from disk instead, for UI work.
    let file = |name: &'static str, body: &'static str, mime: &'static str| {
        move || async move {
            let live = std::env::var_os("WYVERN_STATIC").and_then(|d| std::fs::read_to_string(PathBuf::from(d).join(name)).ok());
            ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "no-cache")], live.unwrap_or_else(|| body.to_string()))
        }
    };
    Router::new()
        .route("/", get(file("index.html", include_str!("../static/index.html"), "text/html; charset=utf-8")))
        .route("/app.js", get(file("app.js", include_str!("../static/app.js"), "text/javascript; charset=utf-8")))
        .route("/finish.js", get(file("finish.js", include_str!("../static/finish.js"), "text/javascript; charset=utf-8")))
        .route("/manage.js", get(file("manage.js", include_str!("../static/manage.js"), "text/javascript; charset=utf-8")))
        .route("/recorders.js", get(file("recorders.js", include_str!("../static/recorders.js"), "text/javascript; charset=utf-8")))
        .route("/inputs.js", get(file("inputs.js", include_str!("../static/inputs.js"), "text/javascript; charset=utf-8")))
        .route("/favicon.png", get(|| async { ([(header::CONTENT_TYPE, "image/png")], &include_bytes!("../static/favicon.png")[..]) }))
        .route("/mark.png", get(|| async { ([(header::CONTENT_TYPE, "image/png")], &include_bytes!("../static/mark.png")[..]) }))
        .route("/style.css", get(file("style.css", include_str!("../static/style.css"), "text/css; charset=utf-8")))
        .route("/healthz", get(|| async { Json(json!({"ok": true, "version": env!("CARGO_PKG_VERSION")})) }))
        .route("/api/meta", get(meta))
        .route("/api/fs", get(browse))
        .route("/api/checks", get(|| async { Json(inspect::catalogue()) }))
        .route("/api/sessions/{id}/change", post(session_change))
        .route("/api/t/{table}", get(t_list).post(t_create))
        .route("/api/t/{table}/{id}", put(t_update).delete(t_delete))
        .route("/api/shows/{id}/summary", get(summary))
        .route("/api/shows/{id}/storage", get(show_storage))
        .route("/api/shows/{id}/scheme", get(scheme_preview))
        .route("/api/shows/{id}/import/preview", post(import_preview))
        .route("/api/shows/{id}/import/commit", post(import_commit))
        .route("/api/shows/{id}/offloads", post(offload_create))
        .route("/api/offloads/{id}/start", post(offload_start))
        .route("/api/shows/{id}/assets", get(assets))
        .route("/api/shows/{id}/recordings.csv", get(recordings_csv))
        .route("/api/assets/{id}", get(asset_detail))
        .route("/api/assets/update", post(assets_update))
        .route("/api/assets/action", post(assets_action))
        .route("/api/rules/catalogue", get(|| async { Json(crate::rules::catalogue()) }))
        .route("/api/shows/{id}/rules/try", post(rules_try))
        .route("/api/shows/{id}/rules/apply", post(rules_apply))
        .route("/api/shows/{id}/jobs", get(jobs_list))
        .route("/api/shows/{id}/jobs/clear", post(jobs_clear))
        .route("/api/jobs/{id}/cancel", post(job_cancel))
        .route("/api/snapshot/{asset}/{name}", get(snapshot))
        .merge(crate::deckapi::routes())
        .merge(crate::colourapi::routes())
        .merge(crate::chainsapi::routes())
        .merge(crate::finishapi::routes())
        .merge(crate::split::routes())
        .merge(crate::offshoot::routes())
        .merge(crate::station::routes())
        .merge(crate::recorders::routes())
        .merge(crate::inputs::routes())
        .layer(axum::extract::DefaultBodyLimit::max(64 << 20))
        .with_state(ctx)
}

// ---------------------------------------------------------------- environment

static MEDIA_ROOTS: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();

/// Folders whose folders are the drives and cards to offload from: --media-root or
/// WYVERN_MEDIA_ROOTS, for a container that has its card readers mounted somewhere of
/// its own. Empty means the system's usual places.
pub fn set_media_roots(roots: Vec<PathBuf>) {
    let _ = MEDIA_ROOTS.set(roots);
}

pub fn media_roots() -> Vec<PathBuf> {
    match MEDIA_ROOTS.get() {
        Some(r) if !r.is_empty() => r.clone(),
        _ => (if cfg!(target_os = "macos") { &["/Volumes"][..] } else { &["/media", "/mnt", "/run/media"][..] }).iter().map(PathBuf::from).collect(),
    }
}

fn volumes() -> Vec<Value> {
    let mut out = Vec::new();
    for r in media_roots() {
        if let Ok(rd) = std::fs::read_dir(r) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if e.path().is_dir() && !name.starts_with('.') {
                    out.push(json!({"name": name, "path": e.path().to_string_lossy()}));
                }
            }
        }
    }
    out
}

async fn meta() -> R {
    let v = tokio::task::spawn_blocking(|| {
        let remotes: Vec<String> = crate::tool_cmd("rclone")
            .ok()
            .and_then(|mut c| c.arg("listremotes").output().ok())
            .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
            .unwrap_or_default();
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "tools": {
                "ffmpeg": crate::tool("ffmpeg").is_some(),
                "ffprobe": crate::tool("ffprobe").is_some(),
                "rclone": crate::tool("rclone").is_some(),
            },
            "volumes": volumes(),
            "remotes": remotes,
            "home": dirs::home_dir().map(|h| h.to_string_lossy().to_string()),
        })
    })
    .await?;
    Ok(Json(v))
}

/// Folders under a path, for the folder picker.
async fn browse(Query(q): Query<HashMap<String, String>>) -> R {
    // With media roots set (a container), the picker starts at the first of them rather
    // than at a home folder that holds nothing of the show's.
    let start = MEDIA_ROOTS.get().and_then(|r| r.first().cloned()).or_else(dirs::home_dir);
    let path = q.get("path").filter(|p| !p.is_empty()).map(PathBuf::from).or(start).unwrap_or_else(|| "/".into());
    let mut dirs_ = Vec::new();
    let mut files = 0;
    for e in std::fs::read_dir(&path).map_err(|e| anyhow!("cannot open {}: {e}", path.display()))?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if e.path().is_dir() {
            dirs_.push(json!({"name": name, "path": e.path().to_string_lossy()}));
        } else {
            files += 1;
        }
    }
    dirs_.sort_by_key(|d| d["name"].as_str().unwrap_or("").to_lowercase());
    Ok(Json(json!({
        "path": path.to_string_lossy(),
        "parent": path.parent().map(|p| p.to_string_lossy().to_string()),
        "dirs": dirs_, "files": files, "volumes": volumes(),
    })))
}

// ---------------------------------------------------------------- generic tables

async fn t_list(State(c): S, Path(table): Path<String>, Query(q): Query<HashMap<String, String>>) -> R {
    let t = db::table(&table)?;
    let conn = c.db();
    let rows = match (t.by_show, q.get("show_id").and_then(|x| x.parse::<i64>().ok())) {
        (true, Some(id)) => db::q(&conn, &format!("SELECT * FROM {} WHERE show_id=? ORDER BY {}", t.name, t.order), &[json!(id)])?,
        (true, None) => return Err(anyhow!("show_id is required").into()),
        _ => db::q(&conn, &format!("SELECT * FROM {} ORDER BY {}", t.name, t.order), &[])?,
    };
    Ok(Json(Value::Array(rows)))
}

/// A change on the day to a session: a speaker swapped, a session moved, a session
/// cancelled, or one of those undone. Kept as a change, with how the schedule had it.
async fn session_change(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    Ok(Json(crate::changes::apply(&c.db(), id, &body)?))
}

/// Keep recordings filed in step with whatever they are named after.
fn after_change(conn: &rusqlite::Connection, table: &str, show_id: Option<i64>) -> anyhow::Result<()> {
    if let (true, Some(id)) = (matches!(table, "shows" | "spaces" | "sessions" | "recording_types" | "inputs"), show_id) {
        scheme::refresh_show(conn, id)?;
    }
    Ok(())
}

async fn t_create(State(c): S, Path(table): Path<String>, Json(mut body): Json<Value>) -> R {
    let t = db::table(&table)?;
    if matches!(table.as_str(), "offloads" | "intakes" | "decks" | "luts") {
        return Err(anyhow!("{table} are started from their own page").into());
    }
    let conn = c.db();
    if table == "shows" {
        let name = s(&body, "name");
        if name.trim().is_empty() {
            return Err(anyhow!("a show needs a name").into());
        }
        if s(&body, "folder_name").trim().is_empty() {
            body["folder_name"] = json!(scheme::slug(&name));
        }
        if body.get("standard_id").map(|v| v.is_null()).unwrap_or(true) {
            body["standard_id"] = db::one(&conn, "SELECT id FROM storage_standards WHERE copies=2 AND verify='checksum' LIMIT 1", &[])?
                .map(|r| r["id"].clone())
                .unwrap_or(Value::Null);
        }
    }
    if table == "ingest_rules" && s(&body, "name").trim().is_empty() {
        return Err(anyhow!("a filter needs a name").into());
    }
    if table == "sound_chains" {
        if s(&body, "name").trim().is_empty() {
            return Err(anyhow!("a sound chain needs a name").into());
        }
        body["steps"] = json!(crate::chains::check(&body)?);
    }
    if table == "recorders" {
        crate::recorders::valid(&conn, &body)?;
    }
    if table == "inputs" {
        crate::inputs::valid(&conn, &body)?;
    }
    let id = db::insert_row(&conn, t, &body)?;
    if table == "shows" {
        db::seed_show(&conn, id)?;
    }
    after_change(&conn, &table, i(&body, "show_id"))?;
    Ok(Json(db::must(&conn, &format!("SELECT * FROM {} WHERE id=?", t.name), &[json!(id)], "row")?))
}

async fn t_update(State(c): S, Path((table, id)): Path<(String, i64)>, Json(mut body): Json<Value>) -> R {
    let t = db::table(&table)?;
    let conn = c.db();
    if table == "sound_chains" {
        if body.get("name").is_some() && s(&body, "name").trim().is_empty() {
            return Err(anyhow!("a sound chain needs a name").into());
        }
        if body.get("steps").is_some() {
            body["steps"] = json!(crate::chains::check(&body)?);
        } else {
            crate::chains::check(&body)?;
        }
    }
    if table == "shows" && body.get("folder_name").is_some() {
        let old = db::must(&conn, "SELECT folder_name FROM shows WHERE id=?", &[json!(id)], "show")?;
        let copied = db::one(&conn, "SELECT 1 x FROM asset_copies c JOIN assets a ON a.id=c.asset_id WHERE a.show_id=? LIMIT 1", &[json!(id)])?;
        if s(&old, "folder_name") != s(&body, "folder_name") && copied.is_some() {
            return Err(anyhow!("recordings have already been offloaded into this show folder, so it cannot be renamed here").into());
        }
    }
    if table == "recorders" {
        let old = db::must(&conn, "SELECT * FROM recorders WHERE id=?", &[json!(id)], "recorder")?;
        let mut new = old.clone();
        for (k, v) in body.as_object().into_iter().flatten().filter(|(k, _)| *k != "show_id") {
            new[k] = v.clone();
        }
        crate::recorders::valid(&conn, &new)?;
        body.as_object_mut().map(|m| m.remove("show_id"));
        if ["address", "kind"].iter().any(|k| new[*k] != old[*k]) {
            // another machine: what the last one said is not said of it
            db::exec(&conn, "UPDATE recorders SET reading=NULL WHERE id=?", &[json!(id)])?;
        }
    }
    if table == "inputs" {
        let mut new = db::must(&conn, "SELECT * FROM inputs WHERE id=?", &[json!(id)], "input")?;
        // it stays in its show and its space: another space's map has its own
        body.as_object_mut().map(|m| (m.remove("show_id"), m.remove("space_id")));
        for (k, v) in body.as_object().into_iter().flatten() {
            new[k] = v.clone();
        }
        crate::inputs::valid(&conn, &new)?;
    }
    db::update_row(&conn, t, id, &body)?;
    // a start or end set by hand gets the same look as one found in the sound
    if table == "sessions" && (body.get("cut_start").is_some() || body.get("cut_end").is_some()) {
        crate::talks::recheck(&conn, &c.data_dir, id)?;
    }
    let row = db::must(&conn, &format!("SELECT * FROM {} WHERE id=?", t.name), &[json!(id)], "row")?;
    after_change(&conn, &table, if table == "shows" { Some(id) } else { i(&row, "show_id") })?;
    Ok(Json(row))
}

async fn t_delete(State(c): S, Path((table, id)): Path<(String, i64)>) -> R {
    let t = db::table(&table)?;
    let conn = c.db();
    let row = db::one(&conn, &format!("SELECT * FROM {} WHERE id=?", t.name), &[json!(id)])?;
    let used = |sql: &str| -> anyhow::Result<bool> { Ok(db::one(&conn, sql, &[json!(id)])?.is_some()) };
    let blocked = match table.as_str() {
        "storage_locations" if used("SELECT 1 x FROM asset_copies WHERE location_id=? LIMIT 1")? => Some("recordings have been copied to this location; disable it instead"),
        "storage_locations" if db::q(&conn, "SELECT steps FROM cascades", &[])?.iter().any(|c| c["steps"].as_array().map(|a| a.iter().any(|st| st["location_id"].as_i64() == Some(id))).unwrap_or(false)) => Some("a cascade still writes to this location"),
        "storage_standards" if used("SELECT 1 x FROM shows WHERE standard_id=? LIMIT 1")? => Some("a show uses this standard"),
        "cascades" if used("SELECT 1 x FROM shows WHERE cascade_id=? LIMIT 1")? => Some("a show uses this cascade"),
        _ => None,
    };
    if let Some(why) = blocked {
        return Err(anyhow!(why).into());
    }
    if table == "graphics" {
        // What this piece took the place of is in use again; if this piece was itself replaced, they are replaced by
        // whatever replaced it.
        let next = row.as_ref().map(|r| r["superseded_by"].clone()).filter(|n| n.is_i64());
        match next {
            Some(n) => db::exec(&conn, "UPDATE graphics SET superseded_by=? WHERE superseded_by=?", &[n, json!(id)])?,
            None => db::exec(&conn, "UPDATE graphics SET superseded_by=NULL, superseded_at=NULL WHERE superseded_by=?", &[json!(id)])?,
        };
    }
    if table == "sound_chains" {
        if row.as_ref().map(|r| r["is_default"] == json!(1)).unwrap_or(false) {
            return Err(anyhow!("this is Wyvern's default chain: make another the default first").into());
        }
        let users = crate::chains::users(&conn, id)?;
        if !users.is_empty() {
            return Err(anyhow!("this chain is chosen for {}", users.join(", ")).into());
        }
    }
    if table == "luts" {
        let users = crate::colourapi::lut_users(&conn, id)?;
        if !users.is_empty() {
            return Err(anyhow!("this LUT is used by the transcode preset \"{}\"", users.join("\", \"")).into());
        }
        if let Some(f) = row.as_ref().map(|r| s(r, "file_name")).filter(|f| !f.is_empty() && !f.contains(['/', '\\'])) {
            let _ = std::fs::remove_file(crate::convert::luts_dir(&c).join(f));
        }
    }
    db::exec(&conn, &format!("DELETE FROM {} WHERE id=?", t.name), &[json!(id)])?;
    if table != "shows" {
        after_change(&conn, &table, row.as_ref().and_then(|r| i(r, "show_id")))?;
    }
    Ok(Json(json!({"ok": true})))
}

// ---------------------------------------------------------------- show overview

fn standard_of(conn: &rusqlite::Connection, show: &Value) -> anyhow::Result<Value> {
    Ok(match i(show, "standard_id") {
        Some(id) => db::one(conn, "SELECT * FROM storage_standards WHERE id=?", &[json!(id)])?,
        None => None,
    }
    .unwrap_or(json!({"name": "none chosen", "copies": 1, "verify": "checksum", "algo": "xxh64"})))
}

/// SQL condition for "this recording has as many good copies as the standard asks".
fn safe_expr(standard: &Value) -> String {
    let ok = if s(standard, "verify") == "none" { "('verified','copied')" } else { "('verified')" };
    format!(
        "(SELECT COUNT(*) FROM asset_copies c WHERE c.asset_id=a.id AND c.status IN {ok}) >= {}",
        i(standard, "copies").unwrap_or(1)
    )
}

async fn summary(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let std = standard_of(&conn, &show)?;
    let safe = safe_expr(&std);
    let row = db::must(
        &conn,
        &format!(
            "SELECT (SELECT COUNT(*) FROM spaces WHERE show_id=?1) spaces,
                    (SELECT COUNT(*) FROM sessions WHERE show_id=?1) sessions,
                    (SELECT COUNT(*) FROM jobs WHERE show_id=?1 AND status IN ('queued','running')) active_jobs,
                    (SELECT COUNT(*) FROM jobs WHERE show_id=?1 AND status='failed') failed_jobs,
                    COUNT(a.id) recordings, COALESCE(SUM(a.size),0) bytes, COALESCE(SUM(a.duration),0) seconds,
                    COALESCE(SUM(a.status='scanned'),0) waiting, COALESCE(SUM(a.status='failed'),0) failed,
                    COALESCE(SUM(a.sort_status='unsorted'),0) unsorted,
                    COALESCE(SUM(a.session_id IS NULL AND a.kind!='other'),0) no_session,
                    COALESCE(SUM({safe}),0) safe,
                    COALESCE(SUM(a.verdict='ISSUES'),0) issues, COALESCE(SUM(a.verdict='CHECK'),0) to_check,
                    COALESCE(SUM(a.verdict='CLEAN'),0) clean, COALESCE(SUM(a.verdict='ERROR'),0) unreadable
             FROM (SELECT * FROM assets WHERE show_id=?1 AND status NOT IN ('duplicate','excluded','replaced')) a"
        ),
        &[json!(id)],
        "summary",
    )?;
    let recorded = db::must(
        &conn,
        "SELECT COUNT(*) want, COALESCE(SUM(EXISTS(SELECT 1 FROM assets a WHERE a.session_id=s.id AND a.status NOT IN ('duplicate','excluded','replaced'))),0) have
         FROM sessions s WHERE show_id=? AND record=1 AND cancelled=0",
        &[json!(id)],
        "summary",
    )?;
    Ok(Json(json!({"show": show, "standard": std, "counts": row, "sessions_to_record": recorded["want"], "sessions_with_recording": recorded["have"]})))
}

async fn show_storage(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let std = standard_of(&conn, &show)?;
    let steps: Vec<Value> = storage::cascade_steps(&conn, &show)?
        .into_iter()
        .map(|(st, loc)| {
            let mounted = loc.as_ref().map(|l| match storage::root_of(l) {
                storage::Root::Fs(p) => p.is_dir(),
                storage::Root::Rclone(_) => crate::tool("rclone").is_some(),
                storage::Root::Wyvern(_) => true,
            });
            json!({"step": st, "location": loc, "available": mounted})
        })
        .collect();
    let mut warnings = Vec::new();
    let want = i(&std, "copies").unwrap_or(1) as usize;
    if i(&show, "cascade_id").is_none() {
        warnings.push("No storage cascade chosen: nothing can be offloaded yet.".to_string());
    } else if steps.len() < want {
        warnings.push(format!("The standard \"{}\" asks for {want} copies but the cascade only writes {}: no recording will ever count as safe.", s(&std, "name"), steps.len()));
    }
    let mut seen = std::collections::HashSet::new();
    for st in &steps {
        match &st["location"] {
            Value::Null => warnings.push("A cascade step points at a storage location that no longer exists.".into()),
            l => {
                if !seen.insert(l["id"].as_i64()) {
                    warnings.push(format!("\"{}\" appears twice in the cascade: two copies on one location are one copy.", s(l, "name")));
                }
                if st["available"] == json!(false) {
                    warnings.push(format!("\"{}\" is not available right now ({}).", s(l, "name"), s(l, "path")));
                }
            }
        }
    }
    Ok(Json(json!({"standard": std, "steps": steps, "warnings": warnings})))
}

async fn scheme_preview(State(c): S, Path(id): Path<i64>) -> R {
    Ok(Json(scheme::preview(&c.db(), id)?))
}

async fn import_preview(Json(body): Json<Value>) -> R {
    Ok(Json(csvimport::preview(&s(&body, "csv"))?))
}

async fn import_commit(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let out = csvimport::commit(&conn, id, &s(&body, "csv"), &body)?;
    scheme::refresh_show(&conn, id)?;
    Ok(Json(out))
}

// ---------------------------------------------------------------- recording

async fn offload_create(State(c): S, Path(show_id): Path<i64>, Json(body): Json<Value>) -> R {
    let src = s(&body, "source_path");
    let path = PathBuf::from(&src);
    if src.trim().is_empty() || !path.exists() {
        return Err(anyhow!("{src} is not there").into());
    }
    let conn = c.db();
    // whose card it is: as chosen, or as the card itself says
    let of = crate::recorders::for_offload(&conn, show_id, &path, i(&body, "recorder_id"))?.unwrap_or(Value::Null);
    let label = Some(s(&body, "label")).filter(|l| !l.trim().is_empty()).or(Some(s(&of, "name")).filter(|n| !n.is_empty())).unwrap_or_else(|| {
        path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "source".into())
    });
    let type_id = Some(body["type_id"].clone()).filter(|t| !t.is_null()).unwrap_or(of["type_id"].clone());
    let id = db::insert(
        &conn,
        "INSERT INTO offloads (show_id, source_path, label, space_id, type_id, auto_copy, created_at, recorder, recorder_space_id, shift) VALUES (?,?,?,?,?,?,?,?,?,?)",
        &[json!(show_id), json!(src), json!(label), body["space_id"].clone(), type_id,
          json!(body["auto_copy"].as_bool().unwrap_or(false) as i64), json!(db::now()),
          json!(s(&of, "name")), of["space_id"].clone(), json!(i(&of, "shift").unwrap_or(0))],
    )?;
    jobs::enqueue(&conn, "scan", show_id, None, Some(id), None, &format!("scan {label}"))?;
    Ok(Json(json!({"id": id, "recorder": of["name"]})))
}

async fn offload_start(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let off = db::must(&conn, "SELECT * FROM offloads WHERE id=?", &[json!(id)], "offload")?;
    let mut n = 0;
    for a in db::q(&conn, "SELECT id, file_name FROM assets WHERE offload_id=? AND status IN ('scanned','failed')", &[json!(id)])? {
        jobs::enqueue(&conn, "copy", i(&off, "show_id").unwrap_or(0), i(&a, "id"), Some(id), None, &s(&a, "file_name"))?;
        n += 1;
    }
    Ok(Json(json!({"queued": n})))
}

async fn assets(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let safe = safe_expr(&standard_of(&conn, &show)?);
    let mut rows = db::q(
        &conn,
        &format!(
            "SELECT a.*, {safe} AS safe,
               (SELECT COUNT(*) FROM asset_copies c WHERE c.asset_id=a.id AND c.status IN ('verified','copied')) copies,
               (SELECT COUNT(*) FROM asset_copies c WHERE c.asset_id=a.id AND c.status='verified') verified,
               (SELECT COUNT(*) FROM asset_copies c WHERE c.asset_id=a.id AND c.status IN ('verified','copied') AND c.rel!=a.dest_rel) misfiled,
               (SELECT COUNT(*) FROM transcodes t WHERE t.asset_id=a.id AND t.status='done') transcodes
             FROM assets a WHERE a.show_id=? ORDER BY a.rec_start IS NULL, a.rec_start, a.file_name"
        ),
        &[json!(id)],
    )?;
    for r in rows.iter_mut() {
        if let Some(m) = r.as_object_mut() {
            m.remove("probe");
        }
    }
    Ok(Json(Value::Array(rows)))
}

async fn asset_detail(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let a = db::must(&conn, "SELECT * FROM assets WHERE id=?", &[json!(id)], "recording")?;
    Ok(Json(json!({
        "asset": a,
        "copies": db::q(&conn, "SELECT c.*, l.name AS location FROM asset_copies c LEFT JOIN storage_locations l ON l.id=c.location_id WHERE asset_id=? ORDER BY step", &[json!(id)])?,
        "events": db::q(&conn, "SELECT * FROM events WHERE asset_id=? ORDER BY start, id", &[json!(id)])?,
        "transcodes": db::q(&conn, "SELECT t.*, p.name AS preset FROM transcodes t LEFT JOIN transcode_presets p ON p.id=t.preset_id WHERE asset_id=?", &[json!(id)])?,
    })))
}

fn ids_of(body: &Value) -> Vec<i64> {
    body["ids"].as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default()
}

fn queue_refile(conn: &rusqlite::Connection, id: i64) -> anyhow::Result<bool> {
    let a = db::must(conn, "SELECT * FROM assets WHERE id=?", &[json!(id)], "recording")?;
    let off = db::one(
        conn,
        "SELECT 1 x FROM asset_copies WHERE asset_id=? AND status IN ('verified','copied') AND rel!=?",
        &[json!(id), a["dest_rel"].clone()],
    )?;
    // filed under another session or type: Final Cut is told, where the show sends it
    let _ = crate::finalcut::queue(conn, i(&a, "show_id").unwrap_or(0));
    if off.is_some() {
        jobs::enqueue(conn, "refile", i(&a, "show_id").unwrap_or(0), Some(id), None, None, &format!("refile {}", s(&a, "file_name")))?;
    }
    Ok(off.is_some())
}

/// Corrections: set by hand what was worked out for recordings (their space, type,
/// session and the time they were recorded), one or many at once, or hand any of it
/// back; leave recordings out of the show or bring them back; a note on each.
///
/// `space_id`, `type_id`, `session_id`: a number, or null for "none". `rec_start`: a
/// date and time. `shift`: seconds to move each recording's time by. `rec_date`: a
/// date, keeping each recording's time of day. `unset`: the things to hand back.
/// `auto`: hand everything back.
async fn assets_update(State(c): S, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let mut refiled = 0;
    let stamp = |v: &str| -> anyhow::Result<chrono::NaiveDateTime> {
        let v = v.trim().replace(' ', "T");
        ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"].iter().find_map(|f| chrono::NaiveDateTime::parse_from_str(&v, f).ok()).ok_or_else(|| anyhow!("{v} is not a date and time"))
    };
    for id in ids_of(&body) {
        let a = db::must(&conn, "SELECT * FROM assets WHERE id=?", &[json!(id)], "recording")?;
        let mut set = serde_json::Map::new();
        let mut unset: Vec<String> = body["unset"].as_array().map(|x| x.iter().filter_map(|k| k.as_str().map(String::from)).collect()).unwrap_or_default();
        if body["auto"].as_bool() == Some(true) {
            unset = sort::FIXABLE.iter().map(|k| k.to_string()).collect();
        }
        for col in ["space_id", "type_id", "session_id", "input_id"] {
            if let Some(v) = body.get(col) {
                set.insert(col.to_string(), if v.as_i64().is_some() { v.clone() } else { Value::Null });
            }
        }
        // the time it was recorded: given whole, moved by so much, or put on another day
        let now = crate::probe::parse_dt(&s(&a, "rec_start"));
        let fmt = |t: chrono::NaiveDateTime| json!(t.format("%Y-%m-%dT%H:%M:%S").to_string());
        if let Some(v) = body["rec_start"].as_str().filter(|v| !v.trim().is_empty()) {
            set.insert("rec_start".into(), fmt(stamp(v)?));
        } else if let Some(n) = body["shift"].as_i64().filter(|n| *n != 0) {
            match now {
                Some(t) => set.insert("rec_start".into(), fmt(t + chrono::Duration::seconds(n))),
                None if s(&a, "kind") == "other" => None,
                None => return Err(anyhow!("{} has no time to move", s(&a, "file_name")).into()),
            };
        } else if let Some(d) = body["rec_date"].as_str().filter(|v| !v.trim().is_empty()) {
            let day = chrono::NaiveDate::parse_from_str(d.trim(), "%Y-%m-%d").map_err(|_| anyhow!("{d} is not a date"))?;
            if let Some(t) = now {
                set.insert("rec_start".into(), fmt(day.and_time(t.time())));
            }
        }
        match body["status"].as_str() {
            Some("excluded") => {
                db::exec(&conn, "UPDATE assets SET status='excluded' WHERE id=? AND status IN ('scanned','duplicate','failed')", &[json!(id)])?;
                unset.push("include".into());
            }
            Some("scanned") => {
                db::exec(&conn, "UPDATE assets SET status='scanned', duplicate_of=NULL WHERE id IN (SELECT id FROM assets WHERE id=?1 OR companion_of=?1) AND status IN ('excluded','duplicate')", &[json!(id)])?;
                // a filter that leaves it out does not get to again
                if a["ruled"]["exclude"] == json!(true) {
                    set.insert("include".into(), json!(true));
                }
            }
            _ => {}
        }
        if let Some(v) = body.get("note").filter(|v| v.is_string()) {
            db::exec(&conn, "UPDATE assets SET note=? WHERE id=?", &[v.clone(), json!(id)])?;
        }
        // The colour space, set by hand over whatever was found; empty hands it back.
        if let Some(v) = body.get("colour_space") {
            let space = v.as_str().unwrap_or("").to_string();
            if !space.is_empty() && space != "pq" && crate::colour::space(&space).is_none() {
                return Err(anyhow!("{space} is not a colour space").into());
            }
            db::exec(&conn, "UPDATE assets SET colour_space=? WHERE id=? AND kind='video'", &[if space.is_empty() { Value::Null } else { json!(space) }, json!(id)])?;
            // which answers "looks like log", and changes what it is compared with
            crate::colourscan::rejudge(&conn, id)?;
        }
        if !set.is_empty() || !unset.is_empty() {
            sort::fix(&conn, id, &set, &unset)?;
        } else {
            scheme::refresh(&conn, id)?;
        }
        if queue_refile(&conn, id)? {
            refiled += 1;
        }
        // its sidecars have moved with it
        for comp in db::q(&conn, "SELECT id FROM assets WHERE companion_of=?", &[json!(id)])? {
            let cid = i(&comp, "id").unwrap_or(0);
            sort::autosort(&conn, cid)?;
            queue_refile(&conn, cid)?;
        }
    }
    Ok(Json(json!({"ok": true, "refiling": refiled})))
}

// ---------------------------------------------------------------- ingest filters

/// Which of the files already in the show a filter (saved or not) would match.
async fn rules_try(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    Ok(Json(crate::rules::matches(&c.db(), id, &body)?))
}

/// Read the show's filters over every recording already in it, and say what changed.
async fn rules_apply(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let look = "SELECT id, space_id, type_id, session_id, input_id, rec_start, status, dest_rel FROM assets WHERE show_id=? AND status NOT IN ('duplicate','replaced') ORDER BY companion_of IS NOT NULL, id";
    let before = db::q(&conn, look, &[json!(id)])?;
    for a in &before {
        sort::derive(&conn, i(a, "id").unwrap_or(0))?;
    }
    let after = db::q(&conn, look, &[json!(id)])?;
    let (mut moved, mut retimed, mut left_out, mut back, mut refiling) = (0, 0, 0, 0, 0);
    for (b, a) in before.iter().zip(after.iter()) {
        if ["space_id", "type_id", "session_id", "input_id"].iter().any(|k| b[*k] != a[*k]) {
            moved += 1;
        }
        if b["rec_start"] != a["rec_start"] {
            retimed += 1;
        }
        match (s(b, "status") == "excluded", s(a, "status") == "excluded") {
            (false, true) => left_out += 1,
            (true, false) => back += 1,
            _ => {}
        }
        if b["dest_rel"] != a["dest_rel"] && queue_refile(&conn, i(a, "id").unwrap_or(0))? {
            refiling += 1;
        }
    }
    Ok(Json(json!({"looked_at": before.len(), "placed_differently": moved, "retimed": retimed, "left_out": left_out, "brought_back": back, "refiling": refiling})))
}

async fn assets_action(State(c): S, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let action = s(&body, "action");
    let mut n = 0;
    for id in ids_of(&body) {
        let a = db::must(&conn, "SELECT * FROM assets WHERE id=?", &[json!(id)], "recording")?;
        let (show_id, name) = (i(&a, "show_id").unwrap_or(0), s(&a, "file_name"));
        match action.as_str() {
            "copy" => {
                if matches!(s(&a, "status").as_str(), "duplicate" | "excluded") {
                    continue;
                }
                jobs::enqueue(&conn, "copy", show_id, Some(id), i(&a, "offload_id"), None, &name)?;
            }
            "inspect" => {
                if s(&a, "kind") == "other" {
                    continue;
                }
                jobs::enqueue(&conn, "inspect", show_id, Some(id), None, None, &name)?;
            }
            "colour" => {
                if s(&a, "kind") != "video" || matches!(s(&a, "status").as_str(), "duplicate" | "excluded") {
                    continue;
                }
                jobs::enqueue(&conn, "colour", show_id, Some(id), None, None, &name)?;
            }
            "transcode" => {
                let pid = i(&body, "preset_id").ok_or_else(|| anyhow!("choose a preset"))?;
                let p = db::must(&conn, "SELECT name FROM transcode_presets WHERE id=?", &[json!(pid)], "preset")?;
                if s(&a, "kind") == "other" {
                    continue;
                }
                jobs::enqueue(&conn, "transcode", show_id, Some(id), None, Some(pid), &format!("{name} → {}", s(&p, "name")))?;
            }
            "sync" => {
                if s(&a, "kind") == "other" || matches!(s(&a, "status").as_str(), "duplicate" | "excluded") {
                    continue;
                }
                jobs::enqueue(&conn, "sync", show_id, Some(id), None, None, &format!("place {name} by its sound"))?;
            }
            "soundfix" | "voice" => {
                if s(&a, "acodec").is_empty() || matches!(s(&a, "status").as_str(), "duplicate" | "excluded") {
                    continue;
                }
                let what = if action == "voice" { "voice track of" } else { "repair the sound of" };
                jobs::enqueue(&conn, &action, show_id, Some(id), None, None, &format!("{what} {name}"))?;
            }
            "refile" => {
                if !queue_refile(&conn, id)? {
                    continue;
                }
            }
            other => return Err(anyhow!("unknown action {other}").into()),
        }
        n += 1;
    }
    Ok(Json(json!({"queued": n})))
}

async fn jobs_list(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    // how long each running job has said nothing: a job is watched by its output, not by its being there
    let now = chrono::Local::now().naive_local();
    let mut active = db::q(&conn, "SELECT * FROM jobs WHERE show_id=? AND status IN ('queued','running') ORDER BY status='queued', id LIMIT 300", &[json!(id)])?;
    for j in active.iter_mut().filter(|j| s(j, "status") == "running") {
        let last = if s(j, "said_at").is_empty() { s(j, "started_at") } else { s(j, "said_at") };
        if let Ok(t) = chrono::NaiveDateTime::parse_from_str(&last, "%Y-%m-%dT%H:%M:%S") {
            j["quiet_s"] = json!((now - t).num_seconds().max(0));
        }
    }
    Ok(Json(json!({
        "active": active,
        "recent": db::q(&conn, "SELECT * FROM jobs WHERE show_id=? AND status NOT IN ('queued','running') ORDER BY finished_at DESC, id DESC LIMIT 100", &[json!(id)])?,
        "queued": db::must(&conn, "SELECT COUNT(*) n FROM jobs WHERE show_id=? AND status='queued'", &[json!(id)], "count")?["n"],
    })))
}

async fn jobs_clear(State(c): S, Path(id): Path<i64>) -> R {
    db::exec(&c.db(), "DELETE FROM jobs WHERE show_id=? AND status IN ('done','failed','cancelled')", &[json!(id)])?;
    Ok(Json(json!({"ok": true})))
}

async fn job_cancel(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let n = db::exec(&conn, "UPDATE jobs SET status='cancelled', finished_at=? WHERE id=? AND status='queued'", &[json!(db::now()), json!(id)])?;
    if n == 0 {
        c.cancels.lock().unwrap().insert(id);
    }
    Ok(Json(json!({"ok": true})))
}

async fn snapshot(State(c): S, Path((asset, name)): Path<(i64, String)>) -> Response {
    if name.contains('/') || name.contains("..") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match tokio::fs::read(c.data_dir.join("snapshots").join(asset.to_string()).join(name)).await {
        Ok(b) => ([(header::CONTENT_TYPE, "image/jpeg")], b).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The recordings index: one row per recording with where it was filed and what it is.
async fn recordings_csv(State(c): S, Path(id): Path<i64>) -> Result<Response, E> {
    let conn = c.db();
    let rows = db::q(
        &conn,
        "SELECT a.dest_rel, sp.name space, t.code type, a.rec_start, a.rec_end, a.duration, s.external_id, s.start_time, s.end_time,
                s.speakers, s.title, a.verdict, a.hash_algo, a.hash, a.size, a.sort_status, a.sort_note, a.status, a.seq, n.name in_name, n.label in_label
         FROM assets a LEFT JOIN inputs n ON n.id=a.input_id LEFT JOIN spaces sp ON sp.id=a.space_id LEFT JOIN recording_types t ON t.id=a.type_id
         LEFT JOIN sessions s ON s.id=a.session_id
         WHERE a.show_id=? AND a.status NOT IN ('duplicate','excluded','replaced') ORDER BY a.rec_start, a.file_name",
        &[json!(id)],
    )?;
    let mut w = csv::Writer::from_writer(Vec::new());
    w.write_record(["file", "space", "type", "rec_start", "rec_end", "minutes", "session_id", "slot", "speakers", "title", "verdict", "checksum", "bytes", "sorted", "sort_note", "status", "input", "number"])?;
    for r in rows {
        let slot = if s(&r, "start_time").is_empty() { String::new() } else { format!("{}-{}", s(&r, "start_time"), s(&r, "end_time")) };
        let sum = if s(&r, "hash").is_empty() { String::new() } else { format!("{}:{}", s(&r, "hash_algo"), s(&r, "hash")) };
        w.write_record([
            s(&r, "dest_rel"), s(&r, "space"), s(&r, "type"), s(&r, "rec_start"), s(&r, "rec_end"),
            r["duration"].as_f64().map(|d| format!("{:.1}", d / 60.0)).unwrap_or_default(),
            s(&r, "external_id"), slot, s(&r, "speakers"), s(&r, "title"), s(&r, "verdict"), sum,
            r["size"].as_i64().unwrap_or(0).to_string(), s(&r, "sort_status"), s(&r, "sort_note"), s(&r, "status"),
            crate::inputs::label(&json!({"name": r["in_name"], "label": r["in_label"]})), s(&r, "seq"),
        ])?;
    }
    let body = w.into_inner().map_err(|e| anyhow!("{e}"))?;
    Ok(([(header::CONTENT_TYPE, "text/csv; charset=utf-8"), (header::CONTENT_DISPOSITION, "attachment; filename=\"recordings-index.csv\"")], body).into_response())
}

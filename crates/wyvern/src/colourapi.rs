//! HTTP for the colour side of the recording strand: the catalogue of colour spaces,
//! a show's recordings grouped by the colour they are in, LUTs made through ACES to
//! take away, and the library of imported LUTs.

use crate::api::{E, R, S};
use crate::db::{self, i, s};
use crate::{colour, colourscan, convert, Ctx};
use anyhow::anyhow;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub fn routes() -> Router<Arc<Ctx>> {
    Router::new()
        .route("/api/colour/catalogue", get(catalogue))
        .route("/api/colour/lut", get(make_lut))
        .route("/api/shows/{id}/colour", get(show_colour))
        .route("/api/luts/upload", post(lut_upload))
        .route("/api/luts/take", post(lut_take))
        .route("/api/luts/{id}/file", get(lut_file))
}

async fn catalogue() -> R {
    let mut c = colour::catalogue();
    c["matrices"] = json!([
        {"id": "bt709", "name": "BT.709 (HD)"},
        {"id": "bt601", "name": "BT.601 (SD)"},
        {"id": "bt2020", "name": "BT.2020 (UHD, HDR)"},
    ]);
    c["ranges"] = json!([
        {"id": "limited", "name": "Video range (64–940 in 10 bits)"},
        {"id": "full", "name": "Full range (0–1023 in 10 bits)"},
    ]);
    c["tags"] = json!([
        {"id": "", "name": "Rec.709"},
        {"id": "srgb", "name": "sRGB"},
        {"id": "rec2020", "name": "Rec.2020 (SDR)"},
        {"id": "hlg", "name": "HLG"},
        {"id": "keep", "name": "whatever the recording was flagged"},
    ]);
    Ok(Json(c))
}

fn attachment(name: &str, body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))], body).into_response()
}

/// A colour transform through ACES as a .cube file to use somewhere else.
async fn make_lut(Query(q): Query<HashMap<String, String>>) -> Result<Response, E> {
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (from, to) = (get("from"), Some(get("to")).filter(|t| !t.is_empty()).unwrap_or_else(|| "aces_rec709".into()));
    let size = q.get("size").and_then(|v| v.parse::<usize>().ok()).unwrap_or(33);
    let (full_in, full_out) = (get("in") == "full", get("out") == "full");
    let text = tokio::task::spawn_blocking(move || colour::lut(&from, &to, !full_in, !full_out, size)).await??;
    let lv = |full: bool| if full { "full" } else { "video" };
    Ok(attachment(&format!("wyvern_{}_to_{}_{}-{}_{size}.cube", get("from"), Some(get("to")).filter(|t| !t.is_empty()).unwrap_or_else(|| "aces_rec709".into()), lv(full_in), lv(full_out)), text))
}

/// A show's video recordings grouped by the colour they are in, and what was found.
async fn show_colour(State(c): S, Path(show_id): Path<i64>) -> R {
    let conn = c.db();
    let rows = db::q(
        &conn,
        "SELECT a.id, a.file_name, a.duration, a.colour, a.colour_space, t.code AS type
         FROM assets a LEFT JOIN recording_types t ON t.id=a.type_id
         WHERE a.show_id=? AND a.kind='video' AND a.status NOT IN ('duplicate','excluded','replaced') ORDER BY a.rec_start, a.file_name",
        &[json!(show_id)],
    )?;
    let mut groups: Vec<Value> = Vec::new();
    let mut findings = Vec::new();
    let (mut unknown, mut measured, mut by_hand) = (0, 0, 0);
    for a in &rows {
        let col = &a["colour"];
        if !col.is_object() {
            unknown += 1;
            continue;
        }
        if col["levels"].is_object() {
            measured += 1;
        }
        let space = colourscan::effective(a);
        let hand = !s(a, "colour_space").is_empty();
        if hand {
            by_hand += 1;
        }
        let key = format!("{}|{}|{}|{}", s(col, "pix_fmt"), s(col, "range"), s(col, "matrix"), space);
        let g = match groups.iter().position(|g| s(g, "key") == key) {
            Some(k) => &mut groups[k],
            None => {
                groups.push(json!({
                    "key": key, "pix_fmt": s(col, "pix_fmt"), "model": s(col, "model"), "sub": s(col, "sub"), "bits": col["bits"],
                    "range": s(col, "range"), "matrix": s(col, "matrix"), "space": space, "label": colour::label(&space),
                    "transformable": colour::space(&space).is_some(), "display": colour::space(&space).map(|x| x.display).unwrap_or(false),
                    "count": 0, "seconds": 0.0, "ids": [], "types": {}, "sources": {},
                }));
                groups.last_mut().unwrap()
            }
        };
        g["count"] = json!(i(g, "count").unwrap_or(0) + 1);
        g["seconds"] = json!(g["seconds"].as_f64().unwrap_or(0.0) + a["duration"].as_f64().unwrap_or(0.0));
        g["ids"].as_array_mut().unwrap().push(a["id"].clone());
        let t = Some(s(a, "type")).filter(|t| !t.is_empty()).unwrap_or_else(|| "unsorted".into());
        g["types"][&t] = json!(g["types"][&t].as_i64().unwrap_or(0) + 1);
        let src = if hand { "set by hand".to_string() } else { s(col, "space_source") };
        g["sources"][&src] = json!(g["sources"][&src].as_i64().unwrap_or(0) + 1);
        for f in col["findings"].as_array().into_iter().flatten() {
            findings.push(json!({"asset_id": a["id"], "file_name": a["file_name"], "check": f["check"], "conf": f["conf"], "note": f["note"]}));
        }
    }
    groups.sort_by_key(|g| -i(g, "count").unwrap_or(0));
    Ok(Json(json!({
        "recordings": rows.len(), "unknown": unknown, "measured": measured, "by_hand": by_hand,
        "groups": groups, "findings": findings, "looks": crate::look::groups(&conn, &convert::luts_dir(&c), &rows)?,
    })))
}

/// Add a .cube LUT to the library. The body is the file; ?name= is what to call it.
async fn lut_upload(State(c): S, Query(q): Query<HashMap<String, String>>, body: axum::body::Bytes) -> R {
    let given = q.get("name").cloned().unwrap_or_default();
    let base = given.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    if !base.to_lowercase().ends_with(".cube") {
        return Err(anyhow!("{base} is not a .cube file: only .cube 3D LUTs can be used").into());
    }
    let text = String::from_utf8(body.to_vec()).map_err(|_| anyhow!("{base} is not a text file, so it is not a .cube LUT"))?;
    Ok(Json(add_lut(&c, &base, text)?))
}

/// Take a .cube file that is on this machine into the library: a copy, the file itself
/// is left where it is. The body names it: {"path": ...}.
async fn lut_take(State(c): S, Json(body): Json<Value>) -> R {
    let path = std::path::PathBuf::from(s(&body, "path"));
    let base = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    if !base.to_lowercase().ends_with(".cube") {
        return Err(anyhow!("{base} is not a .cube file: only .cube 3D LUTs can be used").into());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| anyhow!("{} could not be read ({e})", path.display()))?;
    Ok(Json(add_lut(&c, &base, text)?))
}

fn add_lut(c: &Ctx, base: &str, text: String) -> anyhow::Result<Value> {
    let (size, title) = colour::cube_info(&text).map_err(|e| anyhow!("{base}: {e}"))?;
    let name = base[..base.len() - 5].to_string();
    let dir = convert::luts_dir(c);
    std::fs::create_dir_all(&dir)?;
    let conn = c.db();
    let id = db::insert(
        &conn,
        "INSERT INTO luts (name, file_name, size, title, created_at) VALUES (?,?,?,?,?)",
        &[json!(name), json!(""), json!(size as i64), json!(title), json!(db::now())],
    )?;
    // Stored under its number: the name can be anything, and ffmpeg is given this one.
    let file = format!("{id}.cube");
    if let Err(e) = std::fs::write(dir.join(&file), text) {
        db::exec(&conn, "DELETE FROM luts WHERE id=?", &[json!(id)])?;
        return Err(e.into());
    }
    db::exec(&conn, "UPDATE luts SET file_name=? WHERE id=?", &[json!(file), json!(id)])?;
    db::must(&conn, "SELECT * FROM luts WHERE id=?", &[json!(id)], "LUT")
}

async fn lut_file(State(c): S, Path(id): Path<i64>) -> Result<Response, E> {
    let row = db::must(&c.db(), "SELECT * FROM luts WHERE id=?", &[json!(id)], "LUT")?;
    let text = std::fs::read_to_string(convert::luts_dir(&c).join(s(&row, "file_name"))).map_err(|_| anyhow!("the file of this LUT is missing"))?;
    Ok(attachment(&format!("{}.cube", s(&row, "name").replace(['"', '/', '\\'], "_")), text))
}

/// Presets that use a LUT, by name: it cannot be removed while any do.
pub fn lut_users(conn: &rusqlite::Connection, id: i64) -> anyhow::Result<Vec<String>> {
    Ok(db::q(conn, "SELECT name, colour FROM transcode_presets", &[])?
        .into_iter()
        .filter(|p| s(&p["colour"], "transform") == "lut" && i(&p["colour"], "lut_id") == Some(id))
        .map(|p| s(&p, "name"))
        .collect())
}

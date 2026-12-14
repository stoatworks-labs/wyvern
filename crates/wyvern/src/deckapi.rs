//! HTTP API of the presentation strand.

use crate::api::{E, R, S};
use crate::db::{self, i, s};
use crate::{deckcheck, deckmedia, decks, fonts, jobs, storage, Ctx};
use anyhow::anyhow;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

pub fn routes() -> Router<Arc<Ctx>> {
    Router::new()
        .route("/api/deckchecks", get(|| async { Json(deckcheck::catalogue()) }))
        .route("/api/shows/{id}/decks", get(list))
        .route("/api/shows/{id}/deckoptions", get(options))
        .route("/api/decks/{id}", get(detail))
        .route("/api/shows/{id}/intakes", post(intake_create))
        .route("/api/intakes/{id}/scan", post(intake_scan))
        .route("/api/shows/{id}/decks/upload", post(upload).layer(DefaultBodyLimit::disable()))
        .route("/api/decks/update", post(update))
        .route("/api/decks/action", post(action))
        .route("/api/shows/{id}/fonts", get(font_report))
        .route("/api/shows/{id}/fonts/add", post(font_add))
        .route("/api/shows/{id}/fonts/upload", post(font_upload))
        .route("/api/shows/{id}/fonts/remove", post(font_remove))
        .route("/api/shows/{id}/delivery", get(delivery))
        .route("/api/shows/{id}/delivery/collect", post(collect))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> Result<T, E> {
    Ok(tokio::task::spawn_blocking(f).await??)
}

fn slim(v: &Value) -> Value {
    let m = &v["meta"];
    let n = |k: &str| m[k].as_array().map(|a| a.len()).unwrap_or(0);
    json!({
        "id": v["id"], "version": v["version"], "file_name": v["file_name"], "format": v["format"], "size": v["size"],
        "origin": v["origin"], "status": v["status"], "error": v["error"], "verdict": v["verdict"],
        "inspect_summary": v["inspect_summary"], "inspected_at": v["inspected_at"], "created_at": v["created_at"],
        "slides": m["slides"], "aspect": m["aspect"], "web": n("web"), "fonts": n("fonts"),
        "notes": m["notes"].as_object().map(|o| o.len()).unwrap_or(0),
    })
}

async fn list(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let mut out = Vec::new();
    for mut d in db::q(
        &conn,
        "SELECT d.*, s.title session_title, s.speakers, s.date, s.start_time, s.end_time, s.external_id,
                sp.id place_id, sp.name space, sp.aspect space_aspect, sp.delivery_location_id
         FROM decks d LEFT JOIN sessions s ON s.id=d.session_id LEFT JOIN spaces sp ON sp.id=COALESCE(s.space_id, d.space_id)
         WHERE d.show_id=? ORDER BY s.date IS NULL, s.date, s.start_time, sp.name, d.name",
        &[json!(id)],
    )? {
        let cur = decks::current_version(&conn, &d)?;
        let latest = db::one(&conn, "SELECT id, version FROM deck_versions WHERE deck_id=? ORDER BY version DESC LIMIT 1", &[d["id"].clone()])?;
        let outputs = match &cur {
            Some(v) => db::q(&conn, "SELECT kind, status, COUNT(*) n FROM deck_outputs WHERE version_id=? GROUP BY kind, status", &[v["id"].clone()])?,
            None => vec![],
        };
        d["versions"] = latest.as_ref().map(|l| l["version"].clone()).unwrap_or(json!(0));
        d["newer"] = json!(match (&cur, &latest) {
            (Some(c), Some(l)) => c["id"] != l["id"],
            _ => false,
        });
        d["needs_delivery"] = json!(cur.as_ref().map(|v| v["id"] != d["delivered_version_id"]).unwrap_or(false));
        d["ahead"] = json!(decks::ahead(&conn, &d, cur.as_ref())?);
        d["current"] = cur.as_ref().map(slim).unwrap_or(Value::Null);
        d["outputs"] = json!(outputs);
        out.push(d);
    }
    let awaited = db::q(
        &conn,
        "SELECT s.*, sp.name space FROM sessions s LEFT JOIN spaces sp ON sp.id=s.space_id
         WHERE s.show_id=? AND s.deck_expected=1 AND s.cancelled=0 AND NOT EXISTS (SELECT 1 FROM decks d WHERE d.session_id=s.id AND d.kind='deck')
         ORDER BY s.date, s.start_time, sp.name",
        &[json!(id)],
    )?;
    let intakes = db::q(
        &conn,
        "SELECT i.*, (SELECT COUNT(*) FROM deck_versions v WHERE v.intake_id=i.id) versions, sp.name space, s.title session_title
         FROM intakes i LEFT JOIN spaces sp ON sp.id=i.space_id LEFT JOIN sessions s ON s.id=i.session_id WHERE i.show_id=? ORDER BY i.id DESC",
        &[json!(id)],
    )?;
    Ok(Json(json!({"decks": out, "awaited": awaited, "intakes": intakes})))
}

const OPTIONS: &[&str] = &[
    "auto_inspect", "auto_web", "auto_optimise", "auto_pdf", "deliver_optimised", "deliver_web", "deliver_fonts", "deliver_pdf",
    "video_max_height", "video_max_mbps", "video_crf", "image_max_px", "converter_cmd",
];

async fn options(State(c): S, Path(id): Path<i64>) -> R {
    let show = db::must(&c.db(), "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    blocking(move || {
        let values: serde_json::Map<String, Value> = OPTIONS.iter().map(|k| (k.to_string(), decks::opt(&show, k))).collect();
        Ok(Json(json!({
            "values": values, "converter": deckmedia::converter(&show),
            "tools": {"yt-dlp": crate::tool("yt-dlp").is_some(), "pdfinfo": crate::tool("pdfinfo").is_some(), "ffmpeg": crate::tool("ffmpeg").is_some(), "curl": crate::tool("curl").is_some()},
            "deck_template": show["deck_template"], "delivery_template": show["delivery_template"],
        })))
    })
    .await
}

async fn detail(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let deck = db::must(
        &conn,
        "SELECT d.*, s.title session_title, s.speakers, s.date, s.start_time, s.end_time, sp.name space
         FROM decks d LEFT JOIN sessions s ON s.id=d.session_id LEFT JOIN spaces sp ON sp.id=COALESCE(s.space_id, d.space_id) WHERE d.id=?",
        &[json!(id)],
        "deck",
    )?;
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[deck["show_id"].clone()], "show")?;
    let current = decks::current_version(&conn, &deck)?.map(|v| v["id"].clone());
    let mut versions = db::q(&conn, "SELECT * FROM deck_versions WHERE deck_id=? ORDER BY version DESC", &[json!(id)])?;
    let (lib, ix) = (fonts::library_keys(&conn, i(&deck, "show_id").unwrap_or(0))?, fonts::installed(false));
    for v in versions.iter_mut() {
        v["findings"] = json!(db::q(&conn, "SELECT * FROM deck_findings WHERE version_id=? ORDER BY CASE confidence WHEN 'high' THEN 0 WHEN 'medium' THEN 1 ELSE 2 END, slide, id", &[v["id"].clone()])?);
        v["outputs"] = json!(db::q(&conn, "SELECT * FROM deck_outputs WHERE version_id=? ORDER BY kind, id", &[v["id"].clone()])?);
        // Font cover is worked out now, not when the deck was inspected: the library changes.
        let states: Vec<Value> = v["meta"]["fonts"].as_array().cloned().unwrap_or_default().iter().map(|f| {
            let mut f = f.clone();
            f["state"] = json!(fonts::state(&f, &lib, &ix, true));
            f
        }).collect();
        if !states.is_empty() {
            v["meta"]["fonts"] = json!(states);
        }
    }
    let _ = show;
    Ok(Json(json!({"deck": deck, "current_version_id": current, "versions": versions})))
}

async fn intake_create(State(c): S, Path(show_id): Path<i64>, Json(body): Json<Value>) -> R {
    let src = s(&body, "source").trim().to_string();
    if src.is_empty() {
        return Err(anyhow!("give a folder, an rclone remote or a link").into());
    }
    let web = src.starts_with("http://") || src.starts_with("https://");
    let remote = !web && src.split_once(':').map(|(a, _)| a.len() > 1 && !a.contains('/')).unwrap_or(false);
    if !web && !remote && !PathBuf::from(&src).exists() {
        return Err(anyhow!("{src} is not there").into());
    }
    let label = Some(s(&body, "label")).filter(|l| !l.trim().is_empty()).unwrap_or_else(|| {
        if web { src.split('/').nth(2).unwrap_or("link").to_string() } else { src.trim_end_matches('/').rsplit(['/', ':']).next().unwrap_or("intake").to_string() }
    });
    let conn = c.db();
    let id = db::insert(
        &conn,
        "INSERT INTO intakes (show_id, source, kind, label, watch, space_id, session_id, created_at) VALUES (?,?,?,?,?,?,?,?)",
        &[json!(show_id), json!(src), json!(if web { "url" } else if remote { "remote" } else { "folder" }), json!(label),
          json!((body["watch"].as_bool().unwrap_or(false) && !web) as i64), body["space_id"].clone(), body["session_id"].clone(), json!(db::now())],
    )?;
    jobs::enqueue(&conn, "intake", show_id, None, None, Some(id), &format!("intake {label}"))?;
    Ok(Json(json!({"id": id})))
}

async fn intake_scan(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let it = db::must(&conn, "SELECT * FROM intakes WHERE id=?", &[json!(id)], "intake")?;
    jobs::enqueue(&conn, "intake", i(&it, "show_id").unwrap_or(0), None, None, Some(id), &format!("intake {}", s(&it, "label")))?;
    Ok(Json(json!({"ok": true})))
}

/// Stream a request body to a file under the data folder.
async fn save_body(c: &Ctx, sub: &str, name: &str, body: axum::body::Body) -> Result<PathBuf, E> {
    let name = crate::scheme::clean(name.rsplit(['/', '\\']).next().unwrap_or(""));
    if name.is_empty() {
        return Err(anyhow!("the file needs a name").into());
    }
    let dir = c.data_dir.join("inbox").join(sub).join(chrono::Local::now().format("%Y%m%d-%H%M%S%3f").to_string());
    tokio::fs::create_dir_all(&dir).await?;
    let path = dir.join(&name);
    let mut f = tokio::fs::File::create(&path).await?;
    let mut body = body;
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.map_err(|e| anyhow!("upload interrupted: {e}"))?.into_data() {
            f.write_all(&data).await?;
        }
    }
    f.flush().await?;
    Ok(path)
}

/// A file handed over in the browser: from an email, a download, a stick.
async fn upload(State(c): S, Path(show_id): Path<i64>, Query(q): Query<HashMap<String, String>>, body: axum::body::Body) -> R {
    let name = q.get("name").cloned().unwrap_or_default();
    if decks::format_of(&name).is_none() {
        return Err(anyhow!("{name} is not a presentation or media file").into());
    }
    let path = save_body(&c, "upload", &name, body).await?;
    let num = |k: &str| q.get(k).and_then(|v| v.parse::<i64>().ok());
    let target = match (num("deck_id"), num("session_id")) {
        (Some(d), _) => decks::Target::Deck(d),
        (_, Some(sid)) => decks::Target::Session(sid),
        _ => decks::Target::Auto,
    };
    blocking(move || {
        let show = db::must(&c.db(), "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
        let rel = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let got = decks::ingest_file(&c, &show, &path, "upload", None, &rel, target)?;
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        Ok(Json(match got {
            Some(vid) => {
                let v = db::must(&c.db(), "SELECT v.version, v.status, v.error, d.id deck_id, d.name, d.session_id, d.sort_note FROM deck_versions v JOIN decks d ON d.id=v.deck_id WHERE v.id=?", &[json!(vid)], "version")?;
                json!({"version_id": vid, "deck": v})
            }
            None => json!({"duplicate": true}),
        }))
    })
    .await
}

fn ids_of(body: &Value) -> Vec<i64> {
    body["ids"].as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default()
}

/// Place decks by hand, hand them back to the matcher, approve a version.
async fn update(State(c): S, Json(body): Json<Value>) -> R {
    blocking(move || {
        for id in ids_of(&body) {
            if body.get("session_id").is_some() {
                decks::place_deck(&c, id, body["session_id"].as_i64(), true)?;
            }
            if body["auto"].as_bool() == Some(true) {
                let (deck, parts) = {
                    let conn = c.db();
                    let deck = db::must(&conn, "SELECT * FROM decks WHERE id=?", &[json!(id)], "deck")?;
                    let mut parts: Vec<String> = vec![s(&deck, "name")];
                    for v in db::q(&conn, "SELECT v.source_path, v.file_name, i.source, i.label FROM deck_versions v LEFT JOIN intakes i ON i.id=v.intake_id WHERE v.deck_id=?", &[json!(id)])? {
                        let (path, root) = (s(&v, "source_path"), s(&v, "source"));
                        let rel = path.strip_prefix(&root).unwrap_or(&s(&v, "file_name")).to_string();
                        parts.extend(decks::path_parts(&rel));
                        parts.push(s(&v, "label"));
                    }
                    (deck, parts)
                };
                let (session, note) = decks::match_session(&c.db(), i(&deck, "show_id").unwrap_or(0), &parts, i(&deck, "space_id"))?;
                decks::place_deck(&c, id, session.as_ref().and_then(|x| i(x, "id")), false)?;
                db::exec(&c.db(), "UPDATE decks SET sort_status=?, sort_note=? WHERE id=?", &[json!(if session.is_some() { "auto" } else { "unsorted" }), json!(note), json!(id)])?;
            }
            let conn = c.db();
            match body["approve"].as_bool() {
                Some(true) => {
                    let deck = db::must(&conn, "SELECT * FROM decks WHERE id=?", &[json!(id)], "deck")?;
                    let vid = match body["version_id"].as_i64() {
                        Some(v) => Some(v),
                        None => db::one(&conn, "SELECT id FROM deck_versions WHERE deck_id=? AND status='stored' ORDER BY version DESC LIMIT 1", &[json!(id)])?.and_then(|v| i(&v, "id")),
                    }
                    .ok_or_else(|| anyhow!("{} has no stored version to approve", s(&deck, "name")))?;
                    db::exec(&conn, "UPDATE decks SET approved_version_id=?, status=CASE WHEN delivered_version_id=? THEN 'delivered' ELSE 'approved' END WHERE id=?", &[json!(vid), json!(vid), json!(id)])?;
                }
                Some(false) => {
                    db::exec(&conn, "UPDATE decks SET approved_version_id=NULL, status='received' WHERE id=?", &[json!(id)])?;
                }
                None => {}
            }
            for col in ["name", "notes"] {
                if let Some(v) = body.get(col).filter(|v| v.is_string()) {
                    db::exec(&conn, &format!("UPDATE decks SET {col}=? WHERE id=?"), &[v.clone(), json!(id)])?;
                }
            }
            // the space of a deck that is in no session (a session's deck is in its space)
            if let Some(v) = body.get("space_id") {
                db::exec(&conn, "UPDATE decks SET space_id=? WHERE id=? AND session_id IS NULL", &[if v.as_i64().is_some() { v.clone() } else { Value::Null }, json!(id)])?;
            }
            // what it is: a deck gets versions and is inspected as slides; media is a file to play
            if let Some(k) = body["kind"].as_str() {
                if !matches!(k, "deck" | "media") {
                    anyhow::bail!("{k} is not a kind of content");
                }
                db::exec(&conn, "UPDATE decks SET kind=? WHERE id=?", &[json!(k), json!(id)])?;
            }
        }
        Ok(Json(json!({"ok": true})))
    })
    .await
}

async fn action(State(c): S, Json(body): Json<Value>) -> R {
    let conn = c.db();
    let act = s(&body, "action");
    let (mut n, mut held) = (0, 0);
    for id in ids_of(&body) {
        let deck = db::must(&conn, "SELECT * FROM decks WHERE id=?", &[json!(id)], "deck")?;
        let show_id = i(&deck, "show_id").unwrap_or(0);
        let version = match body["version_id"].as_i64() {
            Some(v) => db::one(&conn, "SELECT * FROM deck_versions WHERE id=? AND deck_id=?", &[json!(v), json!(id)])?,
            None => decks::current_version(&conn, &deck)?,
        };
        let Some(v) = version else { continue };
        // Never undo an edit made on the show machine unless that is asked for by name.
        if act == "deliver" && body["force"] != json!(true) && decks::ahead(&conn, &deck, Some(&v))?.is_some() {
            held += 1;
            continue;
        }
        let (vid, name, format) = (i(&v, "id"), s(&v, "file_name"), s(&v, "format"));
        let queued = match act.as_str() {
            "inspect" => Some(("deck_inspect", vid, name.clone())),
            "optimise" if format == "pptx" => Some(("deck_optimise", vid, format!("optimise {name}"))),
            "web" if v["meta"]["web"].as_array().map(|a| !a.is_empty()).unwrap_or(false) => Some(("deck_web", vid, format!("web content for {name}"))),
            "convert" if !matches!(format.as_str(), "pdf" | "media") => Some(("deck_convert", vid, format!("convert {name}"))),
            "deliver" => Some(("deck_deliver", Some(id), format!("deliver {name}"))),
            "optimise" | "web" | "convert" => None,
            other => return Err(anyhow!("unknown action {other}").into()),
        };
        if let Some((kind, ref_id, label)) = queued {
            jobs::enqueue(&conn, kind, show_id, None, None, ref_id, &label)?;
            n += 1;
        }
    }
    Ok(Json(json!({"queued": n, "held": held})))
}

async fn font_report(State(c): S, Path(id): Path<i64>, Query(q): Query<HashMap<String, String>>) -> R {
    let refresh = q.contains_key("rescan");
    blocking(move || {
        if refresh {
            fonts::installed(true);
        }
        Ok(Json(fonts::report(&c.db(), id)?))
    })
    .await
}

async fn font_add(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    blocking(move || {
        let n = match (body["family"].as_str(), body["path"].as_str()) {
            (Some(f), _) => fonts::add_installed(&c, id, f)?,
            (_, Some(p)) => fonts::add(&c, id, &PathBuf::from(p))?,
            _ => return Err(anyhow!("give a font family or a path")),
        };
        if n == 0 {
            return Err(anyhow!("no fonts were added: they are already in the library, or the files are not fonts"));
        }
        Ok(Json(json!({"added": n})))
    })
    .await
}

async fn font_upload(State(c): S, Path(id): Path<i64>, Query(q): Query<HashMap<String, String>>, body: axum::body::Body) -> R {
    let path = save_body(&c, "fonts", q.get("name").map(|x| x.as_str()).unwrap_or(""), body).await?;
    blocking(move || {
        let res = fonts::add(&c, id, &path);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        Ok(Json(json!({"added": res?})))
    })
    .await
}

async fn font_remove(State(c): S, Path(id): Path<i64>, Json(body): Json<Value>) -> R {
    fonts::remove_file(&c, id, &s(&body, "file_name"))?;
    Ok(Json(json!({"ok": true})))
}

/// Each space's show machine: where its decks go, whether it can be reached, and what
/// is on it.
async fn delivery(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let mut spaces = Vec::new();
    for mut sp in db::q(&conn, "SELECT * FROM spaces WHERE show_id=? ORDER BY sort_order, name", &[json!(id)])? {
        let loc = match i(&sp, "delivery_location_id") {
            Some(l) => db::one(&conn, "SELECT * FROM storage_locations WHERE id=?", &[json!(l)])?,
            None => None,
        };
        sp["available"] = json!(loc.as_ref().map(|l| match storage::root_of(l) {
            storage::Root::Fs(p) => p.is_dir(),
            storage::Root::Rclone(_) => crate::tool("rclone").is_some(),
            storage::Root::Wyvern(_) => false,
        }));
        sp["location"] = loc.unwrap_or(Value::Null);
        spaces.push(sp);
    }
    Ok(Json(json!({"spaces": spaces})))
}

async fn collect(State(c): S, Path(id): Path<i64>) -> R {
    blocking(move || Ok(Json(json!({"collected": decks::collect_edits(&c, id)?})))).await
}

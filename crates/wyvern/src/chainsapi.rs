//! HTTP for sound chains: the kinds of step, the default, and a chain tried on a short
//! stretch of a recording before and after, to listen to. The library itself is a table
//! of the generic endpoints (`/api/t/sound_chains`).

use crate::api::{E, R, S};
use crate::chains::{self, Chain};
use crate::db::{self, f, i, s};
use crate::{finish, storage, Ctx};
use anyhow::{anyhow, bail};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

pub fn routes() -> Router<Arc<Ctx>> {
    Router::new()
        .route("/api/sound_chains/kinds", get(kinds))
        .route("/api/sound_chains/{id}/default", post(make_default))
        .route("/api/sound_chains/try", post(try_chain))
        .route("/api/sound_chains/heard/{name}", get(heard))
        .route("/api/shows/{id}/voice/chains", get(show_chains))
}

async fn kinds() -> R {
    Ok(Json(json!({"kinds": chains::kinds(), "target": chains::TARGET, "ceiling": chains::CEILING})))
}

async fn make_default(State(c): S, Path(id): Path<i64>) -> R {
    chains::make_default(&c.db(), id)?;
    Ok(Json(json!({"ok": true})))
}

/// Which chain each space of a show uses, and why; and how many of its voice tracks
/// were made through another chain than the one it would use now.
async fn show_chains(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let mut spaces = Vec::new();
    for sp in db::q(&conn, "SELECT id, name FROM spaces WHERE show_id=? ORDER BY sort_order, name", &[json!(id)])? {
        let ch = chains::for_space(&conn, &show, i(&sp, "id"))?;
        let key = ch.key();
        let made = db::q(&conn, "SELECT o.detail FROM outputs o JOIN assets a ON a.id=o.asset_id WHERE o.kind='voice' AND o.status='done' AND a.space_id=?", &[sp["id"].clone()])?;
        let other = made.iter().filter(|o| s(&o["detail"]["chain"], "key") != key).count();
        spaces.push(json!({"id": sp["id"], "name": sp["name"], "chain": ch.describe(), "made": made.len(), "made_otherwise": other}));
    }
    Ok(Json(json!({"show": chains::for_space(&conn, &show, None)?.describe(), "default": chains::default_chain(&conn)?.describe(), "spaces": spaces})))
}

fn heard_dir(ctx: &Ctx) -> PathBuf {
    ctx.data_dir.join("previews").join("sound")
}

/// A chain tried on `seconds` (up to 60) of a recording from `start`: the recording's
/// own sound there, and the same through the chain, each a short file to play. The chain
/// is as sent from the page (it need not be saved yet), else the library's by `chain_id`.
async fn try_chain(State(c): S, Json(body): Json<Value>) -> R {
    let ctx = c.clone();
    Ok(Json(tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let (src, chain) = {
            let conn = ctx.db();
            let asset = db::must(&conn, "SELECT * FROM assets WHERE id=?", &[body["asset_id"].clone()], "recording")?;
            let src = match finish::output_file(&conn, "soundfix", i(&asset, "id"), None, "")? {
                Some(p) => p,
                None => storage::readable(&conn, &asset)?.ok_or_else(|| anyhow!("no copy of this recording can be read from this machine"))?,
            };
            let chain = if body["steps"].is_array() {
                let steps = chains::check(&body)?;
                Chain { id: None, name: s(&body, "name"), steps, target: f(&body, "target").unwrap_or(-17.0), ceiling: f(&body, "ceiling").unwrap_or(-1.5), from: "as on the page".into() }
            } else {
                let row = db::must(&conn, "SELECT * FROM sound_chains WHERE id=?", &[body["chain_id"].clone()], "sound chain")?;
                Chain { id: i(&row, "id"), name: s(&row, "name"), steps: row["steps"].as_array().cloned().unwrap_or_default(), target: f(&row, "target").unwrap_or(-17.0), ceiling: f(&row, "ceiling").unwrap_or(-1.5), from: String::new() }
            };
            (src, chain)
        };
        let start = f(&body, "start").unwrap_or(0.0).max(0.0);
        let secs = f(&body, "seconds").unwrap_or(30.0).clamp(5.0, 60.0);
        let dir = heard_dir(&ctx);
        std::fs::create_dir_all(&dir)?;
        // only the last few tries are kept: they are Wyvern's own, made to be listened to once
        let mut old: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&dir)?.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
        old.sort();
        for (_, p) in old.iter().rev().skip(12) {
            let _ = std::fs::remove_file(p);
        }
        let key = crate::timeline::short(&format!("{} {start} {secs} {}", src.display(), chain.key()));
        let (before, after) = (dir.join(format!("{key} before.wav")), dir.join(format!("{key} after.wav")));
        // the stretch, as it is, one channel at the level it was recorded
        let out = crate::tool_cmd("ffmpeg")?
            .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-ss", &format!("{start:.3}"), "-t", &format!("{secs:.3}"), "-i"])
            .arg(&src)
            .args(["-map", "0:a:0", "-vn", "-ac", "1", "-ar", "48000", "-c:a", "pcm_s24le"])
            .arg(&before)
            .output()?;
        if !out.status.success() || std::fs::metadata(&before).map(|m| m.len() < 1000).unwrap_or(true) {
            bail!("no sound could be read there: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("is the start past the end?"));
        }
        let d = crate::soundfix::voice(&before, &after, &chain, &mut |_, _| true)?;
        if !after.is_file() {
            bail!("that stretch is silent: try another start");
        }
        Ok(json!({"before": format!("/api/sound_chains/heard/{}", before.file_name().unwrap_or_default().to_string_lossy()),
                  "after": format!("/api/sound_chains/heard/{}", after.file_name().unwrap_or_default().to_string_lossy()), "detail": d, "start": start, "seconds": secs}))
    })
    .await??))
}

async fn heard(State(c): S, Path(name): Path<String>, headers: HeaderMap) -> Result<Response, E> {
    if name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(anyhow!("no such file").into());
    }
    Ok(crate::finishapi::serve(heard_dir(&c).join(name), &headers).await)
}

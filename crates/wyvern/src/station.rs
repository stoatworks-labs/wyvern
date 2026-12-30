//! Ingest stations. A show can be held on a Wyvern server (a NAS, a machine in the rack)
//! while its cards are read somewhere else: a laptop in the room, beside the recorders.
//! The laptop runs Wyvern as a *station* for the show.
//!
//! - The station keeps a copy of the server's show: its rooms, recording types, sessions
//!   and filters, each row tied to the server's by `remote_id`, brought down again every
//!   few minutes while the server answers. Cards are sorted on the station as they are on
//!   the server.
//! - A card is offloaded on the station as anywhere else: read once, hashed, copied to the
//!   station's own disk (the cache, the cascade's first step) and proved, so the card can
//!   go back in the recorder. The server is the cascade's next step.
//! - Each recording is then sent to the server with the hash taken when the card was read.
//!   The server writes what arrives to a part file, hashing as it goes, and takes it only
//!   if it matches that hash. Its chain of custody begins at the card, read on the
//!   station, and goes on unbroken: the server files the recording where the show keeps
//!   it and proves that copy against the same hash.
//! - What the station has not sent waits on its disk. While the server cannot be reached
//!   nothing is lost and nothing is retried in a loop; once it answers again, everything
//!   still to go is sent. Several stations can send to one show at once, one a room.
//! - A recording sent twice (the link dropped before the answer came) is known by the
//!   station, name, size and hash, and taken once.
//!
//! Stations talk to the server with its password (HTTP Basic), kept on the station apart
//! from the location, and never sent back to a page. The sending is done by `curl`, which
//! is on every Mac, every Windows since 10 and the Docker image.

use crate::api::{R, S};
use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::storage::{self, Root};
use crate::Ctx;
use anyhow::{anyhow, bail, Result};
use axum::body::Body;
use axum::extract::{Path as P, Query, State};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// The schedule a station keeps a copy of, in the order it is brought down (each refers
/// only to those before it).
const MIRRORED: &[&str] = &["spaces", "recording_types", "inputs", "sessions", "ingest_rules", "recorders"];

/// Columns of the server's rows that name things only the server has.
const NOT_MIRRORED: &[&str] = &["delivery_location_id", "delivery_path"];

pub fn routes() -> Router<Arc<Ctx>> {
    Router::new()
        // the server's side
        .route("/api/station/shows", get(server_shows))
        .route("/api/station/shows/{id}", get(server_show))
        .route("/api/station/shows/{id}/have", get(server_have))
        .route("/api/station/shows/{id}/receive", put(server_receive))
        // the station's side
        .route("/api/station/servers/{location_id}/password", post(set_password))
        .route("/api/station/servers/{location_id}/shows", get(remote_shows))
        .route("/api/station/link", post(link))
        .route("/api/shows/{id}/station", get(status))
        .route("/api/shows/{id}/station/refresh", post(refresh_now))
        .route("/api/shows/{id}/station/send", post(send_now))
}

// ---------------------------------------------------------------- the server

fn algo_of(c: &rusqlite::Connection, show: &Value) -> Result<String> {
    Ok(match i(show, "standard_id") {
        Some(id) => db::one(c, "SELECT algo FROM storage_standards WHERE id=?", &[json!(id)])?.map(|r| s(&r, "algo")),
        None => None,
    }
    .filter(|a| !a.is_empty())
    .unwrap_or_else(|| "xxh64".into()))
}

/// The shows a station can be set to offload into.
async fn server_shows(State(c): S) -> R {
    let rows = db::q(&c.db(), "SELECT id, name, code, start_date, end_date, folder_name FROM shows ORDER BY start_date DESC, id DESC", &[])?;
    Ok(Json(json!({"shows": rows, "version": env!("CARGO_PKG_VERSION")})))
}

/// A show as a station keeps it: the show, and the schedule it sorts cards by.
async fn server_show(State(c): S, P(id): P<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    let mut out = json!({"show": show, "algo": algo_of(&conn, &show)?, "version": env!("CARGO_PKG_VERSION")});
    for t in MIRRORED {
        out[*t] = Value::Array(db::q(&conn, &format!("SELECT * FROM {t} WHERE show_id=? ORDER BY id"), &[json!(id)])?);
    }
    Ok(Json(out))
}

/// The recording a station sent before, if it arrived: the same station, name, size and hash.
fn already(c: &rusqlite::Connection, show_id: i64, station: &str, name: &str, size: i64, hash: &str) -> Result<Option<i64>> {
    Ok(db::one(
        c,
        "SELECT id FROM assets WHERE show_id=? AND station=? AND file_name=? AND size=? AND hash=? AND status<>'replaced' ORDER BY id LIMIT 1",
        &[json!(show_id), json!(station), json!(name), json!(size), json!(hash)],
    )?
    .and_then(|r| i(&r, "id")))
}

fn arg(q: &HashMap<String, String>, k: &str) -> String {
    q.get(k).cloned().unwrap_or_default()
}

async fn server_have(State(c): S, P(id): P<i64>, Query(q): Query<HashMap<String, String>>) -> R {
    let size = arg(&q, "size").parse::<i64>().unwrap_or(-1);
    let got = already(&c.db(), id, &arg(&q, "station"), &arg(&q, "name"), size, &arg(&q, "hash").to_lowercase())?;
    Ok(Json(json!({"asset_id": got})))
}

/// Where a recording from a station is written as it arrives: beside the show's folder on
/// the show's first storage, so filing it there is a move and not a second copy, or in
/// Wyvern's own folder when that storage is not here.
fn incoming(c: &Ctx, show_id: i64, station: &str) -> Result<PathBuf> {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let first = storage::cascade_steps(&conn, &show)?.into_iter().next().and_then(|(_, loc)| loc);
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%3f").to_string();
    let who = crate::scheme::clean(station);
    Ok(match first.as_ref().map(storage::root_of) {
        Some(Root::Fs(root)) if root.is_dir() => root.join(".wyvern-incoming").join(s(&show, "folder_name")).join(who).join(stamp),
        _ => c.data_dir.join("inbox").join("station").join(who).join(stamp),
    })
}

/// A recording sent from a station. Taken only if it arrives whole and matches the hash
/// the station took when it read the card; then filed as a card read here is.
async fn server_receive(State(c): S, P(show_id): P<i64>, Query(q): Query<HashMap<String, String>>, body: Body) -> R {
    let station = arg(&q, "station");
    let name = crate::scheme::clean(arg(&q, "name").rsplit(['/', '\\']).next().unwrap_or(""));
    let (algo, hash) = (arg(&q, "algo"), arg(&q, "hash").to_lowercase());
    let size = arg(&q, "size").parse::<i64>().map_err(|_| anyhow!("the recording's size is missing"))?;
    if station.trim().is_empty() || name.is_empty() || hash.is_empty() {
        return Err(anyhow!("a recording from a station needs the station's name, the file's name and the card's hash").into());
    }
    if !matches!(algo.as_str(), "xxh64" | "sha256") {
        return Err(anyhow!("{algo} is not a checksum Wyvern takes").into());
    }
    db::must(&c.db(), "SELECT id FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let mut body = body;
    let before = already(&c.db(), show_id, &station, &name, size, &hash)?;
    if let Some(id) = before {
        // it came before, and the answer did not get back: it is not taken twice
        while let Some(f) = body.frame().await {
            if f.is_err() {
                break;
            }
        }
        return Ok(Json(json!({"asset_id": id, "hash": hash, "already": true})));
    }
    let dir = incoming(&c, show_id, &station)?;
    tokio::fs::create_dir_all(&dir).await?;
    let part = dir.join(format!("{name}.wyvern-part"));
    let mut f = tokio::fs::File::create(&part).await?;
    let mut h = storage::Hasher::new(&algo);
    let mut got = 0i64;
    let res: Result<()> = async {
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame.map_err(|e| anyhow!("the sending stopped part way: {e}"))?.into_data() {
                h.update(&data);
                got += data.len() as i64;
                f.write_all(&data).await?;
            }
        }
        f.sync_all().await?;
        Ok(())
    }
    .await;
    drop(f);
    let here = h.hex();
    let wrong = match &res {
        Err(e) => Some(e.to_string()),
        Ok(()) if got != size => Some(format!("{got} bytes arrived of {size}")),
        Ok(()) if here != hash => Some(format!("what arrived has the checksum {here}, and the card's is {hash}")),
        Ok(()) => None,
    };
    if let Some(why) = wrong {
        // nothing is kept of a sending that went wrong: the station still has the recording, and sends it again
        let _ = tokio::fs::remove_file(&part).await;
        let _ = tokio::fs::remove_dir(&dir).await;
        return Err(anyhow!("{name} was not taken: {why}. The station sends it again.").into());
    }
    let path = dir.join(&name);
    tokio::fs::rename(&part, &path).await?;
    let arrived = Arrived {
        show_id,
        station,
        card: arg(&q, "card"),
        label: arg(&q, "label"),
        rel: Some(arg(&q, "rel")).filter(|r| !r.is_empty()).unwrap_or_else(|| name.clone()),
        name,
        size,
        mtime: arg(&q, "mtime").parse().unwrap_or(0),
        algo,
        hash: hash.clone(),
        fixed: serde_json::from_str(&arg(&q, "fixed")).unwrap_or(Value::Null),
        recorder: serde_json::from_str(&arg(&q, "recorder")).unwrap_or(Value::Null),
        path,
    };
    let c2 = c.clone();
    let id = tokio::task::spawn_blocking(move || file_it(&c2, arrived)).await.map_err(|e| anyhow!("{e}"))??;
    Ok(Json(json!({"asset_id": id, "hash": hash})))
}

struct Arrived {
    show_id: i64,
    station: String,
    card: String,
    label: String,
    rel: String,
    name: String,
    size: i64,
    mtime: i64,
    algo: String,
    hash: String,
    fixed: Value,
    recorder: Value,
    path: PathBuf,
}

/// The card a station read, as an offload of the show here: one for each station and card.
/// `of`: the recorder it was, where the station knew: its name, room and clock.
fn offload_of(c: &rusqlite::Connection, show_id: i64, station: &str, card: &str, label: &str, of: &Value) -> Result<i64> {
    let (who, shift) = (s(of, "name"), i(of, "shift").unwrap_or(0));
    let room = match i(of, "space_id") {
        Some(id) => db::one(c, "SELECT id FROM spaces WHERE id=? AND show_id=?", &[json!(id), json!(show_id)])?.and_then(|r| i(&r, "id")),
        None => None,
    };
    let source = format!("{station}: {card}");
    if let Some(r) = db::one(c, "SELECT id FROM offloads WHERE show_id=? AND station=? AND source_path=? AND label=? AND recorder=? AND recorder_space_id IS ? AND shift=?",
                           &[json!(show_id), json!(station), json!(source), json!(label), json!(who), json!(room), json!(shift)])? {
        return Ok(i(&r, "id").unwrap_or(0));
    }
    db::insert(
        c,
        "INSERT INTO offloads (show_id, source_path, label, status, station, note, created_at, recorder, recorder_space_id, shift) VALUES (?,?,?,'scanned',?,?,?,?,?,?)",
        &[json!(show_id), json!(source), json!(label), json!(station), json!(format!("read at the station {station}")), json!(db::now()), json!(who), json!(room), json!(shift)],
    )
}

/// A recording that arrived whole and matched, recorded as a card read here is, with
/// where it was read, and queued to be filed.
fn file_it(c: &Ctx, a: Arrived) -> Result<i64> {
    let show = db::must(&c.db(), "SELECT * FROM shows WHERE id=?", &[json!(a.show_id)], "show")?;
    // read without holding the database: ffprobe takes its time
    let seen = jobs::look_at(&a.path, &a.name, a.mtime, &s(&show, "time_source"));
    let conn = c.db();
    if let Some(id) = already(&conn, a.show_id, &a.station, &a.name, a.size, &a.hash)? {
        // two sendings of one recording crossed: the first in is the one kept
        let _ = std::fs::remove_file(&a.path);
        let _ = a.path.parent().map(std::fs::remove_dir);
        return Ok(id);
    }
    let off = offload_of(&conn, a.show_id, &a.station, &a.card, &a.label, &a.recorder)?;
    let dup = jobs::duplicate_of(&conn, a.show_id, &a.name, a.size as u64, a.mtime)?;
    let source = format!("{}: {}", a.station, Path::new(&a.card).join(&a.rel).to_string_lossy());
    let id = jobs::record(&conn, a.show_id, off, &source, &a.rel, &a.name, a.size as u64, a.mtime, &seen, dup)?;
    let path = a.path.to_string_lossy().to_string();
    db::exec(&conn, "UPDATE assets SET hash=?, hash_algo=?, station=?, received=? WHERE id=?", &[json!(a.hash), json!(a.algo), json!(a.station), json!(path), json!(id)])?;
    crate::offshoot::log(&conn, id, "read from the card", None, None, &source, &a.algo, &a.hash, true, &format!("at the station {}", a.station))?;
    crate::offshoot::log(&conn, id, "sent from the station, read here and matched the card", None, None, &path, &a.algo, &a.hash, true, "")?;
    // what a person set by hand at the station, where it names things this show has
    let mut fixed = serde_json::Map::new();
    if let Some(m) = a.fixed.as_object() {
        for (k, t) in [("space_id", "spaces"), ("type_id", "recording_types"), ("session_id", "sessions"), ("input_id", "inputs")] {
            if let Some(v) = m.get(k).and_then(|v| v.as_i64()) {
                if db::one(&conn, &format!("SELECT 1 x FROM {t} WHERE id=? AND show_id=?"), &[json!(v), json!(a.show_id)])?.is_some() {
                    fixed.insert(k.into(), json!(v));
                    db::exec(&conn, &format!("UPDATE assets SET {k}=?, sort_status='manual' WHERE id=?"), &[json!(v), json!(id)])?;
                }
            }
        }
    }
    if !fixed.is_empty() {
        db::exec(&conn, "UPDATE assets SET fixed=? WHERE id=?", &[Value::Object(fixed), json!(id)])?;
    }
    crate::sort::derive(&conn, id)?;
    crate::sort::link_companions(&conn, off)?;
    if dup.is_some() {
        // the same recording came in another way first: this one is only noted
        let _ = std::fs::remove_file(&a.path);
        let _ = a.path.parent().map(std::fs::remove_dir);
        db::exec(&conn, "UPDATE assets SET received=NULL WHERE id=?", &[json!(id)])?;
    } else {
        jobs::enqueue(&conn, "copy", a.show_id, Some(id), Some(off), None, &a.name)?;
    }
    Ok(id)
}

// ---------------------------------------------------------------- the station

/// This computer's name, as the server shows where a card was read. `WYVERN_STATION`
/// names it otherwise.
pub fn station_name() -> String {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        std::env::var("WYVERN_STATION")
            .ok()
            .filter(|n| !n.trim().is_empty())
            .or_else(|| crate::cmd("hostname").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|n| !n.is_empty()))
            .unwrap_or_else(|| "station".into())
    })
    .clone()
}

/// A Wyvern server, as a station reaches it.
pub struct Server {
    url: String,
    password: Option<String>,
}

fn server_of(c: &rusqlite::Connection, location_id: i64) -> Result<Server> {
    let loc = db::must(c, "SELECT * FROM storage_locations WHERE id=?", &[json!(location_id)], "storage location")?;
    let Root::Wyvern(url) = storage::root_of(&loc) else { bail!("{} is not a Wyvern server", s(&loc, "name")) };
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("{}: a Wyvern server's address starts with http:// or https://", s(&loc, "name"));
    }
    let password = db::one(c, "SELECT password FROM station_secrets WHERE location_id=?", &[json!(location_id)])?.map(|r| s(&r, "password"));
    Ok(Server { url, password })
}

/// A value made safe to go in a URL's query.
fn enc(v: &str) -> String {
    let mut out = String::new();
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn query(pairs: &[(&str, String)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect::<Vec<_>>().join("&")
}

/// curl's settings for one call, in a file only this user can read, so the password is
/// never on a command line.
struct Settings(PathBuf);

impl Settings {
    fn new(dir: &Path, server: &Server) -> Result<Settings> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("curl-{}-{}.cfg", std::process::id(), rand_tag()));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(&path)?;
        if let Some(pw) = &server.password {
            writeln!(f, "user = \":{}\"", pw.replace('\\', "\\\\").replace('"', "\\\""))?;
        }
        Ok(Settings(path))
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn rand_tag() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.finish()
}

fn curl() -> Result<std::process::Command> {
    let p = crate::tool("curl").ok_or_else(|| anyhow!("curl is not on this computer, and a station sends with it"))?;
    let mut cmd = crate::cmd(p);
    cmd.args(["-sS", "--fail-with-body", "--connect-timeout", "10", "-H", "Accept: application/json"]);
    Ok(cmd)
}

/// What the server answered, or why it did not.
fn answer(out: std::process::Output, url: &str) -> Result<Value> {
    let body = String::from_utf8_lossy(&out.stdout).to_string();
    let parsed: Option<Value> = serde_json::from_str(&body).ok();
    if out.status.success() {
        return parsed.ok_or_else(|| anyhow!("{url} did not answer as a Wyvern server does"));
    }
    if let Some(e) = parsed.as_ref().and_then(|v| v["error"].as_str()) {
        bail!("the server said: {e}");
    }
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    match out.status.code() {
        Some(22) if body.contains("password") => bail!("the server did not take the password"),
        Some(22) => bail!("the server refused: {}", body.trim()),
        Some(6) | Some(7) | Some(28) => bail!("the server cannot be reached ({err})"),
        _ => bail!("{}", if err.is_empty() { body.trim().to_string() } else { err }),
    }
}

/// A question asked of the server.
pub fn ask(c: &Ctx, server: &Server, path: &str) -> Result<Value> {
    let cfg = Settings::new(&c.data_dir.join("tmp"), server)?;
    let url = format!("{}{path}", server.url);
    let out = curl()?.args(["-m", "120", "-K"]).arg(&cfg.0).arg(&url).stdin(Stdio::null()).output()?;
    answer(out, &url)
}

/// Whether the server answers at all, quickly.
fn reachable(c: &Ctx, server: &Server) -> bool {
    let Ok(cfg) = Settings::new(&c.data_dir.join("tmp"), server) else { return false };
    let Ok(mut cmd) = curl() else { return false };
    cmd.args(["-m", "8", "-o"]).arg(if cfg!(windows) { "NUL" } else { "/dev/null" }).arg("-K").arg(&cfg.0).arg(format!("{}/healthz", server.url));
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

/// A file sent to the server, read from the disk as it goes and hashed on the way. The
/// server's answer, and the hash taken here.
fn put_file(ctx: &Ctx, job: i64, server: &Server, path: &str, file: &Path, algo: &str, tick: &mut dyn FnMut(u64)) -> Result<(Value, String)> {
    let cfg = Settings::new(&ctx.data_dir.join("tmp"), server)?;
    let url = format!("{}{path}", server.url);
    let mut child = curl()?
        .args(["-T", "-", "-H", "Expect:", "-H", "Content-Type: application/octet-stream", "-K"])
        .arg(&cfg.0)
        .arg(&url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut h = storage::Hasher::new(algo);
    let sent: Result<()> = (|| {
        let mut f = std::fs::File::open(file).map_err(|e| anyhow!("cannot read {}: {e}", file.display()))?;
        let mut to = child.stdin.take().ok_or_else(|| anyhow!("curl did not start"))?;
        let mut buf = vec![0u8; 4 << 20];
        loop {
            if ctx.cancelled(job) {
                bail!("cancelled");
            }
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            if to.write_all(&buf[..n]).is_err() {
                // curl stopped taking it: what it says comes below
                break;
            }
            tick(n as u64);
        }
        Ok(())
    })();
    if let Err(e) = sent {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let out = child.wait_with_output()?;
    Ok((answer(out, &url)?, h.hex()))
}

/// The show on the server a station's show stands for: the server, and the show's id there.
fn remote_of(c: &rusqlite::Connection, show: &Value) -> Result<(i64, i64)> {
    let r: Value = serde_json::from_str(&s(show, "remote")).map_err(|_| anyhow!("{} is not offloaded for a Wyvern server", s(show, "name")))?;
    match (i(&r, "location_id"), i(&r, "show_id")) {
        (Some(l), Some(id)) => {
            db::must(c, "SELECT id FROM storage_locations WHERE id=?", &[json!(l)], "the server's storage location")?;
            Ok((l, id))
        }
        _ => bail!("{} is not offloaded for a Wyvern server", s(show, "name")),
    }
}

/// The send job: one recording to the server, from the copy on this computer proved
/// against the card (or the card, while it is still here), held to the card's hash.
pub fn send(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let n = job.ref_id.ok_or_else(|| anyhow!("no step"))? as usize;
    let (asset, loc, server, remote_show, offload, copies, fixed, recorder) = {
        let c = ctx.db();
        let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[a["show_id"].clone()], "show")?;
        let (_, rid) = remote_of(&c, &show)?;
        let (_, loc) = storage::cascade_steps(&c, &show)?.get(n).cloned().ok_or_else(|| anyhow!("the cascade has no step {}", n + 1))?;
        let loc = loc.ok_or_else(|| anyhow!("step {}: storage location missing", n + 1))?;
        let server = server_of(&c, i(&loc, "id").unwrap_or(0))?;
        let off = match i(&a, "offload_id") {
            Some(o) => db::one(&c, "SELECT * FROM offloads WHERE id=?", &[json!(o)])?.unwrap_or(Value::Null),
            None => Value::Null,
        };
        let copies = db::q(&c, "SELECT * FROM asset_copies WHERE asset_id=? ORDER BY step", &[json!(asset_id)])?;
        // what a person set by hand here, as the server knows those things
        let mut fixed = serde_json::Map::new();
        for (k, v) in crate::sort::fixed_of(&a) {
            let t = match k.as_str() {
                "space_id" => "spaces",
                "type_id" => "recording_types",
                "session_id" => "sessions",
                "input_id" => "inputs",
                _ => continue,
            };
            if let Some(r) = db::one(&c, &format!("SELECT remote_id FROM {t} WHERE id=?"), &[v])?.and_then(|r| i(&r, "remote_id")) {
                fixed.insert(k, json!(r));
            }
        }
        let room = match i(&off, "recorder_space_id") {
            Some(id) => db::one(&c, "SELECT remote_id FROM spaces WHERE id=?", &[json!(id)])?.and_then(|r| i(&r, "remote_id")),
            None => None,
        };
        let recorder = json!({"name": s(&off, "recorder"), "space_id": room, "shift": i(&off, "shift").unwrap_or(0)});
        (a, loc, server, rid, off, copies, fixed, recorder)
    };
    let (card, algo) = (s(&asset, "hash"), s(&asset, "hash_algo"));
    if card.is_empty() {
        bail!("{} has no hash from the card yet: it is sent once it has been copied here", s(&asset, "file_name"));
    }
    let proved = |c: &Value| ["verified", "copied"].contains(&s(c, "status").as_str()) && i(c, "step").unwrap_or(99) < n as i64 && Path::new(&s(c, "path")).is_file();
    let src = match copies.iter().filter(|c| proved(c)).min_by_key(|c| i(c, "step")) {
        Some(c) => PathBuf::from(s(c, "path")),
        None if Path::new(&s(&asset, "source_path")).is_file() => PathBuf::from(s(&asset, "source_path")),
        None => bail!("nothing to send {} from: no proved copy is on this computer and the card is gone", s(&asset, "file_name")),
    };
    let size = i(&asset, "size").unwrap_or(0);
    let station = station_name();
    let q = query(&[
        ("station", station.clone()),
        ("name", s(&asset, "file_name")),
        ("rel", s(&asset, "rel_path")),
        ("card", s(&offload, "source_path")),
        ("label", s(&offload, "label")),
        ("size", size.to_string()),
        ("mtime", i(&asset, "mtime").unwrap_or(0).to_string()),
        ("algo", algo.clone()),
        ("hash", card.clone()),
        ("fixed", Value::Object(fixed).to_string()),
        ("recorder", recorder.to_string()),
    ]);
    let label = format!("{} → {}", s(&asset, "file_name"), s(&loc, "name"));
    jobs::progress(ctx, job.id, 0.0, &label);
    let have = ask(ctx, &server, &format!("/api/station/shows/{remote_show}/have?{q}"))?;
    let (sid, event) = match have["asset_id"].as_i64() {
        Some(id) => (id, "the server already had it, held to the card's hash"),
        None => {
            let mut moved = 0u64;
            let mut last = std::time::Instant::now();
            let mut tick = |b: u64| {
                moved += b;
                if last.elapsed().as_millis() > 400 {
                    last = std::time::Instant::now();
                    jobs::progress(ctx, job.id, moved as f64 / size.max(1) as f64, &label);
                }
            };
            let (got, here) = put_file(ctx, job.id, &server, &format!("/api/station/shows/{remote_show}/receive?{q}"), &src, &algo, &mut tick)?;
            if here != card {
                // the server would not have taken it either: it is held to the card's hash
                bail!("the copy here ({}) no longer matches the card's checksum", src.display());
            }
            (got["asset_id"].as_i64().ok_or_else(|| anyhow!("the server did not say what it filed {} as", s(&asset, "file_name")))?, "sent to the server, read there and matched the card's hash")
        }
    };
    let c = ctx.db();
    let path = format!("{}/#show={remote_show}&recording={sid}", server.url);
    db::exec(
        &c,
        "INSERT INTO asset_copies (asset_id, step, location_id, path, rel, status, method, hash, error, at) VALUES (?,?,?,?,?,'verified','checksum:wyvern',?,NULL,?)
         ON CONFLICT(asset_id, step) DO UPDATE SET location_id=excluded.location_id, path=excluded.path, rel=excluded.rel,
           status=excluded.status, method=excluded.method, hash=excluded.hash, error=NULL, at=excluded.at",
        &[json!(asset_id), json!(n), loc["id"].clone(), json!(path), json!(s(&asset, "dest_rel")), json!(card), json!(db::now())],
    )?;
    crate::offshoot::log(&c, asset_id, event, Some(n), i(&loc, "id"), &path, &algo, &card, true, &format!("from {station}"))?;
    crate::offshoot::clear_if_safe(&c, asset_id)?;
    Ok(())
}

/// The server steps of a show: their place in the cascade and their location.
fn server_steps(c: &rusqlite::Connection, show: &Value) -> Result<Vec<(usize, Value)>> {
    Ok(storage::cascade_steps(c, show)?
        .into_iter()
        .enumerate()
        .filter_map(|(k, (_, loc))| loc.filter(|l| i(l, "enabled") != Some(0) && matches!(storage::root_of(l), Root::Wyvern(_))).map(|l| (k, l)))
        .collect())
}

/// Everything of a show not yet on its server, queued to be sent. Only what has been
/// copied here and has its card's hash; never what was left out or read twice.
pub fn queue_sends(c: &rusqlite::Connection, show: &Value, only_location: Option<i64>) -> Result<usize> {
    let mut n = 0;
    for (k, loc) in server_steps(c, show)? {
        if only_location.is_some_and(|l| i(&loc, "id") != Some(l)) {
            continue;
        }
        let rows = db::q(
            c,
            "SELECT a.id, a.file_name FROM assets a WHERE a.show_id=? AND a.status IN ('copied','verified') AND a.hash IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM asset_copies k WHERE k.asset_id=a.id AND k.step=? AND k.status='verified')
               AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.kind='send' AND j.asset_id=a.id AND j.status IN ('queued','running'))
             ORDER BY a.id",
            &[show["id"].clone(), json!(k)],
        )?;
        for r in rows {
            jobs::enqueue(c, "send", i(show, "id").unwrap_or(0), i(&r, "id"), None, Some(k as i64), &format!("{} → {}", s(&r, "file_name"), s(&loc, "name")))?;
            n += 1;
        }
    }
    Ok(n)
}

/// Every half minute: for each server a station sends to, whether it answers. While it
/// does, the schedule is brought down again now and then, and whatever is still to go is
/// queued. While it does not, nothing is tried.
pub fn start(ctx: Arc<Ctx>) {
    std::thread::spawn(move || {
        let mut since_refresh: HashMap<i64, std::time::Instant> = HashMap::new();
        loop {
            std::thread::sleep(Duration::from_secs(30));
            let shows = db::q(&ctx.db(), "SELECT * FROM shows WHERE remote IS NOT NULL AND remote<>''", &[]).unwrap_or_default();
            let mut answered: HashMap<i64, bool> = HashMap::new();
            for show in shows {
                let Ok((loc, _)) = remote_of(&ctx.db(), &show) else { continue };
                let up = *answered.entry(loc).or_insert_with(|| server_of(&ctx.db(), loc).map(|sv| reachable(&ctx, &sv)).unwrap_or(false));
                if !up {
                    continue;
                }
                let id = i(&show, "id").unwrap_or(0);
                if since_refresh.get(&id).map(|t| t.elapsed() > Duration::from_secs(300)).unwrap_or(true) {
                    since_refresh.insert(id, std::time::Instant::now());
                    if let Err(e) = refresh(&ctx, id) {
                        eprintln!("station: the schedule of show {id} could not be brought down: {e}");
                    }
                }
                let _ = queue_sends(&ctx.db(), &show, Some(loc));
            }
        }
    });
}

/// The server's schedule brought down into a station's show: rows it has are updated,
/// new ones added; those it no longer has go, unless a recording here is sorted to them.
pub fn refresh(ctx: &Ctx, show_id: i64) -> Result<Value> {
    let (show, server, rid) = {
        let c = ctx.db();
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
        let (loc, rid) = remote_of(&c, &show)?;
        (show, server_of(&c, loc)?, rid)
    };
    let theirs = ask(ctx, &server, &format!("/api/station/shows/{rid}"))?;
    let c = ctx.db();
    mirror(&c, &show, &theirs)
}

fn mirror(c: &rusqlite::Connection, show: &Value, theirs: &Value) -> Result<Value> {
    let show_id = i(show, "id").unwrap_or(0);
    let mut ids: HashMap<&str, HashMap<i64, i64>> = HashMap::new();
    let mut counts = serde_json::Map::new();
    c.execute_batch("BEGIN")?;
    let res = (|| -> Result<()> {
        for t in MIRRORED {
            let table = db::table(t)?;
            let mut here: HashMap<i64, i64> = HashMap::new();
            for r in db::q(c, &format!("SELECT id, remote_id FROM {t} WHERE show_id=? AND remote_id IS NOT NULL"), &[json!(show_id)])? {
                here.insert(i(&r, "remote_id").unwrap_or(0), i(&r, "id").unwrap_or(0));
            }
            let mut seen = Vec::new();
            for row in theirs[*t].as_array().cloned().unwrap_or_default() {
                let Some(remote) = i(&row, "id") else { continue };
                let mut body = serde_json::Map::new();
                for col in table.cols {
                    if NOT_MIRRORED.contains(col) {
                        continue;
                    }
                    if let Some(v) = row.get(*col) {
                        body.insert(col.to_string(), v.clone());
                    }
                }
                body.insert("show_id".into(), json!(show_id));
                let local = |what: &str, v: &Value| v.as_i64().and_then(|r| ids.get(what).and_then(|m| m.get(&r)).copied());
                if *t == "sessions" {
                    body.insert("space_id".into(), json!(row.get("space_id").and_then(|v| local("spaces", v))));
                }
                if *t == "inputs" {
                    for (k, what) in [("space_id", "spaces"), ("type_id", "recording_types")] {
                        body.insert(k.into(), json!(row.get(k).and_then(|v| local(what, v))));
                    }
                }
                if *t == "recorders" {
                    for (k, what) in [("space_id", "spaces"), ("type_id", "recording_types")] {
                        body.insert(k.into(), json!(row.get(k).and_then(|v| local(what, v))));
                    }
                    // a clock measured here is not undone by what the server has of it
                    let measured = here.get(&remote).map(|id| db::one(c, "SELECT ticks FROM recorders WHERE id=?", &[json!(id)])).transpose()?.flatten();
                    if measured.is_some_and(|r| r["ticks"]["clock"].is_object()) {
                        body.remove("clock_error");
                    }
                }
                if *t == "ingest_rules" {
                    let mut actions = match row.get("actions") {
                        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(json!({})),
                        Some(v) => v.clone(),
                        None => json!({}),
                    };
                    for (k, what) in [("space_id", "spaces"), ("type_id", "recording_types"), ("session_id", "sessions")] {
                        if let Some(v) = actions.get(k).cloned().filter(|v| !v.is_null()) {
                            actions[k] = json!(local(what, &v));
                        }
                    }
                    body.insert("actions".into(), actions);
                }
                let body = Value::Object(body);
                let id = match here.get(&remote) {
                    Some(&id) => {
                        db::update_row(c, table, id, &body)?;
                        id
                    }
                    None => {
                        let id = db::insert_row(c, table, &body)?;
                        db::exec(c, &format!("UPDATE {t} SET remote_id=? WHERE id=?"), &[json!(remote), json!(id)])?;
                        id
                    }
                };
                if *t == "recorders" {
                    // the same mark is known to both
                    db::exec(c, "UPDATE recorders SET uid=COALESCE(?, uid) WHERE id=?", &[row["uid"].clone(), json!(id)])?;
                }
                ids.entry(t).or_default().insert(remote, id);
                seen.push(remote);
            }
            // gone from the server: gone here too, unless a recording here is sorted to it
            let mut gone = 0;
            for (remote, id) in &here {
                if seen.contains(remote) {
                    continue;
                }
                let used = match *t {
                    "spaces" => db::one(c, "SELECT 1 x FROM assets WHERE space_id=? UNION SELECT 1 FROM sessions WHERE space_id=? AND remote_id IS NULL LIMIT 1", &[json!(id), json!(id)])?,
                    "recording_types" => db::one(c, "SELECT 1 x FROM assets WHERE type_id=? LIMIT 1", &[json!(id)])?,
                    "inputs" => None,
                    "sessions" => db::one(c, "SELECT 1 x FROM assets WHERE session_id=? LIMIT 1", &[json!(id)])?,
                    _ => None,
                };
                if used.is_none() {
                    db::exec(c, &format!("DELETE FROM {t} WHERE id=?"), &[json!(id)])?;
                    gone += 1;
                }
            }
            counts.insert(t.to_string(), json!({"rows": seen.len(), "gone": gone}));
        }
        Ok(())
    })();
    match res {
        Ok(()) => c.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    // the show's own settings that sorting reads
    let s_ = &theirs["show"];
    db::exec(
        c,
        "UPDATE shows SET start_date=?, end_date=?, dates=?, time_source=COALESCE(NULLIF(?, ''), time_source), unsorted_template=COALESCE(?, unsorted_template) WHERE id=?",
        &[s_["start_date"].clone(), s_["end_date"].clone(), match &s_["dates"] { Value::Null => Value::Null, v => json!(v.to_string()) }, json!(s(s_, "time_source")), s_["unsorted_template"].clone(), json!(show_id)],
    )?;
    // the recordings here sorted again by what came down, and their names with them
    for a in db::q(c, "SELECT id FROM assets WHERE show_id=? AND companion_of IS NULL ORDER BY id", &[json!(show_id)])? {
        crate::sort::derive(c, i(&a, "id").unwrap_or(0))?;
    }
    crate::scheme::refresh_show(c, show_id)?;
    Ok(Value::Object(counts))
}

// ---------------------------------------------------------------- the station's page

/// A server's password, kept on this computer apart from the location. Empty clears it.
async fn set_password(State(c): S, P(loc): P<i64>, Json(body): Json<Value>) -> R {
    let conn = c.db();
    server_of(&conn, loc)?;
    let pw = s(&body, "password");
    if pw.is_empty() {
        db::exec(&conn, "DELETE FROM station_secrets WHERE location_id=?", &[json!(loc)])?;
    } else {
        db::exec(&conn, "INSERT INTO station_secrets (location_id, password) VALUES (?,?) ON CONFLICT(location_id) DO UPDATE SET password=excluded.password", &[json!(loc), json!(pw)])?;
    }
    Ok(Json(json!({"ok": true, "password_set": !pw.is_empty()})))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T, crate::api::E> {
    Ok(tokio::task::spawn_blocking(f).await.map_err(|e| anyhow!("{e}"))??)
}

/// The shows a server holds, for a station to choose from.
async fn remote_shows(State(c): S, P(loc): P<i64>) -> R {
    let out = blocking(move || {
        let server = server_of(&c.db(), loc)?;
        let got = ask(&c, &server, "/api/station/shows")?;
        let linked = db::q(&c.db(), "SELECT id, name, remote FROM shows WHERE remote IS NOT NULL", &[])?;
        Ok(json!({"shows": got["shows"], "version": got["version"], "station": station_name(), "linked": linked}))
    })
    .await?;
    Ok(Json(out))
}

/// A show on a server taken on here: a show of this computer's own that stands for it,
/// with the server's schedule, and a cascade that copies each card to this computer's
/// cache and sends it on to the server. Taken on twice, the one already here is kept.
async fn link(State(c): S, Json(body): Json<Value>) -> R {
    let out = blocking(move || {
        let loc = i(&body, "location_id").ok_or_else(|| anyhow!("which server?"))?;
        let rid = i(&body, "show_id").ok_or_else(|| anyhow!("which show on the server?"))?;
        let cache = i(&body, "cache_location_id").ok_or_else(|| anyhow!("which storage on this computer is the cards copied to first?"))?;
        let server = server_of(&c.db(), loc)?;
        let theirs = ask(&c, &server, &format!("/api/station/shows/{rid}"))?;
        let conn = c.db();
        let cache_loc = db::must(&conn, "SELECT * FROM storage_locations WHERE id=?", &[json!(cache)], "storage location")?;
        if !matches!(storage::root_of(&cache_loc), Root::Fs(_)) {
            bail!("{} is not storage on this computer", s(&cache_loc, "name"));
        }
        let remote = json!({"location_id": loc, "show_id": rid}).to_string();
        for sh in db::q(&conn, "SELECT * FROM shows WHERE remote IS NOT NULL", &[])? {
            if remote_of(&conn, &sh).ok() == Some((loc, rid)) {
                let counts = mirror(&conn, &sh, &theirs)?;
                return Ok(json!({"show": db::must(&conn, "SELECT * FROM shows WHERE id=?", &[sh["id"].clone()], "show")?, "brought_down": counts, "already": true}));
            }
        }
        let algo = s(&theirs, "algo");
        let standard = match db::one(&conn, "SELECT id FROM storage_standards WHERE copies=1 AND verify='checksum' AND algo=? ORDER BY id LIMIT 1", &[json!(algo)])? {
            Some(r) => i(&r, "id").unwrap_or(0),
            None => db::insert(&conn, "INSERT INTO storage_standards (name, copies, verify, algo, notes) VALUES (?,1,'checksum',?,?)", &[json!(format!("Station ({algo})")), json!(algo), json!("one copy on the server besides this computer's, checked by checksum")])?,
        };
        let sv = &theirs["show"];
        let server_name = db::must(&conn, "SELECT name FROM storage_locations WHERE id=?", &[json!(loc)], "storage location")?;
        let steps = json!([
            {"location_id": cache, "cache": true, "clear": body["clear"].as_bool().unwrap_or(false)},
            {"location_id": loc},
        ]);
        let cascade = db::insert(&conn, "INSERT INTO cascades (name, steps, notes) VALUES (?,?,?)", &[json!(format!("{} → {}", s(&cache_loc, "name"), s(&server_name, "name"))), steps, json!("made when a show on a server was taken on at this station")])?;
        let show = db::insert(
            &conn,
            "INSERT INTO shows (name, code, venue, venue_address, start_date, end_date, dates, folder_name, standard_id, cascade_id, time_source, unsorted_template, notes, remote)
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            &[
                sv["name"].clone(), sv["code"].clone(), sv["venue"].clone(), sv["venue_address"].clone(), sv["start_date"].clone(), sv["end_date"].clone(),
                match &sv["dates"] { Value::Null => Value::Null, v => json!(v.to_string()) },
                sv["folder_name"].clone(), json!(standard), json!(cascade), json!(s(sv, "time_source")), sv["unsorted_template"].clone(),
                json!(format!("offloaded here for the show on {}", server.url)), json!(remote),
            ],
        )?;
        let sh = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(show)], "show")?;
        let counts = mirror(&conn, &sh, &theirs)?;
        Ok(json!({"show": db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(show)], "show")?, "brought_down": counts}))
    })
    .await?;
    Ok(Json(out))
}

/// How a station's show stands with its server: whether it answers, and how much is
/// still to send.
async fn status(State(c): S, P(id): P<i64>) -> R {
    let out = blocking(move || {
        let (show, loc) = {
            let conn = c.db();
            let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
            match remote_of(&conn, &show) {
                Ok((loc, _)) => (show, loc),
                Err(_) => return Ok(json!({"station": false})),
            }
        };
        let server = server_of(&c.db(), loc)?;
        let up = reachable(&c, &server);
        let conn = c.db();
        let steps = server_steps(&conn, &show)?;
        let k = steps.first().map(|(k, _)| *k as i64).unwrap_or(-1);
        let counts = db::one(
            &conn,
            "SELECT COUNT(*) total,
               COALESCE(SUM(EXISTS (SELECT 1 FROM asset_copies k WHERE k.asset_id=a.id AND k.step=? AND k.status='verified')),0) sent,
               COALESCE(SUM(CASE WHEN EXISTS (SELECT 1 FROM asset_copies k WHERE k.asset_id=a.id AND k.step=? AND k.status='verified') THEN 0 ELSE a.size END),0) bytes_to_go
             FROM assets a WHERE a.show_id=? AND a.status IN ('copied','verified') AND a.hash IS NOT NULL",
            &[json!(k), json!(k), json!(id)],
        )?;
        let failing = db::q(&conn, "SELECT label, message AS error, finished_at FROM jobs WHERE show_id=? AND kind='send' AND status='failed' ORDER BY id DESC LIMIT 5", &[json!(id)]).unwrap_or_default();
        let running = db::one(&conn, "SELECT COUNT(*) n FROM jobs WHERE show_id=? AND kind='send' AND status IN ('queued','running')", &[json!(id)])?;
        let has_password = db::one(&conn, "SELECT 1 x FROM station_secrets WHERE location_id=?", &[json!(loc)])?.is_some();
        Ok(json!({"station": true, "name": station_name(), "server": server.url, "reachable": up, "password_set": has_password, "recordings": counts, "queued": running.map(|r| r["n"].clone()), "recent_failures": failing}))
    })
    .await?;
    Ok(Json(out))
}

async fn refresh_now(State(c): S, P(id): P<i64>) -> R {
    Ok(Json(blocking(move || refresh(&c, id)).await?))
}

async fn send_now(State(c): S, P(id): P<i64>) -> R {
    let conn = c.db();
    let show = db::must(&conn, "SELECT * FROM shows WHERE id=?", &[json!(id)], "show")?;
    Ok(Json(json!({"queued": queue_sends(&conn, &show, None)?})))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server's schedule comes down with its own ids turned into this computer's: a
    /// session's room, and what a filter files a recording to. A row the server no longer
    /// has goes, unless a recording here is sorted to it.
    #[test]
    fn a_servers_schedule_comes_down_with_its_ids_made_local() {
        let dir = std::env::temp_dir().join(format!("wyvern-station-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = db::open(&dir.join("t.db")).unwrap();
        c.execute("INSERT INTO shows (id, name, folder_name) VALUES (1, 'S', 's')", []).unwrap();
        // ids on this computer that are not the server's
        c.execute("INSERT INTO spaces (id, show_id, name) VALUES (40, 1, 'Mine')", []).unwrap();
        let show = db::must(&c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap();
        let theirs = |sessions: Value| {
            json!({
                "show": {"time_source": "auto", "start_date": "2026-12-14", "end_date": "2026-12-14"},
                "spaces": [{"id": 7, "show_id": 9, "name": "Room A", "code": "RA", "delivery_location_id": 3}, {"id": 8, "show_id": 9, "name": "Room B"}],
                "recording_types": [{"id": 2, "show_id": 9, "code": "PGM", "name": "Programme", "folder_template": "{space}", "name_template": "{original}"}],
                "sessions": sessions,
                "ingest_rules": [{"id": 5, "show_id": 9, "name": "room B cards", "conditions": [], "actions": {"space_id": 8, "type_id": 2}}],
                "inputs": [{"id": 4, "show_id": 9, "space_id": 8, "name": "Cam 1", "type_id": 2, "label": "Wide"}],
                "recorders": [{"id": 6, "show_id": 9, "uid": "abc", "name": "Tascam", "kind": "tascam", "space_id": 8, "clock_error": 40}],
            })
        };
        let got = mirror(&c, &show, &theirs(json!([{"id": 11, "show_id": 9, "space_id": 7, "title": "Opening", "date": "2026-12-14"}, {"id": 12, "show_id": 9, "space_id": 8, "title": "Close", "date": "2026-12-14"}]))).unwrap();
        assert_eq!(got["sessions"]["rows"], json!(2));
        let local = |t: &str, remote: i64| i(&db::must(&c, &format!("SELECT id FROM {t} WHERE remote_id=?"), &[json!(remote)], t).unwrap(), "id").unwrap();
        let (a, b, pgm) = (local("spaces", 7), local("spaces", 8), local("recording_types", 2));
        assert!(a != 7 && b != 8);
        assert_eq!(i(&db::must(&c, "SELECT space_id FROM sessions WHERE remote_id=11", &[], "s").unwrap(), "space_id"), Some(a));
        let wide = db::must(&c, "SELECT * FROM inputs WHERE remote_id=4", &[], "input").unwrap();
        assert_eq!((i(&wide, "space_id"), i(&wide, "type_id"), s(&wide, "label")), (Some(b), Some(pgm), "Wide".into()));
        let tascam = db::must(&c, "SELECT * FROM recorders WHERE remote_id=6", &[], "r").unwrap();
        assert_eq!((s(&tascam, "uid"), i(&tascam, "space_id"), i(&tascam, "clock_error")), ("abc".into(), Some(local("spaces", 8)), Some(40)));
        let rule = db::must(&c, "SELECT actions FROM ingest_rules WHERE remote_id=5", &[], "r").unwrap();
        assert_eq!((i(&rule["actions"], "space_id"), i(&rule["actions"], "type_id")), (Some(b), Some(pgm)));
        assert_eq!(db::must(&c, "SELECT delivery_location_id FROM spaces WHERE remote_id=7", &[], "s").unwrap()["delivery_location_id"], Value::Null);
        // brought down again: nothing doubled; the session gone from the server goes, but not one a recording is sorted to
        c.execute("INSERT INTO assets (show_id, source_path, rel_path, file_name, size, mtime, session_id, created_at) VALUES (1, 'x', 'x', 'x', 1, 0, ?, '')", [local("sessions", 12)]).unwrap();
        mirror(&c, &show, &theirs(json!([{"id": 13, "show_id": 9, "space_id": 7, "title": "Late addition", "date": "2026-12-14"}]))).unwrap();
        let titles: Vec<String> = db::q(&c, "SELECT title FROM sessions ORDER BY id", &[]).unwrap().iter().map(|r| s(r, "title")).collect();
        assert_eq!(titles, ["Close", "Late addition"]);
        assert_eq!(db::q(&c, "SELECT id FROM spaces", &[]).unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn query_values_are_made_safe_for_a_url() {
        assert_eq!(enc("CAM A/clip 01.MOV"), "CAM%20A%2Fclip%2001.MOV");
        assert_eq!(query(&[("a", "x&y".into()), ("b", "é".into())]), "a=x%26y&b=%C3%A9");
    }
}

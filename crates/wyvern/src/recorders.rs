//! Recorder setup: every machine that records at the show, which room it is in, what it
//! should name its recordings, and whether it is ready. A HyperDeck or an ATEM is set
//! over the network; anything else has a list of things to do by hand. A card can be
//! marked with whose it is (`WYVERN.TXT` in its root), and offload reads that back: the
//! recordings on it are that recorder's, in its room, their times moved by what its
//! clock was out.

use crate::api::{E, R, S};
use crate::db::{self, i, s};
use crate::{atem, cards, hyperdeck, Ctx};
use anyhow::{anyhow, bail, Result};
use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::NaiveDateTime;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Driver {
    HyperDeck,
    Atem,
}

struct Kind {
    id: &'static str,
    label: &'static str,
    driver: Option<Driver>,
    /// The most characters of a name of its own it takes, and what kind. 0: it takes none.
    max: usize,
    name_help: &'static str,
}

const KINDS: &[Kind] = &[
    Kind { id: "hyperdeck", label: "Blackmagic HyperDeck", driver: Some(Driver::HyperDeck), max: 60, name_help: "" },
    Kind { id: "atem", label: "Blackmagic ATEM that records", driver: Some(Driver::Atem), max: 60, name_help: "" },
    Kind { id: "tascam", label: "Tascam portable recorder (DR-40X and others)", driver: None, max: 6,
           name_help: "In its menu, FILE NAME: set TYPE to WORD, and the word to" },
    Kind { id: "zoom", label: "Zoom portable recorder", driver: None, max: 0, name_help: "" },
    Kind { id: "sony", label: "Sony camera", driver: None, max: 30, name_help: "In its file name settings, use a title, and set the title to" },
    Kind { id: "canon", label: "Canon camera", driver: None, max: 5, name_help: "In its file name settings, set the user-defined field to" },
    Kind { id: "atomos", label: "Atomos recorder", driver: None, max: 30, name_help: "Where it lets its clip name be set, set it to" },
    Kind { id: "other", label: "Something else", driver: None, max: 30, name_help: "If its file name can be set, set it to" },
];

fn kind(id: &str) -> Result<&'static Kind> {
    KINDS.iter().find(|k| k.id == id).ok_or_else(|| anyhow!("{id} is not a kind of recorder Wyvern knows"))
}

pub fn routes() -> Router<Arc<Ctx>> {
    Router::new()
        .route("/api/recorders/kinds", get(|| async { Json(Value::Array(KINDS.iter().map(|k| json!({"id": k.id, "label": k.label, "network": k.driver.is_some(), "card": cards::wants(k.id).says, "card_source": cards::wants(k.id).source, "card_here": cards::wants(k.id).here})).collect())) }))
        .route("/api/shows/{id}/recorders", get(list))
        .route("/api/shows/{id}/card", get(card))
        .route("/api/cards", get(disks))
        .route("/api/recorders/{id}/format", post(format_card))
        .route("/api/recorders/{id}/check", post(check))
        .route("/api/recorders/{id}/name", post(name))
        .route("/api/recorders/{id}/record", post(record))
        .route("/api/recorders/{id}/tick", post(tick))
        .route("/api/recorders/{id}/clock", post(clock))
        .route("/api/recorders/{id}/mark", post(mark))
}

// ---------------------------------------------------------------- what each should be

/// A recorder, as it is about to be saved: a mistake in it is said before it is kept.
pub fn valid(c: &Connection, r: &Value) -> Result<()> {
    if s(r, "name").trim().is_empty() {
        bail!("a recorder needs a name");
    }
    let k = kind(&s(r, "kind"))?;
    if k.driver.is_some() {
        host_port(&s(r, "address"), 1)?;
    }
    let f = s(r, "card_format");
    if !f.is_empty() && !cards::CHOICES.iter().any(|(id, _)| *id == f) {
        bail!("{f} is not a format Wyvern makes");
    }
    for (key, table) in [("space_id", "spaces"), ("type_id", "recording_types")] {
        if let Some(id) = i(r, key) {
            if db::one(c, &format!("SELECT 1 x FROM {table} WHERE id=? AND show_id=?"), &[json!(id), r["show_id"].clone()])?.is_none() {
                bail!("that {} is not one of this show's", if key == "space_id" { "space" } else { "type" });
            }
        }
    }
    Ok(())
}

/// Letters, digits, `-` and `_`: what every recorder and every disk takes.
fn plain(v: &str) -> String {
    let mut out = String::new();
    for c in v.chars().filter(|c| !matches!(c, '\'' | '\u{2019}')) {
        let c = if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' };
        if !(matches!(c, '-' | '_') && out.ends_with(['-', '_'])) {
            out.push(c);
        } else if c == '_' {
            // between a hyphen and an underscore, the underscore parts the pieces of a name
            out.pop();
            out.push('_');
        }
    }
    out.trim_matches(['-', '_']).to_string()
}

pub const NAME_TEMPLATE: &str = "{space}_{recorder}";

/// What a recorder should name its recordings, and whether that had to be cut to fit it.
fn wanted(r: &Value, show: &Value, spaces: &[Value], types: &[Value]) -> (String, bool) {
    let Ok(k) = kind(&s(r, "kind")) else { return (String::new(), false) };
    if k.max == 0 {
        return (String::new(), false);
    }
    let find = |of: &[Value], key: &str| i(r, key).and_then(|id| of.iter().find(|x| i(x, "id") == Some(id)).cloned()).unwrap_or(Value::Null);
    let short = |v: &Value| Some(s(v, "code")).filter(|c| !c.trim().is_empty()).unwrap_or_else(|| s(v, "name"));
    let tpl = Some(s(r, "name_template")).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| NAME_TEMPLATE.into());
    let full = plain(
        &tpl.replace("{show}", &short(show))
            .replace("{space}", &short(&find(spaces, "space_id")))
            .replace("{type}", &s(&find(types, "type_id"), "code"))
            .replace("{recorder}", &s(r, "name")),
    );
    if k.max <= 6 {
        // a short field on a small screen: capitals and digits only
        let v: String = full.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_uppercase();
        return (v.chars().take(k.max).collect(), v.len() > k.max);
    }
    (full.chars().take(k.max).collect::<String>().trim_end_matches(['-', '_']).to_string(), full.len() > k.max)
}

/// A recorder with what it should be named, what is left to do, and what is wrong.
fn described(r: &Value, show: &Value, spaces: &[Value], types: &[Value]) -> Value {
    let (want, cut) = wanted(r, show, spaces, types);
    let k = kind(&s(r, "kind")).ok();
    let network = k.is_some_and(|k| k.driver.is_some());
    let ticks = &r["ticks"];
    let mut steps = Vec::new();
    let mut step = |id: &str, text: String, done: bool| steps.push(json!({"id": id, "text": text, "done": done, "at": ticks[id]["at"]}));
    if !network {
        step("format", "Format its card: here, or in the recorder itself".into(), ticks["format"].is_object());
        step("mark", "Mark its card as its own, after formatting: formatting takes the mark off".into(), ticks["mark"].is_object());
        if ticks["format"]["here"] == json!(true) && k.is_some_and(|k| !cards::wants(k.id).here) {
            step("trial", "Try a card formatted here in it: its maker says to format in the recorder".into(), ticks["trial"].is_object());
        }
        if let Some(k) = k.filter(|k| k.max > 0) {
            // ticked for one name, it is not done for another
            step("name", format!("{} {want}", k.name_help), !want.is_empty() && ticks["name"]["name"] == json!(want));
        }
        step("clock", "Set its date and time, or measure how far out they are".into(), ticks["clock"].is_object());
    }
    step("test", "Record a short test and play it back".into(), ticks["test"].is_object());
    let mut left: Vec<String> = Vec::new();
    let read = &r["reading"];
    if network {
        if read.is_null() {
            left.push("not checked yet".into());
        } else if read["ok"] != json!(true) {
            left.push(s(read, "error"));
        } else {
            if read["name"] != json!(want) {
                left.push("its name is not set".into());
            }
            if !read["media"].as_array().is_some_and(|m| m.iter().any(|x| x["ready"] == json!(true) && x["seconds"] != json!(0))) {
                left.push("nothing in it to record to".into());
            }
            if let Some(t) = read["trouble"].as_str() {
                left.push(t.into());
            }
        }
    }
    let todo = steps.iter().filter(|x| x["done"] != json!(true)).count();
    if todo > 0 {
        left.push(format!("{todo} thing{} to do by hand", if todo == 1 { "" } else { "s" }));
    }
    let mut out = r.clone();
    out["network"] = json!(network);
    out["want"] = json!(want);
    out["cut"] = json!(cut);
    out["steps"] = json!(steps);
    out["left"] = json!(left);
    out
}

struct Around {
    show: Value,
    spaces: Vec<Value>,
    types: Vec<Value>,
}

fn around(c: &Connection, show_id: i64) -> Result<Around> {
    Ok(Around {
        show: db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?,
        spaces: db::q(c, "SELECT * FROM spaces WHERE show_id=?", &[json!(show_id)])?,
        types: db::q(c, "SELECT * FROM recording_types WHERE show_id=?", &[json!(show_id)])?,
    })
}

fn one(c: &Connection, id: i64) -> Result<Value> {
    let r = db::must(c, "SELECT * FROM recorders WHERE id=?", &[json!(id)], "recorder")?;
    let a = around(c, i(&r, "show_id").unwrap_or(0))?;
    Ok(described(&r, &a.show, &a.spaces, &a.types))
}

async fn list(State(c): S, Path(id): Path<i64>) -> R {
    let conn = c.db();
    let a = around(&conn, id)?;
    let mut rows: Vec<Value> = db::q(&conn, "SELECT * FROM recorders WHERE show_id=? ORDER BY sort_order, id", &[json!(id)])?
        .iter().map(|r| described(r, &a.show, &a.spaces, &a.types)).collect();
    // two that name their recordings alike cannot be told apart by them
    let names: Vec<String> = rows.iter().map(|r| s(r, "want").to_lowercase()).collect();
    for (n, r) in rows.iter_mut().enumerate() {
        r["same_name"] = json!(!names[n].is_empty() && names.iter().filter(|x| **x == names[n]).count() > 1);
    }
    Ok(Json(Value::Array(rows)))
}

// ---------------------------------------------------------------- over the network

/// "10.0.0.5", "deck.local:9993", "[fe80::1]:9993": host and port.
fn host_port(v: &str, usual: u16) -> Result<(String, u16)> {
    let v = v.trim();
    if v.is_empty() {
        bail!("it needs its network address");
    }
    if v.contains(['/', ' ', '@']) {
        bail!("{v} is not an address: write it as 192.168.1.20, or as a name");
    }
    if v.parse::<std::net::Ipv6Addr>().is_ok() {
        return Ok((v.into(), usual));
    }
    match v.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => Ok((h.trim_matches(['[', ']']).into(), p.parse().map_err(|_| anyhow!("{p} is not a port"))?)),
        Some(_) => bail!("{v} is not an address"),
        None => Ok((v.into(), usual)),
    }
}

fn resolve(v: &str, usual: u16) -> Result<SocketAddr> {
    let (h, p) = host_port(v, usual)?;
    let all: Vec<SocketAddr> = (h.as_str(), p).to_socket_addrs().map_err(|e| anyhow!("{h} was not found: {e}"))?.collect();
    all.iter().find(|a| a.is_ipv4()).or(all.first()).copied().ok_or_else(|| anyhow!("{h} was not found"))
}

enum Ask {
    Read,
    Name,
    Record(bool),
}

/// Ask something of a recorder, and keep what it said. The database is not held while
/// the network is waited for.
async fn over_network(c: Arc<Ctx>, id: i64, ask: Ask) -> Result<Value> {
    tokio::task::spawn_blocking(move || {
        let r = one(&c.db(), id)?;
        let d = kind(&s(&r, "kind"))?.driver.ok_or_else(|| anyhow!("this recorder is not set over the network"))?;
        let want = s(&r, "want");
        if matches!(ask, Ask::Name) && want.is_empty() {
            bail!("there is no name to set: give it a space, or a name of its own");
        }
        let address = s(&r, "address");
        let got = match d {
            Driver::HyperDeck => resolve(&address, 9993).and_then(|a| match ask {
                Ask::Read => hyperdeck::read(a),
                Ask::Name => hyperdeck::set_name(a, &want),
                Ask::Record(on) => hyperdeck::record(a, on),
            }),
            Driver::Atem => resolve(&address, 9910).and_then(|a| match ask {
                Ask::Read => atem::read(a),
                Ask::Name => atem::set_name(a, &want),
                Ask::Record(on) => atem::record(a, on),
            }),
        };
        let conn = c.db();
        let reading = match (&got, &ask) {
            (Ok(v), _) => {
                let mut v = v.clone();
                v["ok"] = json!(true);
                v
            }
            (Err(e), Ask::Read) => json!({"ok": false, "error": e.to_string()}),
            // refused: what was known of it still stands, and the person is told why
            (Err(_), _) => return Err(got.unwrap_err()),
        };
        let mut reading = reading;
        reading["at"] = json!(db::now());
        // only if it is still the machine that was asked
        db::exec(&conn, "UPDATE recorders SET reading=? WHERE id=? AND address=? AND kind=?", &[reading, json!(id), json!(address), r["kind"].clone()])?;
        one(&conn, id)
    })
    .await?
}

async fn check(State(c): S, Path(id): Path<i64>) -> R {
    Ok(Json(over_network(c, id, Ask::Read).await?))
}
async fn name(State(c): S, Path(id): Path<i64>) -> R {
    Ok(Json(over_network(c, id, Ask::Name).await?))
}
async fn record(State(c): S, Path(id): Path<i64>, Json(b): Json<Value>) -> R {
    let on = b["on"].as_bool().ok_or_else(|| anyhow!("say whether to record or to stop"))?;
    Ok(Json(over_network(c, id, Ask::Record(on)).await?))
}

// ---------------------------------------------------------------- by hand

fn set_tick(c: &Connection, r: &Value, step: &str, v: Option<Value>) -> Result<()> {
    let mut t = r["ticks"].as_object().cloned().unwrap_or_default();
    match v {
        Some(mut v) => {
            v["at"] = json!(db::now());
            t.insert(step.into(), v);
        }
        None => {
            t.remove(step);
        }
    }
    db::exec(c, "UPDATE recorders SET ticks=? WHERE id=?", &[Value::Object(t), r["id"].clone()])?;
    Ok(())
}

async fn tick(State(c): S, Path(id): Path<i64>, Json(b): Json<Value>) -> R {
    let conn = c.db();
    let r = one(&conn, id)?;
    let step = s(&b, "step");
    if !r["steps"].as_array().is_some_and(|a| a.iter().any(|x| s(x, "id") == step)) {
        return Err(anyhow!("this recorder has nothing called {step} to do").into());
    }
    let on = b["on"].as_bool().unwrap_or(true);
    set_tick(&conn, &r, &step, on.then(|| if step == "name" { json!({"name": r["want"]}) } else { json!({}) }))?;
    if step == "format" && on {
        // whatever mark the card had went with the formatting
        let r = one(&conn, id)?;
        set_tick(&conn, &r, "mark", None)?;
    }
    Ok(Json(one(&conn, id)?))
}

/// `shown`: what the recorder's clock says at this moment; or `right`: that it is right.
/// Kept as the seconds it is ahead of this computer's clock.
async fn clock(State(c): S, Path(id): Path<i64>, Json(b): Json<Value>) -> R {
    let error = if b["right"] == json!(true) {
        0
    } else {
        let v = s(&b, "shown").replace(' ', "T");
        let shown = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"].iter().find_map(|f| NaiveDateTime::parse_from_str(&v, f).ok()).ok_or_else(|| anyhow!("{v} is not a date and time"))?;
        // pressing the button is not more exact than this
        Some((shown - chrono::Local::now().naive_local()).num_seconds()).filter(|n| n.abs() > 2).unwrap_or(0)
    };
    let conn = c.db();
    db::exec(&conn, "UPDATE recorders SET clock_error=? WHERE id=?", &[json!(error), json!(id)])?;
    let r = db::must(&conn, "SELECT * FROM recorders WHERE id=?", &[json!(id)], "recorder")?;
    set_tick(&conn, &r, "clock", Some(json!({})))?;
    Ok(Json(one(&conn, id)?))
}

// ---------------------------------------------------------------- marks on cards

pub const MARK: &str = "WYVERN.TXT";
const FIRST: &str = "WYVERN RECORDER CARD";

/// What a mark says: its lines of `Name: value`.
pub fn read_mark(path: &FsPath) -> Option<HashMap<String, String>> {
    use std::io::Read;
    let mut b = Vec::new();
    std::fs::File::open(path).ok()?.take(8192).read_to_end(&mut b).ok()?;
    let t = String::from_utf8_lossy(&b);
    let mut lines = t.trim_start_matches('\u{feff}').lines();
    if lines.next()?.trim() != FIRST {
        return None;
    }
    Some(lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string())).collect())
}

/// Is this file a mark that Wyvern put on a card? It is not something to offload.
pub fn is_mark(path: &FsPath) -> bool {
    path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(MARK)) && read_mark(path).is_some()
}

/// The mark that covers a source: in the folder itself, or further up its own drive
/// (a folder on a card was chosen rather than the card).
fn mark_over(src: &FsPath, roots: &[PathBuf]) -> Option<HashMap<String, String>> {
    let src = std::fs::canonicalize(src).unwrap_or_else(|_| src.into());
    let roots: Vec<PathBuf> = roots.iter().map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.clone())).collect();
    let drive = src.ancestors().find(|a| a.parent().is_some_and(|p| roots.iter().any(|r| r == p)));
    for a in src.ancestors() {
        if let Some(m) = read_mark(&a.join(MARK)) {
            return Some(m);
        }
        // a folder that is not on a drive is looked in, and not above
        if drive.is_none_or(|d| d == a) {
            break;
        }
    }
    None
}

fn mark_text(r: &Value, a: &Around) -> String {
    let line = |v: &str| v.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string();
    let find = |of: &[Value], key: &str, what: &str| i(r, key).and_then(|id| of.iter().find(|x| i(x, "id") == Some(id))).map(|x| line(&s(x, what))).unwrap_or_default();
    [
        FIRST.to_string(),
        "This card belongs to the recorder named here. Leave this file on it. Wyvern reads it when the card is offloaded.".into(),
        "Formatting the card removes it: mark the card again afterwards.".into(),
        String::new(),
        format!("Recorder: {}", line(&s(r, "name"))),
        format!("Room: {}", find(&a.spaces, "space_id", "name")),
        format!("Type: {}", find(&a.types, "type_id", "code")),
        format!("Show: {}", line(&s(&a.show, "name"))),
        format!("Clock ahead by seconds: {}", i(r, "clock_error").unwrap_or(0)),
        format!("Marked: {}", db::now()),
        format!("Id: {}", s(r, "uid")),
        String::new(),
    ]
    .join("\r\n")
}

/// macOS keeps notes of its own beside a file it writes to a card, as `._NAME`. A
/// recorder has no use for the one beside something Wyvern just made.
fn tidy(made: &FsPath) {
    if let Some(n) = made.file_name() {
        let _ = std::fs::remove_file(made.with_file_name(format!("._{}", n.to_string_lossy())));
    }
}

/// Put the mark in the root of a drive. Only ever in the root of one, and never over a
/// file that is not a mark; nothing else on the card is touched.
fn put_mark(root: &FsPath, roots: &[PathBuf], text: &str) -> Result<()> {
    let real = std::fs::canonicalize(root).map_err(|e| anyhow!("{} is not there: {e}", root.display()))?;
    let on = |r: &PathBuf| std::fs::canonicalize(r).is_ok_and(|r| real.parent() == Some(r.as_path()));
    if !real.is_dir() || !roots.iter().any(on) {
        bail!("{} is not the root of a card or drive attached to this computer", root.display());
    }
    let at = real.join(MARK);
    if std::fs::symlink_metadata(&at).is_ok() && !is_mark(&at) {
        bail!("there is already a {MARK} on it that Wyvern did not write: it was left alone");
    }
    let put = || -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&at)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()
    };
    put().map_err(|e| anyhow!("the card could not be written to: {e}. Is it locked?"))?;
    tidy(&at);
    if std::fs::read(&at).ok().as_deref() != Some(text.as_bytes()) {
        bail!("the mark did not read back as it was written: do not trust this card");
    }
    Ok(())
}

async fn mark(State(c): S, Path(id): Path<i64>, Json(b): Json<Value>) -> R {
    Ok(Json(
        tokio::task::spawn_blocking(move || -> Result<Value> {
            let (r, a) = {
                let conn = c.db();
                let r = db::must(&conn, "SELECT * FROM recorders WHERE id=?", &[json!(id)], "recorder")?;
                let a = around(&conn, i(&r, "show_id").unwrap_or(0))?;
                (r, a)
            };
            let root = PathBuf::from(s(&b, "path"));
            let roots = crate::api::media_roots();
            if let Some(why) = cards::in_use(&c.db(), &c.data_dir, std::slice::from_ref(&root))? {
                bail!("{} is not marked: {why}", root.display());
            }
            // a card that is another recorder's is only made this one's when that is asked for
            if let Some(m) = read_mark(&root.join(MARK)).filter(|m| b["replace"] != json!(true) && m.get("id") != Some(&s(&r, "uid"))) {
                bail!("this card is marked as {}'s", m.get("recorder").map(String::as_str).unwrap_or("another recorder"));
            }
            put_mark(&root, &roots, &mark_text(&r, &a))?;
            let conn = c.db();
            let r = db::must(&conn, "SELECT * FROM recorders WHERE id=?", &[json!(id)], "recorder")?;
            let n = r["ticks"]["mark"]["cards"].as_i64().unwrap_or(0) + 1;
            set_tick(&conn, &r, "mark", Some(json!({"cards": n})))?;
            one(&conn, id)
        })
        .await??,
    ))
}

async fn disks(State(c): S) -> R {
    Ok(Json(tokio::task::spawn_blocking(move || cards::list(&c)).await??))
}

/// Format a card for a recorder and mark it as its own.
async fn format_card(State(c): S, Path(id): Path<i64>, Json(b): Json<Value>) -> R {
    Ok(Json(tokio::task::spawn_blocking(move || prepare(&c, id, &b, &crate::api::media_roots())).await??))
}

fn prepare(c: &Ctx, id: i64, b: &Value, roots: &[PathBuf]) -> Result<Value> {
    let (r, a) = {
        let conn = c.db();
        let r = db::must(&conn, "SELECT * FROM recorders WHERE id=?", &[json!(id)], "recorder")?;
        let a = around(&conn, i(&r, "show_id").unwrap_or(0))?;
        (r, a)
    };
    let kind = s(&r, "kind");
    let agreed = cards::Agreed { disk: s(b, "disk"), print: s(b, "print"), lose: i(b, "lose").unwrap_or(0), unknown: b["unknown"] == json!(true) };
    let plan = cards::plan(&kind, &s(&r, "card_format"), b["size"].as_u64().ok_or_else(|| anyhow!("the card's size is missing"))?)?;
    let at = cards::format(c, &agreed, &plan, &s(&r, "name"))?;
    let done = |mark: bool| -> Result<()> {
        let conn = c.db();
        let fresh = || db::must(&conn, "SELECT * FROM recorders WHERE id=?", &[json!(id)], "recorder");
        set_tick(&conn, &fresh()?, "format", Some(json!({"here": true})))?;
        if mark {
            let r = fresh()?;
            let n = r["ticks"]["mark"]["cards"].as_i64().unwrap_or(0) + 1;
            set_tick(&conn, &r, "mark", Some(json!({"cards": n})))?;
        }
        Ok(())
    };
    done(false)?;
    for f in cards::wants(&kind).folders {
        std::fs::create_dir_all(at.join(f)).map_err(|e| anyhow!("the card was formatted, but the folder {f} could not be made on it: {e}"))?;
        tidy(&at.join(f));
    }
    put_mark(&at, roots, &mark_text(&r, &a)).map_err(|e| anyhow!("the card was formatted, but not marked: {e}"))?;
    done(true)?;
    let mut out = one(&c.db(), id)?;
    out["made"] = json!({"format": plan.words, "name": at.file_name().map(|n| n.to_string_lossy()), "path": at.to_string_lossy()});
    if b["eject"] == json!(true) {
        out["made"]["ejected"] = match cards::eject(&agreed.disk) {
            Ok(()) => json!(true),
            Err(e) => json!(e.to_string()),
        };
    }
    Ok(out)
}

/// Whose card a source is, by its mark: a recorder of this show; or, where the mark was
/// made on another computer for a show of the same name, what the mark itself says.
fn whose(c: &Connection, show_id: i64, m: &HashMap<String, String>) -> Result<Value> {
    let get = |k: &str| m.get(k).cloned().unwrap_or_default();
    if let Some(r) = db::one(c, "SELECT * FROM recorders WHERE show_id=? AND uid=?", &[json!(show_id), json!(get("id"))])? {
        return Ok(as_offload(&r));
    }
    let a = around(c, show_id)?;
    let same = |x: &str, y: &str| !x.trim().is_empty() && x.trim().to_lowercase() == y.trim().to_lowercase();
    if !same(&s(&a.show, "name"), &get("show")) {
        return Ok(json!({"other_show": get("show"), "name": get("recorder")}));
    }
    let id_of = |of: &[Value], key: &str, v: &str| of.iter().find(|x| same(&s(x, key), v)).map(|x| x["id"].clone()).unwrap_or(Value::Null);
    Ok(json!({"id": null, "name": get("recorder"), "space_id": id_of(&a.spaces, "name", &get("room")), "type_id": id_of(&a.types, "code", &get("type")),
              "shift": -get("clock ahead by seconds").parse::<i64>().unwrap_or(0)}))
}

fn as_offload(r: &Value) -> Value {
    json!({"id": r["id"], "name": r["name"], "space_id": r["space_id"], "type_id": r["type_id"], "shift": -i(r, "clock_error").unwrap_or(0)})
}

/// The recorder an offload is of: the one chosen (`recorder_id`), none if 0, else
/// whoever's mark is on the card.
pub fn for_offload(c: &Connection, show_id: i64, src: &FsPath, chosen: Option<i64>) -> Result<Option<Value>> {
    match chosen {
        Some(0) => Ok(None),
        Some(id) => Ok(Some(as_offload(&db::must(c, "SELECT * FROM recorders WHERE id=? AND show_id=?", &[json!(id), json!(show_id)], "recorder")?))),
        None => match mark_over(src, &crate::api::media_roots()) {
            Some(m) => Ok(Some(whose(c, show_id, &m)?).filter(|w| w["other_show"].is_null())),
            None => Ok(None),
        },
    }
}

async fn card(State(c): S, Path(id): Path<i64>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>, E> {
    let path = PathBuf::from(q.get("path").cloned().unwrap_or_default());
    let m = tokio::task::spawn_blocking(move || mark_over(&path, &crate::api::media_roots())).await?;
    Ok(Json(match m {
        Some(m) => whose(&c.db(), id, &m)?,
        None => Value::Object(Map::new()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sort;

    fn show(c: &Connection) -> (i64, i64, i64) {
        let show = db::insert(c, "INSERT INTO shows (name, code, folder_name, start_date, end_date, time_source) VALUES ('Big Show','BS','Big-Show','2026-12-10','2026-12-10','mtime_end')", &[]).unwrap();
        db::seed_show(c, show).unwrap();
        let sp = |n: &str, code: &str| db::insert(c, "INSERT INTO spaces (show_id, name, code) VALUES (?,?,?)", &[json!(show), json!(n), json!(code)]).unwrap();
        (show, sp("Main Hall", "MAIN"), sp("Studio", ""))
    }
    fn add(c: &Connection, show: i64, name: &str, kind: &str, space: i64) -> i64 {
        db::insert(c, "INSERT INTO recorders (show_id, name, kind, address, space_id) VALUES (?,?,?,'127.0.0.1',?)", &[json!(show), json!(name), json!(kind), json!(space)]).unwrap()
    }
    struct Dir(PathBuf);
    impl Dir {
        fn new(n: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("wyvern-rec-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn names_fit_the_recorder() {
        let c = db::open_memory().unwrap();
        let (sh, main, studio) = show(&c);
        let want = |id: i64| { let r = one(&c, id).unwrap(); (s(&r, "want"), r["cut"] == json!(true)) };
        assert_eq!(want(add(&c, sh, "HyperDeck 1", "hyperdeck", main)), ("MAIN_HyperDeck-1".into(), false));
        assert_eq!(want(add(&c, sh, "Speaker's mix: spare", "atem", studio)), ("Studio_Speakers-mix-spare".into(), false));
        assert_eq!(want(add(&c, sh, "Tascam", "tascam", main)), ("MAINTA".into(), true));
        assert_eq!(want(add(&c, sh, "H6", "zoom", main)), (String::new(), false));
        let own = add(&c, sh, "Tascam 2", "tascam", main);
        db::exec(&c, "UPDATE recorders SET name_template='main2' WHERE id=?", &[json!(own)]).unwrap();
        assert_eq!(want(own), ("MAIN2".into(), false));
        assert_eq!(plain("  a -_- b__c / d\n"), "a_b_c-d");
    }

    #[test]
    fn a_mistake_is_said_before_it_is_kept() {
        let c = db::open_memory().unwrap();
        let (sh, main, _) = show(&c);
        let ok = |v: Value| valid(&c, &v).is_ok();
        assert!(ok(json!({"show_id": sh, "name": "A", "kind": "hyperdeck", "address": "10.0.0.5", "space_id": main})));
        assert!(ok(json!({"show_id": sh, "name": "A", "kind": "zoom"})));
        assert!(!ok(json!({"show_id": sh, "name": " ", "kind": "zoom"})));
        assert!(!ok(json!({"show_id": sh, "name": "A", "kind": "toaster"})));
        assert!(!ok(json!({"show_id": sh, "name": "A", "kind": "atem", "address": ""})));
        assert!(!ok(json!({"show_id": sh, "name": "A", "kind": "atem", "address": "http://10.0.0.5/"})));
        assert!(!ok(json!({"show_id": sh, "name": "A", "kind": "zoom", "space_id": 999})));
        assert_eq!(host_port("deck.local:1234", 9993).unwrap(), ("deck.local".into(), 1234));
        assert_eq!(host_port("[::1]:12", 9993).unwrap(), ("::1".into(), 12));
        assert_eq!(host_port("::1", 9993).unwrap(), ("::1".into(), 9993));
    }

    #[test]
    fn a_mark_goes_only_in_the_root_of_a_drive_and_over_nothing_else() {
        let c = db::open_memory().unwrap();
        let (sh, main, _) = show(&c);
        let r = db::must(&c, "SELECT * FROM recorders WHERE id=?", &[json!(add(&c, sh, "Tascam: 1\nId: no", "tascam", main))], "r").unwrap();
        let text = mark_text(&r, &around(&c, sh).unwrap());
        let d = Dir::new("mark");
        let (roots, card) = (vec![d.0.clone()], d.0.join("CARD"));
        std::fs::create_dir_all(card.join("MUSIC")).unwrap();
        assert!(put_mark(&card.join("MUSIC"), &roots, &text).is_err());
        assert!(put_mark(&d.0, &roots, &text).is_err());
        put_mark(&card, &roots, &text).unwrap();
        put_mark(&card, &roots, &text).unwrap();
        assert!(is_mark(&card.join(MARK)));
        // found from the card, and from a folder on it; a name with a line break in it does not make a line of its own
        for src in [card.clone(), card.join("MUSIC")] {
            let m = mark_over(&src, &roots).unwrap();
            assert_eq!((m["recorder"].as_str(), m["room"].as_str(), m["id"].clone()), ("Tascam: 1 Id: no", "Main Hall", s(&r, "uid")));
        }
        // nothing above the drive is taken for its mark
        std::fs::write(d.0.join(MARK), &text).unwrap();
        std::fs::create_dir_all(d.0.join("OTHER/MUSIC")).unwrap();
        assert!(mark_over(&d.0.join("OTHER/MUSIC"), &roots).is_none());
        std::fs::write(d.0.join("OTHER").join(MARK), "my own notes").unwrap();
        assert!(put_mark(&d.0.join("OTHER"), &roots, &text).unwrap_err().to_string().contains("left alone"));
        assert_eq!(std::fs::read_to_string(d.0.join("OTHER").join(MARK)).unwrap(), "my own notes");
        assert!(!is_mark(&d.0.join("OTHER").join(MARK)));
    }

    #[test]
    fn a_mark_from_elsewhere_is_read_for_what_it_says() {
        let c = db::open_memory().unwrap();
        let (sh, main, _) = show(&c);
        let id = add(&c, sh, "Tascam", "tascam", main);
        db::exec(&c, "UPDATE recorders SET clock_error=3600 WHERE id=?", &[json!(id)]).unwrap();
        let uid = s(&db::must(&c, "SELECT uid FROM recorders WHERE id=?", &[json!(id)], "r").unwrap(), "uid");
        assert_eq!(uid.len(), 16);
        let m = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<HashMap<_, _>>();
        // known here: as it is set up now, whatever the card was marked with then
        let w = whose(&c, sh, &m(&[("id", &uid), ("recorder", "Old name"), ("show", "Another")])).unwrap();
        assert_eq!((w["id"].as_i64(), w["name"].as_str(), w["shift"].as_i64()), (Some(id), Some("Tascam"), Some(-3600)));
        let w = whose(&c, sh, &m(&[("id", "x"), ("recorder", "Zoom"), ("show", "big show"), ("room", "main hall"), ("type", "AUDIO"), ("clock ahead by seconds", "-20")])).unwrap();
        assert_eq!((w["id"].as_i64(), w["name"].as_str(), w["space_id"].as_i64(), w["shift"].as_i64()), (None, Some("Zoom"), Some(main), Some(20)));
        assert!(w["type_id"].is_i64());
        // left on a card from another job
        assert_eq!(whose(&c, sh, &m(&[("id", "x"), ("recorder", "Zoom"), ("show", "Last month")])).unwrap()["other_show"], json!("Last month"));
    }

    /// A recorder in the main hall, an hour fast, called after another room, on a card
    /// that says nothing: its recording is the main hall's, an hour earlier than it says.
    #[test]
    fn its_room_and_its_clock_are_used_when_its_card_is_sorted() {
        use chrono::TimeZone;
        let c = db::open_memory().unwrap();
        let (sh, main, studio) = show(&c);
        let sess = |sp: i64, t: &str, a: &str, b: &str| db::insert(&c, "INSERT INTO sessions (show_id, space_id, title, date, start_time, end_time) VALUES (?,?,?,'2026-12-10',?,?)", &[json!(sh), json!(sp), json!(t), json!(a), json!(b)]).unwrap();
        let ten = sess(main, "Ten", "10:00", "10:45");
        sess(main, "Eleven", "11:00", "11:45");
        sess(studio, "Elsewhere", "10:00", "10:45");
        let off = db::insert(&c, "INSERT INTO offloads (show_id, source_path, label, recorder, recorder_space_id, shift, created_at) VALUES (?, '/Volumes/X', 'Studio HyperDeck', 'Studio HyperDeck', ?, -3600, 'now')", &[json!(sh), json!(main)]).unwrap();
        let mtime = chrono::Local.with_ymd_and_hms(2026, 12, 10, 11, 45, 0).unwrap().timestamp();
        let a = db::insert(&c, "INSERT INTO assets (show_id, offload_id, source_path, rel_path, file_name, size, mtime, kind, probe, duration, created_at) VALUES (?,?,'/Volumes/X/A.WAV','A.WAV','A.WAV',1,?,'audio','{\"streams\":[]}',2700,'now')", &[json!(sh), json!(off), json!(mtime)]).unwrap();
        sort::derive(&c, a).unwrap();
        let got = |k: &str| db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(a)], "a").unwrap()[k].clone();
        assert_eq!((got("space_id"), got("session_id"), got("rec_start")), (json!(main), json!(ten), json!("2026-12-10T10:00:00")));
        let note = got("sort_note").as_str().unwrap().to_string();
        assert!(note.contains("space of the recorder \u{201c}Studio HyperDeck\u{201d}") && note.contains("time moved \u{2212}01:00:00 for the recorder's clock"), "{note}");
        // a Tascam is not a camera, whatever its name has in it
        db::exec(&c, "UPDATE offloads SET label='Tascam 1' WHERE id=?", &[json!(off)]).unwrap();
        sort::derive(&c, a).unwrap();
        let audio = db::must(&c, "SELECT id FROM recording_types WHERE show_id=? AND code='AUDIO'", &[json!(sh)], "type").unwrap();
        assert_eq!(got("type_id"), audio["id"]);
        // a person still has the last word
        sort::fix(&c, a, &[("space_id".to_string(), json!(studio))].into_iter().collect(), &[]).unwrap();
        assert_eq!(got("space_id"), json!(studio));
    }

    /// The real thing, on a disk image: `cargo test -- --ignored a_card_is_formatted`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn a_card_is_formatted_and_marked_for_each_recorder() {
        std::env::set_var("WYVERN_FORMAT_IMAGES", "1");
        let d = Dir::new("fmt");
        let sh = |cmd: &str, a: &[&str]| { let o = std::process::Command::new(cmd).args(a).output().unwrap(); assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr)); String::from_utf8_lossy(&o.stdout).to_string() };
        let img = d.0.join("card");
        sh("hdiutil", &["create", "-size", "31g", "-type", "SPARSE", "-layout", "NONE", img.to_str().unwrap()]);
        let dev = sh("hdiutil", &["attach", "-nomount", d.0.join("card.sparseimage").to_str().unwrap()]).split_whitespace().next().unwrap().trim_start_matches("/dev/").to_string();
        let ctx = crate::test_ctx(&d.0);
        let (show, main, _) = show(&ctx.db());
        let roots = vec![PathBuf::from("/Volumes")];
        let see = || cards::list(&ctx).unwrap()["disks"].as_array().unwrap().iter().find(|x| s(x, "disk") == dev).cloned().unwrap();
        let ask = |x: &Value| json!({"disk": x["disk"], "print": x["print"], "size": x["size"], "lose": x["unsaved"], "unknown": x["unknown"]});
        for (kind, want) in [("tascam", "FAT32"), ("hyperdeck", "Mac OS Extended (Journaled)"), ("atomos", "exFAT"), ("sony", "FAT32")] {
            let id = add(&ctx.db(), show, &format!("Wyv {kind}"), kind, main);
            let was = see();
            let r = prepare(&ctx, id, &ask(&was), &roots).unwrap();
            assert_eq!(r["made"]["format"], json!(want));
            let at = PathBuf::from(s(&r["made"], "path"));
            let m = mark_over(&at, &roots).unwrap();
            assert!(!std::fs::read_dir(&at).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("._")));
            assert_eq!((m["recorder"].clone(), at.join("MUSIC").is_dir()), (format!("Wyv {kind}"), kind == "tascam"));
            // the card as it was shown before is not the card as it is now
            assert!(prepare(&ctx, id, &ask(&was), &roots).unwrap_err().to_string().contains("not as it was"));
            // a recording made since is not lost for want of asking
            let now = see();
            assert_eq!((now["unsaved"].as_i64(), now["recorder"].as_str()), (Some(0), Some(format!("Wyv {kind}").as_str())));
            std::fs::write(at.join("TAKE1.WAV"), "sound").unwrap();
            assert!(prepare(&ctx, id, &ask(&now), &roots).unwrap_err().to_string().contains("not proved safe"));
            assert!(at.join("TAKE1.WAV").is_file());
        }
        cards::eject(&dev).unwrap();
    }

    #[tokio::test]
    async fn a_recorder_is_set_over_the_network_and_by_hand() {
        let d = Dir::new("api");
        let ctx = Arc::new(crate::test_ctx(&d.0));
        let (at, deck) = hyperdeck::fake::start(hyperdeck::fake::Fake { prefix: Some("X".into()), ..Default::default() });
        let (hd, tas) = {
            let c = ctx.db();
            let (sh, main, _) = show(&c);
            let hd = add(&c, sh, "HD1", "hyperdeck", main);
            db::exec(&c, "UPDATE recorders SET address=? WHERE id=?", &[json!(at.to_string()), json!(hd)]).unwrap();
            (hd, add(&c, sh, "Tas", "tascam", main))
        };
        let left = |v: &Value| v["left"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect::<Vec<_>>().join("; ");
        let r = over_network(ctx.clone(), hd, Ask::Read).await.unwrap();
        assert_eq!(left(&r), "its name is not set; 1 thing to do by hand");
        let r = over_network(ctx.clone(), hd, Ask::Name).await.unwrap();
        assert_eq!((r["reading"]["name"].as_str(), deck.lock().unwrap().prefix.as_deref()), (Some("MAIN_HD1"), Some("MAIN_HD1")));
        // moved to an address where nothing is: said, not failed
        db::exec(&ctx.db(), "UPDATE recorders SET address='127.0.0.1:1' WHERE id=?", &[json!(hd)]).unwrap();
        assert!(left(&over_network(ctx.clone(), hd, Ask::Read).await.unwrap()).contains("no HyperDeck answers"));
        assert!(over_network(ctx.clone(), tas, Ask::Read).await.is_err());

        let go = |step: &'static str, on: bool| { let ctx = ctx.clone(); async move { tick(State(ctx), Path(tas), Json(json!({"step": step, "on": on}))).await.map_err(|_| ()).unwrap().0 } };
        for x in ["format", "mark", "name", "test"] {
            go(x, true).await;
        }
        let shown = (chrono::Local::now() + chrono::Duration::hours(1)).format("%Y-%m-%dT%H:%M:%S").to_string();
        let r = clock(State(ctx.clone()), Path(tas), Json(json!({"shown": shown}))).await.map_err(|_| ()).unwrap().0;
        assert!((3598..=3600).contains(&i(&r, "clock_error").unwrap()));
        assert_eq!(left(&r), "");
        // a new name is not the one that was set; formatting takes the mark off
        db::exec(&ctx.db(), "UPDATE recorders SET name='Two' WHERE id=?", &[json!(tas)]).unwrap();
        assert_eq!(left(&one(&ctx.db(), tas).unwrap()), "1 thing to do by hand");
        assert_eq!(left(&go("format", true).await), "2 things to do by hand");
    }
}

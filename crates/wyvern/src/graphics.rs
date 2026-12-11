//! The show's graphics: the artwork that goes over, under and around its pictures, and
//! the holding slides that stand between sessions. A folder of them is read, and each
//! file is given a role, a space and where it can be told a session, from where it sat
//! and what it is called.

use crate::db::{self, i, s};
use crate::{decks, scheme, storage};
use anyhow::{anyhow, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// What a piece of artwork is for.
pub const ROLES: &[(&str, &str)] = &[
    ("overlay", "Overlay: sits over the picture, see-through where the camera and slides show"),
    ("card", "Title card: shown before the session"),
    ("background", "Background: sits under everything"),
    ("header", "Header: a strip along the top"),
    ("footer", "Footer: a strip along the bottom"),
    ("holding", "Holding slide: on screen between sessions"),
    ("other", "Other"),
];

const STILL: &[&str] = &["png", "jpg", "jpeg", "tif", "tiff", "webp", "bmp"];
const MOVING: &[&str] = &["mp4", "mov", "m4v", "webm", "mkv"];

fn words(v: &str) -> Vec<String> {
    v.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
}

fn norm(v: &str) -> String {
    v.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// The role a file's folders and name point to.
pub fn guess_role(parts: &[String]) -> &'static str {
    let w: Vec<String> = parts.iter().flat_map(|p| words(p)).collect();
    let has = |x: &[&str]| w.iter().any(|y| x.contains(&y.as_str()));
    if has(&["overlay", "overlays", "frame", "frames", "surround"]) {
        "overlay"
    } else if has(&["card", "cards", "title", "titles", "slate", "slates"]) {
        "card"
    } else if has(&["break", "holding", "hold", "lunch", "welcome", "interval", "standby"]) {
        "holding"
    } else if has(&["background", "backgrounds", "backdrop", "bg"]) {
        "background"
    } else if has(&["header", "headers", "top"]) {
        "header"
    } else if has(&["footer", "footers", "bottom"]) {
        "footer"
    } else {
        "other"
    }
}

/// The day a path names ("Day 2", "day2", or a date of the show), as a date.
fn day_of(parts: &[String], dates: &[String]) -> Option<String> {
    for p in parts {
        let w = words(p);
        for (k, x) in w.iter().enumerate() {
            let n = if x == "day" { w.get(k + 1).and_then(|v| v.parse::<usize>().ok()) } else { x.strip_prefix("day").and_then(|v| v.parse::<usize>().ok()) };
            if let Some(d) = n.and_then(|n| dates.get(n.checked_sub(1)?)) {
                return Some(d.clone());
            }
        }
        let flat = norm(p);
        if let Some(d) = dates.iter().find(|d| flat.contains(&d.replace('-', ""))) {
            return Some(d.clone());
        }
    }
    None
}

/// The number a file name leads with: its place in the running order.
fn order_of(name: &str) -> Option<usize> {
    let digits: String = name.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
    let rest = name.trim()[digits.len()..].chars().next();
    // "3 - Name" and "03_Name" are places in an order; "2026..." and "1920x1080" are not
    (!digits.is_empty() && digits.len() <= 3 && rest.map(|c| !c.is_alphanumeric()).unwrap_or(false)).then(|| digits.parse().ok()).flatten()
}

/// Which space and session a piece of artwork is for.
fn place(c: &Connection, show: &Value, parts: &[String]) -> Result<(Option<i64>, Option<i64>, String)> {
    let show_id = i(show, "id").unwrap_or(0);
    let spaces = db::q(c, "SELECT * FROM spaces WHERE show_id=?", &[json!(show_id)])?;
    let folders: Vec<String> = parts[..parts.len().saturating_sub(1)].iter().map(|p| norm(p)).collect();
    let space = spaces
        .iter()
        .find(|sp| folders.iter().any(|f| *f == norm(&s(sp, "name")) || (!s(sp, "code").is_empty() && *f == norm(&s(sp, "code")))))
        .or_else(|| spaces.iter().filter(|sp| norm(&s(sp, "name")).len() >= 4).find(|sp| folders.iter().any(|f| f.contains(&norm(&s(sp, "name"))))));
    let space_id = space.and_then(|sp| i(sp, "id"));
    let (by_name, _) = decks::match_session(c, show_id, parts, space_id)?;
    let by_name = by_name.filter(|se| space_id.is_none() || se["space_id"].as_i64() == space_id);
    // its place in the day's running order in that space
    let day = day_of(parts, &db::show_dates(show));
    let by_order = match (space_id, &day, parts.last().and_then(|n| order_of(n))) {
        (Some(sp), Some(d), Some(n)) if n >= 1 => db::q(c, "SELECT * FROM sessions WHERE show_id=? AND space_id=? AND date=? ORDER BY start_time, id", &[json!(show_id), json!(sp), json!(d)])?.into_iter().nth(n - 1),
        _ => None,
    };
    let title = |se: &Value| format!("{} {}", s(se, "start_time"), s(se, "title"));
    Ok(match (by_name, by_order) {
        (Some(a), Some(b)) if a["id"] == b["id"] => (a["space_id"].as_i64().or(space_id), i(&a, "id"), "session by its name and its place in the running order".into()),
        (Some(a), Some(b)) => (a["space_id"].as_i64().or(space_id), i(&a, "id"), format!("session by its name; its number in the running order points to {}", title(&b))),
        (Some(a), None) => (a["space_id"].as_i64().or(space_id), i(&a, "id"), "session by its name".into()),
        (None, Some(b)) => (space_id, i(&b, "id"), "session by its place in the running order".into()),
        (None, None) => (space_id, None, if space_id.is_some() { "for the whole space".into() } else { String::new() }),
    })
}

fn files_under(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        if name.starts_with('.') || name.starts_with('_') {
            continue;
        }
        if p.is_dir() {
            if depth > 0 {
                files_under(&p, depth - 1, out);
            }
        } else if p.extension().and_then(|e| e.to_str()).map(|e| STILL.contains(&e.to_ascii_lowercase().as_str()) || MOVING.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false) {
            out.push(p);
        }
    }
}

/// Width, height and (for a moving picture) length of a file.
fn measure(path: &Path) -> (Option<i64>, Option<i64>, Option<f64>) {
    let Ok(mut cmd) = crate::tool_cmd("ffprobe") else { return (None, None, None) };
    let Ok(out) = cmd.args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height:format=duration", "-of", "json"]).arg(path).output() else { return (None, None, None) };
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    let moving = path.extension().and_then(|e| e.to_str()).map(|e| MOVING.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false);
    (v["streams"][0]["width"].as_i64(), v["streams"][0]["height"].as_i64(), v["format"]["duration"].as_str().and_then(|d| d.parse().ok()).filter(|_| moving))
}

/// Read a folder of artwork into the show. Files are copied into the show folder (under
/// `03_GRAPHICS`, keeping the folders they sat in) when the show has one on this
/// machine, and used where they are when it has not. A file read before is brought up
/// to date, keeping a role, space or session set by hand. `role`: the role of
/// everything in the folder, or none to tell each file's from its path.
pub fn scan(c: &Connection, show_id: i64, folder: &Path, role: Option<&str>) -> Result<Value> {
    if !folder.is_dir() {
        return Err(anyhow!("{} is not a folder", folder.display()));
    }
    if let Some(r) = role {
        if !ROLES.iter().any(|x| x.0 == r) {
            return Err(anyhow!("{r} is not a role"));
        }
    }
    let show = db::must(c, "SELECT * FROM shows WHERE id=?", &[json!(show_id)], "show")?;
    let root = storage::work_root(c, &show)?.map(|r| r.join("03_GRAPHICS"));
    let mut files = Vec::new();
    files_under(folder, 6, &mut files);
    let top = folder.file_name().and_then(|n| n.to_str()).unwrap_or("graphics").to_string();
    let (mut added, mut updated) = (0, 0);
    for src in &files {
        let rel = src.strip_prefix(folder).unwrap_or(src).to_string_lossy().replace('\\', "/");
        let rel = format!("{top}/{rel}");
        let parts = decks::path_parts(&rel);
        let name = src.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        // into the show folder, unless it is there already
        let path = match &root {
            Some(root) if !src.starts_with(root) => {
                let dst = root.join(rel.split('/').map(scheme::clean).collect::<Vec<_>>().join("/"));
                let same = std::fs::metadata(&dst).ok().zip(std::fs::metadata(src).ok()).map(|(a, b)| a.len() == b.len()).unwrap_or(false);
                if !same {
                    if let Some(d) = dst.parent() {
                        std::fs::create_dir_all(d)?;
                    }
                    std::fs::copy(src, &dst)?;
                }
                dst
            }
            _ => src.clone(),
        };
        let (space_id, session_id, note) = place(c, &show, &parts)?;
        let guessed = role.unwrap_or_else(|| guess_role(&parts));
        let (w, h, dur) = measure(&path);
        let at = path.to_string_lossy().to_string();
        match db::one(c, "SELECT * FROM graphics WHERE show_id=? AND path=?", &[json!(show_id), json!(at)])? {
            Some(old) => {
                // what was told from the path last time may be told better now; what a person set stays
                let auto = s(&old, "note") != "set by hand";
                if auto {
                    db::exec(c, "UPDATE graphics SET role=?, space_id=?, session_id=?, note=?, width=?, height=?, duration=?, at=? WHERE id=?",
                             &[json!(guessed), json!(space_id), json!(session_id), json!(note), json!(w), json!(h), json!(dur), json!(db::now()), old["id"].clone()])?;
                } else {
                    db::exec(c, "UPDATE graphics SET width=?, height=?, duration=?, at=? WHERE id=?", &[json!(w), json!(h), json!(dur), json!(db::now()), old["id"].clone()])?;
                }
                updated += 1;
            }
            None => {
                db::insert(c, "INSERT INTO graphics (show_id, role, space_id, session_id, name, path, width, height, duration, note, at) VALUES (?,?,?,?,?,?,?,?,?,?,?)",
                           &[json!(show_id), json!(guessed), json!(space_id), json!(session_id), json!(name), json!(at), json!(w), json!(h), json!(dur), json!(note), json!(db::now())])?;
                added += 1;
            }
        }
    }
    Ok(json!({"found": files.len(), "added": added, "updated": updated, "copied_to": root.map(|r| r.to_string_lossy().to_string())}))
}

/// The artwork of one role for a session: the session's own, else its space's, else the
/// show's. The newest read wins among equals.
pub fn for_session(c: &Connection, show_id: i64, session: &Value, role: &str) -> Result<Option<Value>> {
    let rows = db::q(c, "SELECT * FROM graphics WHERE show_id=? AND role=? ORDER BY id DESC", &[json!(show_id), json!(role)])?;
    let there = |g: &&Value| Path::new(&s(g, "path")).is_file();
    Ok(rows
        .iter()
        .filter(there)
        .find(|g| g["session_id"].is_i64() && g["session_id"] == session["id"])
        .or_else(|| rows.iter().filter(there).find(|g| g["session_id"].is_null() && g["space_id"].is_i64() && g["space_id"] == session["space_id"]))
        .or_else(|| rows.iter().filter(there).find(|g| g["session_id"].is_null() && g["space_id"].is_null()))
        .cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(p: &str) -> Vec<String> {
        decks::path_parts(p)
    }

    #[test]
    fn a_role_is_told_from_the_path() {
        assert_eq!(guess_role(&parts("Overlays/Room A/Day 1/1 - EV26_1-speaker_video-overlay_1920x1080_Okafor.png")), "overlay");
        assert_eq!(guess_role(&parts("Speaker cards/Room A/Day 1/1 - Okafor.png")), "card");
        assert_eq!(guess_role(&parts("Break Slides/ev_animation_lunch.mp4")), "holding");
        assert_eq!(guess_role(&parts("Graphics/Backgrounds/blue.jpg")), "background");
        assert_eq!(guess_role(&parts("Graphics/footer strip.png")), "footer");
        assert_eq!(guess_role(&parts("Lectern/rooms.jpg")), "other");
    }

    #[test]
    fn a_day_and_a_place_in_the_order_are_read() {
        let dates = vec!["2026-12-10".to_string(), "2026-12-11".to_string()];
        assert_eq!(day_of(&parts("Overlays/Room A/Day 2/3 - x.png"), &dates), Some("2026-12-11".into()));
        assert_eq!(day_of(&parts("Overlays/day1/x.png"), &dates), Some("2026-12-10".into()));
        assert_eq!(day_of(&parts("Overlays/2026-12-11/x.png"), &dates), Some("2026-12-11".into()));
        assert_eq!(day_of(&parts("Overlays/Day 3/x.png"), &dates), None);
        assert_eq!(day_of(&parts("Overlays/Monday/x.png"), &dates), None);
        assert_eq!(order_of("3 - EV26_overlay_Okafor"), Some(3));
        assert_eq!(order_of("03_Okafor"), Some(3));
        assert_eq!(order_of("1920x1080 overlay"), None);
        assert_eq!(order_of("2026-12-10 overlay"), None);
        assert_eq!(order_of("Okafor"), None);
    }

    #[test]
    fn artwork_is_placed_on_its_space_and_session() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE shows (id INTEGER PRIMARY KEY, name TEXT, start_date TEXT, end_date TEXT, dates TEXT);
             CREATE TABLE spaces (id INTEGER PRIMARY KEY, show_id INTEGER, name TEXT, code TEXT);
             CREATE TABLE sessions (id INTEGER PRIMARY KEY, show_id INTEGER, space_id INTEGER, external_id TEXT, title TEXT, date TEXT, start_time TEXT, end_time TEXT, speakers TEXT);
             INSERT INTO shows VALUES (1, 'Show', '2026-12-10', '2026-12-11', NULL);
             INSERT INTO spaces VALUES (1, 1, 'Room A', 'A'), (2, 1, 'Gallery Hall', 'GH');
             INSERT INTO sessions VALUES (1, 1, 1, 'S1', 'Drawing in the background', '2026-12-10', '10:20', '11:00', 'Ana Okafor'),
               (2, 1, 1, 'S2', 'Protecting the gateway', '2026-12-10', '11:15', '11:55', 'Li Feng'),
               (3, 1, 1, 'S3', 'Yet another performance talk', '2026-12-11', '10:20', '11:00', 'Sam Harlow; Jo Hollo'),
               (4, 1, 2, 'S4', 'Rewrite, refactor or reagent', '2026-12-10', '10:20', '11:00', 'Kit Quill');",
        )
        .unwrap();
        let show = db::must(&c, "SELECT * FROM shows WHERE id=1", &[], "show").unwrap();
        let at = |p: &str| place(&c, &show, &parts(p)).unwrap();
        // the name and the number agree
        let (sp, se, note) = at("Overlays/Room A/Day 1/2 - EV26_1-speaker_video-overlay_1920x1080_Feng.png");
        assert_eq!((sp, se), (Some(1), Some(2)));
        assert!(note.contains("name") && note.contains("running order"), "{note}");
        // a name nobody has: the number places it
        let (sp, se, note) = at("Overlays/Room A/Day 2/1 - EV26_1-speaker_video-overlay_1920x1080_TBC.png");
        assert_eq!((sp, se), (Some(1), Some(3)));
        assert!(note.contains("running order"), "{note}");
        // the name wins over a number that points elsewhere, and says so
        let (sp, se, note) = at("Overlays/Room A/Day 1/2 - EV26_1-speaker_video-overlay_1920x1080_Okafor.png");
        assert_eq!((sp, se), (Some(1), Some(1)));
        assert!(note.contains("points to 11:15"), "{note}");
        // artwork for a whole space, and for the show
        assert_eq!(at("Overlays/Gallery Hall/generic overlay.png"), (Some(2), None, "for the whole space".into()));
        assert_eq!(at("Break Slides/ev_animation_break.mp4"), (None, None, String::new()));
    }
}

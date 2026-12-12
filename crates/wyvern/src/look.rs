//! The look a camera showed.
//!
//! A camera set to a log curve records a flat picture and shows the room another one:
//! its output carries a monitor LUT. A live mix fed from that output has the LUT's look,
//! and the camera's own file does not, so the two do not match until the file is given
//! the same look. The neutral way out of log (through ACES) does not give it: on the job
//! this was learnt on, the camera's file through ACES sat 6 to 7 percent of full scale
//! from the camera as the mix showed it, and through the maker's own LUT for the look,
//! with a small offset, 2.4 to 3.2, where two recordings of the same picture differ by
//! 1.5 to 2.5.
//!
//! Sony's camcorders write the name of the monitor LUT into every frame of an MXF file
//! (`colourscan::camera_inside` reads it); the sidecar does not carry it. The maker's
//! LUT is not Wyvern's to ship. It is looked for in the LUT library by its name, and on
//! this machine where a grading program has put the maker's LUTs.

use crate::db::{self, s};
use crate::{colour, colourscan};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The offset that goes ahead of the maker's LUT unless a preset says another: a
/// fraction of the LUT's input scale, as the Offset control of a grading program is.
pub const OFFSET: f64 = -0.02;

/// Letters and digits only, and "type" as the cameras shorten it ("LC-709typA").
fn squash(v: &str) -> String {
    v.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase().replace("type", "typ")
}

/// The look's own name in what the camera wrote: "LC-709typA" of "SonyProf2:LC-709typA".
pub fn shown(monitor: &str) -> &str {
    monitor.rsplit(':').next().unwrap_or(monitor).trim()
}

/// Is the LUT called `lut` the maker's LUT that gives a recording in `space` the look
/// `monitor` names? Told from its name alone: it ends with the look, and what stands
/// before that names the curve and gamut it takes ("SLog3SGamut3.CineToLC-709TypeA",
/// or Sony's own "2_SGamut3CineSLog3_To_LC-709TypeA").
pub fn fits(lut: &str, space: &str, monitor: &str) -> bool {
    let (name, look) = (squash(lut.strip_suffix(".cube").unwrap_or(lut)), squash(shown(monitor)));
    if look.is_empty() || !name.ends_with(&look) {
        return false;
    }
    let takes = &name[..name.len() - look.len()];
    match space {
        "slog3_sgamut3cine" => takes.contains("slog3") && takes.contains("sgamut3cine"),
        "slog3_sgamut3" => takes.contains("slog3") && takes.contains("sgamut3") && !takes.contains("sgamut3cine"),
        _ => false,
    }
}

/// The file the maker's LUT for a look goes by where DaVinci Resolve installs it, to
/// tell a person what to look for. None for a look or a space not known here.
pub fn wanted(space: &str, monitor: &str) -> Option<String> {
    let look = match squash(shown(monitor)).as_str() {
        "lc709" => "LC-709",
        "lc709typa" => "LC-709TypeA",
        "slog2709" => "SLog2-709",
        "cine709" => "Cine+709",
        _ => return None,
    };
    match space {
        "slog3_sgamut3cine" => Some(format!("SLog3SGamut3.CineTo{look}.cube")),
        "slog3_sgamut3" => Some(format!("SLog3SGamut3To{look}.cube")),
        _ => None,
    }
}

/// A recording that is log and whose camera named the look it showed: its colour space
/// and the monitor LUT's name as the camera wrote it.
pub fn of(asset: &Value) -> Option<(String, String)> {
    let monitor = s(&asset["colour"]["camera"], "monitor_lut");
    let space = colourscan::effective(asset);
    (!monitor.is_empty() && colour::space(&space).map(|x| !x.display).unwrap_or(false)).then_some((space, monitor))
}

/// The LUT in the library that is the maker's for this look: its file and its name.
pub fn in_library(c: &Connection, dir: &Path, space: &str, monitor: &str) -> Result<Option<(String, String, i64)>> {
    Ok(db::q(c, "SELECT id, name, file_name FROM luts ORDER BY id DESC", &[])?
        .iter()
        .find(|l| fits(&s(l, "name"), space, monitor) && dir.join(s(l, "file_name")).is_file())
        .map(|l| (s(l, "file_name"), s(l, "name"), l["id"].as_i64().unwrap_or(0))))
}

/// Where grading programs put the makers' LUTs on this machine.
fn installed() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        out.push(PathBuf::from("/Library/Application Support/Blackmagic Design/DaVinci Resolve/LUT"));
        if let Some(home) = std::env::var_os("HOME") {
            out.push(PathBuf::from(home).join("Library/Application Support/Blackmagic Design/DaVinci Resolve/LUT"));
        }
    } else if cfg!(target_os = "windows") {
        if let Some(pd) = std::env::var_os("PROGRAMDATA") {
            out.push(PathBuf::from(pd).join("Blackmagic Design/DaVinci Resolve/Support/LUT"));
        }
    } else {
        out.push(PathBuf::from("/opt/resolve/LUT"));
        out.push(PathBuf::from("/home/resolve/LUT"));
    }
    out
}

fn search(dir: &Path, depth: usize, space: &str, monitor: &str) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    entries.sort();
    let is_cube = |p: &PathBuf| p.extension().map(|e| e.to_string_lossy().to_lowercase() == "cube").unwrap_or(false);
    if let Some(hit) = entries.iter().find(|p| p.is_file() && is_cube(p) && fits(&p.file_name().unwrap_or_default().to_string_lossy(), space, monitor)) {
        return Some(hit.clone());
    }
    if depth == 0 {
        return None;
    }
    entries.iter().filter(|p| p.is_dir()).find_map(|p| search(p, depth - 1, space, monitor))
}

/// The maker's LUT for a look, if a grading program has put it on this machine. Only
/// its folders of LUTs are read: nothing is asked of the program itself.
pub fn find_here(space: &str, monitor: &str) -> Option<PathBuf> {
    installed().iter().find_map(|d| search(d, 2, space, monitor))
}

/// What to tell an editor about a log camera clip: what it is, the look its camera
/// showed, and what to put on it. `lut`: the name of the LUT file placed beside it.
pub fn words(clip: &str, space: &str, monitor: &str, lut: Option<&str>) -> String {
    let which = match (lut, wanted(space, monitor)) {
        (Some(l), _) => format!("\"{l}\", which is beside the clip"),
        (None, Some(w)) => format!("{w} (it is not in Wyvern's LUT library, so it is not in this folder; DaVinci Resolve keeps it with its Sony LUTs)"),
        (None, None) => "the maker's own LUT for that look (it is not in Wyvern's LUT library, so it is not in this folder)".to_string(),
    };
    format!(
        "{clip} is {}: a flat picture as it is. Its camera showed its output through the monitor LUT \"{}\", so that is how the camera looks in the programme. To match the programme put the maker's LUT for that look on the clip, {which}, with an offset of {OFFSET:+.2} ahead of it, and read the clip at full (data) levels. Resolve reads these clips at data levels by itself; a program that reads them at video levels gives a harder picture, its blacks lower and its whites higher.",
        colour::label(space),
        shown(monitor)
    )
}

/// For the Colour page: the show's log recordings grouped by the look their cameras
/// showed, with the maker's LUT for each where it is in the library or on this machine.
pub fn groups(c: &Connection, dir: &Path, rows: &[Value]) -> Result<Vec<Value>> {
    let mut out: Vec<Value> = Vec::new();
    for a in rows {
        let Some((space, monitor)) = of(a) else { continue };
        let k = match out.iter().position(|g| s(g, "space") == space && s(g, "monitor") == monitor) {
            Some(k) => k,
            None => {
                let lut = in_library(c, dir, &space, &monitor)?;
                let here = if lut.is_none() { find_here(&space, &monitor) } else { None };
                out.push(json!({
                    "space": space, "label": colour::label(&space), "monitor": monitor, "shown": shown(&monitor),
                    "wanted": wanted(&space, &monitor), "lut": lut.map(|(_, name, id)| json!({"id": id, "name": name})),
                    "here": here.map(|p| p.to_string_lossy().to_string()), "count": 0, "ids": [],
                }));
                out.len() - 1
            }
        };
        out[k]["count"] = json!(out[k]["count"].as_i64().unwrap_or(0) + 1);
        out[k]["ids"].as_array_mut().unwrap().push(a["id"].clone());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_makers_lut_is_known_by_its_name() {
        let seen = "SonyProf2:LC-709typA";
        assert_eq!(shown(seen), "LC-709typA");
        // as DaVinci Resolve installs them, and as Sony publishes them
        assert!(fits("SLog3SGamut3.CineToLC-709TypeA", "slog3_sgamut3cine", seen));
        assert!(fits("SLog3SGamut3.CineToLC-709TypeA.cube", "slog3_sgamut3cine", seen));
        assert!(fits("2_SGamut3CineSLog3_To_LC-709TypeA", "slog3_sgamut3cine", seen));
        // another look, another gamut, or no look at all
        assert!(!fits("SLog3SGamut3.CineToLC-709", "slog3_sgamut3cine", seen));
        assert!(!fits("SLog3SGamut3.CineToCine+709", "slog3_sgamut3cine", seen));
        assert!(!fits("SLog3SGamut3.CineToLC-709TypeA", "slog3_sgamut3", seen));
        assert!(fits("SLog3SGamut3ToLC-709TypeA", "slog3_sgamut3", seen));
        assert!(!fits("SLog3SGamut3.CineToLC-709TypeA", "rec709", seen));
        assert!(!fits("SLog3SGamut3.CineToLC-709TypeA", "slog3_sgamut3cine", ""));
        assert!(!fits("LC-709TypeA", "slog3_sgamut3cine", seen));
        // the plain look is not the "type A" one
        assert!(fits("SLog3SGamut3.CineToLC-709", "slog3_sgamut3cine", "SonyProf1:LC-709"));
        assert!(!fits("SLog3SGamut3.CineToLC-709TypeA", "slog3_sgamut3cine", "SonyProf1:LC-709"));
        assert!(fits("SLog3SGamut3.CineToCine+709", "slog3_sgamut3cine", "Cine+709"));
        assert_eq!(wanted("slog3_sgamut3cine", seen).as_deref(), Some("SLog3SGamut3.CineToLC-709TypeA.cube"));
        assert_eq!(wanted("slog3_sgamut3", "SLog2-709").as_deref(), Some("SLog3SGamut3ToSLog2-709.cube"));
        assert_eq!((wanted("slog3_sgamut3cine", "709(800%)"), wanted("vlog_vgamut", seen)), (None, None));
        // what is wanted is what fits
        assert!(fits(&wanted("slog3_sgamut3cine", seen).unwrap(), "slog3_sgamut3cine", seen));
    }

    #[test]
    fn a_log_recording_with_a_look_is_told_and_its_lut_found() {
        let log = json!({"colour": {"space": "slog3_sgamut3cine", "camera": {"gamma": "s-log3", "monitor_lut": "SonyProf2:LC-709typA"}}});
        assert_eq!(of(&log), Some(("slog3_sgamut3cine".into(), "SonyProf2:LC-709typA".into())));
        // one that is not log has the look in its picture already; one set to Rec.709 by hand is taken at that word
        assert_eq!(of(&json!({"colour": {"space": "rec709", "camera": {"gamma": "rec709", "monitor_lut": "SonyProf2:LC-709typA"}}})), None);
        assert_eq!(of(&json!({"colour_space": "rec709", "colour": {"space": "slog3_sgamut3cine", "camera": {"monitor_lut": "SonyProf2:LC-709typA"}}})), None);
        assert_eq!(of(&json!({"colour": {"space": "slog3_sgamut3cine", "camera": {"gamma": "s-log3"}}})), None);

        let dir = std::env::temp_dir().join(format!("wyvern-look-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("LUT/Sony")).unwrap();
        std::fs::write(dir.join("LUT/Sony/SLog3SGamut3.CineToLC-709.cube"), "x").unwrap();
        std::fs::write(dir.join("LUT/Sony/SLog3SGamut3.CineToLC-709TypeA.cube"), "x").unwrap();
        assert_eq!(search(&dir, 2, "slog3_sgamut3cine", "SonyProf2:LC-709typA"), Some(dir.join("LUT/Sony/SLog3SGamut3.CineToLC-709TypeA.cube")));
        assert_eq!(search(&dir, 2, "slog3_sgamut3cine", "SonyProf2:SLog2-709"), None);
        assert_eq!(search(&dir, 0, "slog3_sgamut3cine", "SonyProf2:LC-709typA"), None);

        // in the library: by name, and only while its file is there
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE luts (id INTEGER PRIMARY KEY, name TEXT, file_name TEXT, size INTEGER, title TEXT, notes TEXT, created_at TEXT);
                         INSERT INTO luts VALUES (1, 'My grade', '1.cube', 33, '', '', ''), (2, 'SLog3SGamut3.CineToLC-709TypeA', '2.cube', 33, '', '', '');").unwrap();
        assert_eq!(in_library(&c, &dir, "slog3_sgamut3cine", "SonyProf2:LC-709typA").unwrap(), None);
        std::fs::write(dir.join("2.cube"), "x").unwrap();
        assert_eq!(in_library(&c, &dir, "slog3_sgamut3cine", "SonyProf2:LC-709typA").unwrap(), Some(("2.cube".into(), "SLog3SGamut3.CineToLC-709TypeA".into(), 2)));
        let g = groups(&c, &dir, &[log.clone(), json!({"id": 9, "colour": log["colour"].clone()})]).unwrap();
        assert_eq!((g.len(), g[0]["count"].as_i64(), s(&g[0], "shown"), s(&g[0]["lut"], "name")), (1, Some(2), "LC-709typA".into(), "SLog3SGamut3.CineToLC-709TypeA".into()));
        let said = words("GALLERY0001.MXF", "slog3_sgamut3cine", "SonyProf2:LC-709typA", Some("SLog3SGamut3.CineToLC-709TypeA.cube"));
        assert!(said.contains("S-Log3 / S-Gamut3.Cine") && said.contains("\"LC-709typA\"") && said.contains("offset of -0.02") && said.contains("beside the clip"), "{said}");
        assert!(words("G.MXF", "slog3_sgamut3cine", "SonyProf2:LC-709typA", None).contains("SLog3SGamut3.CineToLC-709TypeA.cube (it is not in Wyvern's LUT library"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

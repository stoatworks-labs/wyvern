//! Camera grades: a LUT and an ASC CDL for each camera clip, set in the editing program
//! and never baked into a file.
//!
//! A show has a grade for its camera clips, and a space can have its own where its
//! camera needs another. A grade is a LUT (the camera maker's LUT for the look the camera
//! showed, found by Wyvern; one from the LUT library; or none) and a CDL: slope, offset
//! and power for red, green and blue, then saturation. The CDL comes first and the LUT
//! after it, as DaVinci Resolve applies them within one node.
//!
//! Wyvern renders nothing graded. The Resolve link sets the grade on the first node of
//! each camera clip, where it can be changed like any other; for Final Cut Pro and
//! Premiere Pro, whose timelines cannot carry one, the editor's folder has a `.cdl`
//! beside each graded clip, the LUT beside it, and the numbers in the notes.

use crate::db::{self, s};
use crate::look;
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// A grade a show starts with: the maker's LUT where Wyvern can tell which, and nothing
/// else.
pub fn plain() -> Value {
    json!({"lut": "auto", "offset": null, "slope": [1, 1, 1], "power": [1, 1, 1], "saturation": 1})
}

/// A grade worked out for one clip.
#[derive(Clone, Debug, PartialEq)]
pub struct Grade {
    /// the LUT file, and the name to give it beside the clip
    pub lut: Option<(PathBuf, String)>,
    /// the LUT is one a grading program installed (Resolve finds it in its own library)
    pub lut_installed: bool,
    pub slope: [f64; 3],
    pub offset: [f64; 3],
    pub power: [f64; 3],
    pub saturation: f64,
    /// where it came from: the space's, the show's
    pub from: String,
    /// anything to tell the editor: a log clip and its look, a LUT that was wanted and not found
    pub said: Vec<String>,
}

fn three(v: &Value, def: f64, lo: f64, hi: f64) -> [f64; 3] {
    match v {
        Value::Array(a) if a.len() == 3 => {
            let g = |k: usize| a[k].as_f64().filter(|x| x.is_finite()).unwrap_or(def).clamp(lo, hi);
            [g(0), g(1), g(2)]
        }
        Value::Number(n) => [n.as_f64().unwrap_or(def).clamp(lo, hi); 3],
        _ => [def; 3],
    }
}

fn num(x: f64) -> String {
    let t = format!("{:.6}", x);
    let t = t.trim_end_matches('0').trim_end_matches('.');
    if t == "-0" { "0".into() } else { t.into() }
}

fn triple(v: &[f64; 3]) -> String {
    v.iter().map(|x| num(*x)).collect::<Vec<_>>().join(" ")
}

impl Grade {
    /// Does it do anything to the picture?
    pub fn is_nothing(&self) -> bool {
        self.lut.is_none() && self.slope == [1.0; 3] && self.offset == [0.0; 3] && self.power == [1.0; 3] && self.saturation == 1.0
    }

    /// What the Resolve link is sent for the clip.
    pub fn to_json(&self) -> Value {
        json!({"lut": self.lut.as_ref().map(|(p, _)| p.to_string_lossy().to_string()), "lut_name": self.lut.as_ref().map(|(_, n)| n.clone()),
               "slope": triple(&self.slope), "offset": triple(&self.offset), "power": triple(&self.power), "saturation": num(self.saturation), "from": self.from})
    }

    /// The CDL as ASC's ColorDecisionList XML, as grading programs read it.
    pub fn cdl(&self, id: &str) -> String {
        let id = id.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ColorDecisionList xmlns=\"urn:ASC:CDL:v1.01\">\n  <ColorDecision>\n    <ColorCorrection id=\"{id}\">\n      <SOPNode>\n        <Slope>{}</Slope>\n        <Offset>{}</Offset>\n        <Power>{}</Power>\n      </SOPNode>\n      <SatNode>\n        <Saturation>{}</Saturation>\n      </SatNode>\n    </ColorCorrection>\n  </ColorDecision>\n</ColorDecisionList>\n",
            triple(&self.slope), triple(&self.offset), triple(&self.power), num(self.saturation)
        )
    }

    /// The grade in words, for the editor's notes.
    pub fn words(&self, clip: &str, cdl_beside: bool) -> String {
        let lut = match &self.lut {
            Some((_, name)) => format!("the LUT \"{name}\""),
            None => "no LUT".into(),
        };
        format!(
            "{clip}: the camera grade ({}) is {lut} after a CDL of slope {}, offset {}, power {}, saturation {}. Sent to DaVinci Resolve by Wyvern, it is set on the clip's first node.{}",
            self.from,
            triple(&self.slope),
            triple(&self.offset),
            triple(&self.power),
            num(self.saturation),
            if cdl_beside { " In other programs: the .cdl and the LUT beside the clip, the CDL first." } else { "" }
        )
    }
}

/// A show's grade for a space: the space's own where it has one, else the show's.
pub fn setting_for(show: &Value, space_id: Option<i64>) -> (Value, String) {
    let st = crate::finish::section(show, "grade");
    if let Some(sp) = space_id {
        let own = &st["spaces"][sp.to_string()];
        if own.is_object() {
            return (own.clone(), "the space's".into());
        }
    }
    let g = &st["default"];
    (if g.is_object() { g.clone() } else { plain() }, "the show's".into())
}

/// The grade for one camera recording, or nothing where it would do nothing.
pub fn for_asset(c: &Connection, luts: &Path, show: &Value, asset: &Value) -> Result<Option<Grade>> {
    let (g, from) = setting_for(show, asset["space_id"].as_i64());
    let mut said = Vec::new();
    let mut offset_default = 0.0;
    let (lut, installed) = match &g["lut"] {
        Value::Number(n) => match db::one(c, "SELECT * FROM luts WHERE id=?", &[json!(n)])? {
            Some(l) if luts.join(s(&l, "file_name")).is_file() => (Some((luts.join(s(&l, "file_name")), format!("{}.cube", s(&l, "name")))), false),
            _ => {
                said.push("The LUT chosen for the camera grade is no longer in the LUT library: the grade has no LUT.".into());
                (None, false)
            }
        },
        v if v.as_str() == Some("auto") || v.is_null() => match look::of(asset) {
            Some((space, monitor)) => {
                let found = match look::in_library(c, luts, &space, &monitor)? {
                    Some((file, name, _)) => Some((luts.join(file), format!("{name}.cube"), false)),
                    None => look::find_here(&space, &monitor).map(|p| {
                        let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                        (p, name, true)
                    }),
                };
                match found {
                    Some((p, name, inst)) => {
                        offset_default = look::OFFSET;
                        (Some((p, name)), inst)
                    }
                    None => {
                        said.push(format!(
                            "{} is log and its camera showed \"{}\": the maker's LUT for that ({}) is neither in Wyvern's LUT library nor where a grading program keeps it here, so its grade has no LUT.",
                            s(asset, "file_name"),
                            look::shown(&monitor),
                            look::wanted(&space, &monitor).unwrap_or_else(|| "the maker's".into())
                        ));
                        (None, false)
                    }
                }
            }
            None => (None, false),
        },
        _ => (None, false),
    };
    let offset = if g["offset"].is_null() { [offset_default; 3] } else { three(&g["offset"], 0.0, -1.0, 1.0) };
    let grade = Grade {
        lut,
        lut_installed: installed,
        slope: three(&g["slope"], 1.0, 0.0, 8.0),
        offset,
        power: three(&g["power"], 1.0, 0.1, 4.0),
        saturation: g["saturation"].as_f64().filter(|x| x.is_finite()).unwrap_or(1.0).clamp(0.0, 4.0),
        from,
        said,
    };
    Ok(if grade.is_nothing() && grade.said.is_empty() { None } else { Some(grade) })
}

/// The grades for a timeline as the Resolve link reads it, by the path of each camera
/// clip. A camera clip is known by the recording it is (`asset_id`, which a timeline
/// written before grades were kept does not carry: it is then found by its name among
/// the session's recordings).
pub fn for_request(c: &Connection, luts: &Path, show: &Value, session: &Value, tl: &Value) -> Result<Value> {
    let mut out = serde_json::Map::new();
    if crate::finish::section(show, "grade")["resolve"] == json!(false) {
        return Ok(Value::Object(out));
    }
    let mut known: Option<Vec<(String, Option<i64>)>> = None;
    for m in tl["media"].as_array().into_iter().flatten().filter(|m| m["folder"] == json!("2 CAMERA")) {
        let id = match m["asset_id"].as_i64() {
            Some(id) => Some(id),
            None => {
                if known.is_none() {
                    known = Some(crate::timeline::for_session(c, show, session)?.media.iter().map(|x| (x.name.clone(), x.asset_id)).collect());
                }
                known.as_ref().and_then(|k| k.iter().find(|(n, _)| *n == s(m, "name")).and_then(|(_, a)| *a))
            }
        };
        let Some(a) = db::one(c, "SELECT * FROM assets WHERE id IS ?", &[json!(id)])? else { continue };
        if let Some(g) = for_asset(c, luts, show, &a)?.filter(|g| !g.is_nothing()) {
            out.insert(s(m, "path"), g.to_json());
        }
    }
    Ok(Value::Object(out))
}

/// Check a grade as sent from the page.
pub fn check(g: &Value) -> Result<()> {
    if !g.is_object() {
        anyhow::bail!("a grade is a set of values");
    }
    match &g["lut"] {
        Value::Null | Value::Number(_) => {}
        Value::String(x) if x == "auto" || x == "none" => {}
        _ => anyhow::bail!("the LUT of a grade is \"auto\", \"none\" or a LUT of the library"),
    }
    for (k, lo, hi) in [("slope", 0.0, 8.0), ("offset", -1.0, 1.0), ("power", 0.1, 4.0)] {
        match &g[k] {
            Value::Null => {}
            Value::Array(a) if a.len() == 3 && a.iter().all(|x| x.as_f64().map(|x| (lo..=hi).contains(&x)).unwrap_or(false)) => {}
            _ => anyhow::bail!("{k} is three numbers from {lo} to {hi}, for red, green and blue"),
        }
    }
    if !g["saturation"].is_null() && !g["saturation"].as_f64().map(|x| (0.0..=4.0).contains(&x)).unwrap_or(false) {
        anyhow::bail!("saturation is a number from 0 to 4");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grade_is_the_spaces_then_the_shows() {
        let c = db::open_memory().unwrap();
        let dir = std::env::temp_dir().join(format!("wyvern-grade-{}", std::process::id()));
        let show = json!({"finish": {"grade": {"default": {"lut": "none", "slope": [1.1, 1.0, 0.9], "saturation": 1.2}, "spaces": {"7": {"lut": "none", "offset": [0.01, 0.0, -0.01]}}}}});
        let plain_clip = json!({"file_name": "CAM.MP4", "space_id": 3, "colour": {}});
        let g = for_asset(&c, &dir, &show, &plain_clip).unwrap().unwrap();
        assert_eq!((g.slope, g.offset, g.saturation, g.from.as_str()), ([1.1, 1.0, 0.9], [0.0; 3], 1.2, "the show's"));
        let g = for_asset(&c, &dir, &show, &json!({"file_name": "CAM.MP4", "space_id": 7})).unwrap().unwrap();
        assert_eq!((g.slope, g.offset, g.from.as_str()), ([1.0; 3], [0.01, 0.0, -0.01], "the space's"));
        // a show that asks for nothing grades nothing: a Rec.709 camera is left alone
        assert!(for_asset(&c, &dir, &json!({}), &plain_clip).unwrap().is_none());
        // what Resolve is sent, and the file other programs read
        let j = g.to_json();
        assert_eq!((j["offset"].as_str(), j["slope"].as_str(), j["saturation"].as_str(), j["lut"].is_null()), (Some("0.01 0 -0.01"), Some("1 1 1"), Some("1"), true));
        let cdl = g.cdl("CAM & 1");
        assert!(cdl.contains("<Offset>0.01 0 -0.01</Offset>") && cdl.contains("id=\"CAM &amp; 1\"") && cdl.contains("<Saturation>1</Saturation>"), "{cdl}");
    }

    #[test]
    fn grades_from_the_page_are_checked() {
        assert!(check(&plain()).is_ok());
        assert!(check(&json!({"lut": 4, "slope": [1, 1, 1.2]})).is_ok());
        assert!(check(&json!({"lut": "sepia"})).is_err());
        assert!(check(&json!({"slope": [1, 1]})).is_err());
        assert!(check(&json!({"offset": [2, 0, 0]})).is_err());
        assert!(check(&json!({"saturation": -1})).is_err());
    }
}

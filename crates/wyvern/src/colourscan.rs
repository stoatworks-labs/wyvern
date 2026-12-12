//! Colour investigation: what colour a recording is in. Three sources, in order of
//! trust: what the camera wrote beside the file, what the file is flagged with, and
//! what the picture itself measures. Frames are sampled through the recording and
//! read in the file's own pixel format, so the levels reported are the code values
//! that are really in it.

use crate::colour;
use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::{probe, storage, Ctx};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub struct Pix {
    /// yuv, rgb, gray or other
    pub model: &'static str,
    /// chroma subsampling, for yuv
    pub sub: &'static str,
    pub bits: u32,
}

fn trailing_number(v: &str) -> Option<u32> {
    let d: String = v.chars().rev().take_while(|c| c.is_ascii_digit()).collect::<String>().chars().rev().collect();
    d.parse().ok()
}

/// What an ffmpeg pixel format name says about the picture.
pub fn pix_info(pf: &str) -> Pix {
    let n = pf.to_lowercase();
    let n = n.trim_end_matches("le").trim_end_matches("be");
    let semi = n.starts_with("nv") || (n.starts_with('p') && n.len() == 4 && n[1..].chars().all(|c| c.is_ascii_digit()));
    let model = if n.starts_with("yuv") || n.starts_with("yuy") || n.starts_with("yvy") || n.starts_with("uyv") || n.starts_with("y2") || semi {
        "yuv"
    } else if ["gbr", "rgb", "bgr", "argb", "abgr", "x2rgb", "x2bgr", "0rgb", "0bgr", "pal8"].iter().any(|p| n.starts_with(p)) {
        "rgb"
    } else if n.starts_with("gray") || n.starts_with("ya") {
        "gray"
    } else {
        "other"
    };
    let sub = if model != "yuv" {
        ""
    } else if n.contains("420") || ["nv12", "nv21", "p010", "p012", "p016"].contains(&n) {
        "4:2:0"
    } else if n.contains("422") || ["nv16", "p210", "p212", "p216", "y210", "y212"].contains(&n) {
        "4:2:2"
    } else if n.contains("444") || ["nv24", "p410", "p412", "p416"].contains(&n) {
        "4:4:4"
    } else if n.contains("411") {
        "4:1:1"
    } else if n.contains("410") {
        "4:1:0"
    } else if n.contains("440") {
        "4:4:0"
    } else {
        ""
    };
    let t = trailing_number(n);
    let bits = if n.starts_with("nv") {
        8
    } else if semi || n.starts_with("y2") {
        // p010, p210, y210: the depth is the last two digits
        t.map(|v| v % 100).filter(|b| [10, 12, 16].contains(b)).unwrap_or(8)
    } else {
        match t {
            Some(48) | Some(64) => 16,
            Some(b @ (9 | 10 | 12 | 14 | 16 | 32)) => b,
            _ => 8,
        }
    };
    Pix { model, sub, bits }
}

/// The planar, alpha-free, little-endian format a picture can be read or written in
/// with no change to its code values.
pub fn planar_of(pf: &str) -> Option<String> {
    let n = pf.to_lowercase();
    let n = n.trim_end_matches("le").trim_end_matches("be").to_string();
    let p = pix_info(&n);
    let suffix = |bits: u32| if bits > 8 { format!("{bits}le") } else { String::new() };
    match p.model {
        "yuv" if !p.sub.is_empty() => Some(format!("yuv{}p{}", p.sub.replace(':', ""), suffix(p.bits))),
        "rgb" => Some(format!("gbrp{}", suffix(if p.bits == 32 { 16 } else { p.bits }))),
        "gray" => Some(format!("gray{}", suffix(p.bits))),
        _ => None,
    }
}

fn flag(v: &Value) -> Option<String> {
    v.as_str().map(|x| x.to_lowercase()).filter(|x| !x.is_empty() && !["unknown", "unspecified", "reserved", "und"].contains(&x.as_str()))
}

fn squash(v: &str) -> String {
    v.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// A camera's own words for its gamma and gamut, to a colour space here.
fn space_from_words(gamma: &str, gamut: &str) -> Option<(&'static str, Option<&'static str>)> {
    let (g, p) = (squash(gamma), squash(gamut));
    let both = format!("{g} {p}");
    Some(if g.contains("slog3") {
        // With no gamut named, the one Sony's cameras come set to: see `gamut_assumed`.
        (if both.contains("cine") || p.is_empty() { "slog3_sgamut3cine" } else { "slog3_sgamut3" }, None)
    } else if g.contains("slog2") {
        ("slog2_sgamut", None)
    } else if g.contains("hlg") {
        ("hlg", None)
    } else if g.contains("scinetone") {
        ("rec709", Some("S-Cinetone"))
    } else if g.contains("logc4") {
        ("logc4_awg4", None)
    } else if g.contains("logc") {
        ("logc3_awg3", None)
    } else if g.contains("vlog") {
        ("vlog_vgamut", None)
    } else if g.contains("canonlog2") || g.contains("clog2") {
        ("clog2_cgamut", None)
    } else if g.contains("canonlog3") || g.contains("clog3") {
        (if p.contains("2020") { "clog3_rec2020" } else if p.contains("709") { "clog3_rec709" } else { "clog3_cgamut" }, None)
    } else if g.contains("flog2") {
        ("flog2_fgamut", None)
    } else if g.contains("flog") {
        ("flog_fgamut", None)
    } else if g.contains("applelog") {
        ("applelog_rec2020", None)
    } else if g.contains("log3g10") {
        ("log3g10_rwg", None)
    } else if g.contains("bmdfilm") || g.contains("blackmagicdesignfilm") {
        ("bmdfilm5_wg", None)
    } else if g.contains("pq") || g.contains("st2084") || g.contains("2084") {
        ("pq", None)
    } else if g.contains("2020") {
        ("rec2020", None)
    } else if g.contains("709") || g.contains("xvycc") {
        ("rec709", None)
    } else {
        return None;
    })
}

/// A transfer-curve label from a camera's frame data (a 16-byte SMPTE universal label)
/// in the words Sony's sidecars use for the same thing. Matched on its last eight
/// bytes: the ninth is only the version of the register it was added in.
///
/// Checked against clips whose curve is known: Rec.709 (PXW-Z200, PXW-FS7), S-Cinetone
/// (PXW-FX9, whose sidecar says so) and the `06 05` S-Log3 label (PXW-FS7 clips that
/// are log to look at). The others are from the published label lists. Sony has two
/// S-Log3 labels, used with one gamut or the other; both are the same curve, and the
/// gamut is taken from its own label.
fn curve_word(label: &[u8]) -> Option<&'static str> {
    if label.len() != 16 || label[..4] != [0x06, 0x0e, 0x2b, 0x34] {
        return None;
    }
    Some(match &label[8..] {
        [0x04, 0x01, 0x01, 0x01, 0x01, 0x02, 0x00, 0x00] => "rec709",
        [0x04, 0x01, 0x01, 0x01, 0x01, 0x08, 0x00, 0x00] => "rec709-xvycc",
        [0x04, 0x01, 0x01, 0x01, 0x01, 0x09, 0x00, 0x00] => "rec2020",
        [0x04, 0x01, 0x01, 0x01, 0x01, 0x0a, 0x00, 0x00] => "rec2100-pq",
        [0x04, 0x01, 0x01, 0x01, 0x01, 0x0b, 0x00, 0x00] => "rec2100-hlg",
        [0x0e, 0x06, 0x04, 0x01, 0x01, 0x01, 0x05, 0x08] => "s-log2",
        [0x0e, 0x06, 0x04, 0x01, 0x01, 0x01, 0x06, 0x04] | [0x0e, 0x06, 0x04, 0x01, 0x01, 0x01, 0x06, 0x05] => "s-log3",
        [0x0e, 0x06, 0x04, 0x01, 0x01, 0x01, 0x07, 0x05] => "s-cinetone",
        _ => return None,
    })
}

/// The same for a colour-primaries label.
fn primaries_word(label: &[u8]) -> Option<&'static str> {
    if label.len() != 16 || label[..4] != [0x06, 0x0e, 0x2b, 0x34] {
        return None;
    }
    Some(match &label[8..] {
        [0x04, 0x01, 0x01, 0x01, 0x03, 0x03, 0x00, 0x00] => "rec709",
        [0x04, 0x01, 0x01, 0x01, 0x03, 0x04, 0x00, 0x00] => "rec2020",
        [0x0e, 0x06, 0x04, 0x01, 0x01, 0x03, 0x01, 0x03] => "s-gamut",
        [0x0e, 0x06, 0x04, 0x01, 0x01, 0x03, 0x01, 0x04] => "s-gamut3",
        [0x0e, 0x06, 0x04, 0x01, 0x01, 0x03, 0x01, 0x05] => "s-gamut3-cine",
        _ => return None,
    })
}

/// And for the YUV coding equations.
fn coding_word(label: &[u8]) -> Option<&'static str> {
    if label.len() != 16 || label[..4] != [0x06, 0x0e, 0x2b, 0x34] {
        return None;
    }
    Some(match &label[8..] {
        [0x04, 0x01, 0x01, 0x01, 0x02, 0x01, 0x00, 0x00] => "rec601",
        [0x04, 0x01, 0x01, 0x01, 0x02, 0x02, 0x00, 0x00] => "rec709",
        [0x04, 0x01, 0x01, 0x01, 0x02, 0x06, 0x00, 0x00] => "rec2020",
        _ => return None,
    })
}

/// The camera settings in one "camera unit" set of an MXF file's frame data, if this
/// is the start of one. `None` also when the set runs past the end of `buf`.
fn camera_unit(buf: &[u8]) -> Option<serde_json::Map<String, Value>> {
    const KEY: [u8; 14] = [0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0c, 0x02, 0x01, 0x01, 0x02, 0x01];
    let mut out = serde_json::Map::new();
    for (tag, v) in local_set(buf, &KEY)? {
        let word = match tag {
            0x3210 => curve_word(v).map(|w| ("gamma", w)),
            0x3219 => primaries_word(v).map(|w| ("gamut", w)),
            0x321a => coding_word(v).map(|w| ("matrix", w)),
            _ => None,
        };
        if let Some((k, w)) = word {
            out.insert(k.into(), json!(w));
        }
    }
    Some(out)
}

/// The items of a set in an MXF file's frame data whose key starts with `key`, if `buf`
/// is the start of one: SMPTE RDD 18, a local set with two-byte tags and two-byte
/// lengths. `None` also when the set runs past the end of `buf`.
fn local_set<'a>(buf: &'a [u8], key: &[u8; 14]) -> Option<Vec<(u16, &'a [u8])>> {
    if buf.len() < 20 || buf[..14] != key[..] {
        return None;
    }
    let (len, mut at) = match buf[16] {
        n if n < 0x80 => (n as usize, 17),
        n => {
            let k = (n & 0x7f) as usize;
            if k == 0 || k > 4 || buf.len() < 17 + k {
                return None;
            }
            (buf[17..17 + k].iter().fold(0usize, |a, b| a << 8 | *b as usize), 17 + k)
        }
    };
    let end = at.checked_add(len).filter(|e| *e <= buf.len())?;
    let mut out = Vec::new();
    while at + 4 <= end {
        let (tag, n) = (u16::from_be_bytes([buf[at], buf[at + 1]]), u16::from_be_bytes([buf[at + 2], buf[at + 3]]) as usize);
        at += 4;
        if at + n > end {
            break;
        }
        out.push((tag, &buf[at..at + n]));
        at += n;
    }
    Some(out)
}

/// The name of the monitor LUT in Sony's own set of a frame's data, if `buf` is the
/// start of one: what the camera put on its output while it recorded
/// ("SonyProf2:LC-709typA"). It is written whatever the camera recorded, so it means a
/// look that the file lacks only when the recording is log.
fn monitor_lut(buf: &[u8]) -> Option<String> {
    const KEY: [u8; 14] = [0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0c, 0x02, 0x01, 0x01, 0x7f, 0x01];
    let set = local_set(buf, &KEY)?;
    let (_, v) = set.iter().find(|(tag, _)| *tag == 0xe109)?;
    let end = v.iter().position(|b| *b == 0).unwrap_or(v.len());
    let text = std::str::from_utf8(&v[..end]).ok()?.trim();
    (text.len() >= 3 && text.len() <= 64 && text.chars().all(|c| c.is_ascii_graphic() || c == ' ')).then(|| text.to_string())
}

/// What the camera wrote about its colour in the frames of an MXF file. Sony's
/// camcorders put the gamma there for every frame, while the file's own header (the
/// part ffprobe reads) says Rec.709 whatever the camera was set to, and an FS7's
/// sidecar says nothing about colour at all.
pub fn camera_inside(media: &Path) -> Option<Value> {
    use std::io::Read;
    if media.extension()?.to_string_lossy().to_lowercase() != "mxf" {
        return None;
    }
    // The first frame sits behind the header and the index: a few megabytes in.
    const BLOCK: usize = 4 << 20;
    const KEEP: usize = 64 << 10;
    const LIMIT: usize = 96 << 20;
    let mut file = std::fs::File::open(media).ok()?;
    let (mut buf, mut seen) = (Vec::with_capacity(BLOCK + KEEP), 0usize);
    loop {
        let old = buf.len();
        buf.resize(old + BLOCK, 0);
        let mut got = 0;
        while got < BLOCK {
            match file.read(&mut buf[old + got..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => got += n,
            }
        }
        buf.truncate(old + got);
        seen += got;
        let mut at = 0;
        while let Some(p) = buf[at..].windows(4).position(|w| w == [0x06, 0x0e, 0x2b, 0x34]) {
            at += p;
            if let Some(mut m) = camera_unit(&buf[at..]).filter(|m| m.contains_key("gamma")) {
                m.insert("from".into(), json!(format!("each frame of {}", media.file_name().unwrap_or_default().to_string_lossy())));
                // Sony's own set follows the camera's in the same frame: a little more of the file, if this is its end
                const AHEAD: usize = 16 << 10;
                if buf.len() - at < AHEAD {
                    let mut more = vec![0u8; AHEAD];
                    let n = file.read(&mut more).unwrap_or(0);
                    buf.extend_from_slice(&more[..n]);
                }
                let end = (at + AHEAD).min(buf.len());
                let mut p = at + 4;
                while let Some(q) = buf[p..end].windows(4).position(|w| w == [0x06, 0x0e, 0x2b, 0x34]) {
                    p += q;
                    if let Some(name) = monitor_lut(&buf[p..]) {
                        m.insert("monitor_lut".into(), json!(name));
                        break;
                    }
                    p += 4;
                }
                return Some(Value::Object(m));
            }
            at += 4;
        }
        if got < BLOCK || seen >= LIMIT {
            return None;
        }
        // a set may straddle two blocks
        let cut = buf.len() - KEEP.min(buf.len());
        buf.drain(..cut);
    }
}

/// Two accounts of the same camera as one. `first` wins where both speak, and where the
/// gamma was read from stays with whichever gave the gamma.
fn merge_camera(first: Option<Value>, second: Option<Value>) -> Option<Value> {
    let (a, b) = match (first, second) {
        (Some(a), Some(b)) => (a, b),
        (a, b) => return a.or(b),
    };
    let mut m = b.as_object().cloned().unwrap_or_default();
    let from_second = a.get("gamma").is_none() && m.contains_key("gamma");
    for (k, v) in a.as_object().into_iter().flatten() {
        if k != "from" || !from_second {
            m.insert(k.clone(), v.clone());
        }
    }
    Some(Value::Object(m))
}

fn says_colour(c: &Option<Value>) -> bool {
    c.as_ref().map(|c| c.get("gamma").is_some() || c.get("gamut").is_some()).unwrap_or(false)
}

/// Everything the camera says about a clip's colour: in the sidecar beside it, and in
/// its own frames. `None` unless one of them names a gamma or a gamut.
pub fn camera_of(media: &Path) -> Option<Value> {
    let side = camera_beside(media);
    // the sidecar is quick to read; the frames are looked at only for what it leaves out: the gamma, and for a
    // log picture the look the camera put on its output
    let plain = side.as_ref().and_then(|c| space_from_words(&s(c, "gamma"), &s(c, "gamut"))).and_then(|(sp, _)| colour::space(sp)).map(|x| x.display).unwrap_or(false);
    let all = if side.as_ref().map(|c| c.get("gamma").is_some()).unwrap_or(false) && plain { side } else { merge_camera(side, camera_inside(media)) };
    all.filter(|c| says_colour(&Some(c.clone())))
}

/// Words to add where a camera named S-Log3 and no gamut. S-Log3 is recorded in
/// S-Gamut3.Cine or S-Gamut3, and an FS7 writes the curve into its frames and the gamut
/// nowhere. S-Gamut3.Cine is what the cameras are set to as they come and what the
/// LUTs supplied for them expect, so it is the one assumed, and said to be assumed.
fn gamut_assumed(gamma: &str, gamut: &str) -> &'static str {
    if squash(gamma).contains("slog3") && !squash(gamma).contains("cine") && gamut.trim().is_empty() { ", and no gamut: S-Gamut3.Cine is assumed" } else { "" }
}

/// The metadata a Sony camera writes beside each clip (C0001.MP4 has C0001M01.XML): the
/// camera's make and model, and on most models the gamma and gamut it was set to.
fn camera_beside(media: &Path) -> Option<Value> {
    let dir = media.parent()?;
    let want = format!("{}m01.xml", media.file_stem()?.to_string_lossy().to_lowercase());
    let side = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase() == want).unwrap_or(false))?;
    if std::fs::metadata(&side).ok()?.len() > 4 << 20 {
        return None;
    }
    let text = std::fs::read_to_string(&side).ok()?;
    let doc = roxmltree::Document::parse(&text).ok()?;
    let mut out = serde_json::Map::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            "Device" => {
                for (k, a) in [("make", "manufacturer"), ("model", "modelName")] {
                    if let Some(v) = n.attribute(a) {
                        out.insert(k.into(), json!(v));
                    }
                }
            }
            "Item" => {
                let key = match n.attribute("name") {
                    Some("CaptureGammaEquation") => "gamma",
                    Some("CaptureColorPrimaries") => "gamut",
                    Some("CodingEquations") => "matrix",
                    _ => continue,
                };
                if let Some(v) = n.attribute("value") {
                    out.insert(key.into(), json!(v));
                }
            }
            _ => {}
        }
    }
    if out.is_empty() {
        return None;
    }
    if out.contains_key("gamma") || out.contains_key("gamut") {
        out.insert("from".into(), json!(side.file_name().unwrap_or_default().to_string_lossy()));
    }
    Some(Value::Object(out))
}

/// Colour words in the file's own tags: recorders and some cameras write the gamma
/// there under keys of their own.
fn camera_in_tags(raw: &Value) -> Option<Value> {
    let mut found = serde_json::Map::new();
    let mut look = |tags: &Value| {
        for (k, v) in tags.as_object().into_iter().flatten() {
            let (key, val) = (k.to_lowercase(), v.as_str().unwrap_or(""));
            if val.is_empty() || val.len() > 80 {
                continue;
            }
            if key.ends_with("make") || key.ends_with("manufacturer") {
                found.entry("make").or_insert(json!(val));
            } else if key.ends_with("model") {
                found.entry("model").or_insert(json!(val));
            } else if ["gamma", "gamut", "color", "colour", "transfer", "curve", "encoding"].iter().any(|w| key.contains(w)) && space_from_words(val, "").is_some() {
                found.entry("gamma").or_insert(json!(val));
                found.entry("from").or_insert(json!(format!("the tag {k}")));
            }
        }
    };
    look(&raw["format"]["tags"]);
    for st in raw["streams"].as_array().into_iter().flatten() {
        look(&st["tags"]);
    }
    if found.is_empty() { None } else { Some(Value::Object(found)) }
}

/// What the file and the camera say, before any picture is looked at. `raw` is the
/// whole ffprobe result; `camera` is what `camera_of` found, if anything.
pub fn describe(raw: &Value, camera: Option<Value>) -> Option<Value> {
    let v = raw["streams"].as_array()?.iter().find(|x| x["codec_type"] == "video" && x["disposition"]["attached_pic"].as_i64().unwrap_or(0) == 0)?;
    let pix_fmt = v["pix_fmt"].as_str().unwrap_or("").to_string();
    let p = pix_info(&pix_fmt);
    let bits = v["bits_per_raw_sample"].as_str().and_then(|b| b.parse::<u32>().ok()).filter(|b| *b > 0).unwrap_or(p.bits);
    let (width, height) = (v["width"].as_i64().unwrap_or(0), v["height"].as_i64().unwrap_or(0));
    let (f_range, f_matrix, f_trc, f_prim) = (flag(&v["color_range"]), flag(&v["color_space"]), flag(&v["color_transfer"]), flag(&v["color_primaries"]));

    let tags = camera_in_tags(raw);
    let sidecar = camera.filter(|c| c.is_object());
    // the sidecar is the camera speaking; tags fill in what it does not say
    let cam = match (&sidecar, &tags) {
        (Some(sc), Some(t)) => {
            let mut m = t.as_object().cloned().unwrap_or_default();
            m.extend(sc.as_object().cloned().unwrap_or_default());
            Some(Value::Object(m))
        }
        (a, b) => a.clone().or(b.clone()),
    };
    let words = cam.as_ref().and_then(|c| space_from_words(&s(c, "gamma"), &s(c, "gamut")));
    let apple = cam.as_ref().map(|c| s(c, "make").to_lowercase().contains("apple")).unwrap_or(false);

    let (space, look, source, why): (&str, Option<&str>, &str, String) = if let (Some((sp, look)), true) = (words, sidecar.as_ref().map(|c| c.get("gamma").is_some()).unwrap_or(false)) {
        let sc = sidecar.as_ref().unwrap();
        (sp, look, "camera", format!("the camera wrote \"{}\" in {}{}", s(sc, "gamma"), s(sc, "from"), gamut_assumed(&s(sc, "gamma"), &s(sc, "gamut"))))
    } else if f_trc.as_deref() == Some("arib-std-b67") {
        ("hlg", None, "flag", "flagged with the HLG transfer".into())
    } else if f_trc.as_deref() == Some("smpte2084") {
        ("pq", None, "flag", "flagged with the PQ (ST 2084) transfer".into())
    } else if let Some((sp, look)) = words {
        (sp, look, "tag", format!("{} says \"{}\"{}", s(cam.as_ref().unwrap(), "from"), s(cam.as_ref().unwrap(), "gamma"), gamut_assumed(&s(cam.as_ref().unwrap(), "gamma"), &s(cam.as_ref().unwrap(), "gamut"))))
    } else if f_trc.as_deref() == Some("iec61966-2-1") {
        ("srgb", None, "flag", "flagged with the sRGB transfer".into())
    } else if let Some(t) = f_trc.as_deref() {
        if f_prim.as_deref() == Some("bt2020") || t.starts_with("bt2020") { ("rec2020", None, "flag", format!("flagged {t} with BT.2020 primaries")) } else { ("rec709", None, "flag", format!("flagged with the {t} transfer")) }
    } else if apple && f_prim.as_deref() == Some("bt2020") {
        ("applelog_rec2020", None, "assumed", "an Apple camera recording BT.2020 with no transfer stated: Apple Log".into())
    } else if f_prim.as_deref() == Some("bt2020") {
        ("rec2020", None, "assumed", "BT.2020 primaries, no transfer stated".into())
    } else {
        ("rec709", None, "assumed", "nothing in the file says: read as ordinary video".into())
    };

    let matrix_flag = f_matrix.as_deref().and_then(|m| match m {
        "bt709" => Some("bt709"),
        "smpte170m" | "bt470bg" => Some("bt601"),
        "bt2020nc" | "bt2020c" | "bt2020ncl" | "bt2020cl" => Some("bt2020"),
        "smpte240m" => Some("smpte240m"),
        "fcc" => Some("fcc"),
        _ => None,
    });
    let said = sidecar.as_ref().map(|c| squash(&s(c, "matrix"))).unwrap_or_default();
    let (matrix, matrix_why) = if p.model == "rgb" {
        ("rgb", "an RGB picture has none")
    } else if let Some(m) = matrix_flag {
        (m, "flagged")
    } else if said.contains("2020") {
        ("bt2020", "from the camera")
    } else if said.contains("709") {
        ("bt709", "from the camera")
    } else if matches!(space, "hlg" | "pq" | "rec2020") || colour::space(space).map(|x| x.tags.0 == "bt2020nc").unwrap_or(false) && source != "assumed" {
        ("bt2020", "assumed from the colour space")
    } else if width >= 1280 || height > 576 {
        ("bt709", "assumed from the picture size")
    } else {
        ("bt601", "assumed from the picture size")
    };
    let (range, range_why) = match f_range.as_deref() {
        Some("pc") | Some("jpeg") | Some("full") => ("full", "flagged"),
        Some(_) => ("limited", "flagged"),
        None if pix_fmt.starts_with("yuvj") => ("full", "from the pixel format"),
        None if p.model == "rgb" => ("full", "RGB"),
        None => ("limited", "assumed"),
    };

    let mut hdr = serde_json::Map::new();
    for sd in v["side_data_list"].as_array().into_iter().flatten() {
        let kind = s(sd, "side_data_type");
        if kind.contains("Mastering display") {
            hdr.insert("mastering".into(), json!(format!("peak {} cd/m², black {}", ratio(&sd["max_luminance"]), ratio(&sd["min_luminance"]))));
        } else if kind.contains("Content light level") {
            hdr.insert("max_cll".into(), sd["max_content"].clone());
            hdr.insert("max_fall".into(), sd["max_average"].clone());
        } else if kind.contains("DOVI") {
            hdr.insert("dolby_vision".into(), json!(format!("profile {}", sd["dv_profile"])));
        }
    }

    let label = match look {
        Some(l) => format!("{} ({l})", colour::label(space)),
        None => colour::label(space),
    };
    Some(json!({
        "pix_fmt": pix_fmt, "model": p.model, "sub": p.sub, "bits": bits, "width": width, "height": height,
        "flags": {"range": f_range, "matrix": f_matrix, "transfer": f_trc, "primaries": f_prim, "chroma_location": flag(&v["chroma_location"])},
        "range": range, "range_why": range_why, "matrix": matrix, "matrix_why": matrix_why,
        "space": space, "space_source": source, "space_why": why, "label": label,
        "camera": cam, "hdr": if hdr.is_empty() { Value::Null } else { Value::Object(hdr) },
    }))
}

fn ratio(v: &Value) -> String {
    let t = v.as_str().unwrap_or("");
    match t.split_once('/') {
        Some((a, b)) => {
            let (a, b): (f64, f64) = (a.parse().unwrap_or(0.0), b.parse().unwrap_or(1.0));
            format!("{}", (a / b.max(1e-9) * 10000.0).round() / 10000.0)
        }
        None => t.to_string(),
    }
}

/// The colour space to treat a recording as: the one set by hand, else the one found.
pub fn effective(asset: &Value) -> String {
    let by_hand = s(asset, "colour_space");
    if !by_hand.is_empty() { by_hand } else { s(&asset["colour"], "space") }
}

/// What two recordings must share to count as "the same colour".
fn key_of(asset: &Value) -> String {
    let c = &asset["colour"];
    format!("{} · {} range · {} · {}", s(c, "pix_fmt"), s(c, "range"), if s(c, "matrix") == "rgb" { "RGB".into() } else { s(c, "matrix") }, colour::label(&effective(asset)))
}

// ------------------------------------------------------------------ measuring the picture

struct Plane {
    hist: Vec<u64>,
    min: u32,
    max: u32,
    count: u64,
    /// sum of |v - mid|, in 10-bit steps
    dev: f64,
}

impl Plane {
    fn new() -> Self {
        Plane { hist: vec![0; 1024], min: u32::MAX, max: 0, count: 0, dev: 0.0 }
    }

    /// The 10-bit code below which `frac` of the samples lie.
    fn pct(&self, frac: f64) -> u32 {
        let want = (self.count as f64 * frac).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (k, n) in self.hist.iter().enumerate() {
            seen += n;
            if seen >= want {
                return k as u32;
            }
        }
        1023
    }

    fn frac(&self, range: std::ops::Range<usize>) -> f64 {
        self.hist[range].iter().sum::<u64>() as f64 / self.count.max(1) as f64
    }
}

/// How many samples each plane of a `w`×`h` picture holds in a planar format.
pub fn plane_sizes(p: &Pix, w: usize, h: usize) -> Vec<usize> {
    let (hs, vs) = match p.sub {
        "4:2:0" => (2, 2),
        "4:2:2" => (2, 1),
        "4:1:1" => (4, 1),
        "4:1:0" => (4, 4),
        "4:4:0" => (1, 2),
        _ => (1, 1),
    };
    match p.model {
        "yuv" => vec![w * h, w.div_ceil(hs) * h.div_ceil(vs), w.div_ceil(hs) * h.div_ceil(vs)],
        "rgb" => vec![w * h; 3],
        _ => vec![w * h],
    }
}

/// How much of a picture must sit on the steps of a shallower depth to say it was that
/// deep before it was recorded.
const DEPTH_SHARE: f64 = 0.9;

/// Sample frames through the file and count its code values, plane by plane.
fn measure(path: &Path, c: &Value, duration: f64) -> Result<Value> {
    let pix_fmt = s(c, "pix_fmt");
    let read = planar_of(&pix_fmt).ok_or_else(|| anyhow!("{pix_fmt} pictures cannot be measured"))?;
    // Full-range files keep their own name so that nothing is scaled on the way out.
    let read = if pix_fmt.starts_with("yuvj") { pix_fmt.clone() } else { read };
    let p = pix_info(&read);
    let (w, h) = (i(c, "width").unwrap_or(0) as usize, i(c, "height").unwrap_or(0) as usize);
    if w == 0 || h == 0 {
        bail!("no picture size");
    }
    let planes = plane_sizes(&p, w, h);
    let bytes = if p.bits > 8 { 2 } else { 1 };
    let frame_bytes: usize = planes.iter().sum::<usize>() * bytes;
    let bits = p.bits.min(16);
    let (down, up) = (bits.saturating_sub(10), 10u32.saturating_sub(bits));

    let n = if duration >= 48.0 { 24 } else { (duration.floor() as usize / 2).clamp(1, 24) };
    let mut st: Vec<Plane> = planes.iter().map(|_| Plane::new()).collect();
    // was the picture a shallower one before it was recorded? (first plane only, at full depth)
    let mut full = vec![0u64; 1usize << bits];
    let mut frames = 0;
    for k in 0..n {
        let t = if duration > 0.0 { duration * (k as f64 + 0.5) / n as f64 } else { 0.0 };
        let out = crate::tool_cmd("ffmpeg")?
            .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-noautorotate", "-ss", &format!("{t:.3}"), "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-frames:v", "1", "-an", "-sn", "-pix_fmt", &read, "-f", "rawvideo", "-"])
            .output()?;
        if out.stdout.len() < frame_bytes {
            continue;
        }
        frames += 1;
        let mut at = 0;
        for (pl, len) in planes.iter().enumerate() {
            let data = &out.stdout[at..at + len * bytes];
            at += len * bytes;
            let s = &mut st[pl];
            let mid = if pl == 0 || p.model != "yuv" { 0.0 } else { 512.0 };
            let mut take = |v: u32| {
                let v = v.min((1 << bits) - 1);
                let ten = ((v >> down) << up) as usize;
                s.hist[ten] += 1;
                s.min = s.min.min(v);
                s.max = s.max.max(v);
                s.dev += (ten as f64 - mid).abs();
                if pl == 0 {
                    full[v as usize] += 1;
                }
            };
            if bytes == 1 {
                data.iter().for_each(|b| take(*b as u32));
            } else {
                data.chunks_exact(2).for_each(|b| take(u16::from_le_bytes([b[0], b[1]]) as u32));
            }
            s.count += *len as u64;
        }
    }
    if frames == 0 {
        bail!("no frame could be read for measuring");
    }
    let ten = |v: u32| (v >> down) << up;
    let stats = |pl: &Plane| json!({"min": ten(pl.min), "p001": pl.pct(0.001), "p01": pl.pct(0.01), "p50": pl.pct(0.5), "p99": pl.pct(0.99), "p999": pl.pct(0.999), "max": ten(pl.max)});

    // An 8-bit picture carried in a deeper file leaves its low bits empty, or repeats
    // its top bits there. A lossy codec blurs that, so it is a share of the picture
    // rather than all of it: chance alone puts a quarter of a true 10-bit picture there.
    let total: u64 = full.iter().sum();
    let codes = full.iter().filter(|n| **n > 0).count();
    let (mut depth_used, mut depth_share) = (bits, 0.0f64);
    if bits > 8 && codes >= 32 && total > 0 {
        for d in [8u32, 10] {
            if d >= bits {
                break;
            }
            let sh = bits - d;
            let mask = (1u32 << sh) - 1;
            let (mut padded, mut repeated) = (0u64, 0u64);
            for (v, n) in full.iter().enumerate() {
                let v = v as u32;
                if v & mask == 0 {
                    padded += n;
                }
                if d == 8 && (v & mask) == ((v >> sh) >> (8 - sh.min(8))) {
                    repeated += n;
                }
            }
            let share = padded.max(repeated) as f64 / total as f64;
            if d == 8 || share >= DEPTH_SHARE {
                depth_share = share;
            }
            if share >= DEPTH_SHARE {
                depth_used = d;
                break;
            }
        }
    }

    let mut out = json!({"frames": frames, "bits": bits, "depth_used": depth_used, "depth_share": (depth_share * 1000.0).round() / 1000.0, "codes_used": codes});
    if p.model == "yuv" {
        let (y, cb, cr) = (&st[0], &st[1], &st[2]);
        out["y"] = stats(y);
        // both colour planes together, for where nearly all of the colour lies
        let mut both = Plane::new();
        for pl in [cb, cr] {
            for (k, n) in pl.hist.iter().enumerate() {
                both.hist[k] += n;
            }
            both.count += pl.count;
        }
        out["c"] = json!({"min": ten(cb.min.min(cr.min)), "p001": both.pct(0.001), "p999": both.pct(0.999), "max": ten(cb.max.max(cr.max)), "spread": ((cb.dev + cr.dev) / (cb.count + cr.count).max(1) as f64 * 10.0).round() / 10.0});
        out["below_black"] = json!(y.frac(0..64));
        out["well_below_black"] = json!(y.frac(0..44));
        out["above_white"] = json!(y.frac(941..1024));
    } else {
        // every channel together
        let mut all = Plane::new();
        for pl in &st {
            for (k, n) in pl.hist.iter().enumerate() {
                all.hist[k] += n;
            }
            all.count += pl.count;
            all.min = all.min.min(pl.min);
            all.max = all.max.max(pl.max);
        }
        out["y"] = stats(&all);
        out["below_black"] = json!(all.frac(0..64));
        out["well_below_black"] = json!(all.frac(0..44));
        out["above_white"] = json!(all.frac(941..1024));
    }
    Ok(out)
}

fn find(out: &mut Vec<Value>, check: &str, conf: &str, note: String) {
    out.push(json!({"check": check, "conf": conf, "note": note}));
}

/// Things about the colour worth a person's attention. `deep_percent`: how much of a
/// video-range picture may sit well below black before it is called full range.
fn findings(c: &Value, content: &str, deep_percent: f64) -> Vec<Value> {
    let mut out = Vec::new();
    let f = &c["flags"];
    let (model, bits, height) = (s(c, "model"), i(c, "bits").unwrap_or(8), i(c, "height").unwrap_or(0));
    // a log recording whose camera showed the room another picture
    let monitor = s(&c["camera"], "monitor_lut");
    if !monitor.is_empty() && colour::space(&s(c, "space")).map(|x| !x.display).unwrap_or(false) {
        find(&mut out, "colour_look", "medium", format!(
            "recorded in {} while the camera's output went through its monitor LUT \"{}\": anything fed from that output (a live mix, a programme recording) has that look, and this file is flat. To match them give it the maker's LUT for that look{} with an offset of {:+.2}, not the neutral ACES rendering: a transcode preset set to \"Match the live mix\" does it",
            s(c, "label"), crate::look::shown(&monitor), crate::look::wanted(&s(c, "space"), &monitor).map(|w| format!(" ({w})")).unwrap_or_default(), crate::look::OFFSET
        ));
    }
    let (fm, ft, fp) = (s(f, "matrix"), s(f, "transfer"), s(f, "primaries"));
    let hd = height >= 720;

    // tags
    if model == "yuv" && fm.is_empty() && ft.is_empty() && fp.is_empty() {
        find(&mut out, "colour_untagged", "low", format!("the file does not say what colour it is in: read as {} with the {} matrix", s(c, "label"), s(c, "matrix").to_uppercase()));
    } else {
        if model == "yuv" && hd && matches!(fm.as_str(), "smpte170m" | "bt470bg") {
            find(&mut out, "colour_tags", "medium", "an HD picture flagged with the SD matrix (BT.601): its colours shift if a player believes the flag, and they are wrong already if the recorder really used it".into());
        }
        if model == "yuv" && !hd && height > 0 && fm == "bt709" {
            find(&mut out, "colour_tags", "low", "an SD picture flagged with the HD matrix (BT.709)".into());
        }
        if model == "yuv" && (fm == "gbr" || fm == "rgb") {
            find(&mut out, "colour_tags", "medium", "a YUV picture flagged as RGB".into());
        }
        if matches!(ft.as_str(), "arib-std-b67" | "smpte2084") && !fp.is_empty() && fp != "bt2020" {
            find(&mut out, "colour_tags", "low", format!("an HDR transfer ({ft}) with {fp} primaries: HDR video uses BT.2020"));
        }
    }
    if matches!(ft.as_str(), "arib-std-b67" | "smpte2084") && bits < 10 {
        find(&mut out, "colour_tags", "low", format!("an HDR transfer in a {bits}-bit file: expect banding"));
    }

    // levels
    let l = &c["levels"];
    if l.is_object() {
        let n = |v: &Value, k: &str| v[k].as_f64().unwrap_or(0.0);
        let y = &l["y"];
        let pc = |code: f64| if s(c, "range") == "full" { code / 1023.0 * 100.0 } else { (code - 64.0) / 876.0 * 100.0 };
        // A picture with a black and a white in it that keeps to the video range. Judged on
        // nearly all of it, not its one darkest and one brightest sample: a codec rings
        // past an edge by a few codes.
        let spans = n(y, "p999") >= 800.0 && n(y, "p001") <= 120.0;
        let inside = spans && n(y, "p001") >= 60.0 && n(y, "p999") <= 944.0;
        if model == "yuv" && s(c, "range") == "limited" {
            let (deep, below, also) = (n(l, "well_below_black") * 100.0, n(l, "below_black") * 100.0, n(l, "above_white") * 100.0);
            let how = if s(c, "range_why") == "flagged" { "flagged" } else { "being read" };
            if deep >= deep_percent.max(0.01) {
                find(&mut out, "colour_range", if deep >= 5.0 * deep_percent { "medium" } else { "low" }, format!(
                    "{deep:.1}% of the picture sits well below video black (lowest code {} of 1023){}: it looks like a full-range picture {how} as video range, so blacks will be crushed",
                    n(y, "min"), if also >= 0.1 { format!(", and {also:.1}% above white") } else { String::new() }
                ));
            } else if also >= 5.0 && (below >= 0.05 || content != "camera") {
                // A camera's highlights may sit above white; a mix or a slide feed has no business there.
                find(&mut out, "colour_range", "low", format!(
                    "{also:.1}% of the picture is above video white{} (codes {}–{} of 1023), more than highlights account for: it may be a full-range picture {how} as video range, so whites will clip",
                    if below >= 0.05 { format!(" and {below:.1}% below black") } else { String::new() }, n(y, "min"), n(y, "max")
                ));
            }
        } else if model == "yuv" && inside && n(&l["c"], "p001") >= 60.0 && n(&l["c"], "p999") <= 964.0 {
            find(&mut out, "colour_range", if n(y, "p001") <= 70.0 && n(y, "p999") >= 930.0 { "medium" } else { "low" }, format!(
                "flagged full range, but the picture stays inside the video range (codes {}–{} of 1023): it looks like a video-range picture flagged full, so it will play washed out",
                n(y, "p001"), n(y, "p999")
            ));
        } else if model == "rgb" && inside {
            find(&mut out, "colour_range", "low", format!("an RGB picture that stays inside codes {}–{} of 1023: it looks like video levels carried in RGB", n(y, "p001"), n(y, "p999")));
        }
        let plain = colour::space(&s(c, "space")).map(|x| x.display).unwrap_or(false) && s(c, "space_source") != "camera";
        // Log puts black a little above video black, a white card near 60% and squeezes
        // colour to a third of what it was. A recorder fed from a log camera flags the
        // file as ordinary video, so a flag does not settle it; a camera's own sidecar does.
        if model == "yuv" && plain && content == "camera" && s(c, "range") == "limited" && n(y, "p01") >= 86.0 && n(y, "p99") <= 720.0 && n(&l["c"], "spread") < 30.0 {
            find(&mut out, "colour_log", "low", format!(
                "a flat picture: black sits at {:.0}% and almost nothing rises above {:.0}% in the frames sampled, with little colour. That is what a log recording looks like, and nothing in the file says it is one",
                pc(n(y, "p01")), pc(n(y, "p99"))
            ));
        }
        let used = i(l, "depth_used").unwrap_or(bits);
        if used < i(l, "bits").unwrap_or(bits) {
            find(&mut out, "colour_depth", "low", format!(
                "a {}-bit file, but {:.0}% of the picture sits on {used}-bit steps: it was {used}-bit before it reached the recorder",
                i(l, "bits").unwrap_or(bits), n(l, "depth_share") * 100.0
            ));
        }
    }
    out
}

/// The whole investigation of one recording, read from `path`.
pub fn investigate(ctx: &Ctx, asset: &Value, path: &Path, content: &str, deep_percent: f64) -> Result<Value> {
    let raw = probe::ffprobe(path)?;
    let known = asset["colour"]["camera"].clone();
    // What the camera says: with this copy, else with the original on the card, else
    // what was read when the card was offloaded.
    let mut camera = camera_of(path);
    if !camera.as_ref().map(|c| c.get("gamma").is_some()).unwrap_or(false) {
        camera = merge_camera(camera, camera_of(&PathBuf::from(s(asset, "source_path"))));
    }
    if !camera.as_ref().map(|c| c.get("gamma").is_some()).unwrap_or(false) {
        camera = merge_camera(camera, Some(known).filter(|k| k.is_object() && k.get("gamma").is_some()));
    }
    let mut c = describe(&raw, camera).ok_or_else(|| anyhow!("no picture in this file"))?;
    let duration = raw["format"]["duration"].as_str().and_then(|d| d.parse::<f64>().ok()).or(asset["duration"].as_f64()).unwrap_or(0.0);
    match measure(path, &c, duration) {
        Ok(l) => c["levels"] = l,
        Err(e) => c["levels_error"] = json!(e.to_string()),
    }
    judge(&ctx.db(), asset, &mut c, content, deep_percent)?;
    c["measured_at"] = json!(db::now());
    Ok(c)
}

/// Put the findings into `c`, a recording's colour with its levels measured: what the
/// picture itself says, and how it compares with the show's other recordings of its type.
fn judge(conn: &rusqlite::Connection, asset: &Value, c: &mut Value, content: &str, deep_percent: f64) -> Result<()> {
    let mut f = findings(c, content, deep_percent);
    if !s(asset, "colour_space").is_empty() {
        // a person has said what it is, which is all that finding asks for
        f.retain(|x| s(x, "check") != "colour_log");
    }

    // what recordings of the same type in this show mostly are
    let mut me = asset.clone();
    me["colour"] = c.clone();
    let mine = key_of(&me);
    let peers = db::q(
        conn,
        "SELECT colour, colour_space FROM assets WHERE show_id=? AND type_id IS ? AND kind='video' AND status NOT IN ('duplicate','replaced') AND colour IS NOT NULL AND id!=?",
        &[asset["show_id"].clone(), asset["type_id"].clone(), asset["id"].clone()],
    )?;
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for p in &peers {
        *counts.entry(key_of(p)).or_default() += 1;
    }
    if let Some((key, n)) = counts.iter().max_by_key(|(_, n)| **n) {
        if *key != mine && *n >= 3 && *n * 2 > peers.len() + 1 {
            // not a fault in the file: something for a person to confirm was meant
            find(&mut f, "colour_mismatch", "low", format!("this is {mine}; most recordings of this type in the show ({n} of {}) are {key}", peers.len() + 1));
        }
    }
    c["findings"] = json!(f);
    Ok(())
}

/// Go over a recording's findings again from what was already measured, without
/// reading the file: its colour space has just been set by hand, or handed back.
pub fn rejudge(conn: &rusqlite::Connection, asset_id: i64) -> Result<()> {
    let a = db::must(conn, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
    if !a["colour"].is_object() {
        return Ok(()); // never measured: nothing to go over
    }
    let show = db::must(conn, "SELECT * FROM shows WHERE id=?", &[a["show_id"].clone()], "show")?;
    let content = match i(&a, "type_id") {
        Some(t) => db::one(conn, "SELECT content FROM recording_types WHERE id=?", &[json!(t)])?.map(|t| s(&t, "content")),
        None => None,
    }
    .unwrap_or_else(|| "programme".into());
    let mut c = a["colour"].clone();
    judge(conn, &a, &mut c, &content, crate::inspect::colour_opts(&show["checks"]))?;
    crate::inspect::only_enabled(&show["checks"], &mut c);
    db::exec(conn, "UPDATE assets SET colour=? WHERE id=?", &[c.clone(), json!(asset_id)])?;
    crate::inspect::apply_colour(conn, asset_id, &show["checks"], &c)?;
    Ok(())
}

/// The "colour" job: investigate one recording on its own, without the full inspection.
pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let (asset, show, content, path) = {
        let c = ctx.db();
        let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[a["show_id"].clone()], "show")?;
        let content = match i(&a, "type_id") {
            Some(t) => db::one(&c, "SELECT content FROM recording_types WHERE id=?", &[json!(t)])?.map(|t| s(&t, "content")),
            None => None,
        }
        .unwrap_or_else(|| "programme".into());
        let path = storage::readable(&c, &a)?;
        (a, show, content, path)
    };
    let path = path.ok_or_else(|| anyhow!("no copy of this recording can be read from this machine"))?;
    jobs::progress(ctx, job.id, 0.1, "measuring the picture");
    let mut colour = investigate(ctx, &asset, &path, &content, crate::inspect::colour_opts(&show["checks"]))?;
    crate::inspect::only_enabled(&show["checks"], &mut colour);
    let c = ctx.db();
    db::exec(&c, "UPDATE assets SET colour=? WHERE id=?", &[colour.clone(), json!(asset_id)])?;
    crate::inspect::apply_colour(&c, asset_id, &show["checks"], &colour)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_formats() {
        for (name, model, sub, bits, planar) in [
            ("yuv420p", "yuv", "4:2:0", 8, "yuv420p"),
            ("yuvj420p", "yuv", "4:2:0", 8, "yuv420p"),
            ("yuv422p10le", "yuv", "4:2:2", 10, "yuv422p10le"),
            ("yuva444p12le", "yuv", "4:4:4", 12, "yuv444p12le"),
            ("yuv410p", "yuv", "4:1:0", 8, "yuv410p"),
            ("nv12", "yuv", "4:2:0", 8, "yuv420p"),
            ("p010le", "yuv", "4:2:0", 10, "yuv420p10le"),
            ("uyvy422", "yuv", "4:2:2", 8, "yuv422p"),
            ("y210le", "yuv", "4:2:2", 10, "yuv422p10le"),
            ("gbrp10le", "rgb", "", 10, "gbrp10le"),
            ("rgb24", "rgb", "", 8, "gbrp"),
            ("bgra", "rgb", "", 8, "gbrp"),
            ("rgb48le", "rgb", "", 16, "gbrp16le"),
            ("x2rgb10le", "rgb", "", 10, "gbrp10le"),
            ("gray10le", "gray", "", 10, "gray10le"),
        ] {
            let p = pix_info(name);
            assert_eq!((p.model, p.sub, p.bits), (model, sub, bits), "{name}");
            assert_eq!(planar_of(name).as_deref(), Some(planar), "{name}");
        }
    }

    /// A camera-unit set as a Sony camcorder writes it for each frame, with these items.
    fn unit(items: &[(u16, &[u8])]) -> Vec<u8> {
        let body: Vec<u8> = items.iter().flat_map(|(t, v)| [&t.to_be_bytes()[..], &(v.len() as u16).to_be_bytes()[..], v].concat()).collect();
        let mut out = vec![0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0c, 0x02, 0x01, 0x01, 0x02, 0x01, 0x00, 0x00, 0x83, 0x00];
        out.extend((body.len() as u16).to_be_bytes());
        out.extend(body);
        out
    }

    const SLOG3: [u8; 16] = [0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x06, 0x0e, 0x06, 0x04, 0x01, 0x01, 0x01, 0x06, 0x05];
    const R709: [u8; 16] = [0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x01, 0x04, 0x01, 0x01, 0x01, 0x01, 0x02, 0x00, 0x00];
    const P709: [u8; 16] = [0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x06, 0x04, 0x01, 0x01, 0x01, 0x03, 0x03, 0x00, 0x00];
    const C709: [u8; 16] = [0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x01, 0x04, 0x01, 0x01, 0x01, 0x02, 0x02, 0x00, 0x00];

    #[test]
    fn the_camera_is_read_from_the_frames_of_an_mxf() {
        // the labels as read from real clips: an FS7 in S-Log3, a Z200 in Rec.709
        assert_eq!(curve_word(&SLOG3), Some("s-log3"));
        assert_eq!((curve_word(&R709), primaries_word(&P709), coding_word(&C709)), (Some("rec709"), Some("rec709"), Some("rec709")));
        assert_eq!(curve_word(&[0u8; 16]), None);
        let m = camera_unit(&unit(&[(0x8100, &[0u8; 16]), (0x3210, &SLOG3), (0x8116, &[0xff])])).unwrap();
        assert_eq!(m.get("gamma"), Some(&json!("s-log3")));
        assert!(m.get("gamut").is_none());
        // a set cut short by the end of what was read is not half-believed
        let whole = unit(&[(0x3210, &SLOG3)]);
        assert!(camera_unit(&whole[..whole.len() - 3]).is_none());

        // In a file: the header says Rec.709 (as an FS7's does whatever it was set to),
        // the frames say S-Log3, and the first of them starts past the first block read.
        let dir = std::env::temp_dir().join(format!("wyvern-mxf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut data = vec![0u8; (4 << 20) - 9];
        data[100..104].copy_from_slice(&[0x32, 0x10, 0x00, 0x10]);
        data[104..120].copy_from_slice(&R709);
        data.extend(unit(&[(0x8100, &[0u8; 16]), (0x3210, &SLOG3)]));
        data.extend(vec![0u8; 5000]);
        std::fs::write(dir.join("CLIP0001.MXF"), &data).unwrap();
        let cam = camera_of(&dir.join("CLIP0001.MXF")).unwrap();
        assert_eq!((s(&cam, "gamma"), s(&cam, "from")), ("s-log3".into(), "each frame of CLIP0001.MXF".into()));
        // the sidecar gives the make and model, the frames the gamma
        std::fs::write(dir.join("CLIP0001M01.XML"), r#"<NonRealTimeMeta><Device manufacturer="Sony" modelName="PXW-FS7"/></NonRealTimeMeta>"#).unwrap();
        let cam = camera_of(&dir.join("CLIP0001.MXF")).unwrap();
        assert_eq!((s(&cam, "model"), s(&cam, "gamma"), s(&cam, "from")), ("PXW-FS7".into(), "s-log3".into(), "each frame of CLIP0001.MXF".into()));
        // ...and a sidecar that names the gamma is believed without reading the frames
        std::fs::write(dir.join("CLIP0001M01.XML"), r#"<NonRealTimeMeta><Device manufacturer="Sony" modelName="PXW-FX9"/><Item name="CaptureGammaEquation" value="s-cinetone"/></NonRealTimeMeta>"#).unwrap();
        let cam = camera_of(&dir.join("CLIP0001.MXF")).unwrap();
        assert_eq!((s(&cam, "gamma"), s(&cam, "from")), ("s-cinetone".into(), "CLIP0001M01.XML".into()));
        // Sony's own set, a little after the camera's, names the monitor LUT: read with the gamma, and for a log
        // picture read even when the sidecar names the gamma (an FX9's does)
        let mut look = vec![0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0c, 0x02, 0x01, 0x01, 0x7f, 0x01, 0x00, 0x00, 44];
        look.extend([0xe0, 0x00, 0x00, 0x10]);
        look.extend([0x96u8; 16]);
        look.extend([0xe1, 0x09, 0x00, 0x14]);
        look.extend(b"SonyProf2:LC-709typA");
        assert_eq!(monitor_lut(&look).as_deref(), Some("SonyProf2:LC-709typA"));
        assert_eq!(monitor_lut(&look[..look.len() - 2]), None);
        let mut with_look = data[..data.len() - 5000].to_vec();
        with_look.extend(vec![0u8; 40]);
        with_look.extend(&look);
        with_look.extend(vec![0u8; 300]);
        std::fs::write(dir.join("LOOK0001.MXF"), &with_look).unwrap();
        let cam = camera_of(&dir.join("LOOK0001.MXF")).unwrap();
        assert_eq!((s(&cam, "gamma"), s(&cam, "monitor_lut")), ("s-log3".into(), "SonyProf2:LC-709typA".into()));
        std::fs::write(dir.join("LOOK0001M01.XML"), r#"<NonRealTimeMeta><Device manufacturer="Sony" modelName="PXW-FX9"/><Item name="CaptureGammaEquation" value="s-log3-cine"/><Item name="CaptureColorPrimaries" value="s-gamut3-cine"/></NonRealTimeMeta>"#).unwrap();
        let cam = camera_of(&dir.join("LOOK0001.MXF")).unwrap();
        assert_eq!((s(&cam, "gamma"), s(&cam, "from"), s(&cam, "monitor_lut")), ("s-log3-cine".into(), "LOOK0001M01.XML".into(), "SonyProf2:LC-709typA".into()));
        // a file with no frame data says nothing, and neither does a sidecar with only a model in it
        std::fs::write(dir.join("PLAIN.MXF"), vec![0u8; 70_000]).unwrap();
        std::fs::write(dir.join("PLAINM01.XML"), r#"<NonRealTimeMeta><Device manufacturer="Sony" modelName="PXW-FS7"/></NonRealTimeMeta>"#).unwrap();
        assert!(camera_of(&dir.join("PLAIN.MXF")).is_none());
        let _ = std::fs::remove_dir_all(&dir);

        // which makes the recording S-Log3, with the gamut it does not name said to be assumed
        let raw = json!({"streams": [{"codec_type": "video", "pix_fmt": "yuv422p10le", "width": 1920, "height": 1080,
                                       "color_range": "tv", "color_space": "bt709", "color_transfer": "bt709", "color_primaries": "bt709"}], "format": {}});
        let c = describe(&raw, Some(json!({"gamma": "s-log3", "from": "each frame of CLIP0001.MXF"}))).unwrap();
        assert_eq!((s(&c, "space"), s(&c, "space_source")), ("slog3_sgamut3cine".into(), "camera".into()));
        assert_eq!(s(&c, "space_why"), "the camera wrote \"s-log3\" in each frame of CLIP0001.MXF, and no gamut: S-Gamut3.Cine is assumed");
        // with the look its camera showed, that is a finding; the same look on a Rec.709 recording is in the picture already
        let mut c = describe(&raw, Some(json!({"gamma": "s-log3", "from": "each frame of CLIP0001.MXF", "monitor_lut": "SonyProf2:LC-709typA"}))).unwrap();
        let found = findings(&c, "camera", 1.0);
        assert_eq!(found.iter().map(|f| s(f, "check")).collect::<Vec<_>>(), ["colour_look"]);
        assert!(s(&found[0], "note").contains("monitor LUT \"LC-709typA\"") && s(&found[0], "note").contains("SLog3SGamut3.CineToLC-709TypeA.cube") && s(&found[0], "note").contains("offset of -0.02"), "{}", found[0]);
        c = describe(&raw, Some(json!({"gamma": "rec709", "from": "each frame of CLIP0001.MXF", "monitor_lut": "SonyProf2:LC-709typA"}))).unwrap();
        assert!(findings(&c, "camera", 1.0).is_empty());
    }

    #[test]
    fn camera_words() {
        assert_eq!(space_from_words("s-log3-cine", "s-gamut3-cine").unwrap().0, "slog3_sgamut3cine");
        assert_eq!(space_from_words("s-log3", "s-gamut3").unwrap().0, "slog3_sgamut3");
        assert_eq!(space_from_words("s-log3", "").unwrap().0, "slog3_sgamut3cine");
        assert_eq!((gamut_assumed("s-log3", ""), gamut_assumed("s-log3", "s-gamut3"), gamut_assumed("rec709", "")), (", and no gamut: S-Gamut3.Cine is assumed", "", ""));
        assert_eq!(space_from_words("s-cinetone", "rec709").unwrap(), ("rec709", Some("S-Cinetone")));
        assert_eq!(space_from_words("rec2100-hlg", "rec2020").unwrap().0, "hlg");
        assert!(space_from_words("something else", "").is_none());
    }

    #[test]
    fn describes_what_the_file_says() {
        let raw = json!({"streams": [{"codec_type": "video", "pix_fmt": "yuv422p10le", "width": 1920, "height": 1080, "bits_per_raw_sample": "10",
                                       "color_range": "tv", "color_space": "bt709", "color_transfer": "bt709", "color_primaries": "bt709"}], "format": {}});
        let c = describe(&raw, None).unwrap();
        assert_eq!((s(&c, "space"), s(&c, "space_source"), s(&c, "matrix"), s(&c, "range")), ("rec709".into(), "flag".into(), "bt709".into(), "limited".into()));
        // the camera's sidecar outranks the flags
        let c = describe(&raw, Some(json!({"gamma": "s-log3-cine", "gamut": "s-gamut3-cine", "from": "C0001M01.XML"}))).unwrap();
        assert_eq!((s(&c, "space"), s(&c, "space_source")), ("slog3_sgamut3cine".into(), "camera".into()));
        // nothing said at all
        let raw = json!({"streams": [{"codec_type": "video", "pix_fmt": "yuv420p", "width": 720, "height": 576}], "format": {}});
        let c = describe(&raw, None).unwrap();
        assert_eq!((s(&c, "space"), s(&c, "space_source"), s(&c, "matrix"), s(&c, "range")), ("rec709".into(), "assumed".into(), "bt601".into(), "limited".into()));
    }

    /// The checks an HD 10-bit file raises, given its flags and what was measured in it.
    /// `y`: luma at 0.1%, 1%, 50%, 99% and 99.9%. `c`: colour at 0.1% and 99.9%, and its spread.
    /// `out`: share of the picture well below black, below black and above white.
    fn raised(range: &str, matrix: &str, content: &str, y: [u32; 5], c: (u32, u32, f64), out: [f64; 3], depth_used: u32) -> Vec<String> {
        let raw = json!({"streams": [{"codec_type": "video", "pix_fmt": "yuv422p10le", "width": 1920, "height": 1080,
                                       "color_range": range, "color_space": matrix, "color_transfer": "bt709", "color_primaries": "bt709"}], "format": {}});
        let mut d = describe(&raw, None).unwrap();
        d["levels"] = json!({
            "frames": 3, "bits": 10, "depth_used": depth_used, "depth_share": 1.0,
            "y": {"min": y[0], "p001": y[0], "p01": y[1], "p50": y[2], "p99": y[3], "p999": y[4], "max": y[4]},
            "c": {"min": c.0, "p001": c.0, "p999": c.1, "max": c.1, "spread": c.2},
            "well_below_black": out[0], "below_black": out[1], "above_white": out[2],
        });
        findings(&d, content, 0.5).iter().map(|f| s(f, "check")).collect()
    }

    #[test]
    fn levels_are_judged_as_a_person_would() {
        let none: Vec<String> = vec![];
        // Measured here from a Sony FX9 recording in S-Cinetone: lifted blacks, highlights
        // a little above white. Ordinary video, whatever it is called.
        let cinetone = ([86, 95, 383, 926, 947], (380, 700, 39.8), [0.0, 0.0002, 0.0026]);
        assert_eq!(raised("tv", "bt709", "camera", cinetone.0, cinetone.1, cinetone.2, 10), none);
        // The same scene as S-Log3 / S-Gamut3.Cine, flagged as ordinary video by a recorder.
        let log = ([133, 147, 396, 600, 610], (434, 618, 10.5), [0.0, 0.0, 0.0]);
        assert_eq!(raised("tv", "bt709", "camera", log.0, log.1, log.2, 10), ["colour_log"]);
        // ...which is no surprise from a slide feed or a mix: a pale slide looks the same.
        assert_eq!(raised("tv", "bt709", "slides", log.0, log.1, log.2, 10), none);

        // The same scene again at full range, flagged video range.
        assert_eq!(raised("tv", "bt709", "camera", [28, 36, 372, 1004, 1020], (300, 760, 45.6), [0.012, 0.0194, 0.0955], 10), ["colour_range"]);
        // A bright picture with no deep black in it: a sixth of it above white.
        assert_eq!(raised("tv", "bt709", "programme", [52, 72, 672, 944, 944], (20, 1000, 331.2), [0.0, 0.0014, 0.164], 10), ["colour_range"]);
        // A camera pointed at a window clips above white without being full range.
        assert_eq!(raised("tv", "bt709", "camera", [70, 90, 500, 1019, 1019], (380, 700, 30.0), [0.0, 0.0, 0.164], 10), none);
        // Video levels flagged full range...
        assert_eq!(raised("pc", "bt709", "programme", [108, 124, 640, 872, 872], (100, 920, 290.8), [0.0, 0.0, 0.0], 10), ["colour_range"]);
        // ...but a full-range picture reaches the ends of the scale.
        assert_eq!(raised("pc", "bt709", "programme", [4, 30, 640, 1000, 1020], (20, 1000, 290.8), [0.01, 0.02, 0.1], 10), none);

        // Flags and depth.
        assert_eq!(raised("tv", "smpte170m", "camera", cinetone.0, cinetone.1, cinetone.2, 10), ["colour_tags"]);
        assert_eq!(raised("tv", "bt709", "camera", cinetone.0, cinetone.1, cinetone.2, 8), ["colour_depth"]);
    }
}

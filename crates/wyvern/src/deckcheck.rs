//! Deck inspection: open each version that arrives and say what will go wrong when it
//! is put on a show machine it was not made on. Every check can be switched off per
//! show, as the recording checks can.

use crate::db::{self, i, s};
use crate::inspect::{Check, Param};
use crate::jobs::{self, Job};
use crate::{decks, fonts, pptx, probe, Ctx};
use anyhow::{anyhow, Result};
use serde_json::{json, Map, Value};
use std::io::Read;
use std::path::Path;

const fn p(key: &'static str, label: &'static str, default: f64) -> Param {
    Param { key, label, default }
}

pub const CHECKS: &[Check] = &[
    Check { id: "unreadable", group: "File", name: "Cannot be opened", help: "Damaged, password-protected, or not the kind of file its name says.", on: true, params: &[] },
    Check { id: "old_format", group: "File", name: "Old or unsupported format", help: "A .ppt, .pps or .odp file: it cannot be looked inside or optimised.", on: true, params: &[] },
    Check { id: "keynote", group: "File", name: "Keynote file", help: "Needs a Mac with Keynote to present; only its media can be inspected.", on: true, params: &[] },
    Check { id: "macros", group: "File", name: "Contains macros", help: "The deck carries VBA code, which show machines often block.", on: true, params: &[] },
    Check { id: "large_file", group: "File", name: "Very large file", help: "Slow to copy and to open.", on: true, params: &[p("max_mb", "Larger than, MB", 500.0)] },
    Check { id: "aspect", group: "Slides", name: "Wrong shape for the screen", help: "The slides are not the aspect ratio set for the deck's space.", on: true, params: &[] },
    Check { id: "hidden_slides", group: "Slides", name: "Hidden slides", help: "Slides the presenter has hidden: they are skipped in the show and have no PDF page.", on: true, params: &[] },
    Check { id: "auto_advance", group: "Slides", name: "Slides on a timer", help: "Slides set to move on by themselves after a time.", on: true, params: &[] },
    Check { id: "slide_count", group: "Slides", name: "Too many slides for the slot", help: "More slides than the session has time for.", on: false, params: &[p("per_minute", "Slides per minute allowed", 2.0)] },
    Check { id: "font_missing", group: "Fonts", name: "Fonts that will not be there", help: "A font the deck uses that is not embedded in it, not in the show's font library and not one that ships with Office.", on: true, params: &[p("assume_office", "Count Office's own fonts as present (1 yes, 0 no)", 1.0)] },
    Check { id: "linked_media", group: "Media", name: "Linked, not embedded", help: "Video, audio or pictures that live in a file on the presenter's own computer.", on: true, params: &[] },
    Check { id: "web_content", group: "Media", name: "Online video", help: "Video played from the web: it needs the internet on the show machine.", on: true, params: &[] },
    Check { id: "web_addin", group: "Media", name: "Web add-in", help: "A live web page or add-in on a slide.", on: true, params: &[] },
    Check { id: "media_unreadable", group: "Media", name: "Media that cannot be read", help: "An embedded video or audio file ffprobe cannot open.", on: true, params: &[] },
    Check { id: "video_codec", group: "Media", name: "Video that may not play", help: "Embedded video that is not H.264 with AAC sound in an MP4: the format PowerPoint plays on both Windows and Mac.", on: true, params: &[] },
    Check { id: "video_heavy", group: "Media", name: "Video heavier than needed", help: "Bigger or at a higher bit rate than the limits set under optimisation.", on: true, params: &[] },
    Check { id: "image_heavy", group: "Media", name: "Oversized images", help: "Pictures with far more pixels than any screen will show.", on: true, params: &[] },
    Check { id: "ole_objects", group: "Media", name: "Embedded documents", help: "Spreadsheets or documents embedded as objects: clicking one opens another application.", on: true, params: &[] },
    Check { id: "unmatched", group: "Schedule", name: "Not matched to a session", help: "Nothing in the file or folder name placed this deck in the schedule.", on: true, params: &[] },
];

pub fn catalogue() -> Value {
    Value::Array(
        CHECKS
            .iter()
            .map(|c| {
                json!({"id": c.id, "group": c.group, "name": c.name, "help": c.help, "on": c.on,
                       "params": c.params.iter().map(|p| json!({"key": p.key, "label": p.label, "default": p.default})).collect::<Vec<_>>()})
            })
            .collect(),
    )
}

struct Cfg<'a>(&'a Value);

impl Cfg<'_> {
    fn on(&self, id: &str) -> bool {
        self.0[id]["enabled"].as_bool().unwrap_or_else(|| CHECKS.iter().find(|c| c.id == id).map(|c| c.on).unwrap_or(false))
    }
    fn p(&self, id: &str, key: &str) -> f64 {
        self.0[id][key].as_f64().unwrap_or_else(|| {
            CHECKS.iter().find(|c| c.id == id).and_then(|c| c.params.iter().find(|p| p.key == key)).map(|p| p.default).unwrap_or(0.0)
        })
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|x| x.parse().ok()))
}

/// What matters about one video or audio file for playing it from a slide.
pub fn media_info(path: &Path) -> Value {
    let raw = match probe::ffprobe(path) {
        Ok(r) => r,
        Err(e) => return json!({"error": e.to_string()}),
    };
    let streams = raw["streams"].as_array().cloned().unwrap_or_default();
    let v = streams.iter().find(|x| x["codec_type"] == "video" && x["disposition"]["attached_pic"] != json!(1));
    let a = streams.iter().find(|x| x["codec_type"] == "audio");
    let duration = num(&raw["format"]["duration"]);
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) as f64;
    let mbps = num(&raw["format"]["bit_rate"]).or(duration.filter(|d| *d > 0.0).map(|d| size * 8.0 / d)).map(|b| (b / 1e4).round() / 100.0);
    json!({
        "vcodec": v.map(|x| x["codec_name"].clone()), "acodec": a.map(|x| x["codec_name"].clone()),
        "width": v.and_then(|x| x["width"].as_i64()), "height": v.and_then(|x| x["height"].as_i64()),
        "pix_fmt": v.map(|x| x["pix_fmt"].clone()), "duration": duration, "mbps": mbps,
    })
}

/// Pixel size from the header of a PNG, GIF or JPEG.
pub fn image_size(b: &[u8]) -> Option<(u32, u32)> {
    let be16 = |o: usize| b.get(o..o + 2).map(|x| u16::from_be_bytes([x[0], x[1]]) as u32);
    let be32 = |o: usize| b.get(o..o + 4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]));
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((be32(16)?, be32(20)?));
    }
    if b.starts_with(b"GIF8") {
        let le16 = |o: usize| b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]) as u32);
        return Some((le16(6)?, le16(8)?));
    }
    if b.starts_with(&[0xFF, 0xD8]) {
        let mut o = 2;
        while o + 9 < b.len() {
            if b[o] != 0xFF {
                o += 1;
                continue;
            }
            let m = b[o + 1];
            if (0xC0..=0xCF).contains(&m) && ![0xC4, 0xC8, 0xCC].contains(&m) {
                return Some((be16(o + 7)?, be16(o + 5)?));
            }
            if m == 0xFF || (0xD0..=0xD9).contains(&m) || m == 0x01 {
                o += 2;
                continue;
            }
            o += 2 + be16(o + 2)? as usize;
        }
    }
    None
}

/// Is this video what PowerPoint plays everywhere? Returns why not, and how sure.
pub fn video_problem(name: &str, m: &Value) -> Option<(&'static str, String)> {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    let (vc, ac) = (s(m, "vcodec"), s(m, "acodec"));
    if vc.is_empty() {
        return None;
    }
    let audio_ok = ac.is_empty() || ac == "aac" || ac == "mp3";
    if vc == "h264" && audio_ok && s(m, "pix_fmt").contains("420") {
        return match ext.as_str() {
            "mp4" | "m4v" => None,
            "mov" => Some(("low", format!("{name} is a QuickTime .mov: fine on a Mac, less reliable in PowerPoint on Windows"))),
            _ => Some(("medium", format!("{name} is H.264 in a .{ext} file, which PowerPoint may not play on every machine"))),
        };
    }
    let what = match vc.as_str() {
        "prores" => "ProRes, which plays on a Mac only".to_string(),
        "hevc" => "HEVC (H.265), which needs a recent machine and a codec Windows does not always have".to_string(),
        "wmv1" | "wmv2" | "wmv3" | "vc1" => "Windows Media Video, which does not play on a Mac".to_string(),
        "h264" if !audio_ok => format!("H.264 with {ac} sound, which may play silently"),
        "h264" => "H.264 in a pixel format (not 4:2:0) most players reject".to_string(),
        other => format!("{other}, which PowerPoint may not play"),
    };
    Some(("medium", format!("{name} is {what}")))
}

fn head(z: &mut pptx::Zip, part: &str, n: u64) -> Vec<u8> {
    let mut b = Vec::new();
    if let Ok(f) = z.by_name(part) {
        let _ = f.take(n).read_to_end(&mut b);
    }
    b
}

/// Read a version into the description the checks work from.
fn describe(ctx: &Ctx, job: &Job, file: &Path, format: &str, vid: i64) -> Result<Value> {
    match format {
        "pptx" => {
            let mut meta = pptx::read(file)?;
            let tmp = ctx.data_dir.join("tmp").join(format!("inspect-{vid}"));
            let mut z = pptx::open(file)?;
            let items = meta["media"].as_array().cloned().unwrap_or_default();
            let mut out = Vec::new();
            for (n, mut m) in items.into_iter().enumerate() {
                let (part, name) = (s(&m, "part"), s(&m, "name"));
                match s(&m, "kind").as_str() {
                    "video" | "audio" => {
                        jobs::progress(ctx, job.id, 0.2 + 0.7 * n as f64 / meta["media"].as_array().map(|a| a.len()).unwrap_or(1) as f64, &format!("reading {name}"));
                        let dest = tmp.join(&name);
                        if pptx::extract(&mut z, &part, &dest).is_ok() {
                            for (k, v) in media_info(&dest).as_object().cloned().unwrap_or_default() {
                                m[k] = v;
                            }
                            let _ = std::fs::remove_file(&dest);
                        }
                    }
                    "image" => {
                        if let Some((w, h)) = image_size(&head(&mut z, &part, 512 << 10)) {
                            m["width"] = json!(w);
                            m["height"] = json!(h);
                        }
                    }
                    _ => {}
                }
                out.push(m);
            }
            let _ = std::fs::remove_dir_all(&tmp);
            meta["media"] = json!(out);
            Ok(meta)
        }
        "pdf" => {
            let out = crate::tool_cmd("pdfinfo")?.arg(file).output()?;
            if !out.status.success() {
                return Err(anyhow!("{}", String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("pdfinfo could not read the file").trim().to_string()));
            }
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            let field = |k: &str| text.lines().find(|l| l.starts_with(k)).map(|l| l[k.len()..].trim().to_string()).unwrap_or_default();
            let size: Vec<f64> = field("Page size:").split_whitespace().filter_map(|x| x.parse().ok()).collect();
            let ratio = if size.len() >= 2 && size[1] > 0.0 { size[0] / size[1] } else { 0.0 };
            let mut fonts_: Vec<Value> = Vec::new();
            if let Ok(o) = crate::tool_cmd("pdffonts").map(|mut c| c.arg(file).output()) {
                for line in String::from_utf8_lossy(&o.map(|o| o.stdout).unwrap_or_default()).lines().skip(2) {
                    let t: Vec<&str> = line.split_whitespace().collect();
                    if t.len() < 6 {
                        continue;
                    }
                    let name = t[0].split_once('+').map(|x| x.1).unwrap_or(t[0]).to_string();
                    let emb = t[t.len() - 5] == "yes";
                    if !fonts_.iter().any(|f| f["name"] == json!(name)) {
                        fonts_.push(json!({"name": name, "slides": [], "where": "slides", "embedded": emb}));
                    }
                }
            }
            Ok(json!({"format": "pdf", "slides": field("Pages:").parse::<i64>().unwrap_or(0), "ratio": ratio,
                      "aspect": if ratio > 0.0 { pptx::aspect_name(ratio) } else { String::new() },
                      "locked": field("Encrypted:").starts_with("yes"), "fonts": fonts_, "app": field("Creator:")}))
        }
        "keynote" => {
            // A single-file Keynote deck is a zip; its media sit under Data/.
            let mut media = Vec::new();
            if let Ok(mut z) = pptx::open(file) {
                for idx in 0..z.len() {
                    let Ok(f) = z.by_index_raw(idx) else { continue };
                    let Ok(name) = f.name().map(|n| n.to_string()) else { continue };
                    let kind = pptx::media_kind(&name);
                    if name.starts_with("Data/") && (kind == "video" || kind == "audio") {
                        media.push(json!({"part": name, "name": name.rsplit('/').next().unwrap_or(""), "kind": kind, "size": f.size(), "slides": []}));
                    }
                }
            }
            Ok(json!({"format": "keynote", "media": media}))
        }
        "media" => {
            let name = file.file_name().unwrap_or_default().to_string_lossy().to_string();
            let mut m = media_info(file);
            m["name"] = json!(name);
            m["kind"] = json!(probe::kind_of(&name));
            m["size"] = json!(std::fs::metadata(file).map(|x| x.len()).unwrap_or(0));
            m["slides"] = json!([]);
            Ok(json!({"format": "media", "media": [m]}))
        }
        other => Ok(json!({"format": other})),
    }
}

struct Finding {
    check: &'static str,
    conf: &'static str,
    slide: Option<i64>,
    detail: Value,
}

fn list(v: &Value) -> String {
    v.as_array().map(|a| a.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", ")).unwrap_or_default()
}

pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let vid = job.ref_id.ok_or_else(|| anyhow!("no deck version"))?;
    let (version, deck, show, session, space) = {
        let c = ctx.db();
        let version = db::must(&c, "SELECT * FROM deck_versions WHERE id=?", &[json!(vid)], "deck version")?;
        let deck = db::must(&c, "SELECT * FROM decks WHERE id=?", &[version["deck_id"].clone()], "deck")?;
        let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[deck["show_id"].clone()], "show")?;
        let get = |sql: &str, id: Option<i64>| -> Result<Option<Value>> {
            match id {
                Some(id) => db::one(&c, sql, &[json!(id)]),
                None => Ok(None),
            }
        };
        let session = get("SELECT * FROM sessions WHERE id=?", i(&deck, "session_id"))?;
        let space = get("SELECT * FROM spaces WHERE id=?", session.as_ref().and_then(|x| i(x, "space_id")).or(i(&deck, "space_id")))?;
        (version, deck, show, session, space)
    };
    let cfg = Cfg(&show["deck_checks"]);
    let format = s(&version, "format");
    let name = s(&version, "file_name");
    let file = decks::version_file(&version).ok_or_else(|| anyhow!("no copy of {name} can be read from this machine"))?;
    jobs::progress(ctx, job.id, 0.1, &format!("opening {name}"));

    let mut found: Vec<Finding> = Vec::new();
    let mut add = |check: &'static str, conf: &'static str, slide: Option<i64>, detail: Value| {
        if cfg.on(check) {
            found.push(Finding { check, conf, slide, detail });
        }
    };
    let (meta, broken) = match describe(ctx, job, &file, &format, vid) {
        Ok(m) => (m, false),
        Err(e) => {
            add("unreadable", "high", None, json!({"text": e.to_string()}));
            (json!({"format": format}), true)
        }
    };

    match format.as_str() {
        "ppt" | "odp" => add("old_format", "medium", None, json!({"text": "This format cannot be looked inside or optimised: ask for a .pptx, or open it and save it as one."})),
        "keynote" => add("keynote", "low", None, json!({"text": "A Keynote deck: it needs a Mac with Keynote to present. Fonts, links and slide shape are not checked."})),
        _ => {}
    }
    if meta["locked"] == json!(true) {
        add("unreadable", "high", None, json!({"text": "The PDF is encrypted: it may ask for a password when opened."}));
    }
    if meta["macros"] == json!(true) {
        add("macros", "medium", None, json!({"text": "The deck contains VBA macros."}));
    }
    let mb = i(&version, "size").unwrap_or(0) as f64 / 1e6;
    if mb > cfg.p("large_file", "max_mb") {
        add("large_file", "low", None, json!({"text": format!("{mb:.0} MB"), "mb": mb}));
    }
    if deck["session_id"].is_null() {
        add("unmatched", "medium", None, json!({"text": s(&deck, "sort_note")}));
    }

    // Slides
    let ratio = meta["ratio"].as_f64().unwrap_or(0.0);
    if let (true, Some(sp)) = (ratio > 0.0, space.as_ref()) {
        if let Some(want) = pptx::parse_aspect(&s(sp, "aspect")) {
            if (ratio / want - 1.0).abs() > 0.02 {
                add("aspect", "medium", None, json!({"text": format!("The slides are {}; {} is {}.", s(&meta, "aspect"), s(sp, "name"), s(sp, "aspect")), "deck": meta["aspect"], "space": sp["aspect"]}));
            }
        }
    }
    let hidden = meta["hidden"].as_array().map(|a| a.len()).unwrap_or(0);
    if hidden > 0 {
        add("hidden_slides", "low", None, json!({"text": format!("{hidden} hidden: slide {}", list(&meta["hidden"])), "slides": meta["hidden"]}));
    }
    if meta["auto_advance"].as_array().map(|a| !a.is_empty()).unwrap_or(false) {
        add("auto_advance", "low", None, json!({"text": format!("Slide {} moves on after a set time", list(&meta["auto_advance"])), "slides": meta["auto_advance"]}));
    }
    if let Some(se) = session.as_ref() {
        let mins = |k: &str| {
            let t = s(se, k);
            let mut it = t.split(':').filter_map(|x| x.parse::<f64>().ok());
            Some(it.next()? * 60.0 + it.next()?)
        };
        if let (Some(a), Some(b)) = (mins("start_time"), mins("end_time")) {
            let visible = meta["slides"].as_i64().unwrap_or(0) - hidden as i64;
            let allowed = (b - a) * cfg.p("slide_count", "per_minute");
            if b > a && visible as f64 > allowed {
                add("slide_count", "low", None, json!({"text": format!("{visible} slides for a {:.0}-minute slot", b - a)}));
            }
        }
    }

    // Fonts
    if cfg.on("font_missing") {
        let (lib, ix) = (fonts::library_keys(&ctx.db(), job.show_id)?, fonts::installed(false));
        let office = cfg.p("font_missing", "assume_office") != 0.0;
        for f in meta["fonts"].as_array().cloned().unwrap_or_default() {
            let fname = s(&f, "name");
            let direct = s(&f, "where") == "slides";
            let on = if direct && !list(&f["slides"]).is_empty() { format!(" (slide {})", list(&f["slides"])) } else { String::new() };
            match fonts::state(&f, &lib, &ix, office) {
                "missing" if format == "pdf" => add("font_missing", "high", None, json!({"font": fname, "text": format!("{fname} is not embedded in the PDF: it will be swapped for another font wherever it is not installed")})),
                "missing" if direct => add("font_missing", "high", None, json!({"font": fname, "slides": f["slides"], "text": format!("{fname}{on} is not embedded, not in the font library and not on this computer: get it from the presenter")})),
                "missing" => add("font_missing", "low", None, json!({"font": fname, "text": format!("{fname} is named by the deck's template but may not be used on any slide")})),
                "here" if format == "pdf" => add("font_missing", "medium", None, json!({"font": fname, "text": format!("{fname} is not embedded in the PDF; it is on this computer, so add it to the font library")})),
                "here" => add("font_missing", if direct { "medium" } else { "low" }, None, json!({"font": fname, "slides": f["slides"], "text": format!("{fname}{on} is on this computer but not in the show's font library: add it so it travels with the deck")})),
                _ => {}
            }
        }
    }

    // Media
    for l in meta["linked"].as_array().cloned().unwrap_or_default() {
        add("linked_media", "high", i(&l, "slide"), json!({"text": format!("{} linked to {}", s(&l, "kind"), s(&l, "target")), "target": l["target"]}));
    }
    for w in meta["web"].as_array().cloned().unwrap_or_default() {
        let how = if s(&w, "kind") == "link" { "links to" } else { "plays" };
        add("web_content", if s(&w, "kind") == "link" { "low" } else { "medium" }, i(&w, "slide"), json!({"text": format!("{how} online video {}", s(&w, "url")), "url": w["url"]}));
    }
    for a in meta["addins"].as_array().cloned().unwrap_or_default() {
        add("web_addin", "medium", None, json!({"text": format!("Add-in {} {}", s(&a, "id"), s(&a, "url")).trim().to_string()}));
    }
    if meta["ole"].as_i64().unwrap_or(0) > 0 {
        add("ole_objects", "low", None, json!({"text": format!("{} embedded object(s)", meta["ole"])}));
    }
    let max_h = decks::opt(&show, "video_max_height").as_f64().unwrap_or(1080.0);
    let max_mbps = decks::opt(&show, "video_max_mbps").as_f64().unwrap_or(20.0);
    let max_px = decks::opt(&show, "image_max_px").as_f64().unwrap_or(4096.0);
    let (mut big_images, mut biggest) = (0, (0i64, 0i64));
    for m in meta["media"].as_array().cloned().unwrap_or_default() {
        let mname = s(&m, "name");
        let slide = m["slides"].get(0).and_then(|x| x.as_i64());
        match s(&m, "kind").as_str() {
            "video" | "audio" if m.get("error").map(|e| !e.is_null()).unwrap_or(false) => {
                add("media_unreadable", "medium", slide, json!({"text": format!("{mname}: {}", s(&m, "error")), "media": mname}));
            }
            "video" => {
                if let Some((conf, text)) = video_problem(&mname, &m) {
                    add("video_codec", conf, slide, json!({"text": text, "media": mname}));
                }
                let (h, mbps) = (m["height"].as_f64().unwrap_or(0.0), m["mbps"].as_f64().unwrap_or(0.0));
                if h > max_h || mbps > max_mbps {
                    add("video_heavy", "low", slide, json!({"text": format!("{mname} is {}×{} at {mbps:.1} Mb/s ({:.0} MB)", m["width"], m["height"], m["size"].as_f64().unwrap_or(0.0) / 1e6), "media": mname}));
                }
            }
            "image" => {
                let (w, h) = (m["width"].as_i64().unwrap_or(0), m["height"].as_i64().unwrap_or(0));
                if w.max(h) as f64 > max_px {
                    big_images += 1;
                    if w * h > biggest.0 * biggest.1 {
                        biggest = (w, h);
                    }
                }
            }
            _ => {}
        }
    }
    if big_images > 0 {
        add("image_heavy", "low", None, json!({"text": format!("{big_images} picture(s) over {max_px:.0} px; the largest is {}×{}", biggest.0, biggest.1), "count": big_images}));
    }

    let count = |c: &str| found.iter().filter(|f| f.conf == c).count();
    let verdict = if broken {
        "ERROR"
    } else if count("high") > 0 {
        "ISSUES"
    } else if !found.is_empty() {
        "CHECK"
    } else {
        "CLEAN"
    };
    let mut by_check = Map::new();
    for f in &found {
        let n = by_check.get(f.check).and_then(|v| v.as_i64()).unwrap_or(0);
        by_check.insert(f.check.to_string(), json!(n + 1));
    }
    let summary = json!({"high": count("high"), "medium": count("medium"), "low": count("low"), "checks": by_check});
    let heavy = found.iter().any(|f| matches!(f.check, "video_codec" | "video_heavy" | "image_heavy"));
    let has_web = meta["web"].as_array().map(|a| !a.is_empty()).unwrap_or(false);
    let c = ctx.db();
    db::exec(&c, "DELETE FROM deck_findings WHERE version_id=?", &[json!(vid)])?;
    for f in &found {
        db::exec(&c, "INSERT INTO deck_findings (version_id, check_id, confidence, slide, detail) VALUES (?,?,?,?,?)", &[json!(vid), json!(f.check), json!(f.conf), json!(f.slide), f.detail.clone()])?;
    }
    db::exec(
        &c,
        "UPDATE deck_versions SET meta=?, verdict=?, inspect_summary=?, inspected_at=? WHERE id=?",
        &[meta, json!(verdict), summary, json!(db::now()), json!(vid)],
    )?;
    // Follow-on work the show has asked to happen by itself.
    if !broken {
        if has_web && decks::opt_on(&show, "auto_web") {
            jobs::enqueue(&c, "deck_web", job.show_id, None, None, Some(vid), &format!("web content for {name}"))?;
        }
        if heavy && format == "pptx" && decks::opt_on(&show, "auto_optimise") {
            jobs::enqueue(&c, "deck_optimise", job.show_id, None, None, Some(vid), &format!("optimise {name}"))?;
        }
        if matches!(format.as_str(), "pptx" | "keynote" | "ppt" | "odp") && decks::opt_on(&show, "auto_pdf") {
            jobs::enqueue(&c, "deck_convert", job.show_id, None, None, Some(vid), &format!("convert {name}"))?;
        }
    }
    Ok(())
}

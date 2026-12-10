//! Reading a PowerPoint file. A .pptx is a zip of XML parts joined by relationship
//! files; this walks the slides in running order and reports what the deck is made of:
//! its shape, fonts, media, links out of the file, notes and anything that will not
//! survive a move to another machine.

use anyhow::{anyhow, bail, Result};
use roxmltree::{Document, Node};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub type Zip = zip::ZipArchive<File>;

pub fn open(path: &Path) -> Result<Zip> {
    let mut f = File::open(path).map_err(|e| anyhow!("cannot read {}: {e}", path.display()))?;
    let mut magic = [0u8; 8];
    let n = f.read(&mut magic)?;
    if n == 8 && magic == [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1] {
        bail!("the file is password-protected (or an old .ppt saved with a .pptx name): it cannot be opened without the password");
    }
    f.seek(SeekFrom::Start(0))?;
    zip::ZipArchive::new(f).map_err(|e| anyhow!("not a readable PowerPoint file: {e}"))
}

pub fn part(z: &mut Zip, name: &str) -> Option<String> {
    let mut f = z.by_name(name).ok()?;
    let mut b = Vec::new();
    f.read_to_end(&mut b).ok()?;
    let t = String::from_utf8_lossy(&b).to_string();
    Some(t.trim_start_matches('\u{feff}').to_string())
}

pub fn names(z: &Zip) -> Vec<String> {
    z.file_names().filter_map(|n| n.ok().map(|n| n.to_string())).collect()
}

/// Write one part out to a file.
pub fn extract(z: &mut Zip, name: &str, dest: &Path) -> Result<()> {
    let mut f = z.by_name(name).map_err(|e| anyhow!("{name}: {e}"))?;
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut out = File::create(dest)?;
    std::io::copy(&mut f, &mut out)?;
    Ok(())
}

pub struct Rel {
    pub id: String,
    /// Last segment of the relationship type: image, video, audio, media, hyperlink…
    pub kind: String,
    /// A part name inside the file, or the outside address as written.
    pub target: String,
    pub external: bool,
}

fn join(dir: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let mut segs: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for s in target.split('/') {
        match s {
            ".." => {
                segs.pop();
            }
            "." | "" => {}
            x => segs.push(x),
        }
    }
    segs.join("/")
}

pub fn rels_path(part_name: &str) -> String {
    match part_name.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part_name}.rels"),
    }
}

pub fn rels(z: &mut Zip, part_name: &str) -> Vec<Rel> {
    let dir = part_name.rsplit_once('/').map(|x| x.0).unwrap_or("");
    let Some(xml) = part(z, &rels_path(part_name)) else { return vec![] };
    let Ok(doc) = Document::parse(&xml) else { return vec![] };
    doc.descendants()
        .filter(|n| n.has_tag_name("Relationship"))
        .map(|n| {
            let external = n.attribute("TargetMode").map(|m| m.eq_ignore_ascii_case("external")).unwrap_or(false);
            let target = n.attribute("Target").unwrap_or("");
            Rel {
                id: n.attribute("Id").unwrap_or("").to_string(),
                kind: n.attribute("Type").unwrap_or("").rsplit('/').next().unwrap_or("").to_string(),
                target: if external { target.to_string() } else { join(dir, target) },
                external,
            }
        })
        .collect()
}

/// A relationship attribute (`r:id`, `r:embed`): the namespaced one, not a plain `id`.
fn rid<'a>(n: Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attributes().find(|a| a.name() == name && a.namespace().is_some()).map(|a| a.value())
}

fn text_of(n: Node) -> String {
    let mut paras = Vec::new();
    for p in n.descendants().filter(|x| x.has_tag_name("p")) {
        let mut line = String::new();
        for x in p.descendants() {
            if x.has_tag_name("t") {
                line.push_str(x.text().unwrap_or(""));
            } else if x.has_tag_name("br") {
                line.push('\n');
            }
        }
        paras.push(line);
    }
    paras.join("\n").trim().to_string()
}

fn placeholder(sp: Node) -> Option<String> {
    sp.descendants().find(|x| x.has_tag_name("ph")).map(|ph| ph.attribute("type").unwrap_or("body").to_string())
}

/// Typefaces named in a part. Theme references ("+mn-lt") come back as they are.
fn typefaces(doc: &Document) -> BTreeSet<String> {
    doc.descendants()
        .filter(|n| ["latin", "ea", "cs", "sym", "buFont"].iter().any(|t| n.has_tag_name(*t)))
        .filter_map(|n| n.attribute("typeface"))
        .filter(|t| !t.trim().is_empty())
        .map(|t| t.to_string())
        .collect()
}

pub fn aspect_name(ratio: f64) -> String {
    for (n, v) in [("16:9", 16.0 / 9.0), ("4:3", 4.0 / 3.0), ("16:10", 1.6), ("21:9", 21.0 / 9.0), ("3:2", 1.5), ("1:1", 1.0), ("9:16", 9.0 / 16.0), ("32:9", 32.0 / 9.0)] {
        if (ratio - v).abs() < 0.012 {
            return n.to_string();
        }
    }
    format!("{ratio:.2}:1")
}

/// "16:9", "1920x1080" or "1.78" as a ratio.
pub fn parse_aspect(v: &str) -> Option<f64> {
    let nums: Vec<f64> = v.split(|c: char| c == ':' || c == 'x' || c == 'X' || c == '/' || c == '×').filter_map(|p| p.trim().parse().ok()).collect();
    match nums.as_slice() {
        [a, b] if *b > 0.0 => Some(a / b),
        [a] if *a > 0.0 => Some(*a),
        _ => None,
    }
}

pub fn media_kind(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" | "mov" | "wmv" | "avi" | "mpg" | "mpeg" | "mkv" | "webm" | "asf" | "3gp" | "flv" | "swf" => "video",
        "mp3" | "m4a" | "wav" | "wma" | "aac" | "aif" | "aiff" | "ogg" | "flac" | "mid" | "midi" | "au" => "audio",
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "tif" | "tiff" | "emf" | "wmf" | "svg" | "webp" | "heic" | "jxr" | "wdp" => "image",
        _ => "other",
    }
}

const VIDEO_HOSTS: &[&str] = &["youtube.com", "youtu.be", "youtube-nocookie.com", "vimeo.com", "wistia.", "loom.com", "dailymotion.", "microsoftstream.com", "brightcove.", "vidyard.", "ted.com/talks", "twitch.tv", "tiktok.com"];

pub fn is_video_host(url: &str) -> bool {
    let l = url.to_lowercase();
    VIDEO_HOSTS.iter().any(|h| l.contains(h))
}

fn is_web(url: &str) -> bool {
    let l = url.to_lowercase();
    l.starts_with("http://") || l.starts_with("https://")
}

/// Everything the checks, the fonts page and the notes export need from a deck.
pub fn read(path: &Path) -> Result<Value> {
    let mut z = open(path)?;
    let all = names(&z);
    let main = rels(&mut z, "")
        .into_iter()
        .find(|r| r.kind == "officeDocument")
        .map(|r| r.target)
        .filter(|t| all.contains(t))
        .unwrap_or_else(|| "ppt/presentation.xml".to_string());
    let pres_xml = part(&mut z, &main).ok_or_else(|| anyhow!("this is a zip but not a PowerPoint file: it has no presentation part"))?;
    let pres = Document::parse(&pres_xml).map_err(|e| anyhow!("the presentation part is damaged: {e}"))?;
    let pres_rels = rels(&mut z, &main);

    let (mut cx, mut cy) = (0.0, 0.0);
    if let Some(sz) = pres.descendants().find(|n| n.has_tag_name("sldSz")) {
        cx = sz.attribute("cx").and_then(|v| v.parse().ok()).unwrap_or(0.0);
        cy = sz.attribute("cy").and_then(|v| v.parse().ok()).unwrap_or(0.0);
    }
    let ratio = if cy > 0.0 { cx / cy } else { 0.0 };
    let embedded: BTreeSet<String> = pres
        .descendants()
        .filter(|n| n.has_tag_name("embeddedFont"))
        .filter_map(|n| n.children().find(|c| c.has_tag_name("font")).and_then(|f| f.attribute("typeface")))
        .map(|t| t.to_string())
        .collect();
    let slide_parts: Vec<String> = pres
        .descendants()
        .filter(|n| n.has_tag_name("sldId"))
        .filter_map(|n| rid(n, "id"))
        .filter_map(|rid| pres_rels.iter().find(|r| r.id == rid).map(|r| r.target.clone()))
        .collect();

    // Theme fonts: what "+mj-lt" and "+mn-lt" stand for, and what text with no font named uses.
    let mut theme = (String::new(), String::new());
    if let Some(t) = pres_rels.iter().find(|r| r.kind == "theme").and_then(|r| part(&mut z, &r.target)) {
        if let Ok(doc) = Document::parse(&t) {
            let face = |tag: &str| {
                doc.descendants().find(|n| n.has_tag_name(tag)).and_then(|n| n.children().find(|c| c.has_tag_name("latin"))).and_then(|l| l.attribute("typeface")).unwrap_or("").to_string()
            };
            theme = (face("majorFont"), face("minorFont"));
        }
    }
    let resolve = |face: &str| -> Option<String> {
        match face {
            "+mj-lt" => Some(theme.0.clone()).filter(|x| !x.is_empty()),
            "+mn-lt" => Some(theme.1.clone()).filter(|x| !x.is_empty()),
            f if f.starts_with('+') => None,
            f => Some(f.to_string()),
        }
    };

    // font → (slides it is named on, where else it comes from)
    let mut fonts: BTreeMap<String, (BTreeSet<usize>, BTreeSet<&'static str>)> = BTreeMap::new();
    let mut media_slides: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let (mut hidden, mut auto_advance) = (Vec::new(), Vec::new());
    let (mut titles, mut notes) = (Map::new(), Map::new());
    let (mut linked, mut web, mut links) = (Vec::new(), Vec::new(), Vec::new());
    let mut layouts: BTreeSet<String> = BTreeSet::new();
    let (mut any_text, mut ole) = (false, 0);

    for (idx, sp) in slide_parts.iter().enumerate() {
        let n = idx + 1;
        let Some(xml) = part(&mut z, sp) else { continue };
        let Ok(doc) = Document::parse(&xml) else { continue };
        let root = doc.root_element();
        if root.attribute("show") == Some("0") {
            hidden.push(n);
        }
        if doc.descendants().any(|x| x.has_tag_name("transition") && x.attribute("advTm").is_some()) {
            auto_advance.push(n);
        }
        for face in typefaces(&doc) {
            if let Some(f) = resolve(&face) {
                fonts.entry(f).or_default().0.insert(n);
            }
        }
        if doc.descendants().any(|x| x.has_tag_name("t") && !x.text().unwrap_or("").trim().is_empty()) {
            any_text = true;
        }
        if let Some(t) = doc
            .descendants()
            .filter(|x| x.has_tag_name("sp"))
            .find(|x| matches!(placeholder(*x).as_deref(), Some("title") | Some("ctrTitle")))
            .map(text_of)
            .filter(|t| !t.is_empty())
        {
            titles.insert(n.to_string(), json!(t.replace('\n', " ")));
        }
        for r in rels(&mut z, sp) {
            match (r.kind.as_str(), r.external) {
                ("notesSlide", false) => {
                    if let Some(nx) = part(&mut z, &r.target) {
                        if let Ok(nd) = Document::parse(&nx) {
                            let t = nd.descendants().filter(|x| x.has_tag_name("sp")).filter(|x| placeholder(*x).as_deref() == Some("body")).map(text_of).collect::<Vec<_>>().join("\n");
                            if !t.trim().is_empty() {
                                notes.insert(n.to_string(), json!(t.trim()));
                            }
                        }
                    }
                }
                ("slideLayout", false) => {
                    layouts.insert(r.target.clone());
                }
                ("image" | "video" | "audio" | "media", false) => {
                    media_slides.entry(r.target.clone()).or_default().insert(n);
                }
                ("oleObject" | "package", false) => ole += 1,
                ("hyperlink", true) => {
                    if is_web(&r.target) {
                        if is_video_host(&r.target) {
                            web.push(json!({"slide": n, "kind": "link", "url": r.target}));
                        } else {
                            links.push(json!({"slide": n, "url": r.target}));
                        }
                    } else if !r.target.starts_with("mailto:") {
                        linked.push(json!({"slide": n, "kind": "file link", "target": r.target}));
                    }
                }
                ("video" | "audio" | "media" | "image" | "oleObject", true) => {
                    if is_web(&r.target) && r.kind != "image" {
                        web.push(json!({"slide": n, "kind": "video", "url": r.target}));
                    } else if !is_web(&r.target) {
                        let kind = if r.kind == "media" { media_kind(&r.target) } else { r.kind.as_str() };
                        linked.push(json!({"slide": n, "kind": kind, "target": r.target}));
                    }
                }
                _ => {}
            }
        }
    }
    // The same online video is often held under two relationships on one slide.
    let mut seen = BTreeSet::new();
    web.retain(|w| seen.insert(format!("{}|{}", w["slide"], w["url"])));
    let mut seen = BTreeSet::new();
    linked.retain(|w| seen.insert(format!("{}|{}", w["slide"], w["target"])));

    // Layouts and masters in use set the fonts of placeholder text.
    let mut masters: BTreeSet<String> = BTreeSet::new();
    for l in &layouts {
        for r in rels(&mut z, l) {
            if r.kind == "slideMaster" && !r.external {
                masters.insert(r.target);
            }
        }
    }
    for p in layouts.iter().chain(masters.iter()) {
        if let Some(doc) = part(&mut z, p).as_deref().and_then(|x| Document::parse(x).ok().map(|d| typefaces(&d))) {
            for face in doc {
                if let Some(f) = resolve(&face) {
                    fonts.entry(f).or_default().1.insert("master");
                }
            }
        }
    }
    if any_text {
        for f in [&theme.0, &theme.1] {
            if !f.is_empty() {
                fonts.entry(f.clone()).or_default().1.insert("theme");
            }
        }
    }

    let mut media = Vec::new();
    for idx in 0..z.len() {
        let Ok(f) = z.by_index_raw(idx) else { continue };
        let Ok(name) = f.name().map(|n| n.to_string()) else { continue };
        if !name.starts_with("ppt/media/") || f.is_dir() {
            continue;
        }
        let slides: Vec<usize> = media_slides.get(&name).map(|s| s.iter().copied().collect()).unwrap_or_default();
        media.push(json!({"part": name, "name": name.rsplit('/').next().unwrap_or(""), "kind": media_kind(&name), "size": f.size(), "slides": slides}));
    }

    let mut addins = Vec::new();
    for n in all.iter().filter(|n| n.starts_with("ppt/webextensions/webextension") && n.ends_with(".xml")) {
        if let Some(doc) = part(&mut z, n) {
            if let Ok(d) = Document::parse(&doc) {
                let id = d.descendants().find(|x| x.has_tag_name("reference")).and_then(|x| x.attribute("id")).unwrap_or("").to_string();
                let url = d.descendants().filter(|x| x.has_tag_name("property")).filter_map(|x| x.attribute("value")).map(|v| v.trim_matches('"').to_string()).find(|v| v.contains("://") || v.contains("www."));
                addins.push(json!({"id": id, "url": url}));
            }
        }
    }
    let mut app = (String::new(), String::new());
    if let Some(doc) = part(&mut z, "docProps/app.xml") {
        if let Ok(d) = Document::parse(&doc) {
            let get = |tag: &str| d.descendants().find(|x| x.has_tag_name(tag)).and_then(|x| x.text()).unwrap_or("").to_string();
            app = (get("Application"), get("AppVersion"));
        }
    }

    let fonts: Vec<Value> = fonts
        .into_iter()
        .map(|(name, (slides, via))| {
            let on: Vec<usize> = slides.into_iter().collect();
            let how = if !on.is_empty() { "slides" } else if via.contains("theme") { "theme" } else { "master" };
            json!({"name": name, "slides": on, "where": how, "embedded": embedded.contains(&name)})
        })
        .collect();
    Ok(json!({
        "format": "pptx", "slides": slide_parts.len(), "hidden": hidden, "width": cx, "height": cy, "ratio": ratio,
        "aspect": if ratio > 0.0 { aspect_name(ratio) } else { String::new() },
        "titles": titles, "notes": notes, "fonts": fonts, "embedded_fonts": embedded, "media": media,
        "linked": linked, "web": web, "links": links, "auto_advance": auto_advance,
        "macros": all.iter().any(|n| n.ends_with("vbaProject.bin")), "ole": ole, "addins": addins,
        "app": app.0, "app_version": app.1,
    }))
}

/// Speaker notes in the sidecar shape presentation-converter writes and Presentation
/// Commander reads: PDF page number to note text, hidden slides having no page.
pub fn notes_sidecar(meta: &Value, source_file: &str, pdf_file: &str) -> Value {
    let hidden: Vec<u64> = meta["hidden"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
    let total = meta["slides"].as_u64().unwrap_or(0);
    let mut notes = Map::new();
    let mut slides = Vec::new();
    let mut page = 0;
    for n in 1..=total {
        let is_hidden = hidden.contains(&n);
        if !is_hidden {
            page += 1;
        }
        let text = meta["notes"][n.to_string()].as_str().unwrap_or("");
        if !is_hidden && !text.is_empty() {
            notes.insert(page.to_string(), json!(text));
        }
        slides.push(json!({"index": n, "page": if is_hidden { Value::Null } else { json!(page) }, "title": meta["titles"][n.to_string()], "notes": text, "hidden": is_hidden}));
    }
    json!({
        "schemaVersion": 1,
        "generator": format!("wyvern {}", env!("CARGO_PKG_VERSION")),
        "convertedAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "source": {"file": source_file, "format": "powerpoint"},
        "pdf": {"file": pdf_file, "pageCount": page},
        "slideCount": total,
        "engines": {"pdf": Value::Null, "notes": "wyvern"},
        "alignment": if hidden.is_empty() { "exact" } else { "adjusted" },
        "notes": notes, "slides": slides, "warnings": [],
    })
}

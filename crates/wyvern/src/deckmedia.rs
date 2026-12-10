//! Work done to a deck version without touching the original: an optimised copy with
//! its media made playable and no heavier than it needs to be, the online video its
//! slides point at brought down as files, and a PDF with a speaker-notes sidecar.
//! Everything is written beside the version it came from and recorded in `deck_outputs`.

use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::{deckcheck, decks, pptx, storage, transcode, Ctx};
use anyhow::{anyhow, bail, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn record(c: &Connection, vid: i64, kind: &str, label: &str, path: Option<&Path>, status: &str, error: Option<String>, detail: Value) -> Result<()> {
    db::exec(
        c,
        "INSERT INTO deck_outputs (version_id, kind, label, path, status, error, detail, at) VALUES (?,?,?,?,?,?,?,?)
         ON CONFLICT(version_id, kind, label) DO UPDATE SET path=excluded.path, status=excluded.status, error=excluded.error, detail=excluded.detail, at=excluded.at",
        &[json!(vid), json!(kind), json!(label), json!(path.map(|p| p.to_string_lossy().to_string())), json!(status), json!(error), detail, json!(db::now())],
    )?;
    Ok(())
}

struct Loaded {
    version: Value,
    show: Value,
    file: PathBuf,
    /// The version's folder on the first mounted storage location.
    dir: PathBuf,
}

fn load(ctx: &Ctx, job: &Job) -> Result<Loaded> {
    let vid = job.ref_id.ok_or_else(|| anyhow!("no deck version"))?;
    let c = ctx.db();
    let version = db::must(&c, "SELECT * FROM deck_versions WHERE id=?", &[json!(vid)], "deck version")?;
    let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[version["show_id"].clone()], "show")?;
    let file = decks::version_file(&version).ok_or_else(|| anyhow!("no copy of {} can be read from this machine", s(&version, "file_name")))?;
    let root = storage::work_root(&c, &show)?.ok_or_else(|| anyhow!("no mounted storage location to write to"))?;
    let rel = s(&version, "stored_rel");
    let dir = root.join(rel.rsplit_once('/').map(|x| x.0).unwrap_or(""));
    Ok(Loaded { version, show, file, dir })
}

fn ffmpeg(ctx: &Ctx, job: i64, args: &[String]) -> Result<()> {
    if ctx.cancelled(job) {
        bail!("cancelled");
    }
    let out = crate::tool_cmd("ffmpeg")?.args(["-hide_banner", "-loglevel", "error", "-y"]).args(args).output()?;
    if !out.status.success() {
        bail!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("failed").trim());
    }
    Ok(())
}

struct Change {
    new_part: String,
    file: PathBuf,
    before: u64,
    after: u64,
    what: String,
}

/// Make a copy of a .pptx with its embedded media re-encoded where that helps.
pub fn optimise(ctx: &Ctx, job: &Job) -> Result<()> {
    let l = load(ctx, job)?;
    let vid = i(&l.version, "id").unwrap_or(0);
    let name = s(&l.version, "file_name");
    if s(&l.version, "format") != "pptx" {
        bail!("only PowerPoint (.pptx) files can be optimised");
    }
    let num = |k: &str, d: f64| decks::opt(&l.show, k).as_f64().unwrap_or(d);
    let (max_h, max_mbps, crf, max_px) = (num("video_max_height", 1080.0), num("video_max_mbps", 20.0), num("video_crf", 20.0), num("image_max_px", 4096.0));
    let tmp = ctx.data_dir.join("tmp").join(format!("optimise-{vid}"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("out"))?;
    let res = optimise_inner(ctx, job, &l, &tmp, max_h, max_mbps, crf, max_px);
    let _ = std::fs::remove_dir_all(&tmp);
    if let Err(e) = &res {
        if !ctx.cancelled(job.id) {
            record(&ctx.db(), vid, "optimised", "", None, "failed", Some(e.to_string()), Value::Null)?;
        }
    }
    let _ = name;
    res
}

#[allow(clippy::too_many_arguments)]
fn optimise_inner(ctx: &Ctx, job: &Job, l: &Loaded, tmp: &Path, max_h: f64, max_mbps: f64, crf: f64, max_px: f64) -> Result<()> {
    let vid = i(&l.version, "id").unwrap_or(0);
    let name = s(&l.version, "file_name");
    let mut z = pptx::open(&l.file)?;
    let mut entries: Vec<(String, u64)> = Vec::new();
    for idx in 0..z.len() {
        let f = z.by_index_raw(idx)?;
        entries.push((f.name()?.to_string(), f.size()));
    }
    let media: Vec<(String, u64)> = entries.iter().filter(|(n, _)| n.starts_with("ppt/media/") && !n.ends_with('/')).cloned().collect();
    let mut taken: Vec<String> = entries.iter().map(|e| e.0.to_lowercase()).collect();
    let mut plan: HashMap<String, Change> = HashMap::new();
    let mut skipped = Vec::new();
    for (n, (part, size)) in media.iter().enumerate() {
        let base = part.rsplit('/').next().unwrap_or("").to_string();
        let (stem, ext) = crate::scheme::split_ext(&base);
        let ext = ext.trim_start_matches('.').to_lowercase();
        let kind = pptx::media_kind(&base);
        jobs::progress(ctx, job.id, 0.05 + 0.8 * n as f64 / media.len().max(1) as f64, &format!("{name}: {base}"));
        let src = tmp.join(&base);
        // (output extension, ffmpeg arguments after the input, why, keep even if not smaller)
        let todo: Option<(&str, Vec<String>, String, bool)> = match kind {
            "video" => {
                pptx::extract(&mut z, part, &src)?;
                let info = deckcheck::media_info(&src);
                let problem = deckcheck::video_problem(&base, &info);
                let (h, mbps) = (info["height"].as_f64().unwrap_or(0.0), info["mbps"].as_f64().unwrap_or(0.0));
                if info.get("error").map(|e| !e.is_null()).unwrap_or(false) || s(&info, "vcodec").is_empty() {
                    skipped.push(format!("{base}: cannot be read"));
                    None
                } else if problem.is_some() || h > max_h || mbps > max_mbps {
                    let mut a: Vec<String> = ["-map", "0:v:0", "-map", "0:a:0?", "-c:v", "libx264", "-preset", "medium", "-pix_fmt", "yuv420p"].iter().map(|x| x.to_string()).collect();
                    a.extend(["-crf".into(), format!("{crf:.0}"), "-maxrate".into(), format!("{max_mbps}M"), "-bufsize".into(), format!("{}M", max_mbps * 2.0)]);
                    a.extend(["-vf".into(), format!("scale=-2:'trunc(min(ih,{max_h:.0})/2)*2'"), "-c:a".into(), "aac".into(), "-b:a".into(), "192k".into(), "-movflags".into(), "+faststart".into()]);
                    let why = match &problem {
                        Some((_, text)) => format!("{text}: made H.264 MP4"),
                        None => format!("{}×{} at {mbps:.1} Mb/s: reduced", info["width"], info["height"]),
                    };
                    Some(("mp4", a, why, problem.is_some()))
                } else {
                    None
                }
            }
            "audio" if matches!(ext.as_str(), "wav" | "aif" | "aiff") && *size > (4 << 20) => {
                pptx::extract(&mut z, part, &src)?;
                Some(("m4a", ["-vn", "-c:a", "aac", "-b:a", "256k", "-movflags", "+faststart"].iter().map(|x| x.to_string()).collect(), "uncompressed audio: made AAC".into(), false))
            }
            "image" if matches!(ext.as_str(), "png" | "jpg" | "jpeg") => {
                let mut head = Vec::new();
                if let Ok(f) = z.by_name(part) {
                    let _ = std::io::Read::read_to_end(&mut std::io::Read::take(f, 512 << 10), &mut head);
                }
                match deckcheck::image_size(&head) {
                    Some((w, h)) if w.max(h) as f64 > max_px => {
                        pptx::extract(&mut z, part, &src)?;
                        let mut a = vec!["-vf".to_string(), format!("scale='min(iw,{max_px:.0})':'min(ih,{max_px:.0})':force_original_aspect_ratio=decrease")];
                        if ext != "png" {
                            a.extend(["-q:v".into(), "2".into()]);
                        }
                        Some((if ext == "png" { "png" } else { "jpg" }, a, format!("{w}×{h} picture: reduced to {max_px:.0} px"), false))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        let Some((new_ext, args, why, always)) = todo else {
            let _ = std::fs::remove_file(&src);
            continue;
        };
        let same_ext = new_ext == ext || (new_ext == "jpg" && ext == "jpeg");
        let mut new_base = if same_ext { base.clone() } else { format!("{stem}.{new_ext}") };
        if !same_ext {
            let mut k = 1;
            while taken.contains(&format!("ppt/media/{new_base}").to_lowercase()) {
                k += 1;
                new_base = format!("{stem}_{k}.{new_ext}");
            }
            taken.push(format!("ppt/media/{new_base}").to_lowercase());
        }
        let out = tmp.join("out").join(&new_base);
        let mut a = vec!["-i".to_string(), src.to_string_lossy().to_string()];
        a.extend(args);
        a.push(out.to_string_lossy().to_string());
        let made = ffmpeg(ctx, job.id, &a);
        let _ = std::fs::remove_file(&src);
        match made {
            Err(e) if ctx.cancelled(job.id) => return Err(e),
            Err(e) => skipped.push(format!("{base}: {e}")),
            Ok(()) => {
                let after = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                if after > 0 && (always || (after as f64) < *size as f64 * 0.9) {
                    plan.insert(part.clone(), Change { new_part: format!("ppt/media/{new_base}"), file: out, before: *size, after, what: why });
                } else {
                    let _ = std::fs::remove_file(&out);
                }
            }
        }
    }
    let detail_items: Vec<Value> = plan.iter().map(|(p, c)| json!({"part": p.rsplit('/').next(), "now": c.new_part.rsplit('/').next(), "before": c.before, "after": c.after, "what": c.what})).collect();
    if plan.is_empty() {
        record(&ctx.db(), vid, "optimised", "", None, "done", None, json!({"changed": 0, "skipped": skipped, "note": "nothing to gain: the original is delivered as it is"}))?;
        return Ok(());
    }

    jobs::progress(ctx, job.id, 0.9, &format!("{name}: writing the optimised copy"));
    let renames: Vec<(String, String)> = plan
        .iter()
        .filter(|(p, c)| **p != c.new_part)
        .map(|(p, c)| (p.rsplit('/').next().unwrap_or("").to_string(), c.new_part.rsplit('/').next().unwrap_or("").to_string()))
        .collect();
    let out_dir = l.dir.join("optimised");
    std::fs::create_dir_all(&out_dir)?;
    let dest = out_dir.join(crate::scheme::clean(&name));
    let part_file = out_dir.join(format!(".{}.wyvern-part", crate::scheme::clean(&name)));
    let mut w = zip::ZipWriter::new(File::create(&part_file)?);
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for idx in 0..z.len() {
        let pname = entries[idx].0.clone();
        if let Some(ch) = plan.get(&pname) {
            w.start_file(ch.new_part.clone(), stored.large_file(ch.after >= u32::MAX as u64))?;
            std::io::copy(&mut File::open(&ch.file)?, &mut w)?;
        } else if !renames.is_empty() && (pname.ends_with(".rels") || pname == "[Content_Types].xml") {
            let mut text = pptx::part(&mut z, &pname).unwrap_or_default();
            for (old, new) in &renames {
                text = text.replace(&format!("media/{old}\""), &format!("media/{new}\""));
            }
            if pname == "[Content_Types].xml" {
                for (ext, mime) in [("mp4", "video/mp4"), ("m4a", "audio/mp4")] {
                    let used = renames.iter().any(|(_, n)| n.ends_with(&format!(".{ext}")));
                    if used && !text.to_lowercase().contains(&format!("extension=\"{ext}\"")) {
                        if let Some(pos) = text.find("<Default ").or_else(|| text.find("<Override ")) {
                            text.insert_str(pos, &format!("<Default Extension=\"{ext}\" ContentType=\"{mime}\"/>"));
                        }
                    }
                }
            }
            w.start_file(pname, deflated)?;
            w.write_all(text.as_bytes())?;
        } else {
            w.raw_copy_file(z.by_index_raw(idx)?)?;
        }
    }
    w.finish()?.sync_all()?;
    // The copy must still be the same deck.
    let (was, now) = (pptx::read(&l.file)?, pptx::read(&part_file)?);
    let n_media = |m: &Value| m["media"].as_array().map(|a| a.len()).unwrap_or(0);
    if was["slides"] != now["slides"] || n_media(&was) != n_media(&now) || was["linked"] != now["linked"] {
        let _ = std::fs::remove_file(&part_file);
        bail!("the optimised copy did not read back as the same deck, so it was thrown away");
    }
    std::fs::rename(&part_file, &dest)?;
    let (before, after) = (i(&l.version, "size").unwrap_or(0), std::fs::metadata(&dest)?.len());
    record(&ctx.db(), vid, "optimised", "", Some(&dest), "done", None, json!({"changed": plan.len(), "before": before, "after": after, "items": detail_items, "skipped": skipped}))?;
    Ok(())
}

fn download(url: &str, dir: &Path, slide: i64) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let prefix = format!("slide{slide:02}_");
    let tail = url.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or("");
    if matches!(pptx::media_kind(tail), "video" | "audio") {
        let dest = dir.join(format!("{prefix}{}", crate::scheme::clean(tail)));
        let out = crate::tool_cmd("curl")?.args(["-sSL", "-f", "--max-time", "1800", "-o"]).arg(&dest).arg(url).output()?;
        if !out.status.success() {
            bail!("download failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        return Ok(dest);
    }
    let Ok(mut cmd) = crate::tool_cmd("yt-dlp") else {
        bail!("yt-dlp is not installed, so online video cannot be brought down. Install it (brew install yt-dlp) and try again");
    };
    let out = cmd
        .args(["--no-playlist", "--no-progress", "--restrict-filenames", "--merge-output-format", "mp4"])
        .args(["-f", "bv*[height<=1080][vcodec^=avc1]+ba[ext=m4a]/b[ext=mp4][height<=1080]/bv*[height<=1080]+ba/b"])
        .arg("-o")
        .arg(dir.join(format!("{prefix}%(title).60s.%(ext)s")))
        .args(["--print", "after_move:filepath"])
        .arg(url)
        .output()?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        bail!("{}", e.lines().rev().find(|l| l.contains("ERROR")).unwrap_or(e.lines().last().unwrap_or("yt-dlp failed")).trim());
    }
    let path = String::from_utf8_lossy(&out.stdout).lines().last().map(|l| PathBuf::from(l.trim())).filter(|p| p.is_file());
    path.ok_or_else(|| anyhow!("yt-dlp finished but left no file"))
}

/// Bring down the online video a deck's slides play or link to.
pub fn web(ctx: &Ctx, job: &Job) -> Result<()> {
    let l = load(ctx, job)?;
    let vid = i(&l.version, "id").unwrap_or(0);
    let items = l.version["meta"]["web"].as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        return Ok(());
    }
    let dir = l.dir.join("web");
    let mut failed = Vec::new();
    for (n, w) in items.iter().enumerate() {
        if ctx.cancelled(job.id) {
            bail!("cancelled");
        }
        let (url, slide) = (s(w, "url"), i(w, "slide").unwrap_or(0));
        let have = db::one(&ctx.db(), "SELECT path FROM deck_outputs WHERE version_id=? AND kind='web' AND label=? AND status='done'", &[json!(vid), json!(url)])?;
        if have.map(|h| Path::new(&s(&h, "path")).is_file()).unwrap_or(false) {
            continue;
        }
        jobs::progress(ctx, job.id, n as f64 / items.len() as f64, &format!("slide {slide}: {url}"));
        match download(&url, &dir, slide) {
            Ok(p) => record(&ctx.db(), vid, "web", &url, Some(&p), "done", None, json!({"slide": slide, "size": std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0)}))?,
            Err(e) => {
                record(&ctx.db(), vid, "web", &url, None, "failed", Some(e.to_string()), json!({"slide": slide}))?;
                failed.push(e.to_string());
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(anyhow!("{} of {} could not be downloaded: {}", failed.len(), items.len(), failed[0]))
    }
}

fn soffice() -> Option<PathBuf> {
    crate::tool("soffice").or_else(|| Some(PathBuf::from("/Applications/LibreOffice.app/Contents/MacOS/soffice")).filter(|p| p.is_file()))
}

/// Which PDF converter would be used, for the options page.
pub fn converter(show: &Value) -> Value {
    let cmd = decks::opt(show, "converter_cmd").as_str().unwrap_or("").to_string();
    let prog = transcode::split_args(&cmd).into_iter().next().unwrap_or_default();
    let found = !prog.is_empty() && (if prog.contains('/') { Path::new(&prog).is_file() } else { crate::tool(&prog).is_some() });
    json!({"command": cmd, "command_found": found, "soffice": soffice().is_some(),
           "engine": if found { "command" } else if soffice().is_some() { "soffice" } else { "none" }})
}

/// A PDF of the deck and its speaker notes as a `.notes.json` sidecar.
pub fn convert(ctx: &Ctx, job: &Job) -> Result<()> {
    let l = load(ctx, job)?;
    let vid = i(&l.version, "id").unwrap_or(0);
    let (name, format) = (s(&l.version, "file_name"), s(&l.version, "format"));
    if format == "pdf" || format == "media" {
        bail!("{name} needs no conversion");
    }
    let stem = crate::scheme::split_ext(&crate::scheme::clean(&name)).0;
    let dir = l.dir.join("pdf");
    std::fs::create_dir_all(&dir)?;
    let (pdf, notes) = (dir.join(format!("{stem}.pdf")), dir.join(format!("{stem}.notes.json")));
    let _ = std::fs::remove_file(&pdf);
    let _ = std::fs::remove_file(&notes);

    jobs::progress(ctx, job.id, 0.2, &format!("converting {name}"));
    let which = converter(&l.show);
    let made: Result<&str> = match s(&which, "engine").as_str() {
        "command" => {
            let fill = |a: &str| a.replace("{in}", &l.file.to_string_lossy()).replace("{outdir}", &dir.to_string_lossy()).replace("{out}", &pdf.to_string_lossy());
            let args: Vec<String> = transcode::split_args(&s(&which, "command")).iter().map(|a| fill(a)).collect();
            let prog = if args[0].contains('/') { PathBuf::from(&args[0]) } else { crate::tool(&args[0]).unwrap_or_else(|| PathBuf::from(&args[0])) };
            let out = std::process::Command::new(prog).args(&args[1..]).stdin(std::process::Stdio::null()).output()?;
            if out.status.success() && pdf.is_file() {
                Ok("command")
            } else {
                let e = String::from_utf8_lossy(&out.stderr);
                Err(anyhow!("the converter did not produce a PDF: {}", e.lines().last().unwrap_or("no error given").trim()))
            }
        }
        "soffice" => {
            let out = std::process::Command::new(soffice().unwrap()).args(["--headless", "--convert-to", "pdf", "--outdir"]).arg(&dir).arg(&l.file).stdin(std::process::Stdio::null()).output()?;
            if out.status.success() && pdf.is_file() {
                Ok("libreoffice")
            } else {
                Err(anyhow!("LibreOffice did not produce a PDF: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("").trim()))
            }
        }
        _ => Err(anyhow!("no PDF converter is set up: install presentation-converter or LibreOffice, or set the converter command under Deck checks")),
    };
    let c = ctx.db();
    match &made {
        Ok(engine) => record(&c, vid, "pdf", "", Some(&pdf), "done", None, json!({"engine": engine}))?,
        Err(e) => record(&c, vid, "pdf", "", None, "failed", Some(e.to_string()), Value::Null)?,
    }
    // Notes: the converter's own sidecar knows the real page mapping; otherwise write
    // one from the deck itself.
    if notes.is_file() {
        record(&c, vid, "notes", "", Some(&notes), "done", None, json!({"engine": "converter"}))?;
    } else if format == "pptx" {
        let meta = if l.version["meta"]["slides"].is_null() { pptx::read(&l.file)? } else { l.version["meta"].clone() };
        let mut side = pptx::notes_sidecar(&meta, &name, &format!("{stem}.pdf"));
        if let Ok(e) = &made {
            side["engines"]["pdf"] = json!(e);
        }
        std::fs::write(&notes, serde_json::to_vec_pretty(&side)?)?;
        record(&c, vid, "notes", "", Some(&notes), "done", None, json!({"engine": "wyvern", "count": side["notes"].as_object().map(|o| o.len())}))?;
    }
    made.map(|_| ())
}

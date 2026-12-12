//! Colour conversion for transcodes: the ffmpeg filter chain that takes a recording
//! from the colour it is in to the colour a preset asks for. A LUT (made here through
//! ACES, or imported) works on RGB, so the chain is: to RGB with the recording's own
//! matrix and range, the LUT, back to the pixel format, matrix and range wanted, and
//! flags that say what the result is.
//!
//! ffmpeg's scaler does not put white quite where it belongs when it goes between
//! video-range YUV and 16-bit RGB (it is about 0.4% out, the same way in every build
//! tried). Its black and white points are therefore measured once for each conversion
//! used, and a levels step puts them right.
//!
//! It also loses about 1% of the picture's gain when it changes matrix or range in the
//! same step as it goes to or from 8 bits, so those are never one step here: depth
//! first, matrix and range at 10 bits or more, then depth again.

use crate::colour;
use crate::colourscan::{self, pix_info, planar_of, plane_sizes};
use crate::db::{self, i, s};
use crate::Ctx;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};

#[derive(Debug)]
pub struct Plan {
    /// The filter chain, for -vf.
    pub vf: String,
    /// Folder ffmpeg must run in: LUT files are named relative to it.
    pub cwd: Option<PathBuf>,
    /// What the chain does, in words.
    pub note: String,
}

pub fn luts_dir(ctx: &Ctx) -> PathBuf {
    ctx.data_dir.join("luts")
}

const N: usize = 16;

/// Run a few flat frames through a filter chain and read back the first sample of each.
fn probe_frames(in_fmt: &str, data: &[u8], vf: &str, out_fmt: &str, frames: usize) -> Result<Vec<f64>> {
    let mut child = crate::tool_cmd("ffmpeg")?
        .args(["-hide_banner", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", in_fmt, "-s", &format!("{N}x{N}"), "-i", "pipe:0", "-vf", vf, "-f", "rawvideo", "-pix_fmt", out_fmt, "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(data)?;
    let out = child.wait_with_output()?;
    let frame = out.stdout.len() / frames.max(1);
    if !out.status.success() || frame < 2 {
        bail!("ffmpeg could not run {vf}: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("no output").trim());
    }
    Ok((0..frames).map(|k| u16::from_le_bytes([out.stdout[k * frame], out.stdout[k * frame + 1]]) as f64).collect())
}

fn flat(planes: &[usize], bits: u32, values: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    for (n, v) in planes.iter().zip(values) {
        for _ in 0..*n {
            if bits > 8 {
                out.extend_from_slice(&(*v as u16).to_le_bytes());
            } else {
                out.push(*v as u8);
            }
        }
    }
    out
}

fn cache() -> &'static Mutex<HashMap<String, (f64, f64)>> {
    static C: OnceLock<Mutex<HashMap<String, (f64, f64)>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn cached(key: String, make: impl FnOnce() -> Result<(f64, f64)>) -> Result<(f64, f64)> {
    if let Some(v) = cache().lock().unwrap().get(&key) {
        return Ok(*v);
    }
    let v = make()?;
    cache().lock().unwrap().insert(key, v);
    Ok(v)
}

fn to_rgb_filters(model: &str, matrix: &str, rng: &str) -> String {
    match model {
        "rgb" => "format=gbrp16le".into(),
        "gray" => format!("scale=in_range={rng}:out_range=pc,format=gbrp16le"),
        _ => format!("scale=in_color_matrix={matrix}:in_range={rng}:out_range=pc,format=gbrp16le"),
    }
}

/// Where black and white of a picture in `planar` land in 16-bit RGB, as fractions of
/// full scale.
fn cal_in(planar: &str, matrix: &str, rng: &str) -> Result<(f64, f64)> {
    let p = pix_info(planar);
    cached(format!("in {planar} {matrix} {rng}"), || {
        let sizes = plane_sizes(&p, N, N);
        let top = (1u32 << p.bits) - 1;
        let (lo, hi) = if rng == "tv" && p.model != "rgb" { (16 << (p.bits - 8), 235 << (p.bits - 8)) } else { (0, top) };
        let mid = 1u32 << (p.bits - 1);
        let frame = |y: u32| if p.model == "yuv" { flat(&sizes, p.bits, &[y, mid, mid]) } else { flat(&sizes, p.bits, &[y, y, y]) };
        let mut data = frame(lo);
        data.extend(frame(hi));
        let v = probe_frames(planar, &data, &to_rgb_filters(p.model, matrix, rng), "gbrp16le", 2)?;
        let (b, w) = (v[0] / 65535.0, v[1] / 65535.0);
        if w - b < 0.5 {
            bail!("ffmpeg's conversion of {planar} to RGB measured as {b:.4}..{w:.4}: not usable");
        }
        Ok((b, w))
    })
}

/// The gain of the scaler from 16-bit RGB to YUV: 1.0 would be exact.
fn cal_out(matrix: &str, rng: &str) -> Result<f64> {
    cached(format!("out {matrix} {rng}"), || {
        let (a, c) = (16384u32, 49152u32);
        let sizes = [N * N; 3];
        let mut data = flat(&sizes, 16, &[a, a, a]);
        data.extend(flat(&sizes, 16, &[c, c, c]));
        let v = probe_frames("gbrp16le", &data, &format!("scale=in_range=pc:out_color_matrix={matrix}:out_range={rng},format=yuv444p16le"), "yuv444p16le", 2)?;
        let span = if rng == "tv" { 56064.0 } else { 65535.0 };
        let k = (v[1] - v[0]) / ((c - a) as f64 / 65535.0 * span);
        if !(0.9..1.1).contains(&k) {
            bail!("ffmpeg's conversion from RGB to {matrix} measured a gain of {k:.4}: not usable");
        }
        Ok((k, 0.0))
    })
    .map(|v| v.0)
}

/// A levels step on all three channels; nothing if it would change nothing.
fn levels(imin: f64, imax: f64, omin: f64, omax: f64) -> Option<String> {
    if imin.abs() < 1e-6 && (imax - 1.0).abs() < 1e-6 && omin.abs() < 1e-6 && (omax - 1.0).abs() < 1e-6 {
        return None;
    }
    let (omin, omax) = (omin.clamp(0.0, 1.0), omax.clamp(0.0, 1.0));
    Some(format!(
        "colorlevels=rimin={imin:.6}:gimin={imin:.6}:bimin={imin:.6}:rimax={imax:.6}:gimax={imax:.6}:bimax={imax:.6}:romin={omin:.6}:gomin={omin:.6}:bomin={omin:.6}:romax={omax:.6}:gomax={omax:.6}:bomax={omax:.6}"
    ))
}

fn rng(range: &str) -> &'static str {
    if range == "full" { "pc" } else { "tv" }
}

/// ffmpeg's name for a matrix as a frame flag.
fn matrix_flag(m: &str) -> &str {
    match m {
        "bt601" => "smpte170m",
        "bt2020" => "bt2020nc",
        "rgb" => "gbr",
        other => other,
    }
}

fn matrix_name(m: &str) -> String {
    match m {
        "bt709" => "BT.709".into(),
        "bt601" => "BT.601".into(),
        "bt2020" => "BT.2020".into(),
        "rgb" => "RGB".into(),
        other => other.to_uppercase(),
    }
}

fn pix_name(pf: &str) -> String {
    let p = pix_info(pf);
    match p.model {
        "rgb" => format!("RGB {}-bit", p.bits),
        "gray" => format!("grey {}-bit", p.bits),
        _ => format!("YUV {} {}-bit", p.sub, p.bits),
    }
}

/// Points a side of the 3D LUT a transform is run through. A LUT is out where the
/// colour bends most between two of its points, which is in the channel nearest black
/// of a very saturated colour; against the transform's own maths the worst of 240 such
/// colours was 20 codes of 1023 out at 65 points and 7 at 129, for a second to make
/// the LUT and a second for ffmpeg to read it.
const LATTICE: usize = 129;

/// Put the LUT files of a transform in `dir` as `first` and, if it has a second stage,
/// `finish`; whether it has one. They are made once in each run of the program: a
/// queue of transcodes shares them, and two jobs never write the same file at once.
fn lut_files(dir: &Path, first: &str, finish: &str, make: impl FnOnce() -> Result<(String, Option<String>)>) -> Result<bool> {
    static MADE: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let made = made.get_or_insert_with(HashMap::new);
    let (a, b) = (dir.join(first), dir.join(finish));
    if let Some(staged) = made.get(&a) {
        if a.is_file() && (!*staged || b.is_file()) {
            return Ok(*staged);
        }
    }
    let put = |path: &Path, text: String| -> Result<()> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    };
    let (text, second) = make()?;
    put(&a, text)?;
    let staged = second.is_some();
    if let Some(text) = second {
        put(&b, text)?;
    }
    made.insert(a, staged);
    Ok(staged)
}

/// The planar YUV format with the chroma layout of `fmt` at `bits` a sample.
fn twin(fmt: &str, bits: u32) -> String {
    let base = match pix_info(fmt).sub {
        "4:2:0" => "yuv420p",
        "4:2:2" => "yuv422p",
        _ => "yuv444p",
    };
    if bits > 8 { format!("{base}{bits}le") } else { base.to_string() }
}

/// The LUT a chain applies.
enum Lut {
    None,
    /// Made here through ACES: (from, to), written when the output levels are known.
    Aces(&'static colour::Space, String),
    /// An imported .cube: file under the LUT folder, its name, whether it expects code
    /// values as they are in the file ("data") rather than video levels opened out to
    /// 0..1, and whether what it gives is code values too. The two are separate because
    /// a camera maker's log LUT as an editor uses it takes code values and gives a
    /// picture with black at 0 and white at 1, while the same LUT made for a LUT box
    /// gives code values back.
    File(String, String, bool, bool),
}

/// The colour a recording is in: what the investigation stored, or a quick look now.
pub fn source_of(asset: &Value, path: &Path) -> Result<Value> {
    if asset["colour"].is_object() && !s(&asset["colour"], "pix_fmt").is_empty() {
        return Ok(asset["colour"].clone());
    }
    colourscan::describe(&crate::probe::ffprobe(path)?, colourscan::camera_of(path)).ok_or_else(|| anyhow!("no picture in this file"))
}

/// Does this preset ask for anything to be done about colour?
pub fn wanted(spec: &Value) -> bool {
    spec.is_object() && (!matches!(s(spec, "transform").as_str(), "" | "none") || ["pix", "matrix", "range"].iter().any(|k| !s(spec, k).is_empty()))
}

pub fn plan(ctx: &Ctx, asset: &Value, path: &Path, spec: &Value) -> Result<Option<Plan>> {
    if !wanted(spec) {
        return Ok(None);
    }
    let col = source_of(asset, path)?;
    let mut me = asset.clone();
    me["colour"] = col.clone();
    let imported = if s(spec, "transform") == "maker" {
        // the maker's LUT for the look this recording's camera showed, if the recording is log and the library has it
        match crate::look::of(&me) {
            Some((space, monitor)) => crate::look::in_library(&ctx.db(), &luts_dir(ctx), &space, &monitor)?.map(|(file, name, _)| (file, name)),
            None => None,
        }
    } else if s(spec, "transform") == "lut" {
        let id = i(spec, "lut_id").ok_or_else(|| anyhow!("the preset does not say which LUT to use"))?;
        let row = db::one(&ctx.db(), "SELECT * FROM luts WHERE id=?", &[json!(id)])?.ok_or_else(|| anyhow!("the preset's LUT has been removed"))?;
        if !luts_dir(ctx).join(s(&row, "file_name")).is_file() {
            bail!("the file of the LUT \"{}\" is missing", s(&row, "name"));
        }
        Some((s(&row, "file_name"), s(&row, "name")))
    } else {
        None
    };
    build(&col, &colourscan::effective(&me), spec, &luts_dir(ctx), imported)
}

/// The chain for a recording described by `col` (see `colourscan::describe`), in the
/// colour space `space`, under a preset's colour settings.
pub fn build(col: &Value, space: &str, spec: &Value, dir: &Path, imported: Option<(String, String)>) -> Result<Option<Plan>> {
    let (model, src_pix) = (s(col, "model"), s(col, "pix_fmt"));
    if !matches!(model.as_str(), "yuv" | "rgb" | "gray") {
        bail!("{src_pix} pictures cannot be converted");
    }
    let planar = planar_of(&src_pix).ok_or_else(|| anyhow!("{src_pix} pictures cannot be converted"))?;
    let (src_matrix, src_range) = (s(col, "matrix"), s(col, "range"));
    let is_rgb = model == "rgb";

    // what is to be done to the colour itself
    let mut skipped = String::new();
    // a finished picture that an ACES preset lets through: the space it is in
    let mut through: Option<&'static colour::Space> = None;
    // a preset that matches the live mix, on a log recording that names no look to match
    let mut no_look = false;
    let lut = match s(spec, "transform").as_str() {
        "aces" => {
            let auto = matches!(s(spec, "from").as_str(), "" | "auto");
            let from = if auto { space.to_string() } else { s(spec, "from") };
            let to = Some(s(spec, "to")).filter(|t| !t.is_empty()).unwrap_or_else(|| "aces_rec709".into());
            if colour::target(&to).is_none() {
                bail!("the preset asks for an unknown colour target ({to})");
            }
            let fs = colour::space(&from).ok_or_else(|| anyhow!("a {} recording cannot be transformed through ACES here: set its colour space by hand if that is wrong", colour::label(&from)))?;
            if from == to || (auto && fs.display && to.starts_with("aces_")) {
                skipped = format!("already {}: colour left as it is", fs.name);
                through = Some(fs);
                Lut::None
            } else {
                Lut::Aces(fs, to)
            }
        }
        // A log camera recorded beside a live mix: the look its camera put on its output, from the maker's own LUT
        // for it. The LUT takes code values and gives a picture, as an editor uses it.
        "maker" => {
            let monitor = s(&col["camera"], "monitor_lut");
            match (colour::space(space), imported) {
                (Some(fs), _) if fs.display => {
                    skipped = format!("already {}: colour left as it is", fs.name);
                    through = Some(fs);
                    Lut::None
                }
                (_, Some((file, name))) if !monitor.is_empty() => Lut::File(file, name, true, false),
                (_, _) if !monitor.is_empty() => bail!(
                    "this {} recording went out of its camera through the monitor LUT \"{}\", and the maker's LUT for that look{} is not in the LUT library: add it on the Colour page, or use a preset that transforms through ACES",
                    colour::label(space),
                    crate::look::shown(&monitor),
                    crate::look::wanted(space, &monitor).map(|w| format!(" ({w})")).unwrap_or_default()
                ),
                (Some(fs), _) => {
                    no_look = true;
                    Lut::Aces(fs, "aces_rec709".into())
                }
                (None, _) => bail!("a {} recording names no monitor LUT and cannot be transformed through ACES here: set its colour space by hand if that is wrong", colour::label(space)),
            }
        }
        "lut" => {
            let (file, name) = imported.ok_or_else(|| anyhow!("the preset does not say which LUT to use"))?;
            let data_in = s(spec, "levels") == "data";
            // a preset that says nothing about the way out means the same at both ends
            let data_out = match s(spec, "levels_out").as_str() {
                "data" => true,
                "video" => false,
                _ => data_in,
            };
            Lut::File(file, name, data_in, data_out)
        }
        _ => Lut::None,
    };
    let lut_used = !matches!(lut, Lut::None);
    // A trim added to every channel just ahead of the LUT, as a fraction of the scale the
    // LUT works on: an exposure trim on a log picture.
    let maker = s(spec, "transform") == "maker";
    let offset = if !lut_used || no_look { 0.0 } else { spec["offset"].as_f64().unwrap_or(if maker { crate::look::OFFSET } else { 0.0 }).clamp(-0.5, 0.5) };
    let trim = if offset.abs() >= 1e-6 { format!(", after an offset of {offset:+.3}") } else { String::new() };

    // what the result is to be
    let out_pix = s(spec, "pix");
    let out_fmt = if out_pix.is_empty() { planar.clone() } else { out_pix.clone() };
    let out_rgb = pix_info(&out_fmt).model == "rgb";
    if pix_info(&out_fmt).model == "other" {
        bail!("{out_fmt} is not a pixel format a preset can ask for");
    }
    let out_range = match s(spec, "range").as_str() {
        _ if out_rgb => "full",
        "full" => "full",
        "limited" => "limited",
        _ if is_rgb => "limited",
        _ => if src_range == "full" { "full" } else { "limited" },
    };
    let by_size = if i(col, "width").unwrap_or(0) >= 1280 || i(col, "height").unwrap_or(0) > 576 { "bt709" } else { "bt601" };
    let out_matrix = if out_rgb {
        "rgb".to_string()
    } else if !s(spec, "matrix").is_empty() {
        s(spec, "matrix")
    } else if let Lut::Aces(_, to) = &lut {
        if colour::target_tags(to).0 == "bt2020nc" { "bt2020".into() } else { "bt709".into() }
    } else if model == "yuv" {
        src_matrix.clone()
    } else {
        by_size.to_string()
    };

    let mut f: Vec<String> = Vec::new();
    let mut cwd = None;
    let mut said: Vec<String> = Vec::new();
    let (in_bits, out_bits) = (pix_info(&planar).bits.min(16), pix_info(&out_fmt).bits.min(16));
    let relevel = model == "yuv" && !out_rgb && (src_matrix != out_matrix || src_range != out_range);
    // An 8-bit full-range picture has its white at 255, which the scaler carries into a
    // deeper format as 255 × 4 and not as that format's own white: only the measured
    // path through RGB puts it right.
    let grey_change = model == "gray" && (out_fmt != planar || src_range != out_range);
    let via_rgb = lut_used || is_rgb != out_rgb || grey_change || (relevel && in_bits == 8 && src_range == "full" && out_bits > 8);
    if !via_rgb {
        // the same kind of picture and no LUT: the scaler alone
        if relevel {
            let deep = in_bits.max(out_bits).max(10);
            if in_bits != deep {
                f.push(format!("format={}", twin(&planar, deep)));
            }
            f.push(format!("scale=in_color_matrix={src_matrix}:in_range={}:out_color_matrix={out_matrix}:out_range={}", rng(&src_range), rng(out_range)));
            f.push(format!("format={}", twin(&out_fmt, deep)));
            if out_fmt != twin(&out_fmt, deep) {
                f.push(format!("format={out_fmt}"));
            }
        } else if out_fmt != planar {
            f.push(format!("format={out_fmt}"));
        }
        if f.is_empty() && through.is_none() {
            return Ok(None);
        }
    } else {
        // to RGB, with the recording's own matrix and range
        let (b, w) = cal_in(&planar, &src_matrix, rng(&src_range))?;
        f.push(to_rgb_filters(&model, &src_matrix, rng(&src_range)));
        let data = matches!(&lut, Lut::File(_, _, true, _));
        let data_out = matches!(&lut, Lut::File(_, _, _, true));
        let (lo, hi) = (64.0 / 1023.0, 940.0 / 1023.0);
        let opened = src_range != "full" && !is_rgb; // video levels were opened out to 0..1
        f.extend(if data && opened { levels(b, w, lo, hi) } else { levels(b, w, 0.0, 1.0) });
        // the offset moves everything by the same amount: a slope of exactly one
        f.extend(levels((-offset).max(0.0), (1.0 - offset).min(1.0), offset.max(0.0), (1.0 + offset).min(1.0)));
        match &lut {
            Lut::Aces(from, to) => {
                // In two stages, which is what keeps saturated colours right: see `colour::Transform::staged`.
                let name = format!("gen/{}__{}__{}{}.cube", from.id, to, if opened { "v" } else { "f" }, if out_range == "limited" { "v" } else { "f" });
                let finish = format!("gen/{to}__finish.cube");
                let staged = lut_files(dir, &name, &finish, || colour::lut_staged(from.id, to, opened, out_range == "limited", LATTICE))?;
                f.push(format!("lut3d=file={name}:interp=tetrahedral"));
                if staged {
                    f.push(format!("lut1d=file={finish}:interp=linear"));
                }
                cwd = Some(dir.to_path_buf());
                said.push(format!("{} → {}{trim}{}", from.name, colour::target_name(to), if no_look { " (the recording names no monitor LUT, so there is no maker's LUT to choose: the neutral rendering)" } else { "" }));
            }
            Lut::File(file, name, _, _) => {
                f.push(format!("lut3d=file={file}:interp=tetrahedral"));
                cwd = Some(dir.to_path_buf());
                let how = match (data, data_out) {
                    (true, true) => " at data levels",
                    (true, false) => ", which is given code values and gives a picture",
                    (false, true) => ", which is given a picture and gives code values",
                    (false, false) => "",
                };
                said.push(if maker {
                    format!("{} through the maker's LUT for the look its camera showed (\"{name}\"), read at data levels{trim}", colour::label(space))
                } else {
                    format!("{} through the LUT \"{name}\"{how}{trim}", colour::label(space))
                });
            }
            Lut::None => {}
        }
        // and back: code values from the LUT are opened out as the recording's were
        let closing = data_out && out_range == "limited";
        if out_rgb {
            f.extend(if closing { levels(lo, hi, 0.0, 1.0) } else { None });
            f.push(format!("format={out_fmt}"));
        } else {
            let k = cal_out(&out_matrix, rng(out_range))?;
            f.extend(if closing { levels(lo, hi, 0.0, 1.0 / k) } else { levels(0.0, 1.0, 0.0, 1.0 / k) });
            f.push(format!("scale=in_range=pc:out_color_matrix={out_matrix}:out_range={}", rng(out_range)));
            f.push("format=yuv444p16le".into());
            f.push(format!("format={out_fmt}"));
        }
    }

    // say what it now is
    let mut flags = format!("setparams=range={}:colorspace={}", rng(out_range), matrix_flag(&out_matrix));
    let tagged = match &lut {
        Lut::Aces(_, to) => {
            let t = colour::target_tags(to);
            Some((t.1, t.2))
        }
        Lut::File(..) => match s(spec, "tag").as_str() {
            "keep" => None,
            "srgb" => Some(("bt709", "iec61966-2-1")),
            "rec2020" => Some(("bt2020", "bt2020-10")),
            "hlg" => Some(("bt2020", "arib-std-b67")),
            _ => Some(("bt709", "bt709")),
        },
        // Let through as the finished picture it was read as. A file that said nothing
        // about itself gets that written into the result; one that did keeps its own words.
        Lut::None => through.filter(|_| s(&col["flags"], "transfer").is_empty() && s(&col["flags"], "primaries").is_empty()).map(|fs| (fs.tags.1, fs.tags.2)),
    };
    if let Some((prim, trc)) = tagged {
        flags.push_str(&format!(":color_primaries={prim}:color_trc={trc}"));
    }
    f.push(flags);

    if said.is_empty() && !skipped.is_empty() {
        said.push(skipped);
    }
    let mut what = pix_name(&out_fmt);
    if !out_rgb {
        what.push_str(&format!(", {}, {} range", matrix_name(&out_matrix), if out_range == "full" { "full" } else { "video" }));
    }
    let was = format!("{}{}", pix_name(&src_pix), if is_rgb { String::new() } else { format!(", {}, {} range", matrix_name(&src_matrix), if src_range == "full" { "full" } else { "video" }) });
    said.push(if was == what { what } else { format!("{was} → {what}") });
    Ok(Some(Plan { vf: f.join(","), cwd, note: said.join(" · ") }))
}

/// Put the colour chain into a preset's ffmpeg arguments, ahead of any filters of its own.
pub fn merge_args(mut args: Vec<String>, chain: &str) -> Result<Vec<String>> {
    if args.iter().any(|a| a == "-vn") {
        return Ok(args); // no picture in the output
    }
    if args.iter().any(|a| matches!(a.as_str(), "-filter_complex" | "-lavfi" | "-filter_complex_script")) {
        bail!("this preset builds its own filter graph (-filter_complex), so wyvern cannot add the colour conversion to it: use -vf, or do the colour in the graph");
    }
    if args.windows(2).any(|w| matches!(w[0].as_str(), "-c" | "-codec" | "-c:v" | "-codec:v" | "-vcodec" | "-c:v:0") && w[1] == "copy") {
        bail!("this preset copies the picture as it is, so its colour cannot be changed");
    }
    match args.iter().position(|a| a == "-vf" || a.starts_with("-filter:v")) {
        Some(k) if k + 1 < args.len() => args[k + 1] = format!("{chain},{}", args[k + 1]),
        _ => {
            args.insert(0, chain.to_string());
            args.insert(0, "-vf".into());
        }
    }
    Ok(args)
}

#[cfg(test)]
#[path = "convert_tests.rs"]
mod tests;

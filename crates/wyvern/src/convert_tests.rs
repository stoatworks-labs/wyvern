//! The conversion chains, run through the ffmpeg on this machine with known colours in
//! and the code values the standards give expected out. Skipped where there is no ffmpeg.

use super::*;

const PATCH: usize = 32;
const PATCHES: [[f64; 3]; 10] = [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.5, 0.5, 0.5], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.75, 0.25, 0.1], [0.2, 0.6, 0.9], [0.18, 0.18, 0.18], [0.9, 0.8, 0.1]];

fn k(matrix: &str) -> (f64, f64) {
    match matrix {
        "bt601" => (0.299, 0.114),
        "bt2020" => (0.2627, 0.0593),
        _ => (0.2126, 0.0722),
    }
}

/// R'G'B' 0..1 to 10-bit Y'CbCr code values, by the book.
fn ycc(rgb: [f64; 3], matrix: &str, full: bool) -> [f64; 3] {
    let (kr, kb) = k(matrix);
    let y = kr * rgb[0] + (1.0 - kr - kb) * rgb[1] + kb * rgb[2];
    let (cb, cr) = ((rgb[2] - y) / (2.0 * (1.0 - kb)), (rgb[0] - y) / (2.0 * (1.0 - kr)));
    if full { [y * 1023.0, 512.0 + cb * 1023.0, 512.0 + cr * 1023.0] } else { [64.0 + 876.0 * y, 512.0 + 896.0 * cb, 512.0 + 896.0 * cr] }
}

/// And back: 10-bit Y'CbCr code values to R'G'B' 0..1.
fn rgb_of(v: [f64; 3], matrix: &str, full: bool) -> [f64; 3] {
    let (kr, kb) = k(matrix);
    let (y, cb, cr) = if full { (v[0] / 1023.0, (v[1] - 512.0) / 1023.0, (v[2] - 512.0) / 1023.0) } else { ((v[0] - 64.0) / 876.0, (v[1] - 512.0) / 896.0, (v[2] - 512.0) / 896.0) };
    let (r, b) = (y + 2.0 * (1.0 - kr) * cr, y + 2.0 * (1.0 - kb) * cb);
    [r, (y - kr * r - kb * b) / (1.0 - kr - kb), b].map(|x| x.clamp(0.0, 1.0))
}

/// Width and height of each plane of a strip of `n` patches.
fn planes(fmt: &str, n: usize) -> Vec<(usize, usize)> {
    let (p, w) = (pix_info(fmt), PATCH * n);
    let cw = if p.model == "yuv" && matches!(p.sub, "4:2:2" | "4:2:0") { w / 2 } else { w };
    let ch = if p.model == "yuv" && p.sub == "4:2:0" { PATCH / 2 } else { PATCH };
    vec![(w, PATCH), (cw, ch), (cw, ch)]
}

/// A strip of flat patches in a planar format, from each patch's three code values.
fn strip(fmt: &str, vals: &[[f64; 3]]) -> Vec<u8> {
    let (deep, mut out) = (pix_info(fmt).bits > 8, Vec::new());
    for (pl, (pw, ph)) in planes(fmt, vals.len()).into_iter().enumerate() {
        for _ in 0..ph {
            for x in 0..pw {
                let v = vals[x * vals.len() / pw][pl].round().clamp(0.0, 65535.0) as u16;
                if deep { out.extend_from_slice(&v.to_le_bytes()) } else { out.push(v as u8) }
            }
        }
    }
    out
}

/// Run a strip through a chain; the code values in the middle of each patch come back.
fn through(in_fmt: &str, vals: &[[f64; 3]], vf: &str, out_fmt: &str, cwd: Option<&Path>) -> Vec<[f64; 3]> {
    let n = vals.len();
    let mut cmd = crate::tool_cmd("ffmpeg").unwrap();
    cmd.args(["-hide_banner", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", in_fmt, "-s", &format!("{}x{PATCH}", PATCH * n), "-i", "pipe:0", "-vf", vf, "-f", "rawvideo", "-pix_fmt", out_fmt, "pipe:1"]);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let data = strip(in_fmt, vals);
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(out.status.success(), "{vf}: {}", String::from_utf8_lossy(&out.stderr));
    let bytes = if pix_info(out_fmt).bits > 8 { 2 } else { 1 };
    let mut got = vec![[0.0; 3]; n];
    let mut at = 0;
    for (pl, (pw, ph)) in planes(out_fmt, n).into_iter().enumerate() {
        for (j, g) in got.iter_mut().enumerate() {
            let o = at + ((ph / 2) * pw + j * pw / n + pw / n / 2) * bytes;
            g[pl] = if bytes == 2 { u16::from_le_bytes([out.stdout[o], out.stdout[o + 1]]) as f64 } else { out.stdout[o] as f64 };
        }
        at += pw * ph * bytes;
    }
    got
}

fn worst(got: &[[f64; 3]], want: &[[f64; 3]]) -> f64 {
    got.iter().zip(want).flat_map(|(g, w)| (0..3).map(move |c| (g[c] - w[c]).abs())).fold(0.0, f64::max)
}

fn col(pix: &str, matrix: &str, range: &str) -> Value {
    let p = pix_info(pix);
    json!({"pix_fmt": pix, "model": p.model, "sub": p.sub, "bits": p.bits, "width": 1920, "height": 1080, "matrix": matrix, "range": range})
}

fn have_ffmpeg() -> bool {
    crate::tool("ffmpeg").is_some()
}

fn rounded(v: Vec<[f64; 3]>) -> Vec<[f64; 3]> {
    v.into_iter().map(|p| p.map(f64::round)).collect()
}

/// 16-bit G, B, R planes as R, G, B on the 10-bit scale.
fn rgb10(v: &[[f64; 3]]) -> Vec<[f64; 3]> {
    v.iter().map(|g| [g[2], g[0], g[1]].map(|x| x / 65535.0 * 1023.0)).collect()
}

#[test]
fn yuv_to_rgb_and_back_is_within_a_code_value_or_two() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = std::env::temp_dir();
    for (matrix, range) in [("bt709", "limited"), ("bt601", "limited"), ("bt2020", "limited"), ("bt709", "full")] {
        let full = range == "full";
        // YUV → RGB with the recording's matrix and range; the file holds whole code values
        let yuv = rounded(PATCHES.iter().map(|p| ycc(*p, matrix, full)).collect());
        let plan = build(&col("yuv422p10le", matrix, range), "rec709", &json!({"pix": "gbrp16le"}), &tmp, None).unwrap().unwrap();
        let got = rgb10(&through("yuv422p10le", &yuv, &plan.vf, "gbrp16le", None));
        let want: Vec<[f64; 3]> = yuv.iter().map(|v| rgb_of(*v, matrix, full).map(|x| x * 1023.0)).collect();
        let e = worst(&got, &want);
        assert!(e <= 2.0, "YUV {matrix} {range} → RGB: {e:.2} codes of 1023 out\n{}", plan.vf);

        // RGB → YUV: an RGB picture into this matrix and range
        let plan = build(&col("gbrp16le", "rgb", "full"), "rec709", &json!({"pix": "yuv422p10le", "matrix": matrix, "range": range}), &tmp, None).unwrap().unwrap();
        let rgb: Vec<[f64; 3]> = PATCHES.iter().map(|p| [p[1], p[2], p[0]].map(|x| x * 65535.0)).collect();
        let got = through("gbrp16le", &rgb, &plan.vf, "yuv422p10le", None);
        let want: Vec<[f64; 3]> = PATCHES.iter().map(|p| ycc(*p, matrix, full)).collect();
        let e = worst(&got, &want);
        assert!(e <= 1.0, "RGB → YUV {matrix} {range}: {e:.2} codes of 1023 out\n{}", plan.vf);
    }
}

#[test]
fn eight_bit_pictures_convert_too() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = std::env::temp_dir();
    // 8-bit 4:2:0 video range in, 8-bit RGB out, on the 8-bit scale
    let yuv: Vec<[f64; 3]> = PATCHES.iter().map(|p| ycc(*p, "bt709", false).map(|x| (x / 4.0).round())).collect();
    let plan = build(&col("yuv420p", "bt709", "limited"), "rec709", &json!({"pix": "gbrp"}), &tmp, None).unwrap().unwrap();
    let got: Vec<[f64; 3]> = through("yuv420p", &yuv, &plan.vf, "gbrp", None).iter().map(|g| [g[2], g[0], g[1]]).collect();
    let want: Vec<[f64; 3]> = yuv.iter().map(|v| rgb_of(v.map(|x| x * 4.0), "bt709", false).map(|x| x * 255.0)).collect();
    let e = worst(&got, &want);
    assert!(e <= 1.0, "8-bit YUV → RGB: {e:.2} codes of 255 out\n{}", plan.vf);
    // and back from 8-bit RGB
    let plan = build(&col("gbrp", "rgb", "full"), "rec709", &json!({"pix": "yuv420p", "matrix": "bt709", "range": "limited"}), &tmp, None).unwrap().unwrap();
    let rgb: Vec<[f64; 3]> = PATCHES.iter().map(|p| [p[1], p[2], p[0]].map(|x| (x * 255.0).round())).collect();
    let got = through("gbrp", &rgb, &plan.vf, "yuv420p", None);
    let want: Vec<[f64; 3]> = rgb.iter().map(|g| ycc([g[2], g[0], g[1]].map(|x| x / 255.0), "bt709", false).map(|x| x / 4.0)).collect();
    let e = worst(&got, &want);
    assert!(e <= 1.0, "8-bit RGB → YUV: {e:.2} codes of 255 out\n{}", plan.vf);
}

#[test]
fn matrix_and_range_changes_land_where_the_standards_say() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = std::env::temp_dir();
    for (m0, r0, m1, r1) in [("bt601", "limited", "bt709", "limited"), ("bt709", "full", "bt709", "limited"), ("bt709", "limited", "bt2020", "full")] {
        let src = rounded(PATCHES.iter().map(|p| ycc(*p, m0, r0 == "full")).collect());
        let want: Vec<[f64; 3]> = src.iter().map(|v| ycc(rgb_of(*v, m0, r0 == "full"), m1, r1 == "full")).collect();
        let plan = build(&col("yuv422p10le", m0, r0), "rec709", &json!({"matrix": m1, "range": r1}), &tmp, None).unwrap().unwrap();
        let got = through("yuv422p10le", &src, &plan.vf, "yuv422p10le", None);
        let e = worst(&got, &want);
        assert!(e <= 1.5, "{m0} {r0} → {m1} {r1}: {e:.2} codes of 1023 out\n{}", plan.vf);
    }
    // nothing asked that the recording is not already: no chain at all
    assert!(build(&col("yuv422p10le", "bt709", "limited"), "rec709", &json!({"matrix": "bt709", "range": "limited"}), &tmp, None).unwrap().is_none());
}

/// Y'CbCr code values at `bits` a sample from the 10-bit ones, as the standards scale them.
fn at_depth(v: [f64; 3], full: bool, bits: u32) -> [f64; 3] {
    if bits == 10 {
        v
    } else if full {
        let (top, mid) = (((1u32 << bits) - 1) as f64, (1u32 << (bits - 1)) as f64);
        [v[0] / 1023.0 * top, mid + (v[1] - 512.0) / 1023.0 * top, mid + (v[2] - 512.0) / 1023.0 * top]
    } else {
        v.map(|x| x * 2f64.powi(bits as i32 - 10))
    }
}

/// ffmpeg's scaler loses gain when it changes matrix or range in the step that goes to
/// or from 8 bits (white lands 2 codes of 255 low). These are the cases that showed it.
#[test]
fn eight_bit_matrix_and_range_changes_keep_their_levels() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = std::env::temp_dir();
    for (f0, b0, m0, r0, f1, b1, m1, r1) in [
        ("yuv422p10le", 10, "bt709", "limited", "yuv420p", 8, "bt601", "full"),
        ("yuv422p10le", 10, "bt709", "limited", "yuv420p", 8, "bt601", "limited"),
        ("yuv420p", 8, "bt601", "limited", "yuv422p10le", 10, "bt709", "limited"),
        ("yuv420p", 8, "bt601", "limited", "yuv420p", 8, "bt709", "full"),
        ("yuv420p", 8, "bt709", "full", "yuv422p10le", 10, "bt709", "limited"),
        ("yuv420p", 8, "bt709", "full", "yuv420p", 8, "bt601", "limited"),
    ] {
        // Colours a little inside the gamut: rounded to 8 bits, a pure primary lands just
        // outside it, where the book clips and the scaler rightly does not.
        let patches = PATCHES.map(|p| if p[0] == p[1] && p[1] == p[2] { p } else { p.map(|x| 0.05 + 0.9 * x) });
        let src: Vec<[f64; 3]> = patches.iter().map(|p| at_depth(ycc(*p, m0, r0 == "full"), r0 == "full", b0).map(|x| x.round().clamp(0.0, ((1u32 << b0) - 1) as f64))).collect();
        let back = |v: &[f64; 3]| rgb_of(if b0 == 10 { *v } else if r0 == "full" { [v[0] / 255.0 * 1023.0, 512.0 + (v[1] - 128.0) / 255.0 * 1023.0, 512.0 + (v[2] - 128.0) / 255.0 * 1023.0] } else { v.map(|x| x * 4.0) }, m0, r0 == "full");
        let want: Vec<[f64; 3]> = src.iter().map(|v| at_depth(ycc(back(v), m1, r1 == "full"), r1 == "full", b1)).collect();
        let plan = build(&col(f0, m0, r0), "rec709", &json!({"pix": f1, "matrix": m1, "range": r1}), &tmp, None).unwrap().unwrap();
        let got = through(f0, &src, &plan.vf, f1, None);
        let (e, limit) = (worst(&got, &want), if b1 == 8 { 1.0 } else { 1.6 });
        assert!(e <= limit, "{f0} {m0} {r0} → {f1} {m1} {r1}: {e:.2} codes of {} out\n{}\ngot {got:?}\nwant {want:?}", (1 << b1) - 1, plan.vf);
        // white is white
        assert!((got[1][0] - want[1][0]).abs() <= if b1 == 8 { 0.5 } else { 1.0 }, "{f0} {m0} {r0} → {f1} {m1} {r1}: white at {} not {}\n{}", got[1][0], want[1][0], plan.vf);
    }
}

#[test]
fn a_log_recording_comes_out_as_the_aces_maths_says() {
    if !have_ffmpeg() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("wyvern-lut-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // S-Log3 code values over the full scale (CV/1023), as a video-range 4:2:2 10-bit
    // file holds them: a grey ramp and some colours
    let inputs = [[0.10, 0.10, 0.10], [0.25, 0.25, 0.25], [0.40, 0.40, 0.40], [0.55, 0.55, 0.55], [0.70, 0.70, 0.70], [0.85, 0.85, 0.85], [0.60, 0.40, 0.30], [0.30, 0.50, 0.35], [0.35, 0.35, 0.60], [0.80, 0.70, 0.30]];
    let src = rounded(inputs.iter().map(|i| ycc(i.map(|x: f64| (x * 1023.0 - 64.0) / 876.0), "bt709", false)).collect());
    let spec = json!({"transform": "aces", "from": "auto", "to": "aces_rec709", "pix": "yuv422p10le", "matrix": "bt709", "range": "limited"});
    let plan = build(&col("yuv422p10le", "bt709", "limited"), "slog3_sgamut3cine", &spec, &dir, None).unwrap().unwrap();
    let got = through("yuv422p10le", &src, &plan.vf, "yuv422p10le", plan.cwd.as_deref());
    let _ = std::fs::remove_dir_all(&dir);
    // what the transform itself gives for the RGB those code values decode to
    let t = colour::Transform::new(colour::space("slog3_sgamut3cine").unwrap(), colour::target("aces_rec709").unwrap(), true, true);
    let want: Vec<[f64; 3]> = src.iter().map(|v| ycc(t.apply(rgb_of(*v, "bt709", false)), "bt709", false)).collect();
    let e = worst(&got, &want);
    assert!(e <= 2.0, "S-Log3 → Rec.709 through ACES: {e:.2} codes of 1023 from the transform\n{}\ngot {got:?}\nwant {want:?}", plan.vf);
    // The OpenColorIO reference for S-Log3 mid grey (code 0.40) is display 0.365361.
    let grey = (got[2][0] - 64.0) / 876.0;
    assert!((grey - 0.365361).abs() < 0.003, "S-Log3 0.40 came out at {grey:.4}, the reference says 0.3654");
    // A recording that is already Rec.709 is not transformed by the same preset: its
    // picture is left alone and the result only says what it is.
    let plan = build(&col("yuv422p10le", "bt709", "limited"), "rec709", &spec, &dir, None).unwrap().unwrap();
    assert_eq!(plan.vf, "setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709");
    assert!(plan.note.starts_with("already Rec.709"), "{}", plan.note);
    // ...and a file with flags of its own keeps them
    let mut flagged = col("yuv422p10le", "bt709", "limited");
    flagged["flags"] = json!({"transfer": "smpte170m", "primaries": "bt470bg"});
    assert_eq!(build(&flagged, "rec709", &spec, &dir, None).unwrap().unwrap().vf, "setparams=range=tv:colorspace=bt709");
}

/// A colour the display cannot show (a pure blue is one) is clipped by the output
/// transform. The LUT ffmpeg is given carries on past the clip so that interpolating
/// near it stays right; with a clipped LUT these came out 15 codes of 1023 wrong.
#[test]
fn saturated_colours_survive_the_lut() {
    if !have_ffmpeg() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("wyvern-lut-sat-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Rec.709 primaries, secondaries and some off-lattice mixes of them, as a camera
    // would have recorded them in S-Log3 / S-Gamut3.Cine
    let scene = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 1.0, 0.0], [0.0, 1.0, 1.0], [1.0, 0.0, 1.0], [0.03, 0.02, 0.9], [0.7, 0.01, 0.05], [0.02, 0.55, 0.04], [0.33, 0.0, 0.61]];
    let to_log = colour::Transform::new(colour::space("rec709").unwrap(), colour::target("slog3_sgamut3cine").unwrap(), true, true);
    let src = rounded(scene.iter().map(|p| ycc(to_log.apply(*p), "bt709", false)).collect());
    let spec = json!({"transform": "aces", "from": "auto", "to": "aces_rec709", "pix": "yuv422p10le", "matrix": "bt709", "range": "limited"});
    let plan = build(&col("yuv422p10le", "bt709", "limited"), "slog3_sgamut3cine", &spec, &dir, None).unwrap().unwrap();
    let got = through("yuv422p10le", &src, &plan.vf, "yuv422p10le", plan.cwd.as_deref());
    let _ = std::fs::remove_dir_all(&dir);
    let t = colour::Transform::new(colour::space("slog3_sgamut3cine").unwrap(), colour::target("aces_rec709").unwrap(), true, true);
    let want: Vec<[f64; 3]> = src.iter().map(|v| ycc(t.apply(rgb_of(*v, "bt709", false)), "bt709", false)).collect();
    let e = worst(&got, &want);
    assert!(e <= 1.5, "saturated colours through the LUT: {e:.2} codes of 1023 from the transform\ngot {got:?}\nwant {want:?}");
}

/// A LUT from elsewhere is given the picture the way it was made to take it: opened out
/// to 0..1 (most camera LUTs), or as the file's own code values ("data levels").
#[test]
fn a_library_lut_sees_the_levels_it_was_made_for() {
    if !have_ffmpeg() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("wyvern-lut-lib-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // a LUT that halves every value: two points a side say that exactly
    let mut cube = String::from("LUT_3D_SIZE 2\n");
    for n in 0..8 {
        cube += &format!("{} {} {}\n", (n & 1) as f64 * 0.5, (n >> 1 & 1) as f64 * 0.5, (n >> 2 & 1) as f64 * 0.5);
    }
    std::fs::write(dir.join("half.cube"), cube).unwrap();
    let src = rounded([[0.5, 0.5, 0.5], [1.0, 1.0, 1.0], [0.75, 0.25, 0.1], [0.2, 0.6, 0.9]].iter().map(|p| ycc(*p, "bt709", false)).collect());
    let lut = || Some(("half.cube".to_string(), "Half".to_string()));
    for levels in ["video", "data"] {
        let spec = json!({"transform": "lut", "levels": levels, "pix": "yuv422p10le", "matrix": "bt709", "range": "limited"});
        let plan = build(&col("yuv422p10le", "bt709", "limited"), "slog3_sgamut3cine", &spec, &dir, lut()).unwrap().unwrap();
        let got = through("yuv422p10le", &src, &plan.vf, "yuv422p10le", plan.cwd.as_deref());
        // video: half of the opened-out picture; data: half of each code value
        let half = |x: f64| if levels == "data" { ((64.0 + 876.0 * x) / 2.0 - 64.0) / 876.0 } else { x / 2.0 };
        let want: Vec<[f64; 3]> = src.iter().map(|v| ycc(rgb_of(*v, "bt709", false).map(half), "bt709", false)).collect();
        let e = worst(&got, &want);
        assert!(e <= 2.0, "{levels} levels: {e:.2} codes of 1023 out\n{}\ngot {got:?}\nwant {want:?}", plan.vf);
        // unless told otherwise, the result of a LUT is said to be Rec.709
        assert!(plan.vf.ends_with("setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709"), "{}", plan.vf);
        assert_eq!(plan.note.contains("at data levels"), levels == "data", "{}", plan.note);
    }
    // A camera maker's log LUT as an editor uses it: code values in, a picture with black
    // at 0 and white at 1 out. Half of each code value, written as a picture.
    let spec = json!({"transform": "lut", "levels": "data", "levels_out": "video", "pix": "yuv422p10le", "matrix": "bt709", "range": "limited"});
    let plan = build(&col("yuv422p10le", "bt709", "limited"), "slog3_sgamut3cine", &spec, &dir, lut()).unwrap().unwrap();
    let got = through("yuv422p10le", &src, &plan.vf, "yuv422p10le", plan.cwd.as_deref());
    let want: Vec<[f64; 3]> = src.iter().map(|v| ycc(rgb_of(*v, "bt709", false).map(|x| (64.0 + 876.0 * x) / 1023.0 / 2.0), "bt709", false)).collect();
    let e = worst(&got, &want);
    assert!(e <= 2.0, "code values in, picture out: {e:.2} codes of 1023 out\n{}\ngot {got:?}\nwant {want:?}", plan.vf);
    assert!(plan.note.contains("given code values and gives a picture"), "{}", plan.note);
    // ...and an offset ahead of it moves every code value by that much of full scale
    let spec = json!({"transform": "lut", "levels": "data", "levels_out": "video", "offset": -0.02, "pix": "yuv422p10le", "matrix": "bt709", "range": "limited"});
    let plan = build(&col("yuv422p10le", "bt709", "limited"), "slog3_sgamut3cine", &spec, &dir, lut()).unwrap().unwrap();
    let got = through("yuv422p10le", &src, &plan.vf, "yuv422p10le", plan.cwd.as_deref());
    let want: Vec<[f64; 3]> = src.iter().map(|v| ycc(rgb_of(*v, "bt709", false).map(|x| ((64.0 + 876.0 * x) / 1023.0 - 0.02) / 2.0), "bt709", false)).collect();
    let e = worst(&got, &want);
    assert!(e <= 2.0, "with an offset: {e:.2} codes of 1023 out\n{}\ngot {got:?}\nwant {want:?}", plan.vf);
    assert!(plan.note.contains("after an offset of -0.020"), "{}", plan.note);
    // no LUT, no offset: there is nothing for it to go ahead of
    let plain = build(&col("yuv422p10le", "bt709", "limited"), "rec709", &json!({"offset": -0.02, "range": "full"}), &dir, None).unwrap().unwrap();
    assert!(!plain.vf.contains("colorlevels"), "{}", plain.vf);

    let spec = json!({"transform": "lut", "tag": "keep", "pix": "yuv422p10le"});
    let plan = build(&col("yuv422p10le", "bt709", "limited"), "rec709", &spec, &dir, lut()).unwrap().unwrap();
    assert!(plan.vf.ends_with("setparams=range=tv:colorspace=bt709"), "{}", plan.vf);
    // a preset that names no LUT is refused, not run without one
    assert!(build(&col("yuv422p10le", "bt709", "limited"), "rec709", &json!({"transform": "lut"}), &dir, None).is_err());

    // A preset that matches the live mix. A log recording whose camera named its monitor LUT gets the maker's LUT
    // for that look: code values in, a picture out, the usual offset ahead of it, and nothing for a person to set.
    let mut log = col("yuv422p10le", "bt709", "limited");
    log["camera"] = json!({"gamma": "s-log3", "monitor_lut": "SonyProf2:LC-709typA"});
    let spec = json!({"transform": "maker", "pix": "yuv422p10le", "matrix": "bt709", "range": "limited"});
    let plan = build(&log, "slog3_sgamut3cine", &spec, &dir, lut()).unwrap().unwrap();
    let got = through("yuv422p10le", &src, &plan.vf, "yuv422p10le", plan.cwd.as_deref());
    let want: Vec<[f64; 3]> = src.iter().map(|v| ycc(rgb_of(*v, "bt709", false).map(|x| ((64.0 + 876.0 * x) / 1023.0 - 0.02) / 2.0), "bt709", false)).collect();
    let e = worst(&got, &want);
    assert!(e <= 2.0, "the maker's LUT: {e:.2} codes of 1023 out\n{}\ngot {got:?}\nwant {want:?}", plan.vf);
    assert!(plan.note.contains("through the maker's LUT for the look its camera showed (\"Half\"), read at data levels, after an offset of -0.020"), "{}", plan.note);
    // the offset is the preset's to change, to none as well
    let none = build(&log, "slog3_sgamut3cine", &json!({"transform": "maker", "offset": 0, "pix": "yuv422p10le"}), &dir, lut()).unwrap().unwrap();
    assert!(!none.note.contains("offset") && none.vf.contains("lut3d=file=half.cube"), "{}", none.note);
    // the LUT is not in the library: refused, with the file to look for
    let err = build(&log, "slog3_sgamut3cine", &spec, &dir, None).unwrap_err().to_string();
    assert!(err.contains("monitor LUT \"LC-709typA\"") && err.contains("SLog3SGamut3.CineToLC-709TypeA.cube") && err.contains("LUT library"), "{err}");
    // a recording that is Rec.709 already passes through, whatever its camera had on its output
    let mut plain = col("yuv422p10le", "bt709", "limited");
    plain["camera"] = log["camera"].clone();
    let through_it = build(&plain, "rec709", &spec, &dir, lut()).unwrap().unwrap();
    assert!(!through_it.vf.contains("lut3d") && through_it.note.contains("already Rec.709: colour left as it is"), "{} | {}", through_it.vf, through_it.note);
    // a log recording that names no look: the neutral rendering, with no offset, and said
    let neutral = build(&col("yuv422p10le", "bt709", "limited"), "slog3_sgamut3cine", &spec, &dir, None).unwrap().unwrap();
    assert!(neutral.vf.contains("lut3d=file=gen/slog3_sgamut3cine__aces_rec709") && neutral.note.contains("names no monitor LUT") && !neutral.note.contains("offset"), "{} | {}", neutral.vf, neutral.note);
    let _ = std::fs::remove_dir_all(&dir);
}

/// By hand, on real recordings: `WYVERN_LOOK_REAL` names a JSON file
/// {clip, lut, pgm, box: [x, y, w, h], crop: [x, y, w, h], pairs: [[seconds into the clip, seconds into the programme], ...]}.
/// A log camera clip as it is, through ACES and through the preset that matches the live
/// mix, each against the camera as the programme recording shows it (`box` there, `crop`
/// of the camera's frame): how far apart the two spreads of values lie, in percent of
/// full scale. Pixel by pixel cannot tell one LUT from another; the spreads can.
#[test]
#[ignore]
fn real_look() {
    let Ok(conf) = std::env::var("WYVERN_LOOK_REAL") else { return };
    let v: Value = serde_json::from_str(&std::fs::read_to_string(conf).unwrap()).unwrap();
    let (clip, pgm, lut) = (PathBuf::from(s(&v, "clip")), PathBuf::from(s(&v, "pgm")), PathBuf::from(s(&v, "lut")));
    let cam = colourscan::camera_of(&clip);
    println!("the camera says {}", cam.clone().unwrap_or(Value::Null));
    let c = colourscan::describe(&crate::probe::ffprobe(&clip).unwrap(), cam).unwrap();
    let (space, monitor) = (s(&c, "space"), s(&c["camera"], "monitor_lut"));
    println!("{}: {} ({}); the maker's LUT wanted: {:?}", clip.file_name().unwrap().to_string_lossy(), s(&c, "label"), s(&c, "space_why"), crate::look::wanted(&space, &monitor));
    let lut_name = lut.file_name().unwrap().to_string_lossy().to_string();
    assert!(crate::look::fits(&lut_name, &space, &monitor), "{lut_name} is not the maker's LUT for {monitor} on {space}");
    let dir = std::env::temp_dir().join(format!("wyvern-look-real-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(&lut, dir.join("1.cube")).unwrap();
    let n = |k: &str, j: usize| v[k][j].as_i64().unwrap();
    let (bx, cr) = (format!("crop={}:{}:{}:{}", n("box", 2), n("box", 3), n("box", 0), n("box", 1)), format!("crop={}:{}:{}:{}", n("crop", 2), n("crop", 3), n("crop", 0), n("crop", 1)));
    const SIZE: &str = "scale=200:154:flags=area";
    let grab = |path: &Path, t: f64, vf: &str, cwd: Option<&Path>| -> Vec<u8> {
        let mut cmd = crate::tool_cmd("ffmpeg").unwrap();
        if let Some(d) = cwd {
            cmd.current_dir(d);
        }
        let out = cmd.args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{t:.3}"), "-i"]).arg(path).args(["-frames:v", "1", "-vf", vf, "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]).output().unwrap();
        assert!(out.status.success() && out.stdout.len() == 200 * 154 * 3, "{vf}: {}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    };
    let same = json!({"pix": "yuv422p10le", "matrix": "bt709", "range": "limited"});
    let with = |more: Value| {
        let mut spec = same.clone();
        for (k, x) in more.as_object().unwrap() {
            spec[k] = x.clone();
        }
        spec
    };
    let maker = Some(("1.cube".to_string(), lut_name.clone()));
    let ways: Vec<(&str, Option<Plan>)> = vec![
        ("as it is", None),
        ("through ACES", build(&c, &space, &with(json!({"transform": "aces", "to": "aces_rec709"})), &dir, None).unwrap()),
        ("the maker's LUT, no offset", build(&c, &space, &with(json!({"transform": "maker", "offset": 0})), &dir, maker.clone()).unwrap()),
        ("the maker's LUT, read at video levels", build(&c, &space, &with(json!({"transform": "lut", "levels": "video", "offset": -0.02})), &dir, maker.clone()).unwrap()),
        ("the preset that matches the live mix", build(&c, &space, &with(json!({"transform": "maker"})), &dir, maker.clone()).unwrap()),
    ];
    println!("{}", ways.last().unwrap().1.as_ref().unwrap().note);
    let pairs: Vec<(f64, f64)> = v["pairs"].as_array().unwrap().iter().map(|p| (p[0].as_f64().unwrap(), p[1].as_f64().unwrap())).collect();
    // the camera as the programme shows it, and the spread of each channel over every frame taken
    let spread = |frames: &[Vec<u8>]| -> Vec<Vec<u8>> {
        (0..3).map(|ch| {
            let mut all: Vec<u8> = frames.iter().flat_map(|f| f.iter().skip(ch).step_by(3).copied()).collect();
            all.sort_unstable();
            all
        }).collect()
    };
    let want = spread(&pairs.iter().map(|(_, t)| grab(&pgm, *t, &format!("{bx},{SIZE}"), None)).collect::<Vec<_>>());
    let mean = |x: &[u8]| x.iter().map(|b| *b as f64).sum::<f64>() / x.len() as f64 / 2.55;
    println!("{:<40} R {:5.1}  G {:5.1}  B {:5.1}  (mean, percent of full scale)", "the camera in the programme", mean(&want[0]), mean(&want[1]), mean(&want[2]));
    let mut apart = Vec::new();
    for (name, plan) in &ways {
        let vf = match plan {
            Some(p) => format!("{},{cr},{SIZE}", p.vf),
            None => format!("{cr},{SIZE}"),
        };
        let got = spread(&pairs.iter().map(|(t, _)| grab(&clip, *t, &vf, plan.as_ref().and_then(|p| p.cwd.as_deref()))).collect::<Vec<_>>());
        let d: Vec<f64> = (0..3).map(|ch| got[ch].iter().zip(&want[ch]).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / got[ch].len() as f64 / 2.55).collect();
        println!("{name:<40} R {:5.1}  G {:5.1}  B {:5.1}  | spreads apart by R {:.1}  G {:.1}  B {:.1}: {:.1} percent of full scale", mean(&got[0]), mean(&got[1]), mean(&got[2]), d[0], d[1], d[2], (d[0] + d[1] + d[2]) / 3.0);
        apart.push((d[0] + d[1] + d[2]) / 3.0);
    }
    // the preset is the nearest of them
    assert!(apart[4] < apart[0] && apart[4] < apart[1] && apart[4] <= apart[2] + 0.5 && apart[4] < apart[3], "{apart:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the LUT itself costs: many saturated colours as a log camera records them (one
/// or two channels a stop or two above the rest), through the chain and through the
/// transform's own maths.
#[test]
fn the_lut_stays_close_to_the_maths_on_saturated_colours() {
    if !have_ffmpeg() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("wyvern-lut-dense-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut seed = 0x2545_f491u32;
    let mut rnd = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f64 / (1u32 << 24) as f64
    };
    let mut src = Vec::new();
    while src.len() < 240 {
        let (base, lift, which) = (0.2 + 0.4 * rnd(), 0.04 + 0.18 * rnd(), (rnd() * 6.0) as usize);
        let rgb = [0, 1, 2].map(|c| base + if which % 3 == c || (which >= 3 && (which + 1) % 3 == c) { lift * if which % 3 == c { 1.0 } else { rnd() } } else { 0.0 });
        let v = ycc(rgb, "bt709", false).map(f64::round);
        if v.iter().all(|x| (64.0..=940.0).contains(x)) {
            src.push(v);
        }
    }
    let spec = json!({"transform": "aces", "from": "auto", "to": "aces_rec709", "pix": "yuv444p10le", "matrix": "bt709", "range": "limited"});
    let plan = build(&col("yuv444p10le", "bt709", "limited"), "slog3_sgamut3cine", &spec, &dir, None).unwrap().unwrap();
    let got = through("yuv444p10le", &src, &plan.vf, "yuv444p10le", plan.cwd.as_deref());
    let t = colour::Transform::new(colour::space("slog3_sgamut3cine").unwrap(), colour::target("aces_rec709").unwrap(), true, true);
    let want: Vec<[f64; 3]> = src.iter().map(|v| ycc(t.apply(rgb_of(*v, "bt709", false)), "bt709", false)).collect();
    let each: Vec<f64> = got.iter().zip(&want).map(|(g, w)| (0..3).map(|c| (g[c] - w[c]).abs()).fold(0.0, f64::max)).collect();
    let (e, mean) = (worst(&got, &want), each.iter().sum::<f64>() / each.len() as f64);

    // the same through one clipped LUT of the same size, as a LUT to take away is
    std::fs::write(dir.join("single.cube"), colour::lut("slog3_sgamut3cine", "aces_rec709", true, true, LATTICE).unwrap()).unwrap();
    let a = plan.vf.find("lut3d=").unwrap();
    let b = a + plan.vf[a..].find(",colorlevels").or_else(|| plan.vf[a..].find(",scale=in_range=pc")).unwrap();
    let single = format!("{}lut3d=file=single.cube:interp=tetrahedral{}", &plan.vf[..a], &plan.vf[b..]);
    let one = worst(&through("yuv444p10le", &src, &single, "yuv444p10le", plan.cwd.as_deref()), &want);
    let _ = std::fs::remove_dir_all(&dir);
    let mut sorted = each.clone();
    sorted.sort_by(f64::total_cmp);
    let most = sorted[sorted.len() * 9 / 10];
    let mut said = format!("{LATTICE} points, codes of 1023 from the transform: worst {e:.2}, mean {mean:.2}, nine in ten within {most:.2}; one clipped LUT worst {one:.2}");
    let mut order: Vec<usize> = (0..each.len()).collect();
    order.sort_by(|a, b| each[*b].total_cmp(&each[*a]));
    for i in order.iter().take(4) {
        let rgb = |v: [f64; 3]| rgb_of(v, "bt709", false).map(|x| (x * 1000.0).round() / 1000.0);
        said += &format!("\n  {:.2}: log {:?} → want {:?} got {:?}", each[*i], rgb(src[*i]), rgb(want[*i]), rgb(got[*i]));
    }
    println!("{said}");
    // the worst are in the channel nearest black of the most saturated colours
    assert!(e <= 9.0 && mean <= 0.8 && most <= 1.0, "{said}\n{}", plan.vf);
    assert!(e < one, "two stages should beat one clipped LUT\n{said}");
}

#[test]
fn the_chain_goes_ahead_of_a_presets_own_filters() {
    let a = |v: &str| crate::transcode::split_args(v);
    assert_eq!(merge_args(a("-c:v libx264 -vf scale=-2:1080"), "X").unwrap(), a("-c:v libx264 -vf X,scale=-2:1080"));
    assert_eq!(merge_args(a("-c:v prores_ks"), "X").unwrap(), a("-vf X -c:v prores_ks"));
    assert_eq!(merge_args(a("-vn -c:a pcm_s24le"), "X").unwrap(), a("-vn -c:a pcm_s24le"));
    assert!(merge_args(a("-c:v copy"), "X").is_err());
    assert!(merge_args(a("-filter_complex [0:v]null"), "X").is_err());
}

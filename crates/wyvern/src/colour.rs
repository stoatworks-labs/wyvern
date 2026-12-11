//! Colour maths: camera encodings and gamuts, the ACES 1.x reference rendering (RRT)
//! and output (ODT) transforms, and 3D LUTs baked from them.
//!
//! Every transform goes through ACES2065-1. The source is decoded to scene-linear
//! light and moved to the ACES primaries; from there it is either rendered for a
//! display (RRT + ODT, the picture ACES calls "SDR video") or re-encoded in another
//! space's terms with no tone mapping.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::fmt::Write as _;

pub type V3 = [f64; 3];
pub type M3 = [[f64; 3]; 3];

fn mv(m: &M3, v: V3) -> V3 {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn mm(a: &M3, b: &M3) -> M3 {
    let mut o = [[0.0; 3]; 3];
    for (r, row) in o.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            *cell = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    o
}

fn inv(m: &M3) -> M3 {
    let c = |a: usize, b: usize, c: usize, d: usize| m[a][b] * m[c][d] - m[a][d] * m[c][b];
    let det = m[0][0] * c(1, 1, 2, 2) - m[0][1] * c(1, 0, 2, 2) + m[0][2] * c(1, 0, 2, 1);
    let d = 1.0 / det;
    [
        [c(1, 1, 2, 2) * d, -c(0, 1, 2, 2) * d, c(0, 1, 1, 2) * d],
        [-c(1, 0, 2, 2) * d, c(0, 0, 2, 2) * d, -c(0, 0, 1, 2) * d],
        [c(1, 0, 2, 1) * d, -c(0, 0, 2, 1) * d, c(0, 0, 1, 1) * d],
    ]
}

const ID: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

// ------------------------------------------------------------------ gamuts

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cat {
    Bradford,
    Cat02,
}

#[derive(Debug)]
pub struct Gamut {
    pub name: &'static str,
    r: [f64; 2],
    g: [f64; 2],
    b: [f64; 2],
    w: [f64; 2],
    /// The white-point adaptation the maker's own ACES input transform uses.
    cat: Cat,
}

const D65: [f64; 2] = [0.3127, 0.3290];
const ACES_W: [f64; 2] = [0.32168, 0.33767];

const fn gamut(name: &'static str, r: [f64; 2], g: [f64; 2], b: [f64; 2], w: [f64; 2], cat: Cat) -> Gamut {
    Gamut { name, r, g, b, w, cat }
}

pub static REC709: Gamut = gamut("Rec.709", [0.64, 0.33], [0.30, 0.60], [0.15, 0.06], D65, Cat::Bradford);
pub static REC2020: Gamut = gamut("Rec.2020", [0.708, 0.292], [0.170, 0.797], [0.131, 0.046], D65, Cat::Bradford);
pub static SGAMUT3: Gamut = gamut("S-Gamut3", [0.730, 0.280], [0.140, 0.855], [0.100, -0.050], D65, Cat::Cat02);
pub static SGAMUT3CINE: Gamut = gamut("S-Gamut3.Cine", [0.766, 0.275], [0.225, 0.800], [0.089, -0.087], D65, Cat::Cat02);
pub static AWG3: Gamut = gamut("ARRI Wide Gamut 3", [0.6840, 0.3130], [0.2210, 0.8480], [0.0861, -0.1020], D65, Cat::Cat02);
pub static AWG4: Gamut = gamut("ARRI Wide Gamut 4", [0.7347, 0.2653], [0.1424, 0.8576], [0.0991, -0.0308], D65, Cat::Cat02);
pub static VGAMUT: Gamut = gamut("V-Gamut", [0.730, 0.280], [0.165, 0.840], [0.100, -0.030], D65, Cat::Bradford);
pub static CGAMUT: Gamut = gamut("Cinema Gamut", [0.740, 0.270], [0.170, 1.140], [0.080, -0.100], D65, Cat::Cat02);
pub static BMDWG: Gamut = gamut("Blackmagic Wide Gamut", [0.7177215, 0.3171181], [0.2280410, 0.8615690], [0.1005841, -0.0820452], [0.3127170, 0.3290312], Cat::Cat02);
pub static RWG: Gamut = gamut("REDWideGamutRGB", [0.780308, 0.304253], [0.121595, 1.493994], [0.095612, -0.084589], D65, Cat::Bradford);
pub static AP0: Gamut = gamut("ACES AP0", [0.7347, 0.2653], [0.0, 1.0], [0.0001, -0.0770], ACES_W, Cat::Bradford);
pub static AP1: Gamut = gamut("ACES AP1", [0.713, 0.293], [0.165, 0.830], [0.128, 0.044], ACES_W, Cat::Bradford);

fn xyz_of(p: [f64; 2]) -> V3 {
    [p[0] / p[1], 1.0, (1.0 - p[0] - p[1]) / p[1]]
}

/// White-point adaptation from `from` to `to`, as a matrix over XYZ.
fn adapt(cat: Cat, from: [f64; 2], to: [f64; 2]) -> M3 {
    if from == to {
        return ID;
    }
    let cone: M3 = match cat {
        Cat::Bradford => [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]],
        Cat::Cat02 => [[0.7328, 0.4296, -0.1624], [-0.7036, 1.6975, 0.0061], [0.0030, 0.0136, 0.9834]],
    };
    let (a, b) = (mv(&cone, xyz_of(from)), mv(&cone, xyz_of(to)));
    let scale: M3 = [[b[0] / a[0], 0.0, 0.0], [0.0, b[1] / a[1], 0.0], [0.0, 0.0, b[2] / a[2]]];
    mm(&inv(&cone), &mm(&scale, &cone))
}

impl Gamut {
    /// RGB in this gamut to CIE XYZ, white at Y = 1.
    fn to_xyz(&self) -> M3 {
        let (r, g, b) = (xyz_of(self.r), xyz_of(self.g), xyz_of(self.b));
        let p: M3 = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
        let s = mv(&inv(&p), xyz_of(self.w));
        [
            [p[0][0] * s[0], p[0][1] * s[1], p[0][2] * s[2]],
            [p[1][0] * s[0], p[1][1] * s[1], p[1][2] * s[2]],
            [p[2][0] * s[0], p[2][1] * s[1], p[2][2] * s[2]],
        ]
    }

    /// Linear RGB in this gamut to ACES2065-1.
    pub fn to_aces(&self) -> M3 {
        mm(&inv(&AP0.to_xyz()), &mm(&adapt(self.cat, self.w, ACES_W), &self.to_xyz()))
    }
}

// ------------------------------------------------------------------ curves

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Curve {
    Rec709,
    Srgb,
    Hlg,
    SLog3,
    SLog2,
    LogC3,
    LogC4,
    VLog,
    CLog2,
    CLog3,
    BmdFilm5,
    Log3G10,
    FLog,
    FLog2,
    AppleLog,
    AcesCct,
    AcesCc,
}

// HLG is scene-referred here: signal 0.75 (HDR reference white) is linear 1.0, which
// puts an 18% grey card at the 38% signal BT.2408 asks for.
const HLG_A: f64 = 0.17883277;
const HLG_B: f64 = 0.28466892;
const HLG_C: f64 = 0.55991073;

fn hlg_inv(v: f64) -> f64 {
    if v <= 0.5 { v * v / 3.0 } else { (((v - HLG_C) / HLG_A).exp() + HLG_B) / 12.0 }
}

fn logc4() -> (f64, f64, f64, f64, f64) {
    let a = (2f64.powi(18) - 16.0) / 117.45;
    let b = (1023.0 - 95.0) / 1023.0;
    let c = 95.0 / 1023.0;
    let s = (7.0 * 2f64.ln() * 2f64.powf(7.0 - 14.0 * c / b)) / (a * b);
    let t = (2f64.powf(14.0 * (-c / b) + 6.0) - 64.0) / a;
    (a, b, c, s, t)
}

impl Curve {
    /// Code value (0..1, in the terms the maker's formula is written in) to linear light,
    /// where 0.18 is an 18% grey card.
    pub fn decode(self, v: f64) -> f64 {
        match self {
            Curve::Rec709 => {
                if v < 0.081 { v / 4.5 } else { ((v + 0.099) / 1.099).powf(1.0 / 0.45) }
            }
            Curve::Srgb => {
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            }
            Curve::Hlg => hlg_inv(v.max(0.0)) / hlg_inv(0.75),
            Curve::SLog3 => {
                if v >= 171.2102946929 / 1023.0 {
                    10f64.powf((v * 1023.0 - 420.0) / 261.5) * (0.18 + 0.01) - 0.01
                } else {
                    (v * 1023.0 - 95.0) * 0.01125 / (171.2102946929 - 95.0)
                }
            }
            Curve::SLog2 => {
                let x = if v >= 0.030001222851889303 { 10f64.powf((v - 0.616596 - 0.03) / 0.432699) - 0.037584 } else { (v - 0.030001222851889303) / 5.0 };
                x * 219.0 / 155.0 * 0.9
            }
            Curve::LogC3 => {
                let (cut, a, b, c, d, e, f) = (0.010591, 5.555556, 0.052272, 0.247190, 0.385537, 5.367655, 0.092809);
                if v > e * cut + f { (10f64.powf((v - d) / c) - b) / a } else { (v - f) / e }
            }
            Curve::LogC4 => {
                let (a, b, c, s, t) = logc4();
                if v >= 0.0 { (2f64.powf(14.0 * (v - c) / b + 6.0) - 64.0) / a } else { v * s + t }
            }
            Curve::VLog => {
                if v < 0.181 { (v - 0.125) / 5.6 } else { 10f64.powf((v - 0.598206) / 0.241514) - 0.00873 }
            }
            Curve::CLog2 => {
                let x = if v < 0.035388128 { -(10f64.powf((0.035388128 - v) / 0.281863093) - 1.0) / 87.09937546 } else { (10f64.powf((v - 0.035388128) / 0.281863093) - 1.0) / 87.09937546 };
                0.9 * x
            }
            Curve::CLog3 => {
                let x = if v < 0.04076162 {
                    -(10f64.powf((0.07623209 - v) / 0.42889912) - 1.0) / 14.98325
                } else if v <= 0.105357102 {
                    (v - 0.073059361) / 2.3069815
                } else {
                    (10f64.powf((v - 0.069886632) / 0.42889912) - 1.0) / 14.98325
                };
                0.9 * x
            }
            Curve::BmdFilm5 => {
                let (a, b, c, d, e) = (0.08692876065491224, 0.005494072432257808, 0.5300133392291939, 8.283605932402494, 0.09246575342465753);
                if v < d * 0.005 + e { (v - e) / d } else { ((v - c) / a).exp() - b }
            }
            Curve::Log3G10 => {
                let (a, b, c, g) = (0.224282, 155.975327, 0.01, 15.1927);
                if v < 0.0 { v / g - c } else { (10f64.powf(v / a) - 1.0) / b - c }
            }
            Curve::FLog => {
                let (a, b, c, d, e, f) = (0.555556, 0.009468, 0.344676, 0.790453, 8.735631, 0.092864);
                if v >= 0.100537775223865 { (10f64.powf((v - d) / c) - b) / a } else { (v - f) / e }
            }
            Curve::FLog2 => {
                let (a, b, c, d, e, f) = (5.555556, 0.064829, 0.245281, 0.384316, 8.799461, 0.092864);
                if v >= 0.100686685370811 { (10f64.powf((v - d) / c) - b) / a } else { (v - f) / e }
            }
            Curve::AppleLog => {
                let (r0, rt, c, beta, gamma, delta) = (-0.05641088, 0.01, 47.28711236, 0.00964052, 0.08550479, 0.69336945);
                let pt = c * (rt - r0) * (rt - r0);
                if v >= pt {
                    2f64.powf((v - delta) / gamma) - beta
                } else if v >= 0.0 {
                    (v / c).sqrt() + r0
                } else {
                    r0
                }
            }
            Curve::AcesCct => {
                if v <= 0.155251141552511 { (v - 0.0729055341958355) / 10.5402377416545 } else { 2f64.powf(v * 17.52 - 9.72) }
            }
            Curve::AcesCc => {
                if v < (9.72 - 15.0) / 17.52 { (2f64.powf(v * 17.52 - 9.72) - 2f64.powi(-16)) * 2.0 } else { 2f64.powf(v * 17.52 - 9.72) }
            }
        }
    }

    /// Linear light to code value: the inverse of `decode`.
    pub fn encode(self, l: f64) -> f64 {
        match self {
            Curve::Rec709 => {
                let l = l.max(0.0);
                if l < 0.018 { 4.5 * l } else { 1.099 * l.powf(0.45) - 0.099 }
            }
            Curve::Srgb => {
                let l = l.max(0.0);
                if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
            }
            Curve::Hlg => {
                let e = (l * hlg_inv(0.75)).max(0.0);
                if e <= 1.0 / 12.0 { (3.0 * e).sqrt() } else { HLG_A * (12.0 * e - HLG_B).ln() + HLG_C }
            }
            Curve::SLog3 => {
                if l >= 0.01125 {
                    (420.0 + ((l + 0.01) / (0.18 + 0.01)).log10() * 261.5) / 1023.0
                } else {
                    (l * (171.2102946929 - 95.0) / 0.01125 + 95.0) / 1023.0
                }
            }
            Curve::SLog2 => {
                let x = l / 0.9 * 155.0 / 219.0;
                if x >= 0.0 { 0.432699 * (x + 0.037584).log10() + 0.616596 + 0.03 } else { x * 5.0 + 0.030001222851889303 }
            }
            Curve::LogC3 => {
                let (cut, a, b, c, d, e, f) = (0.010591, 5.555556, 0.052272, 0.247190, 0.385537, 5.367655, 0.092809);
                if l > cut { c * (a * l + b).log10() + d } else { e * l + f }
            }
            Curve::LogC4 => {
                let (a, b, c, s, t) = logc4();
                if l >= t { ((a * l + 64.0).log2() - 6.0) / 14.0 * b + c } else { (l - t) / s }
            }
            Curve::VLog => {
                if l < 0.01 { 5.6 * l + 0.125 } else { 0.241514 * (l + 0.00873).log10() + 0.598206 }
            }
            Curve::CLog2 => {
                let x = l / 0.9;
                if x < 0.0 { -0.281863093 * (1.0 - 87.09937546 * x).log10() + 0.035388128 } else { 0.281863093 * (1.0 + 87.09937546 * x).log10() + 0.035388128 }
            }
            Curve::CLog3 => {
                let x = l / 0.9;
                if x < -0.014 {
                    -0.42889912 * (1.0 - 14.98325 * x).log10() + 0.07623209
                } else if x <= 0.014 {
                    2.3069815 * x + 0.073059361
                } else {
                    0.42889912 * (1.0 + 14.98325 * x).log10() + 0.069886632
                }
            }
            Curve::BmdFilm5 => {
                let (a, b, c, d, e) = (0.08692876065491224, 0.005494072432257808, 0.5300133392291939, 8.283605932402494, 0.09246575342465753);
                if l < 0.005 { d * l + e } else { a * (l + b).ln() + c }
            }
            Curve::Log3G10 => {
                let (a, b, c, g) = (0.224282, 155.975327, 0.01, 15.1927);
                let x = l + c;
                if x < 0.0 { x * g } else { a * (x * b + 1.0).log10() }
            }
            Curve::FLog => {
                let (a, b, c, d, e, f) = (0.555556, 0.009468, 0.344676, 0.790453, 8.735631, 0.092864);
                if l >= 0.00089 { c * (a * l + b).log10() + d } else { e * l + f }
            }
            Curve::FLog2 => {
                let (a, b, c, d, e, f) = (5.555556, 0.064829, 0.245281, 0.384316, 8.799461, 0.092864);
                if l >= 0.000889 { c * (a * l + b).log10() + d } else { e * l + f }
            }
            Curve::AppleLog => {
                let (r0, rt, c, beta, gamma, delta) = (-0.05641088, 0.01, 47.28711236, 0.00964052, 0.08550479, 0.69336945);
                if l >= rt {
                    gamma * (l + beta).log2() + delta
                } else if l >= r0 {
                    c * (l - r0) * (l - r0)
                } else {
                    0.0
                }
            }
            Curve::AcesCct => {
                if l <= 0.0078125 { 10.5402377416545 * l + 0.0729055341958355 } else { (l.log2() + 9.72) / 17.52 }
            }
            Curve::AcesCc => {
                if l <= 0.0 {
                    (-16.0 + 9.72) / 17.52
                } else if l < 2f64.powi(-15) {
                    ((2f64.powi(-16) + l * 0.5).log2() + 9.72) / 17.52
                } else {
                    (l.log2() + 9.72) / 17.52
                }
            }
        }
    }
}

// ------------------------------------------------------------------ colour spaces

/// How a maker's formula relates to the code values in a file.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Coding {
    /// The curve runs 0..1 and is recorded as 64..940 in a video-range file (ARRI,
    /// Blackmagic, RED, Apple, and plain video).
    Unit,
    /// The formula is written in code values over the whole 10-bit scale, and those are
    /// the code values found in a video-range file: black sits above 64 by design (Sony
    /// S-Log3, Panasonic, Fujifilm).
    Code,
    /// The formula is written in IRE, 0% at code 64 and 100% at 940 (Canon, S-Log2).
    Ire,
}

impl Coding {
    /// RGB as it reaches a LUT, to the number the formula wants. `legal`: the RGB was
    /// expanded from a video-range file (64..940 became 0..1); otherwise it is the code
    /// value over the full scale.
    fn to_formula(self, x: f64, legal: bool) -> f64 {
        match (self, legal) {
            (Coding::Code, true) => (x * 876.0 + 64.0) / 1023.0,
            (Coding::Ire, false) => (x * 1023.0 - 64.0) / 876.0,
            _ => x,
        }
    }

    fn from_formula(self, x: f64, legal: bool) -> f64 {
        match (self, legal) {
            (Coding::Code, true) => (x * 1023.0 - 64.0) / 876.0,
            (Coding::Ire, false) => (x * 876.0 + 64.0) / 1023.0,
            _ => x,
        }
    }
}

pub struct Space {
    pub id: &'static str,
    pub name: &'static str,
    pub group: &'static str,
    pub curve: Curve,
    pub gamut: &'static Gamut,
    pub coding: Coding,
    /// Already a finished picture for a Rec.709 screen: nothing to transform.
    pub display: bool,
    /// What a file in this space is flagged with: matrix, primaries, transfer.
    pub tags: (&'static str, &'static str, &'static str),
}

const fn sp(id: &'static str, name: &'static str, group: &'static str, curve: Curve, gamut: &'static Gamut, coding: Coding, display: bool, tags: (&'static str, &'static str, &'static str)) -> Space {
    Space { id, name, group, curve, gamut, coding, display, tags }
}

const T709: (&str, &str, &str) = ("bt709", "bt709", "bt709");
const TLOG: (&str, &str, &str) = ("bt709", "unknown", "unknown");
const TLOG2020: (&str, &str, &str) = ("bt2020nc", "bt2020", "unknown");
use Coding::{Code, Ire, Unit};

pub static SPACES: &[Space] = &[
    sp("rec709", "Rec.709", "Video", Curve::Rec709, &REC709, Unit, true, T709),
    sp("srgb", "sRGB", "Video", Curve::Srgb, &REC709, Unit, true, ("bt709", "bt709", "iec61966-2-1")),
    sp("rec2020", "Rec.2020 (SDR)", "Video", Curve::Rec709, &REC2020, Unit, false, ("bt2020nc", "bt2020", "bt2020-10")),
    sp("hlg", "HLG (Rec.2100)", "Video", Curve::Hlg, &REC2020, Unit, false, ("bt2020nc", "bt2020", "arib-std-b67")),
    sp("slog3_sgamut3cine", "S-Log3 / S-Gamut3.Cine", "Sony", Curve::SLog3, &SGAMUT3CINE, Code, false, TLOG),
    sp("slog3_sgamut3", "S-Log3 / S-Gamut3", "Sony", Curve::SLog3, &SGAMUT3, Code, false, TLOG),
    sp("slog2_sgamut", "S-Log2 / S-Gamut", "Sony", Curve::SLog2, &SGAMUT3, Ire, false, TLOG),
    sp("logc3_awg3", "ARRI LogC3 (EI 800) / Wide Gamut 3", "ARRI", Curve::LogC3, &AWG3, Unit, false, TLOG),
    sp("logc4_awg4", "ARRI LogC4 / Wide Gamut 4", "ARRI", Curve::LogC4, &AWG4, Unit, false, TLOG),
    sp("vlog_vgamut", "V-Log / V-Gamut", "Panasonic", Curve::VLog, &VGAMUT, Code, false, TLOG),
    sp("clog2_cgamut", "Canon Log 2 / Cinema Gamut", "Canon", Curve::CLog2, &CGAMUT, Ire, false, TLOG),
    sp("clog3_cgamut", "Canon Log 3 / Cinema Gamut", "Canon", Curve::CLog3, &CGAMUT, Ire, false, TLOG),
    sp("clog3_rec709", "Canon Log 3 / BT.709", "Canon", Curve::CLog3, &REC709, Ire, false, TLOG),
    sp("clog3_rec2020", "Canon Log 3 / BT.2020", "Canon", Curve::CLog3, &REC2020, Ire, false, TLOG2020),
    sp("bmdfilm5_wg", "Blackmagic Film Gen 5 / Wide Gamut", "Blackmagic", Curve::BmdFilm5, &BMDWG, Unit, false, TLOG),
    sp("log3g10_rwg", "RED Log3G10 / REDWideGamutRGB", "RED", Curve::Log3G10, &RWG, Unit, false, TLOG),
    sp("flog_fgamut", "F-Log / F-Gamut", "Fujifilm", Curve::FLog, &REC2020, Code, false, TLOG2020),
    sp("flog2_fgamut", "F-Log2 / F-Gamut", "Fujifilm", Curve::FLog2, &REC2020, Code, false, TLOG2020),
    sp("applelog_rec2020", "Apple Log / Rec.2020", "Apple", Curve::AppleLog, &REC2020, Unit, false, TLOG2020),
    sp("acescct", "ACEScct", "ACES", Curve::AcesCct, &AP1, Unit, false, TLOG),
    sp("acescc", "ACEScc", "ACES", Curve::AcesCc, &AP1, Unit, false, TLOG),
];

pub fn space(id: &str) -> Option<&'static Space> {
    SPACES.iter().find(|s| s.id == id)
}

/// What a recording is called when its colour is known but is not a space above.
pub fn label(id: &str) -> String {
    match (space(id), id) {
        (Some(s), _) => s.name.to_string(),
        (None, "pq") => "PQ (HDR10)".into(),
        (None, "") => "unknown".into(),
        (None, other) => other.to_string(),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Display {
    Rec709,
    Srgb,
}

#[derive(Clone, Copy)]
pub enum Target {
    /// ACES rendering for a display: RRT + ODT, 100 nits, dim surround.
    Aces(Display),
    /// Another space's encoding, straight through ACES2065-1 with no tone mapping.
    Space(&'static Space),
}

pub const TARGETS: &[(&str, &str)] = &[
    ("aces_rec709", "Rec.709, ACES output transform (SDR video)"),
    ("aces_srgb", "sRGB, ACES output transform (SDR video)"),
];

pub fn target(id: &str) -> Option<Target> {
    match id {
        "aces_rec709" => Some(Target::Aces(Display::Rec709)),
        "aces_srgb" => Some(Target::Aces(Display::Srgb)),
        other => space(other).map(Target::Space),
    }
}

pub fn target_name(id: &str) -> String {
    TARGETS.iter().find(|t| t.0 == id).map(|t| t.1.to_string()).unwrap_or_else(|| label(id))
}

/// Matrix, primaries and transfer a file written for `target` should be flagged with.
pub fn target_tags(id: &str) -> (&'static str, &'static str, &'static str) {
    match target(id) {
        Some(Target::Aces(Display::Srgb)) => ("bt709", "bt709", "iec61966-2-1"),
        Some(Target::Space(s)) => s.tags,
        _ => T709,
    }
}

pub fn catalogue() -> Value {
    json!({
        "spaces": SPACES.iter().map(|s| json!({"id": s.id, "name": s.name, "group": s.group, "display": s.display, "gamut": s.gamut.name})).collect::<Vec<_>>(),
        "targets": TARGETS.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "pix": PIX.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
    })
}

/// Pixel formats a transcode preset can ask for by name.
pub const PIX: &[(&str, &str)] = &[
    ("yuv420p", "YUV 4:2:0 8-bit"),
    ("yuv422p", "YUV 4:2:2 8-bit"),
    ("yuv444p", "YUV 4:4:4 8-bit"),
    ("yuv420p10le", "YUV 4:2:0 10-bit"),
    ("yuv422p10le", "YUV 4:2:2 10-bit"),
    ("yuv444p10le", "YUV 4:4:4 10-bit"),
    ("yuv422p12le", "YUV 4:2:2 12-bit"),
    ("yuv444p12le", "YUV 4:4:4 12-bit"),
    ("gbrp", "RGB 8-bit"),
    ("gbrp10le", "RGB 10-bit"),
    ("gbrp12le", "RGB 12-bit"),
    ("gbrp16le", "RGB 16-bit"),
    ("rgb24", "RGB 8-bit, packed (image sequences, RGB H.264)"),
    ("rgb48le", "RGB 16-bit, packed (TIFF, PNG, DPX)"),
];

// ------------------------------------------------------------------ ACES rendering
//
// The Reference Rendering Transform and the 100-nit dim-surround Output Device
// Transform, after the Academy's CTL (ACES 1.0.3 to 1.3: the SDR video pair did not
// change between them).

fn sat_adjust(rgb: V3, sat: f64, y: V3) -> V3 {
    let l = rgb[0] * y[0] + rgb[1] * y[1] + rgb[2] * y[2];
    [(1.0 - sat) * l + sat * rgb[0], (1.0 - sat) * l + sat * rgb[1], (1.0 - sat) * l + sat * rgb[2]]
}

struct Spline<const N: usize> {
    low: [f64; N],
    high: [f64; N],
    min: (f64, f64),
    mid: (f64, f64),
    max: (f64, f64),
    slope_low: f64,
    slope_high: f64,
}

impl<const N: usize> Spline<N> {
    fn fwd(&self, x: f64) -> f64 {
        let knots = (N - 3) as f64; // intervals on each side of the middle point
        let logx = x.max(1e-10).log10();
        let (lmin, lmid, lmax) = (self.min.0.log10(), self.mid.0.log10(), self.max.0.log10());
        let seg = |cf: &[f64; N], k: f64| {
            let j = (k as usize).min(N - 3);
            let t = k - j as f64;
            let (a, b, c) = (cf[j], cf[j + 1], cf[j + 2]);
            // quadratic B-spline: [t² t 1] · M · [a b c]
            t * t * (0.5 * a - b + 0.5 * c) + t * (b - a) + 0.5 * (a + b)
        };
        let logy = if logx <= lmin {
            logx * self.slope_low + (self.min.1.log10() - self.slope_low * lmin)
        } else if logx < lmid {
            seg(&self.low, knots * (logx - lmin) / (lmid - lmin))
        } else if logx < lmax {
            seg(&self.high, knots * (logx - lmid) / (lmax - lmid))
        } else {
            logx * self.slope_high + (self.max.1.log10() - self.slope_high * lmax)
        };
        10f64.powf(logy)
    }
}

fn rrt_spline() -> Spline<6> {
    Spline {
        low: [-4.0, -4.0, -3.1573765773, -0.4852499958, 1.8477324706, 1.8477324706],
        high: [-0.7185482425, 2.0810307172, 3.6681241237, 4.0, 4.0, 4.0],
        min: (0.18 * 2f64.powi(-15), 0.0001),
        mid: (0.18, 4.8),
        max: (0.18 * 2f64.powi(18), 10000.0),
        slope_low: 0.0,
        slope_high: 0.0,
    }
}

fn odt_spline(rrt: &Spline<6>) -> Spline<10> {
    Spline {
        low: [-1.6989700043, -1.6989700043, -1.4779, -1.2291, -0.8648, -0.448, 0.00518, 0.4511080334, 0.9113744414, 0.9113744414],
        high: [0.5154386965, 0.8470437783, 1.1358, 1.3802, 1.5197, 1.5985, 1.6467, 1.6746091357, 1.687873339, 1.687873339],
        min: (rrt.fwd(0.18 * 2f64.powf(-6.5)), 0.02),
        mid: (rrt.fwd(0.18), 4.8),
        max: (rrt.fwd(0.18 * 2f64.powf(6.5)), 48.0),
        slope_low: 0.0,
        slope_high: 0.04,
    }
}

/// Everything a transform needs worked out once, not once per lattice point.
pub struct Renderer {
    ap0_ap1: M3,
    ap1_ap0: M3,
    ap1_xyz: M3,
    xyz_ap1: M3,
    ap1_y: V3,
    xyz_709: M3,
    rrt: Spline<6>,
    odt: Spline<10>,
}

impl Renderer {
    pub fn new() -> Self {
        let ap1_xyz = AP1.to_xyz();
        let ap0_ap1 = mm(&inv(&ap1_xyz), &AP0.to_xyz());
        let rrt = rrt_spline();
        let odt = odt_spline(&rrt);
        Renderer {
            ap0_ap1,
            ap1_ap0: inv(&ap0_ap1),
            xyz_ap1: inv(&ap1_xyz),
            ap1_y: ap1_xyz[1],
            ap1_xyz,
            // D60 to D65 for the observer, then into the display's primaries
            xyz_709: mm(&inv(&REC709.to_xyz()), &adapt(Cat::Bradford, ACES_W, D65)),
            rrt,
            odt,
        }
    }

    /// ACES2065-1 to output-referred light (OCES).
    fn rrt(&self, aces: V3) -> V3 {
        let mut a = aces;
        let mx = a[0].max(a[1]).max(a[2]);
        let mn = a[0].min(a[1]).min(a[2]);
        let sat = (mx.max(1e-10) - mn.max(1e-10)) / mx.max(1e-2);
        // glow: lift dark, saturated colours a little
        let chroma = (a[2] * (a[2] - a[1]) + a[1] * (a[1] - a[0]) + a[0] * (a[0] - a[2])).max(0.0).sqrt();
        let yc = (a[2] + a[1] + a[0] + 1.75 * chroma) / 3.0;
        let x = (sat - 0.4) / 0.2;
        let t = (1.0 - (x / 2.0).abs()).max(0.0);
        let s = (1.0 + x.signum() * (1.0 - t * t)) / 2.0;
        let (gain, mid) = (0.05 * s, 0.08);
        let glow = if yc <= 2.0 / 3.0 * mid {
            gain
        } else if yc >= 2.0 * mid {
            0.0
        } else {
            gain * (mid / yc - 0.5)
        };
        a = a.map(|v| v * (1.0 + glow));
        // red modifier: pull saturated reds towards the pivot
        let hue = if a[0] == a[1] && a[1] == a[2] {
            0.0
        } else {
            let h = (3f64.sqrt() * (a[1] - a[2])).atan2(2.0 * a[0] - a[1] - a[2]).to_degrees();
            if h < 0.0 { h + 360.0 } else { h }
        };
        let centred = if hue > 180.0 { hue - 360.0 } else { hue };
        let w = 135.0;
        let weight = if centred > -w / 2.0 && centred < w / 2.0 {
            let k = (centred + w / 2.0) * 4.0 / w;
            let j = k as usize;
            let t = k - j as f64;
            let (t3, t2) = (t * t * t, t * t);
            1.5 * match j {
                3 => (-t3 + 3.0 * t2 - 3.0 * t + 1.0) / 6.0,
                2 => (3.0 * t3 - 6.0 * t2 + 4.0) / 6.0,
                1 => (-3.0 * t3 + 3.0 * t2 + 3.0 * t + 1.0) / 6.0,
                0 => t3 / 6.0,
                _ => 0.0,
            }
        } else {
            0.0
        };
        a[0] += weight * sat * (0.03 - a[0]) * (1.0 - 0.82);
        // into the rendering primaries, a touch of desaturation, then the tone scale
        let rgb = mv(&self.ap0_ap1, a.map(|v| v.max(0.0))).map(|v| v.max(0.0));
        let rgb = sat_adjust(rgb, 0.96, self.ap1_y);
        mv(&self.ap1_ap0, rgb.map(|v| self.rrt.fwd(v)))
    }

    /// OCES to display code values for a 100-nit Rec.709-primaries display in a dim room.
    /// `staged`: the first of two stages instead (see `Transform::staged`): light the
    /// display cannot show is not clipped, and it is written in the sRGB curve whatever
    /// the display's own.
    fn odt(&self, oces: V3, d: Display, staged: bool) -> V3 {
        let rgb = mv(&self.ap0_ap1, oces).map(|v| self.odt.fwd(v));
        let lin = rgb.map(|v| (v - 0.02) / (48.0 - 0.02));
        // dark to dim surround: a gamma on luminance only
        let xyz = mv(&self.ap1_xyz, lin);
        let sum = (xyz[0] + xyz[1] + xyz[2]).abs().max(1e-10) * if xyz[0] + xyz[1] + xyz[2] < 0.0 { -1.0 } else { 1.0 };
        let (cx, cy) = (xyz[0] / sum, xyz[1] / sum);
        let y = xyz[1].max(0.0).powf(0.9811);
        let m = cy.max(1e-10);
        let lin = mv(&self.xyz_ap1, [cx * y / m, y, (1.0 - cx - cy) * y / m]);
        let lin = sat_adjust(lin, 0.93, self.ap1_y);
        let out = mv(&self.xyz_709, mv(&self.ap1_xyz, lin));
        if staged {
            // mirrored below zero: the sRGB curve is a straight line through black
            return out.map(|v| if v < 0.0 { -Curve::Srgb.encode(-v) } else { Curve::Srgb.encode(v) });
        }
        let out = out.map(|v| v.clamp(0.0, 1.0));
        match d {
            Display::Rec709 => out.map(|v| v.powf(1.0 / 2.4)),
            Display::Srgb => out.map(|v| Curve::Srgb.encode(v)),
        }
    }
}

// ------------------------------------------------------------------ transforms and LUTs

/// One conversion, ready to run on RGB triplets.
pub struct Transform {
    from: &'static Space,
    to: Target,
    /// The RGB handed in was expanded from a limited-range file (64..940 became 0..1).
    in_legal: bool,
    /// The RGB handed back will be squeezed into a limited-range file.
    out_legal: bool,
    to_aces: M3,
    from_aces: M3,
    r: Renderer,
}

impl Transform {
    pub fn new(from: &'static Space, to: Target, in_legal: bool, out_legal: bool) -> Self {
        let from_aces = match to {
            Target::Space(s) => inv(&s.gamut.to_aces()),
            Target::Aces(_) => ID,
        };
        Transform { from, to, in_legal, out_legal, to_aces: from.gamut.to_aces(), from_aces, r: Renderer::new() }
    }

    /// Source code values to scene-linear ACES2065-1.
    pub fn to_aces(&self, rgb: V3) -> V3 {
        mv(&self.to_aces, rgb.map(|x| self.from.curve.decode(self.from.coding.to_formula(x, self.in_legal))))
    }

    pub fn apply(&self, rgb: V3) -> V3 {
        self.run(rgb, false).map(|x| x.clamp(0.0, 1.0))
    }

    fn run(&self, rgb: V3, staged: bool) -> V3 {
        let aces = self.to_aces(rgb);
        let out = match self.to {
            Target::Aces(d) => self.r.odt(self.r.rrt(aces), d, staged),
            Target::Space(s) => {
                mv(&self.from_aces, aces).map(|x| s.coding.from_formula(s.curve.encode(x), self.out_legal))
            }
        };
        out.map(|x| if x.is_finite() { x.clamp(-1.0, 2.0) } else { 0.0 })
    }

    /// The transform as a .cube 3D LUT with every row inside 0..1: one file that any
    /// tool, LUT box or monitor reads.
    pub fn cube(&self, size: usize, title: &str) -> String {
        self.lattice(size, title, false)
    }

    /// The transform in two stages, for a tool that runs a 3D LUT and then a 1D one and
    /// clips only at the end (ffmpeg does): the 3D LUT, and the 1D LUT that finishes it
    /// if one is needed.
    ///
    /// A display's gamma curve leaves black vertically, and a saturated colour has a
    /// channel at or below black. A 3D LUT cannot follow that corner between two of its
    /// points, nor a clip: against the transform's own maths, one clipped LUT of 129
    /// points put the worst of 240 very saturated colours 20 codes of 1023 out in the
    /// channel near black, and the two stages 7. Here the 3D rows are not clipped and
    /// hold the display light in the sRGB curve, which passes through black in a
    /// straight line; the corner is left to the 1D LUT, which has points enough for it.
    pub fn staged(&self, size: usize, title: &str) -> (String, Option<String>) {
        let finish = match self.to {
            Target::Aces(Display::Rec709) => {
                const N: usize = 65536;
                let mut out = String::with_capacity(N * 27 + 200);
                let _ = writeln!(out, "TITLE \"sRGB curve to gamma 2.4\"");
                let _ = writeln!(out, "# made by wyvern: the second stage of an ACES output transform");
                let _ = writeln!(out, "LUT_1D_SIZE {N}");
                for k in 0..N {
                    let v = Curve::Srgb.decode(k as f64 / (N - 1) as f64).clamp(0.0, 1.0).powf(1.0 / 2.4);
                    let _ = writeln!(out, "{v:.6} {v:.6} {v:.6}");
                }
                Some(out)
            }
            _ => None,
        };
        (self.lattice(size, title, true), finish)
    }

    /// Red changes fastest.
    fn lattice(&self, size: usize, title: &str, staged: bool) -> String {
        let mut out = String::with_capacity(size * size * size * 27 + 200);
        let _ = writeln!(out, "TITLE \"{}\"", title.replace('"', "'"));
        let _ = writeln!(out, "# made by wyvern through ACES2065-1");
        let _ = writeln!(out, "LUT_3D_SIZE {size}");
        let _ = writeln!(out, "DOMAIN_MIN 0.0 0.0 0.0");
        let _ = writeln!(out, "DOMAIN_MAX 1.0 1.0 1.0");
        let n = (size - 1) as f64;
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    let at = [r as f64 / n, g as f64 / n, b as f64 / n];
                    let o = if staged { self.run(at, true) } else { self.apply(at) };
                    let _ = writeln!(out, "{:.6} {:.6} {:.6}", o[0], o[1], o[2]);
                }
            }
        }
        out
    }
}

fn named(from: &str, to: &str, in_legal: bool, out_legal: bool, size: usize) -> Result<(Transform, String)> {
    let f = space(from).ok_or_else(|| anyhow!("{} is not a colour space a LUT can be made from", label(from)))?;
    let t = target(to).ok_or_else(|| anyhow!("unknown target {to}"))?;
    if !(2..=129).contains(&size) {
        bail!("a LUT has between 2 and 129 points a side");
    }
    let levels = if in_legal { "for video-range files" } else { "for full-range code values" };
    Ok((Transform::new(f, t, in_legal, out_legal), format!("{} to {} ({levels})", f.name, target_name(to))))
}

/// Build the LUT for `from` → `to` by id, to take away.
pub fn lut(from: &str, to: &str, in_legal: bool, out_legal: bool, size: usize) -> Result<String> {
    let (t, title) = named(from, to, in_legal, out_legal, size)?;
    Ok(t.cube(size, &title))
}

/// The same in two stages, for ffmpeg: see `Transform::staged`.
pub fn lut_staged(from: &str, to: &str, in_legal: bool, out_legal: bool, size: usize) -> Result<(String, Option<String>)> {
    let (t, title) = named(from, to, in_legal, out_legal, size)?;
    Ok(t.staged(size, &format!("{title}, first stage")))
}

/// Check an imported .cube file: its lattice size, and that it holds that many rows.
pub fn cube_info(text: &str) -> Result<(usize, String)> {
    let (mut size, mut title, mut rows) = (0usize, String::new(), 0usize);
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let up = l.to_ascii_uppercase();
        if let Some(v) = up.strip_prefix("LUT_3D_SIZE") {
            size = v.trim().parse().map_err(|_| anyhow!("LUT_3D_SIZE is not a number"))?;
        } else if up.starts_with("LUT_1D_SIZE") {
            bail!("this is a 1D LUT; only 3D .cube LUTs can be used");
        } else if up.starts_with("TITLE") {
            title = l[5..].trim().trim_matches('"').to_string();
        } else if l.chars().next().map(|c| c.is_ascii_digit() || c == '-' || c == '.').unwrap_or(false) {
            if l.split_whitespace().filter(|x| x.parse::<f64>().is_ok()).count() != 3 {
                bail!("row {} is not three numbers", rows + 1);
            }
            rows += 1;
        }
    }
    if size < 2 {
        bail!("no LUT_3D_SIZE line: not a 3D .cube LUT");
    }
    if rows != size * size * size {
        bail!("LUT_3D_SIZE {size} needs {} rows, the file has {rows}", size * size * size);
    }
    Ok((size, title))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: V3, b: V3, tol: f64) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() <= tol)
    }

    #[test]
    fn curves_round_trip() {
        for s in SPACES {
            for k in 0..=100 {
                let v = 0.02 + 0.96 * k as f64 / 100.0;
                let back = s.curve.encode(s.curve.decode(v));
                assert!((back - v).abs() < 1e-6, "{} at {v}: {back}", s.id);
            }
        }
    }

    #[test]
    fn grey_card_sits_where_the_makers_say() {
        // 18% grey as a 10-bit code value in a video-range file
        let cv = |s: &Space| {
            let v = s.curve.encode(0.18);
            if s.coding == Coding::Code { v * 1023.0 } else { v * 876.0 + 64.0 }
        };
        for (id, want) in [("slog3_sgamut3cine", 420.0), ("slog2_sgamut", 347.0), ("vlog_vgamut", 433.0), ("flog_fgamut", 470.0), ("clog3_cgamut", 351.0), ("clog2_cgamut", 407.0), ("logc3_awg3", 407.0)] {
            let got = cv(space(id).unwrap());
            assert!((got - want).abs() < 1.0, "{id}: {got}");
        }
    }

    #[test]
    fn cube_is_well_formed() {
        let rows = |text: &str| -> Vec<f64> { text.lines().filter(|l| l.starts_with(|c: char| c.is_ascii_digit() || c == '-')).flat_map(|l| l.split_whitespace().map(|x| x.parse::<f64>().unwrap()).collect::<Vec<_>>()).collect() };
        // a LUT to take away stays inside 0..1, whatever reads it
        let text = lut("slog3_sgamut3cine", "aces_rec709", true, true, 5).unwrap();
        assert_eq!(cube_info(&text).unwrap().0, 5);
        assert_eq!(rows(&text).len(), 5 * 5 * 5 * 3);
        assert!(rows(&text).iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(lut("pq", "aces_rec709", true, true, 5).is_err());

        // The pair ffmpeg is given: the first carries on past the clip, and the two
        // together land where the single LUT does.
        let (first, finish) = lut_staged("slog3_sgamut3cine", "aces_rec709", true, true, 5).unwrap();
        assert_eq!(cube_info(&first).unwrap().0, 5);
        assert!(rows(&first).iter().any(|v| *v < 0.0));
        let curve = rows(&finish.unwrap());
        assert_eq!(curve.len(), 65536 * 3);
        assert_eq!((curve[0], curve[curve.len() - 1]), (0.0, 1.0));
        let finished = |v: f64| curve[(v.clamp(0.0, 1.0) * 65535.0).round() as usize * 3];
        for (a, b) in rows(&first).iter().zip(rows(&text)) {
            assert!((finished(*a) - b).abs() < 4e-3, "{a} finishes at {}, the single LUT has {b}", finished(*a));
        }
        // an sRGB screen and another camera space need no second stage
        assert!(lut_staged("slog3_sgamut3cine", "aces_srgb", true, true, 5).unwrap().1.is_none());
        assert!(lut_staged("slog3_sgamut3cine", "logc3_awg3", true, true, 5).unwrap().1.is_none());
    }

    // Reference values below were taken from OpenColorIO 2.4.2 with its built-in
    // studio-config-v2.2.0_aces-v1.3 (see README, "How the colour maths was checked").
    include!("colour_reference.rs");

    #[test]
    fn matches_the_reference_implementation() {
        for (from, to, tol, rows) in REFERENCE {
            let t = Transform::new(space(from).unwrap(), target(to).unwrap(), false, false);
            for (input, want) in rows.iter() {
                let got = t.apply(*input);
                assert!(close(got, *want, *tol), "{from} → {to} at {input:?}: got {got:?}, reference {want:?}");
            }
        }
    }
}

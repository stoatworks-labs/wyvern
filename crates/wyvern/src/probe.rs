//! Metadata analysis: what ffprobe says about a file, boiled down to the fields the
//! rest of the app sorts and checks by, including when the recording really ran.

use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration, Local, NaiveDateTime, NaiveTime, TimeZone};
use serde_json::{json, Value};
use std::path::Path;

pub const VIDEO_EXT: &[&str] = &["mov", "mp4", "m4v", "mxf", "mkv", "ts", "mts", "m2ts", "avi", "webm", "braw", "r3d"];
pub const AUDIO_EXT: &[&str] = &["wav", "bwf", "aif", "aiff", "flac", "mp3", "m4a", "aac", "ogg", "opus", "caf"];

pub fn kind_of(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    if VIDEO_EXT.contains(&ext.as_str()) {
        "video"
    } else if AUDIO_EXT.contains(&ext.as_str()) {
        "audio"
    } else {
        "other"
    }
}

/// What a file is, if it is on a source and is not footage; None for footage and for
/// anything else that should be brought in.
///
/// - A **proxy**: a file in a folder named `Proxy` whose own folder holds the clip it is
///   of (the same name, whatever its ending). DaVinci Resolve writes one beside every
///   file a cloud project is shown, into ingest trees and camera card folders alike,
///   and some cameras write their own the same way. A proxy is not a recording and not
///   a fault, and is never copied, counted or inspected.
/// - A **transfer record**: what a copying tool leaves with a card (`ascmhl` and
///   `Transfer Logs` folders, `.mhl` lists). Wyvern keeps its own checksums.
///
/// A camera's own sidecar beside a clip is neither: it is part of the recording.
pub fn not_footage(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_string_lossy().to_string();
    if name.to_lowercase().ends_with(".mhl") {
        return Some("transfer record");
    }
    if path.parent().into_iter().flat_map(|p| p.components()).any(|c| matches!(c.as_os_str().to_str(), Some("ascmhl") | Some("Transfer Logs"))) {
        return Some("transfer record");
    }
    let dir = path.parent()?;
    if !dir.file_name()?.to_string_lossy().eq_ignore_ascii_case("proxy") {
        return None;
    }
    let stem = Path::new(&name).file_stem()?.to_string_lossy().to_lowercase();
    let of = std::fs::read_dir(dir.parent()?).ok()?.flatten().any(|e| {
        let p = e.path();
        p.is_file() && p.file_stem().map(|s| s.to_string_lossy().to_lowercase() == stem).unwrap_or(false)
    });
    of.then_some("proxy")
}

pub fn ffprobe(path: &Path) -> Result<Value> {
    let out = crate::tool_cmd("ffprobe")?
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(path)
        .output()?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow!(if e.is_empty() { "ffprobe could not read the file".to_string() } else { e }));
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn ratio(v: &Value) -> f64 {
    let t = v.as_str().unwrap_or("");
    match t.split_once('/') {
        Some((a, b)) => {
            let (a, b): (f64, f64) = (a.parse().unwrap_or(0.0), b.parse().unwrap_or(0.0));
            if b != 0.0 { a / b } else { 0.0 }
        }
        None => t.parse().unwrap_or(0.0),
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|x| x.parse().ok()))
}

pub struct Summary {
    pub kind: &'static str,
    pub duration: Option<f64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub fps: Option<f64>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    pub channels: Option<i64>,
    pub timecode: Option<String>,
    pub rec_start: Option<String>,
    pub rec_end: Option<String>,
    /// Trimmed probe kept with the asset: format, per-stream facts, tags.
    pub kept: Value,
}

const FMT: &str = "%Y-%m-%dT%H:%M:%S";

fn tag(raw: &Value, key: &str) -> Option<String> {
    let look = |o: &Value| {
        o.get("tags").and_then(|t| t.as_object()).and_then(|t| {
            t.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).and_then(|(_, v)| v.as_str().map(String::from))
        })
    };
    look(&raw["format"]).or_else(|| raw["streams"].as_array().and_then(|a| a.iter().find_map(look)))
}

pub const TIME_SOURCES: &[(&str, &str)] = &[
    ("auto", "the file's creation time, else the time it was last written less its length"),
    ("creation_time", "the creation time written in the file"),
    ("mtime_end", "the time the file was last written, less its length"),
    ("mtime_start", "the time the file was last written"),
    ("timecode", "the start timecode, as a time of day"),
];

/// When a recording started, by the clock chosen. `tags` is the probe (as ffprobe gave
/// it, or as it was kept): the creation time and timecode are looked for in the
/// format's tags, then each stream's.
fn clock_start(tags: &Value, duration: Option<f64>, mtime: i64, time_source: &str) -> NaiveDateTime {
    let timecode = tag(tags, "timecode");
    let mt: DateTime<Local> = Local.timestamp_opt(mtime, 0).single().unwrap_or_else(Local::now);
    let dur = Duration::milliseconds((duration.unwrap_or(0.0) * 1000.0) as i64);
    let from_creation = || -> Option<NaiveDateTime> {
        let t = tag(tags, "creation_time")?;
        DateTime::parse_from_rfc3339(&t).ok().map(|d| d.with_timezone(&Local).naive_local())
    };
    let from_tc = || -> Option<NaiveDateTime> {
        let tc = timecode.as_ref()?;
        let p: Vec<u32> = tc.split([':', ';']).filter_map(|x| x.parse().ok()).collect();
        if p.len() < 3 {
            return None;
        }
        let t = NaiveTime::from_hms_opt(p[0] % 24, p[1], p[2])?;
        Some((mt - dur).date_naive().and_time(t))
    };
    let mtime_end = (mt - dur).naive_local();
    match time_source {
        "creation_time" => from_creation(),
        "mtime_start" => Some(mt.naive_local()),
        "timecode" => from_tc(),
        "mtime_end" => Some(mtime_end),
        _ => from_creation().or(Some(mtime_end)),
    }
    .unwrap_or(mtime_end)
}

/// The same answer later, from what was kept of the probe with the recording: when it
/// started and ended by the clock chosen, moved by `shift` seconds.
pub fn span(kept: &Value, duration: Option<f64>, mtime: i64, time_source: &str, shift: i64) -> (String, String) {
    // what was kept has the format's tags beside its streams
    let tags = json!({"format": {"tags": kept["tags"]}, "streams": kept["streams"]});
    let start = clock_start(&tags, duration, mtime, time_source) + Duration::seconds(shift);
    let end = start + Duration::milliseconds((duration.unwrap_or(0.0) * 1000.0) as i64);
    (start.format(FMT).to_string(), end.format(FMT).to_string())
}

/// Reduce an ffprobe result. `mtime` is the file's modification time (unix seconds);
/// `time_source` is the show's choice of clock: auto, creation_time, mtime_end,
/// mtime_start or timecode.
pub fn summarise(raw: &Value, mtime: i64, time_source: &str) -> Summary {
    let streams = raw["streams"].as_array().cloned().unwrap_or_default();
    let v = streams.iter().find(|x| {
        x["codec_type"] == "video" && x["disposition"]["attached_pic"].as_i64().unwrap_or(0) == 0
    });
    let a = streams.iter().find(|x| x["codec_type"] == "audio");
    let duration = num(&raw["format"]["duration"]).filter(|d| *d > 0.0);
    let fps = v.map(|x| {
        let r = ratio(&x["avg_frame_rate"]);
        if r > 0.0 { r } else { ratio(&x["r_frame_rate"]) }
    });
    let timecode = tag(raw, "timecode");
    let dur = Duration::milliseconds((duration.unwrap_or(0.0) * 1000.0) as i64);
    let start = Some(clock_start(raw, duration, mtime, time_source));

    let kept = json!({
        "format": raw["format"]["format_long_name"],
        "bit_rate": raw["format"]["bit_rate"],
        "tags": raw["format"]["tags"],
        "streams": streams.iter().map(|x| json!({
            "type": x["codec_type"], "codec": x["codec_name"], "profile": x["profile"],
            "width": x["width"], "height": x["height"], "pix_fmt": x["pix_fmt"],
            "field_order": x["field_order"], "avg_frame_rate": x["avg_frame_rate"],
            "r_frame_rate": x["r_frame_rate"], "duration": x["duration"],
            "sample_rate": x["sample_rate"], "channels": x["channels"],
            "channel_layout": x["channel_layout"], "bit_rate": x["bit_rate"],
            "bits": x["bits_per_raw_sample"], "tags": x["tags"],
            "color_range": x["color_range"], "color_space": x["color_space"],
            "color_transfer": x["color_transfer"], "color_primaries": x["color_primaries"],
            "chroma_location": x["chroma_location"],
        })).collect::<Vec<_>>(),
    });
    Summary {
        kind: if v.is_some() { "video" } else if a.is_some() { "audio" } else { "other" },
        duration,
        width: v.and_then(|x| x["width"].as_i64()),
        height: v.and_then(|x| x["height"].as_i64()),
        fps: fps.filter(|f| *f > 0.0).map(|f| (f * 1000.0).round() / 1000.0),
        vcodec: v.and_then(|x| x["codec_name"].as_str().map(String::from)),
        acodec: a.and_then(|x| x["codec_name"].as_str().map(String::from)),
        channels: a.and_then(|x| x["channels"].as_i64()),
        timecode,
        rec_start: start.map(|t| t.format(FMT).to_string()),
        rec_end: start.map(|t| (t + dur).format(FMT).to_string()),
        kept,
    }
}

pub fn parse_dt(v: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(v, FMT).ok()
}

/// A metadata tag of a recording by name, whatever its case: the file's own first, then
/// each stream's. Works on what was kept of the probe.
pub fn kept_tag(kept: &Value, key: &str) -> Option<String> {
    tag(&json!({"format": {"tags": kept["tags"]}, "streams": kept["streams"]}), key)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What was worked out when a file was first read is worked out the same again
    /// from what was kept of it, for every clock; and a rule's shift moves both ends.
    #[test]
    fn what_is_not_footage() {
        let dir = std::env::temp_dir().join(format!("wyvern-notfootage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for f in ["CLIP/C0001.MP4", "CLIP/C0001M01.XML", "CLIP/Proxy/C0001.mov", "CLIP/Proxy/elsewhere.mov", "Proxy/show reel.mp4", "ascmhl/0001_card.mhl", "Transfer Logs/card.txt", "card.mhl", "PGM/Proxy/RoomA_ (2).mp4", "PGM/RoomA_ (2).mp4"] {
            std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let what = |f: &str| not_footage(&dir.join(f));
        // a proxy beside its clip, in a card folder and in an ingest tree
        assert_eq!((what("CLIP/Proxy/C0001.mov"), what("PGM/Proxy/RoomA_ (2).mp4")), (Some("proxy"), Some("proxy")));
        // a folder that happens to be named Proxy, holding something that is a proxy of nothing here, is footage
        assert_eq!((what("CLIP/Proxy/elsewhere.mov"), what("Proxy/show reel.mp4")), (None, None));
        // the clip and the camera's own sidecar are the recording
        assert_eq!((what("CLIP/C0001.MP4"), what("CLIP/C0001M01.XML"), what("PGM/RoomA_ (2).mp4")), (None, None, None));
        assert_eq!((what("ascmhl/0001_card.mhl"), what("Transfer Logs/card.txt"), what("card.mhl")), (Some("transfer record"), Some("transfer record"), Some("transfer record")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_clock_reads_the_same_from_what_was_kept() {
        let raw = json!({
            "format": {"duration": "1800.04", "format_long_name": "QuickTime / MOV", "tags": {"creation_time": "2026-12-10T10:20:05.000000Z"}},
            "streams": [
                {"codec_type": "video", "codec_name": "h264", "width": 1920, "height": 1080, "avg_frame_rate": "25/1", "tags": {"timecode": "10:19:58:12"}},
                {"codec_type": "audio", "codec_name": "aac", "channels": 2},
            ],
        });
        let mtime = 1_797_000_000;
        for source in TIME_SOURCES.iter().map(|x| x.0) {
            let sm = summarise(&raw, mtime, source);
            let (a, b) = span(&sm.kept, sm.duration, mtime, source, 0);
            assert_eq!((Some(a), Some(b)), (sm.rec_start.clone(), sm.rec_end.clone()), "{source}");
        }
        let sm = summarise(&raw, mtime, "timecode");
        assert_eq!(&sm.rec_start.clone().unwrap()[11..], "10:19:58");
        let (a, b) = span(&sm.kept, sm.duration, mtime, "timecode", -3600);
        assert_eq!((&a[11..], &b[11..]), ("09:19:58", "09:49:58"));
        assert_eq!(kept_tag(&sm.kept, "TimeCode").as_deref(), Some("10:19:58:12"));
        assert_eq!(kept_tag(&sm.kept, "creation_time").as_deref(), Some("2026-12-10T10:20:05.000000Z"));
    }
}

//! A session as an editor's timeline.
//!
//! The programme, the camera and slide recordings, the repaired sound, the voice track
//! and the session's artwork, each on its own track at the time of day it happened, with
//! markers where the talk starts and ends and where inspection found something. One
//! description, written out in the forms editing programs read: CMX 3600 EDLs, Final
//! Cut Pro's FCPXML, the older Final Cut XML that Premiere Pro reads, and the list of
//! clips that the Resolve link places through Resolve's own scripting.

use crate::db::{self, f, i, s};
use crate::render::{cover, Piece};
use crate::{board, finish, graphics, inspect, scheme, storage, talks};
use anyhow::{anyhow, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Media {
    pub path: PathBuf,
    pub name: String,
    /// seconds; 0 for a still
    pub dur: f64,
    pub fps: f64,
    pub w: i64,
    pub h: i64,
    pub channels: i64,
    pub video: bool,
    pub still: bool,
    /// the timecode of its first frame, in seconds
    pub tc: f64,
    /// where it goes in an editor's folder
    pub folder: &'static str,
    /// the recording it is, where it is one
    pub asset_id: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct Clip {
    pub media: usize,
    /// seconds into the file
    pub offset: f64,
    pub len: f64,
    /// seconds from the start of the timeline
    pub at: f64,
}

#[derive(Clone, Debug)]
pub struct Track {
    pub name: String,
    pub video: bool,
    /// a video track whose clips bring their own sound with them
    pub sound: bool,
    /// laid in place but switched off, for the editor to switch on
    pub enabled: bool,
    pub clips: Vec<Clip>,
}

#[derive(Clone, Debug)]
pub struct Marker {
    pub at: f64,
    pub len: f64,
    pub name: String,
    pub note: String,
    /// Blue, Green, Yellow or Red
    pub colour: &'static str,
}

/// A recording as a whole clip of the event: its keywords, and markers at seconds into
/// the file.
#[derive(Clone, Debug)]
pub struct Whole {
    pub media: usize,
    pub keywords: Vec<String>,
    pub markers: Vec<Marker>,
}

#[derive(Clone, Debug)]
pub struct Timeline {
    pub name: String,
    pub fps: f64,
    pub w: i64,
    pub h: i64,
    /// the time of day it starts at, in seconds: its start timecode
    pub start: f64,
    pub seconds: f64,
    pub media: Vec<Media>,
    pub tracks: Vec<Track>,
    pub markers: Vec<Marker>,
}

/// A short value that stands for a longer one: it changes when that does.
pub fn short(v: &str) -> String {
    use sha2::Digest;
    hex::encode(&sha2::Sha256::digest(v.as_bytes())[..6])
}

/// What a timeline is made from, part by part, each as a short value that changes when
/// the part does: the talk's times, every track (which files, the size and time of
/// each, and where each is used), and the findings marked on it. Kept with whatever is
/// made from the timeline, so that a later change shows it as behind.
pub fn made_from(tl: &Timeline) -> Value {
    let mut m = serde_json::Map::new();
    m.insert("times".into(), json!(short(&format!("{:.3} {:.3} {} {}x{}", tl.start, tl.seconds, tl.fps, tl.w, tl.h))));
    for t in &tl.tracks {
        let mut v = format!("{} {} {}", t.video, t.sound, t.enabled);
        for k in &t.clips {
            let md = &tl.media[k.media];
            let on_disk = std::fs::metadata(&md.path).ok().map(|x| format!("{} {}", x.len(), filetime::FileTime::from_last_modification_time(&x).unix_seconds())).unwrap_or_else(|| "gone".into());
            v.push_str(&format!("|{} {on_disk} {:.3} {:.3} {:.3}", md.name, k.offset, k.len, k.at));
        }
        m.insert(format!("track:{}", t.name), json!(short(&v)));
    }
    m.insert("findings".into(), json!(short(&tl.markers.iter().map(|k| format!("{:.2} {:.2} {}", k.at, k.len, k.name)).collect::<Vec<_>>().join("|"))));
    Value::Object(m)
}

/// The parts that are no longer as they were when something was made from them, in
/// words. Nothing when it is not known what it was made from (made before that was kept).
pub fn behind(was: &Value, now: &Value) -> Vec<String> {
    let (Some(a), Some(b)) = (was.as_object(), now.as_object()) else { return Vec::new() };
    let mut keys: Vec<&String> = a.keys().chain(b.keys().filter(|k| !a.contains_key(*k) && k.starts_with("track:"))).collect();
    keys.sort();
    keys.into_iter().filter(|k| a.get(*k) != b.get(*k)).map(|k| match k.as_str() {
        "times" => "the talk's start or end".to_string(),
        "findings" => "what inspection found".to_string(),
        "flashes" => "what is done about black flashes in the slides".to_string(),
        "layout" => "the layout".to_string(),
        other => match (a.contains_key(k), b.contains_key(k)) {
            (true, false) => format!("the {} track (there is none now)", other.trim_start_matches("track:").to_lowercase()),
            (false, true) => format!("the {} track (there was none)", other.trim_start_matches("track:").to_lowercase()),
            _ => format!("the {} track", other.trim_start_matches("track:").to_lowercase()),
        },
    }).collect()
}

fn xml(v: &str) -> String {
    v.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A file as a URL.
pub fn file_url(p: &Path, host: &str) -> String {
    let mut out = format!("file://{host}");
    for b in p.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A whole frame rate and whether it is one of the 1000/1001 ones.
fn timebase(fps: f64) -> (i64, bool) {
    let whole = fps.round() as i64;
    (whole.max(1), (fps - whole as f64).abs() > 0.005)
}

/// HH:MM:SS:FF, counted without dropping frames.
pub fn timecode(frames: i64, fps: f64) -> String {
    let (tb, _) = timebase(fps);
    let fr = frames.max(0);
    format!("{:02}:{:02}:{:02}:{:02}", fr / (tb * 3600), fr / (tb * 60) % 60, fr / tb % 60, fr % tb)
}

impl Timeline {
    pub fn fr(&self, t: f64) -> i64 {
        (t * self.fps).round() as i64
    }

    fn add_media(&mut self, m: Media) -> usize {
        match self.media.iter().position(|x| x.path == m.path) {
            Some(k) => k,
            None => {
                self.media.push(m);
                self.media.len() - 1
            }
        }
    }

    /// The tracks of one kind, with the number each has among them (1 is the lowest).
    fn numbered(&self, video: bool) -> Vec<(usize, &Track)> {
        self.tracks.iter().filter(|t| t.video == video).enumerate().map(|(k, t)| (k + 1, t)).collect()
    }

    /// One track as a CMX 3600 list: where each piece is in its file, and the time of
    /// day it goes at.
    pub fn edl(&self, track: &Track) -> String {
        let mut out = format!("TITLE: {} - {}\r\nFCM: NON-DROP FRAME\r\n\r\n", self.name, track.name);
        for (n, c) in track.clips.iter().enumerate() {
            let m = &self.media[c.media];
            let chans = if !track.video { if m.channels >= 2 { "AA" } else { "A" } } else if track.sound && m.channels >= 2 { "AA/V" } else if track.sound && m.channels == 1 { "A/V" } else { "V" };
            let src = self.fr(m.tc + c.offset);
            let rec = self.fr(self.start) + self.fr(c.at);
            let len = self.fr(c.at + c.len) - self.fr(c.at);
            out.push_str(&format!("{:03}  AX       {:<5} C        {} {} {} {}\r\n* FROM CLIP NAME: {}\r\n* SOURCE FILE: {}\r\n\r\n", n + 1, chans,
                                  timecode(src, self.fps), timecode(src + len, self.fps), timecode(rec, self.fps), timecode(rec + len, self.fps), m.name, m.path.to_string_lossy()));
        }
        out
    }

    /// A time as FCPXML writes one: a whole number of frames, as a fraction of a second.
    fn rt(&self, t: f64) -> String {
        let (tb, ntsc) = timebase(self.fps);
        let n = self.fr(t);
        if ntsc {
            format!("{}/{}s", n * 1001, tb * 1000)
        } else if n % tb == 0 {
            format!("{}s", n / tb)
        } else {
            format!("{n}/{tb}s")
        }
    }

    fn fcp_format_name(w: i64, h: i64, fps: f64) -> Option<String> {
        let rate = match (fps * 100.0).round() as i64 {
            2398 => "2398",
            2400 => "24",
            2500 => "25",
            2997 => "2997",
            3000 => "30",
            5000 => "50",
            5994 => "5994",
            6000 => "60",
            _ => return None,
        };
        match (w, h) {
            (1920, 1080) => Some(format!("FFVideoFormat1080p{rate}")),
            (1280, 720) => Some(format!("FFVideoFormat720p{rate}")),
            (3840, 2160) => Some(format!("FFVideoFormat3840x2160p{rate}")),
            _ => None,
        }
    }

    /// The timeline as Final Cut Pro reads it (FCPXML 1.10). Everything hangs from one
    /// stretch of nothing as long as the timeline, each track in its own lane, so a clip
    /// sits at its time whatever is or is not under it.
    pub fn fcpxml(&self, event: &str) -> String {
        // each recording is a clip of the event too, whole, to be found in the browser apart from the timeline
        let whole: Vec<Whole> = (0..self.media.len()).filter(|&k| !self.media[k].still).map(|k| Whole { media: k, keywords: Vec::new(), markers: Vec::new() }).collect();
        self.fcpxml_with(event, Some(&self.name), &whole, &[])
    }

    /// FCPXML of this timeline's recordings as clips of the event (`whole`), each with its
    /// keywords and its markers (at seconds into the file), and of the timeline itself as a
    /// project named `project` where one is given; `options` are what Final Cut is told
    /// about the import itself (`import-options`: "library location", "copy assets"…).
    pub fn fcpxml_with(&self, event: &str, project: Option<&str>, whole: &[Whole], options: &[(&str, String)]) -> String {
        let mut formats: Vec<(i64, i64, i64)> = Vec::new(); // w, h, fps*1000
        let key = |m: &Media| (m.w, m.h, (m.fps * 1000.0).round() as i64);
        let seq = (self.w, self.h, (self.fps * 1000.0).round() as i64);
        formats.push(seq);
        for m in self.media.iter().filter(|m| m.video && !m.still) {
            if !formats.contains(&key(m)) {
                formats.push(key(m));
            }
        }
        let fid = |k: &(i64, i64, i64)| format!("r{}", formats.iter().position(|x| x == k).unwrap_or(0) + 1);
        let frame_dur = |fps1000: i64| {
            let fps = fps1000 as f64 / 1000.0;
            let (tb, ntsc) = timebase(fps);
            if ntsc { format!("1001/{}s", tb * 1000) } else { format!("1/{tb}s") }
        };
        let mut res = String::new();
        for k in &formats {
            let name = Self::fcp_format_name(k.0, k.1, k.2 as f64 / 1000.0).map(|n| format!(" name=\"{n}\"")).unwrap_or_default();
            res.push_str(&format!("    <format id=\"{}\"{name} frameDuration=\"{}\" width=\"{}\" height=\"{}\"/>\n", fid(k), frame_dur(k.2), k.0, k.1));
        }
        let stills = self.media.iter().any(|m| m.still);
        let still_id = format!("r{}", formats.len() + 1);
        if stills {
            res.push_str(&format!("    <format id=\"{still_id}\" name=\"FFVideoFormatRateUndefined\" width=\"{}\" height=\"{}\"/>\n", self.w, self.h));
        }
        let aid = |k: usize| format!("r{}", formats.len() + 2 + k);
        for (k, m) in self.media.iter().enumerate() {
            let mut at = format!("id=\"{}\" name=\"{}\" start=\"{}\" duration=\"{}\"", aid(k), xml(&m.name), self.rt(m.tc), if m.still { "0s".to_string() } else { self.rt(m.dur) });
            if m.video {
                at.push_str(&format!(" hasVideo=\"1\" format=\"{}\"", if m.still { still_id.clone() } else { fid(&key(m)) }));
            }
            if m.channels > 0 {
                at.push_str(&format!(" hasAudio=\"1\" audioSources=\"1\" audioChannels=\"{}\" audioRate=\"48000\"", m.channels));
            }
            res.push_str(&format!("    <asset {at}>\n      <media-rep kind=\"original-media\" src=\"{}\"/>\n    </asset>\n", xml(&file_url(&m.path, ""))));
        }
        // the gap's own clock starts at an hour, as Final Cut's do
        const GAP: f64 = 3600.0;
        let mut items = String::new();
        let mut lay = |tracks: Vec<(usize, &Track)>, sign: i64| {
            for (n, t) in tracks {
                for c in &t.clips {
                    let m = &self.media[c.media];
                    let common = format!("ref=\"{}\" lane=\"{}\" offset=\"{}\" name=\"{}\" duration=\"{}\"{}", aid(c.media), sign * n as i64, self.rt(GAP + c.at), xml(&m.name), self.rt(c.len), if t.enabled { "" } else { " enabled=\"0\"" });
                    if m.still {
                        items.push_str(&format!("            <video {common} start=\"0s\"/>\n"));
                    } else {
                        let only = if t.video && !t.sound && m.channels > 0 { " srcEnable=\"video\"" } else { "" };
                        let role = if t.video { "" } else { " audioRole=\"dialogue\"" };
                        items.push_str(&format!("            <asset-clip {common} start=\"{}\"{only}{role}/>\n", self.rt(m.tc + c.offset)));
                    }
                }
            }
        };
        lay(self.numbered(true), 1);
        lay(self.numbered(false), -1);
        for mk in &self.markers {
            items.push_str(&format!("            <marker start=\"{}\" duration=\"{}\" value=\"{}\"{}/>\n", self.rt(GAP + mk.at), self.rt(1.0 / self.fps), xml(&mk.name), if mk.note.is_empty() { String::new() } else { format!(" note=\"{}\"", xml(&mk.note)) }));
        }
        let mut clips = String::new();
        for w in whole {
            let m = &self.media[w.media];
            let head = format!("ref=\"{}\" name=\"{}\" start=\"{}\" duration=\"{}\"{}", aid(w.media), xml(&m.name), self.rt(m.tc), self.rt(m.dur), if m.video { "" } else { " audioRole=\"dialogue\"" });
            if w.keywords.is_empty() && w.markers.is_empty() {
                clips.push_str(&format!("      <asset-clip {head}/>\n"));
                continue;
            }
            clips.push_str(&format!("      <asset-clip {head}>\n"));
            // markers before keywords: the order Final Cut's own description asks for; and two
            // markers cannot share a frame (Final Cut keeps one): the later one moves on by one
            let mut marks: Vec<&Marker> = w.markers.iter().collect();
            marks.sort_by(|x, y| x.at.partial_cmp(&y.at).unwrap_or(std::cmp::Ordering::Equal));
            let mut last = -1;
            for mk in marks {
                let mut fr = (((m.tc + mk.at).clamp(m.tc, m.tc + m.dur)) * self.fps).round() as i64;
                if fr <= last {
                    fr = last + 1;
                }
                last = fr;
                let at = fr as f64 / self.fps;
                clips.push_str(&format!("        <marker start=\"{}\" duration=\"{}\" value=\"{}\"{}/>\n", self.rt(at), self.rt(1.0 / self.fps), xml(&mk.name), if mk.note.is_empty() { String::new() } else { format!(" note=\"{}\"", xml(&mk.note)) }));
            }
            if !w.keywords.is_empty() {
                clips.push_str(&format!("        <keyword start=\"{}\" duration=\"{}\" value=\"{}\"/>\n", self.rt(m.tc), self.rt(m.dur), xml(&w.keywords.iter().map(|k| k.replace(',', " ")).collect::<Vec<_>>().join(", "))));
            }
            clips.push_str("      </asset-clip>\n");
        }
        let project = project.map(|name| format!(
            "      <project name=\"{}\">\n        <sequence format=\"r1\" duration=\"{}\" tcStart=\"{}\" tcFormat=\"NDF\" audioLayout=\"stereo\" audioRate=\"48k\">\n          <spine>\n            <gap name=\"Gap\" offset=\"{}\" start=\"{}\" duration=\"{}\">\n{items}            </gap>\n          </spine>\n        </sequence>\n      </project>\n",
            xml(name), self.rt(self.seconds), self.rt(self.start), self.rt(self.start), self.rt(GAP), self.rt(self.seconds))).unwrap_or_default();
        let options = if options.is_empty() { String::new() } else {
            format!("  <import-options>\n{}  </import-options>\n", options.iter().map(|(k, v)| format!("    <option key=\"{}\" value=\"{}\"/>\n", xml(k), xml(v))).collect::<String>())
        };
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE fcpxml>\n<fcpxml version=\"1.10\">\n{options}  <resources>\n{res}  </resources>\n  <library>\n    <event name=\"{}\">\n{clips}{project}    </event>\n  </library>\n</fcpxml>\n", xml(event))
    }

    /// The timeline as the older Final Cut XML (xmeml), which Premiere Pro reads.
    pub fn xmeml(&self) -> String {
        let (tb, ntsc) = timebase(self.fps);
        let rate = format!("<rate><timebase>{tb}</timebase><ntsc>{}</ntsc></rate>", if ntsc { "TRUE" } else { "FALSE" });
        let mut seen: Vec<usize> = Vec::new();
        let mut n = 0;
        let mut file = |k: usize| -> String {
            let m = &self.media[k];
            if seen.contains(&k) {
                return format!("<file id=\"file-{}\"/>", k + 1);
            }
            seen.push(k);
            // a file is described at its own frame rate, whatever the sequence's
            let own = if m.video && !m.still && m.fps > 0.0 { m.fps } else { self.fps };
            let (ftb, fntsc) = timebase(own);
            let frate = format!("<rate><timebase>{ftb}</timebase><ntsc>{}</ntsc></rate>", if fntsc { "TRUE" } else { "FALSE" });
            let count = |t: f64| (t * own).round() as i64;
            let frames = if m.still { count(self.seconds) } else { count(m.dur) };
            let video = if m.video { format!("<video><samplecharacteristics>{frate}<width>{}</width><height>{}</height><pixelaspectratio>square</pixelaspectratio></samplecharacteristics></video>", m.w, m.h) } else { String::new() };
            let audio = if m.channels > 0 { format!("<audio><samplecharacteristics><depth>16</depth><samplerate>48000</samplerate></samplecharacteristics><channelcount>{}</channelcount></audio>", m.channels) } else { String::new() };
            format!("<file id=\"file-{}\"><name>{}</name><pathurl>{}</pathurl>{frate}<duration>{frames}</duration><timecode>{frate}<string>{}</string><frame>{}</frame><displayformat>NDF</displayformat></timecode><media>{video}{audio}</media></file>",
                    k + 1, xml(&m.name), xml(&file_url(&m.path, "localhost")), timecode(count(m.tc), own), count(m.tc))
        };
        let mut item = |t: &Track, c: &Clip, audio_ch: Option<i64>, file: &mut dyn FnMut(usize) -> String| -> String {
            n += 1;
            let m = &self.media[c.media];
            let (a, b) = (self.fr(c.at), self.fr(c.at + c.len));
            let src = self.fr(c.offset);
            let frames = if m.still { self.fr(self.seconds) } else { self.fr(m.dur) };
            let source = audio_ch.map(|ch| format!("<sourcetrack><mediatype>audio</mediatype><trackindex>{ch}</trackindex></sourcetrack>")).unwrap_or_default();
            format!("          <clipitem id=\"clipitem-{n}\"><name>{}</name><enabled>{}</enabled><duration>{frames}</duration>{rate}<start>{a}</start><end>{b}</end><in>{src}</in><out>{}</out>{}{source}</clipitem>\n",
                    xml(&m.name), if t.enabled { "TRUE" } else { "FALSE" }, src + (b - a), file(c.media))
        };
        let mut video = String::new();
        for (_, t) in self.numbered(true) {
            video.push_str(&format!("        <track>\n{}        </track>\n", t.clips.iter().map(|c| item(t, c, None, &mut file)).collect::<String>()));
        }
        // sound: a track a channel, the programme's own first
        let mut audio = String::new();
        let with_sound: Vec<&Track> = self.tracks.iter().filter(|t| (t.video && t.sound) || !t.video).collect();
        for t in with_sound {
            let chans = t.clips.iter().map(|c| self.media[c.media].channels).max().unwrap_or(0).clamp(0, 2);
            for ch in 1..=chans {
                let clips: String = t.clips.iter().filter(|c| self.media[c.media].channels >= ch).map(|c| item(t, c, Some(ch), &mut file)).collect();
                audio.push_str(&format!("        <track>\n{clips}        </track>\n"));
            }
        }
        let markers: String = self.markers.iter().map(|m| format!("    <marker><name>{}</name><comment>{}</comment><in>{}</in><out>-1</out></marker>\n", xml(&m.name), xml(&m.note), self.fr(m.at))).collect();
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xmeml>\n<xmeml version=\"4\">\n  <sequence id=\"sequence-1\">\n    <name>{}</name>\n    <duration>{}</duration>\n    {rate}\n    <timecode>{rate}<string>{}</string><frame>{}</frame><displayformat>NDF</displayformat></timecode>\n    <media>\n      <video>\n        <format><samplecharacteristics>{rate}<width>{}</width><height>{}</height><pixelaspectratio>square</pixelaspectratio></samplecharacteristics></format>\n{video}      </video>\n      <audio>\n{audio}      </audio>\n    </media>\n{markers}  </sequence>\n</xmeml>\n",
            xml(&self.name), self.fr(self.seconds), timecode(self.fr(self.start), self.fps), self.fr(self.start), self.w, self.h
        )
    }

    /// The timeline as plain data: what the Resolve link reads. Places are in frames:
    /// a clip's in its own file's, its place in the timeline's.
    pub fn to_json(&self) -> Value {
        let track = |n: usize, t: &Track| {
            json!({"name": t.name, "index": n, "video": t.video, "sound": t.sound, "enabled": t.enabled, "clips": t.clips.iter().map(|c| {
                let m = &self.media[c.media];
                let src_fps = if m.video && !m.still && m.fps > 0.0 { m.fps } else { self.fps };
                let len = self.fr(c.at + c.len) - self.fr(c.at);
                let first = (c.offset * src_fps).round() as i64;
                json!({"path": m.path.to_string_lossy(), "name": m.name, "still": m.still, "start_frame": first, "end_frame": first + (len as f64 * src_fps / self.fps).round() as i64,
                       "record_frame": self.fr(self.start) + self.fr(c.at), "frames": len, "at": c.at, "offset": c.offset, "seconds": c.len})
            }).collect::<Vec<_>>()})
        };
        json!({
            "name": self.name, "fps": self.fps, "width": self.w, "height": self.h, "start_timecode": timecode(self.fr(self.start), self.fps), "start_frame": self.fr(self.start), "frames": self.fr(self.seconds), "seconds": self.seconds,
            "media": self.media.iter().map(|m| json!({"path": m.path.to_string_lossy(), "name": m.name, "folder": m.folder, "still": m.still, "video": m.video, "channels": m.channels, "asset_id": m.asset_id})).collect::<Vec<_>>(),
            "video": self.numbered(true).into_iter().map(|(n, t)| track(n, t)).collect::<Vec<_>>(),
            "audio": self.numbered(false).into_iter().map(|(n, t)| track(n, t)).collect::<Vec<_>>(),
            "markers": self.markers.iter().map(|m| json!({"frame": self.fr(m.at), "frames": self.fr(m.len).max(1), "name": m.name, "note": m.note, "colour": m.colour})).collect::<Vec<_>>(),
        })
    }
}

/// The folders a file of an editor's folder goes in, and the colours a marker has: a
/// timeline kept by `kept` is read back by `from_kept` to these.
const FOLDERS: [&str; 8] = ["", "1 PROGRAMME", "2 CAMERA", "3 SLIDES", "4 SOUND", "5 GRAPHICS", "6 SLIDE PATCHES", "7 FINISHED"];
const COLOURS: [&str; 4] = ["Blue", "Green", "Yellow", "Red"];

impl Timeline {
    /// All of it, as Wyvern keeps it to make it again later (a timeline made for a hand-off,
    /// sent to Final Cut when that is turned on afterwards). `to_json` is what others read.
    pub fn kept(&self) -> Value {
        let marker = |m: &Marker| json!({"at": m.at, "len": m.len, "name": m.name, "note": m.note, "colour": m.colour});
        json!({
            "name": self.name, "fps": self.fps, "w": self.w, "h": self.h, "start": self.start, "seconds": self.seconds,
            "media": self.media.iter().map(|m| json!({"path": m.path.to_string_lossy(), "name": m.name, "dur": m.dur, "fps": m.fps, "w": m.w, "h": m.h, "channels": m.channels,
                                                      "video": m.video, "still": m.still, "tc": m.tc, "folder": m.folder, "asset_id": m.asset_id})).collect::<Vec<_>>(),
            "tracks": self.tracks.iter().map(|t| json!({"name": t.name, "video": t.video, "sound": t.sound, "enabled": t.enabled,
                                                        "clips": t.clips.iter().map(|c| json!([c.media, c.offset, c.len, c.at])).collect::<Vec<_>>()})).collect::<Vec<_>>(),
            "markers": self.markers.iter().map(marker).collect::<Vec<_>>(),
        })
    }

    pub fn from_kept(v: &Value) -> Option<Timeline> {
        let f = |v: &Value, k: &str| v[k].as_f64();
        let n = |v: &Value, k: &str| v[k].as_i64();
        let b = |v: &Value, k: &str| v[k].as_bool();
        let st = |v: &Value, k: &str| v[k].as_str().map(str::to_string);
        let media = v["media"].as_array()?.iter().map(|m| {
            Some(Media { path: PathBuf::from(m["path"].as_str()?), name: st(m, "name")?, dur: f(m, "dur")?, fps: f(m, "fps")?, w: n(m, "w")?, h: n(m, "h")?, channels: n(m, "channels")?,
                         video: b(m, "video")?, still: b(m, "still")?, tc: f(m, "tc")?, folder: FOLDERS.into_iter().find(|x| Some(*x) == m["folder"].as_str())?, asset_id: n(m, "asset_id") })
        }).collect::<Option<Vec<_>>>()?;
        let tracks = v["tracks"].as_array()?.iter().map(|t| {
            let clips = t["clips"].as_array()?.iter().map(|c| {
                let c = c.as_array()?;
                Some(Clip { media: c.first()?.as_u64()? as usize, offset: c.get(1)?.as_f64()?, len: c.get(2)?.as_f64()?, at: c.get(3)?.as_f64()? })
            }).collect::<Option<Vec<_>>>()?;
            Some(Track { name: st(t, "name")?, video: b(t, "video")?, sound: b(t, "sound")?, enabled: b(t, "enabled")?, clips })
        }).collect::<Option<Vec<_>>>()?;
        if tracks.iter().flat_map(|t| &t.clips).any(|c| c.media >= media.len()) {
            return None;
        }
        let markers = v["markers"].as_array()?.iter().map(|m| {
            Some(Marker { at: f(m, "at")?, len: f(m, "len")?, name: st(m, "name")?, note: st(m, "note")?, colour: COLOURS.into_iter().find(|x| Some(*x) == m["colour"].as_str())? })
        }).collect::<Option<Vec<_>>>()?;
        Some(Timeline { name: st(v, "name")?, fps: f(v, "fps")?, w: n(v, "w")?, h: n(v, "h")?, start: f(v, "start")?, seconds: f(v, "seconds")?, media, tracks, markers })
    }
}

fn tc_seconds(tc: &str, fps: f64) -> f64 {
    let p: Vec<f64> = tc.split([':', ';']).filter_map(|x| x.trim().parse().ok()).collect();
    if p.len() != 4 || fps <= 0.0 {
        return 0.0;
    }
    p[0] * 3600.0 + p[1] * 60.0 + p[2] + p[3] / fps.round().max(1.0)
}

pub fn media_of(asset: &Value, path: &Path, folder: &'static str) -> Media {
    let fps = f(asset, "fps").unwrap_or(0.0);
    Media {
        path: path.to_path_buf(),
        name: s(asset, "file_name"),
        dur: f(asset, "duration").unwrap_or(0.0),
        fps,
        w: i(asset, "width").unwrap_or(0),
        h: i(asset, "height").unwrap_or(0),
        channels: if s(asset, "acodec").is_empty() { 0 } else { i(asset, "channels").unwrap_or(2).max(1) },
        video: s(asset, "kind") == "video",
        still: false,
        tc: tc_seconds(&s(asset, "timecode"), fps),
        folder,
        asset_id: i(asset, "id"),
    }
}

/// The name a session's timeline and folder go by: its start, its space, who speaks.
pub fn name_of(c: &Connection, session: &Value) -> String {
    let space = i(session, "space_id").and_then(|id| db::one(c, "SELECT name, code FROM spaces WHERE id=?", &[json!(id)]).ok().flatten());
    let code = space.as_ref().map(|sp| Some(s(sp, "code")).filter(|v| !v.is_empty()).unwrap_or_else(|| s(sp, "name"))).unwrap_or_default();
    let who = Some(s(session, "speakers")).filter(|v| !v.trim().is_empty()).unwrap_or_else(|| s(session, "title"));
    let clean: String = format!("{} {} {}", s(session, "start_time").replace(':', "").chars().take(4).collect::<String>(), code, who).chars().map(|ch| if "/\\:*?\"<>|".contains(ch) { '-' } else { ch }).collect();
    // cut to length first, its end tidied after: a folder is named this, and one that ends in a full stop or a space does not open on Windows
    crate::scheme::segment(clean.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect::<String>().trim().trim_matches('.'))
}

/// Recordings of a session that ran together with nothing to say which input each is of:
/// only the later of them is on the timeline, and this says so.
pub fn run_together(c: &Connection, show_id: i64, session: &Value) -> Result<Vec<String>> {
    let Some((a, b, _)) = board::window(session) else { return Ok(Vec::new()) };
    let recs = board::recordings(c, show_id)?;
    let mut out = Vec::new();
    for (kind, name) in [("camera", "camera"), ("slides", "slides"), ("audio", "sound")] {
        for (input, own) in crate::inputs::lanes(c, board::of_session(&recs, session, kind), |r| &r.asset)? {
            if input.is_none() && crate::inputs::together(&own.iter().map(|r| (r.start, r.dur)).collect::<Vec<_>>(), a, b) {
                out.push(format!("Several {name} recordings ran at the same time and are in no input map, so the timeline has only the one that started last at any moment. Say what each is under Recording → Input map to have a track for each."));
            }
        }
    }
    Ok(out)
}

/// Build a session's timeline from what the show holds for it.
pub fn for_session(c: &Connection, show: &Value, session: &Value) -> Result<Timeline> {
    let st = finish::settings(show);
    let show_id = i(show, "id").unwrap_or(0);
    let (a, b, found) = board::window(session).ok_or_else(|| anyhow!("the session has no start and end"))?;
    let handle = f(&st["talks"], "handle").unwrap_or(5.0).max(0.0);
    let (t0, t1) = (a - handle, b + handle);
    let recs = board::recordings(c, show_id)?;
    let pgm = board::of_session(&recs, session, "programme");
    let first = pgm.iter().find(|r| r.start < t1 && r.start + r.dur > t0).or(pgm.first());
    let (fps, w, h) = first.map(|r| (f(&r.asset, "fps").unwrap_or(25.0), i(&r.asset, "width").unwrap_or(1920), i(&r.asset, "height").unwrap_or(1080))).unwrap_or((25.0, st["frame"][0].as_i64().unwrap_or(1920), st["frame"][1].as_i64().unwrap_or(1080)));
    let mut tl = Timeline { name: name_of(c, session), fps: if fps > 0.0 { fps } else { 25.0 }, w, h, start: t0, seconds: t1 - t0, media: Vec::new(), tracks: Vec::new(), markers: Vec::new() };
    let names: std::collections::HashMap<String, String> = inspect::catalogue().as_array().into_iter().flatten().map(|ch| (s(ch, "id"), s(ch, "name"))).collect();
    // the programme, with its sound; and the sound made from it
    let mut programme = Track { name: "Programme".into(), video: true, sound: true, enabled: true, clips: Vec::new() };
    let mut repaired = Track { name: "Repaired sound".into(), video: false, sound: true, enabled: true, clips: Vec::new() };
    let mut voice = Track { name: "Voice".into(), video: false, sound: true, enabled: true, clips: Vec::new() };
    let mut at = 0.0;
    // the last clip of repaired sound, where its file runs on past its recording across a break
    let mut runs_on: Option<(usize, f64)> = None;
    for p in cover(&pgm.iter().map(|r| (r.start, r.dur)).collect::<Vec<_>>(), t0, t1) {
        match p {
            Piece::Gap(len) => {
                if let Some((k, extra)) = runs_on.take() {
                    repaired.clips[k].len += len.min(extra);
                }
                at += len
            }
            Piece::Clip { src, offset, len } => {
                runs_on = None;
                let r = pgm[src];
                let Some(path) = storage::readable(c, &r.asset)? else {
                    at += len;
                    continue;
                };
                let k = tl.add_media(media_of(&r.asset, &path, "1 PROGRAMME"));
                programme.clips.push(Clip { media: k, offset, len, at });
                let id = i(&r.asset, "id");
                let fixed = db::one(c, "SELECT detail FROM outputs WHERE kind='soundfix' AND asset_id=? AND status='done'", &[r.asset["id"].clone()])?.map(|o| o["detail"].clone()).unwrap_or(Value::Null);
                let extra = f(&fixed, "extra_tail_s").unwrap_or(0.0);
                for (kind, track, chans) in [("soundfix", &mut repaired, i(&r.asset, "channels").unwrap_or(2)), ("voice", &mut voice, 1)] {
                    if let Some(file) = finish::output_file(c, kind, id, None, "")? {
                        if kind == "soundfix" && extra > 0.0 && offset + len >= r.dur - 0.05 {
                            runs_on = Some((track.clips.len(), extra));
                        }
                        let k = tl.add_media(Media { name: file.file_name().unwrap_or_default().to_string_lossy().to_string(), path: file, dur: r.dur + if kind == "soundfix" { extra } else { 0.0 }, fps: 0.0, w: 0, h: 0, channels: chans.max(1), video: false, still: false, tc: 0.0, folder: "4 SOUND", asset_id: None });
                        track.clips.push(Clip { media: k, offset, len, at });
                    }
                }
                // what was found in it, and what was filled
                for e in db::q(c, "SELECT check_id, start, end, confidence, detail FROM events WHERE asset_id=? AND confidence<>'low' ORDER BY start", &[r.asset["id"].clone()])? {
                    let (es, ee) = (f(&e, "start").unwrap_or(0.0), f(&e, "end").unwrap_or(0.0));
                    if ee < offset || es > offset + len {
                        continue;
                    }
                    let check = s(&e, "check_id");
                    let win = s(&e["detail"], "window");
                    tl.markers.push(Marker { at: at + (es - offset).max(0.0), len: (ee - es).max(0.0), name: names.get(&check).cloned().unwrap_or(check), colour: if s(&e, "confidence") == "high" { "Red" } else { "Yellow" },
                                             note: format!("{:.2} s{}; {} confidence", ee - es, if win.is_empty() { String::new() } else { format!(", in the {win} box") }, s(&e, "confidence")) });
                }
                // where the repaired sound is the camera's
                for l in fixed["camera"].as_array().into_iter().flatten() {
                    let (es, secs) = (f(l, "at").unwrap_or(0.0), f(l, "seconds").unwrap_or(0.0));
                    if es + secs <= offset || es >= offset + len + extra {
                        continue;
                    }
                    let (a, z) = (es.max(offset), (es + secs).min(offset + len + extra));
                    let what = match s(l, "kind").as_str() {
                        "too quiet" => "Sound replaced: the camera's",
                        "break" => "Break in the recording: sound from the camera",
                        _ => "Dead sound filled from the camera",
                    };
                    tl.markers.push(Marker { at: at + a - offset, len: z - a, name: what.into(), colour: "Yellow",
                                             note: format!("{:.1} s on the repaired sound track are the sound of {} at {:+.1} dB", z - a, s(l, "camera"), f(l, "gain_db").unwrap_or(0.0)) });
                }
                {
                    let o = json!({"detail": fixed});
                    for hole in o["detail"]["patched"].as_array().into_iter().flatten() {
                        let (es, ms) = (f(hole, "at").unwrap_or(0.0), f(hole, "ms").unwrap_or(0.0));
                        if es >= offset && es <= offset + len {
                            tl.markers.push(Marker { at: at + es - offset, len: ms / 1000.0, name: "Dropout filled".into(), note: format!("{ms:.1} ms of silence in the programme sound, filled in the repaired sound"), colour: "Blue" });
                        }
                    }
                }
                at += len;
            }
        }
    }
    tl.tracks.push(programme);
    // the camera and the slides, in place but off: the programme already shows them; and the sound
    // recorded apart from the programme (the desk's own), in place but off: the programme already carries the mix
    let mut sounds = Vec::new();
    for (kind, name, folder) in [("camera", "Camera", "2 CAMERA"), ("slides", "Slides", "3 SLIDES"), ("audio", "Sound", "4 SOUND")] {
        // the inputs of an ISO recorder run together: a track each, by what the input map calls them
        for (input, own) in crate::inputs::lanes(c, board::of_session(&recs, session, kind), |r| &r.asset)? {
            let called = input.as_ref().map(|x| scheme::clean(&crate::inputs::label(x)).chars().take(40).collect::<String>());
            let video = kind != "audio";
            let name = match &called {
                Some(l) if !l.eq_ignore_ascii_case(name) => format!("{name} - {l}"),
                None if tl.tracks.iter().chain(&sounds).any(|t: &Track| t.name == name) => format!("{name} - no input"),
                _ => name.to_string(),
            };
            let mut track = Track { name, video, sound: !video, enabled: false, clips: Vec::new() };
            let mut at = 0.0;
            for p in cover(&own.iter().map(|r| (r.start, r.dur)).collect::<Vec<_>>(), t0, t1) {
                match p {
                    Piece::Gap(len) => at += len,
                    Piece::Clip { src, offset, len } => {
                        if let Some(path) = storage::readable(c, &own[src].asset)? {
                            let mut m = media_of(&own[src].asset, &path, folder);
                            // two cameras each have a C0001: they go in one folder, so the later says whose it is
                            if let Some(l) = called.as_ref().filter(|_| tl.media.iter().any(|x| x.folder == folder && x.path != m.path && x.name.eq_ignore_ascii_case(&m.name))) {
                                m.name = format!("{l} - {}", m.name);
                            }
                            let k = tl.add_media(m);
                            track.clips.push(Clip { media: k, offset, len, at });
                        }
                        at += len;
                    }
                }
            }
            if track.clips.is_empty() {
                continue;
            }
            if video {
                tl.tracks.push(track);
            } else {
                sounds.push(track);
            }
        }
    }
    if let Some(g) = graphics::for_session(c, show_id, session, "overlay")?.filter(|g| !g["duration"].is_number()) {
        let k = tl.add_media(Media { path: PathBuf::from(s(&g, "path")), name: s(&g, "name"), dur: 0.0, fps: tl.fps, w: i(&g, "width").unwrap_or(w), h: i(&g, "height").unwrap_or(h), channels: 0, video: true, still: true, tc: 0.0, folder: "5 GRAPHICS", asset_id: None });
        tl.tracks.push(Track { name: "Overlay".into(), video: true, sound: false, enabled: false, clips: vec![Clip { media: k, offset: 0.0, len: tl.seconds, at: 0.0 }] });
    }
    for t in [repaired, voice].into_iter().chain(sounds) {
        if !t.clips.is_empty() {
            tl.tracks.push(t);
        }
    }
    if found {
        tl.markers.push(Marker { at: handle, len: 0.0, name: "Talk starts".into(), note: talks::hms(a.round() as i64), colour: "Green" });
        tl.markers.push(Marker { at: tl.seconds - handle, len: 0.0, name: "Talk ends".into(), note: talks::hms(b.round() as i64), colour: "Green" });
    }
    tl.markers.sort_by(|x, y| x.at.partial_cmp(&y.at).unwrap_or(std::cmp::Ordering::Equal));
    // two markers cannot share a frame: the later one moves on by one
    let mut last = -1;
    let fps = tl.fps;
    for m in tl.markers.iter_mut() {
        let mut fr = (m.at * fps).round() as i64;
        if fr <= last {
            fr = last + 1;
            m.at = fr as f64 / fps;
        }
        last = fr;
    }
    Ok(tl)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// What was made from a timeline is behind when its times, a file of it, where a file is used or a finding
    /// has changed, and says which.
    #[test]
    fn what_changed_since_is_told() {
        let dir = std::env::temp_dir().join(format!("wyvern-madefrom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut tl = sample();
        tl.media[3].path = dir.join("voice.wav");
        std::fs::write(&tl.media[3].path, b"one").unwrap();
        let was = made_from(&tl);
        assert_eq!(behind(&was, &made_from(&tl)), Vec::<String>::new());
        // the voice track is made again, the same length
        std::fs::write(&tl.media[3].path, b"two").unwrap();
        filetime::set_file_mtime(&tl.media[3].path, filetime::FileTime::from_unix_time(1_800_000_000, 0)).unwrap();
        assert_eq!(behind(&was, &made_from(&tl)), vec!["the voice track"]);
        // the start is set by hand, a finding goes, the camera is placed again, a slide recording turns up
        tl.start += 12.0;
        tl.markers.pop();
        tl.tracks[1].clips[0].offset += 0.04;
        tl.tracks.push(Track { name: "Slides".into(), video: true, sound: false, enabled: false, clips: vec![Clip { media: 2, offset: 0.0, len: 10.0, at: 0.0 }] });
        assert_eq!(behind(&was, &made_from(&tl)), vec!["what inspection found", "the talk's start or end", "the camera track", "the slides track (there was none)", "the voice track"]);
        // parts that only some things are made from are compared where they were kept
        let mut with = was.clone();
        with["layout"] = json!("aaaa");
        let mut now = was.clone();
        now["layout"] = json!("bbbb");
        assert_eq!(behind(&with, &now), vec!["the layout"]);
        assert_eq!(behind(&was, &now), Vec::<String>::new());
        // made before this was kept: not known, so nothing is said
        assert_eq!(behind(&Value::Null, &now), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    pub fn sample() -> Timeline {
        let media = |name: &str, dur: f64, video: bool, channels: i64, still: bool, folder: &'static str| Media {
            path: PathBuf::from(format!("/Volumes/Show & Tell/{folder}/{name}")), name: name.into(), dur, fps: if !video || still { 0.0 } else if folder == "2 CAMERA" { 50.0 } else { 25.0 }, w: if video { 1920 } else { 0 }, h: if video { 1080 } else { 0 }, channels, video, still, tc: 0.0, folder, asset_id: None,
        };
        Timeline {
            name: "1020 BC Gil <Tarrant>".into(),
            fps: 25.0,
            w: 1920,
            h: 1080,
            start: 37215.0,
            seconds: 600.0,
            media: vec![media("RoomBC_.mp4", 3600.0, true, 2, false, "1 PROGRAMME"), media("RoomBC_ (2).mp4", 1800.0, true, 2, false, "1 PROGRAMME"), media("ROOMBC0001.MP4", 2400.0, true, 2, false, "2 CAMERA"),
                        media("RoomBC_ voice.wav", 3600.0, false, 1, false, "4 SOUND"), media("overlay.png", 0.0, true, 0, true, "5 GRAPHICS")],
            tracks: vec![
                Track { name: "Programme".into(), video: true, sound: true, enabled: true, clips: vec![Clip { media: 0, offset: 3200.0, len: 400.0, at: 0.0 }, Clip { media: 1, offset: 0.0, len: 198.0, at: 402.0 }] },
                Track { name: "Camera".into(), video: true, sound: false, enabled: false, clips: vec![Clip { media: 2, offset: 210.04, len: 600.0, at: 0.0 }] },
                Track { name: "Overlay".into(), video: true, sound: false, enabled: false, clips: vec![Clip { media: 4, offset: 0.0, len: 600.0, at: 0.0 }] },
                Track { name: "Voice".into(), video: false, sound: true, enabled: true, clips: vec![Clip { media: 3, offset: 3200.0, len: 400.0, at: 0.0 }] },
            ],
            markers: vec![Marker { at: 5.0, len: 0.0, name: "Talk starts".into(), note: "10:20:20".into(), colour: "Green" }, Marker { at: 120.48, len: 0.12, name: "A box of the programme drops to black".into(), note: "0.12 s, in the slides box".into(), colour: "Red" }],
        }
    }

    #[test]
    fn a_list_of_cuts_is_written_at_the_time_of_day() {
        let tl = sample();
        let edl = tl.edl(&tl.tracks[0]);
        let lines: Vec<&str> = edl.lines().collect();
        assert_eq!(lines[0], "TITLE: 1020 BC Gil <Tarrant> - Programme");
        assert_eq!(lines[1], "FCM: NON-DROP FRAME");
        // 3200 s into the file for 400 s, at 10:20:15; then the next file from its start, two seconds on
        assert_eq!(lines[3], "001  AX       AA/V  C        00:53:20:00 01:00:00:00 10:20:15:00 10:26:55:00");
        assert_eq!(lines[4], "* FROM CLIP NAME: RoomBC_.mp4");
        assert_eq!(lines[7], "002  AX       AA/V  C        00:00:00:00 00:03:18:00 10:26:57:00 10:30:15:00");
        let cam = tl.edl(&tl.tracks[1]);
        assert!(cam.contains("001  AX       V     C        00:03:30:01 00:13:30:01 10:20:15:00 10:30:15:00"), "{cam}");
        let voice = tl.edl(&tl.tracks[3]);
        assert!(voice.contains("001  AX       A     C        00:53:20:00 01:00:00:00 10:20:15:00 10:26:55:00"), "{voice}");
        assert_eq!(timecode(25 * 3600 * 10 + 7, 25.0), "10:00:00:07");
        assert_eq!(timecode(30 * 61 + 29, 29.97), "00:01:01:29");
    }

    #[test]
    fn final_cut_reads_it() {
        let tl = sample();
        let x = tl.fcpxml("Example Show 2026");
        let doc = roxmltree::Document::parse_with_options(&x, roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() }).unwrap();
        let all = |tag: &str| doc.descendants().filter(|n| n.has_tag_name(tag)).count();
        // three shapes of picture: the timeline's and the programme's, the camera's at 50 frames a second, and a still's
        // and each recording a clip of the event besides, whole: the still is not one
        assert_eq!((all("format"), all("asset"), all("asset-clip"), all("video"), all("marker")), (3, 5, 4 + 4, 1, 2));
        let event = doc.descendants().find(|n| n.has_tag_name("event")).unwrap();
        let whole: Vec<_> = event.children().filter(|n| n.has_tag_name("asset-clip")).map(|n| (n.attribute("name").unwrap(), n.attribute("duration").unwrap())).collect();
        assert_eq!(whole, vec![("RoomBC_.mp4", "3600s"), ("RoomBC_ (2).mp4", "1800s"), ("ROOMBC0001.MP4", "2400s"), ("RoomBC_ voice.wav", "3600s")]);
        let in_gap = |name: &str| doc.descendants().find(|n| n.attribute("name") == Some(name) && n.has_tag_name("asset-clip") && n.parent().map(|p| p.has_tag_name("gap")).unwrap_or(false)).unwrap();
        let seq = doc.descendants().find(|n| n.has_tag_name("sequence")).unwrap();
        assert_eq!((seq.attribute("tcStart"), seq.attribute("duration")), (Some("37215s"), Some("600s")));
        // the camera, off, a frame past 210 s into its file; its own sound not used
        let cam = in_gap("ROOMBC0001.MP4");
        assert_eq!((cam.attribute("lane"), cam.attribute("offset"), cam.attribute("start"), cam.attribute("enabled"), cam.attribute("srcEnable")), (Some("2"), Some("3600s"), Some("5251/25s"), Some("0"), Some("video")));
        let voice = in_gap("RoomBC_ voice.wav");
        assert_eq!((voice.attribute("lane"), voice.attribute("start")), (Some("-1"), Some("3200s")));
        assert!(x.contains("src=\"file:///Volumes/Show%20%26%20Tell/1%20PROGRAMME/RoomBC_.mp4\""), "{x}");
        assert!(x.contains("project name=\"1020 BC Gil &lt;Tarrant&gt;\""));
        // against Final Cut Pro's own description of the format, where it is installed
        let dtd = std::fs::read_dir("/Applications").ok().into_iter().flatten().flatten().map(|e| e.path().join("Contents/Frameworks/Interchange.framework/Versions/A/Resources/FCPXMLv1_10.dtd")).find(|p| p.is_file());
        let (Some(dtd), Some(lint)) = (dtd, crate::tool("xmllint")) else {
            eprintln!("Final Cut Pro or xmllint is not here: not checked against its own format");
            return;
        };
        let file = std::env::temp_dir().join(format!("wyvern-fcpxml-{}.fcpxml", std::process::id()));
        std::fs::write(&file, &x).unwrap();
        let out = crate::cmd(lint).arg("--noout").arg("--dtdvalid").arg(&dtd).arg(&file).output().unwrap();
        let _ = std::fs::remove_file(&file);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn premiere_reads_it() {
        let tl = sample();
        let x = tl.xmeml();
        let doc = roxmltree::Document::parse_with_options(&x, roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() }).unwrap();
        let video = doc.descendants().find(|n| n.has_tag_name("video") && n.parent().map(|p| p.has_tag_name("media") && p.parent().map(|q| q.has_tag_name("sequence")).unwrap_or(false)).unwrap_or(false)).unwrap();
        let tracks: Vec<_> = video.children().filter(|n| n.has_tag_name("track")).collect();
        assert_eq!(tracks.len(), 3);
        let text = |n: roxmltree::Node, tag: &str| n.children().find(|c| c.has_tag_name(tag)).and_then(|c| c.text()).unwrap_or("").to_string();
        let second = tracks[0].children().filter(|n| n.has_tag_name("clipitem")).nth(1).unwrap();
        assert_eq!((text(second, "start"), text(second, "end"), text(second, "in"), text(second, "out")), ("10050".into(), "15000".into(), "0".into(), "4950".into()));
        let cam = tracks[1].children().find(|n| n.has_tag_name("clipitem")).unwrap();
        assert_eq!((text(cam, "enabled"), text(cam, "in")), ("FALSE".into(), "5251".into()));
        // the camera's file is described at its own 50 frames a second, 40 minutes long; the clip of it in the sequence's 25
        assert!(x.contains("<pathurl>file://localhost/Volumes/Show%20%26%20Tell/2%20CAMERA/ROOMBC0001.MP4</pathurl><rate><timebase>50</timebase><ntsc>FALSE</ntsc></rate><duration>120000</duration>"), "{x}");
        // sound: the programme's two channels, then the voice's one
        let audio = doc.descendants().find(|n| n.has_tag_name("audio") && n.parent().map(|p| p.has_tag_name("media") && p.parent().map(|q| q.has_tag_name("sequence")).unwrap_or(false)).unwrap_or(false)).unwrap();
        assert_eq!(audio.children().filter(|n| n.has_tag_name("track")).count(), 3);
        // a file is described once, and pointed at after that
        assert_eq!(x.matches("<pathurl>file://localhost/Volumes/Show%20%26%20Tell/1%20PROGRAMME/RoomBC_.mp4</pathurl>").count(), 1);
        assert!(x.matches("<file id=\"file-1\"/>").count() == 2, "{}", x.matches("<file id=\"file-1\"/>").count());
        assert!(x.contains("<string>10:20:15:00</string><frame>930375</frame>"));
        assert_eq!(doc.descendants().filter(|n| n.has_tag_name("marker")).count(), 2);
    }

    #[test]
    fn resolve_is_told_where_each_clip_goes() {
        let tl = sample();
        let j = tl.to_json();
        assert_eq!((j["start_timecode"].as_str(), j["start_frame"].as_i64(), j["frames"].as_i64()), (Some("10:20:15:00"), Some(930375), Some(15000)));
        assert_eq!((j["video"].as_array().unwrap().len(), j["audio"].as_array().unwrap().len()), (3, 1));
        let c = &j["video"][0]["clips"][1];
        assert_eq!((c["start_frame"].as_i64(), c["end_frame"].as_i64(), c["record_frame"].as_i64()), (Some(0), Some(4950), Some(930375 + 10050)));
        assert_eq!((j["video"][1]["enabled"].as_bool(), j["video"][1]["index"].as_i64()), (Some(false), Some(2)));
        // the camera's place in its own file is in its own frames: 50 a second
        let cam = &j["video"][1]["clips"][0];
        assert_eq!((cam["start_frame"].as_i64(), cam["end_frame"].as_i64(), cam["frames"].as_i64()), (Some(10502), Some(40502), Some(15000)));
        assert_eq!(j["markers"][1]["frame"].as_i64(), Some(3012));
    }
}

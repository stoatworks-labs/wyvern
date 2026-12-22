//! HyperDeck disk recorders over Blackmagic's Ethernet Protocol: lines of text on TCP
//! port 9993, a numbered answer to each. Only what setting one up needs: what it is,
//! what it is doing, its disks, the prefix it names recordings with, start and stop.
//! A connection is opened for each thing asked and closed after it, so a deck that
//! takes few clients is not held.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(3);

struct Answer {
    code: u16,
    text: String,
    fields: HashMap<String, String>,
}

struct Deck {
    r: BufReader<TcpStream>,
    model: String,
}

impl Deck {
    fn open(addr: SocketAddr) -> Result<Deck> {
        let t = TcpStream::connect_timeout(&addr, WAIT).map_err(|e| anyhow!("no HyperDeck answers at {addr}: {e}"))?;
        t.set_read_timeout(Some(WAIT))?;
        t.set_write_timeout(Some(WAIT))?;
        let mut d = Deck { r: BufReader::new(t), model: String::new() };
        let hello = d.answer()?;
        match hello.code {
            500 => d.model = hello.fields.get("model").cloned().unwrap_or_default(),
            120 => bail!("the HyperDeck has as many connections as it takes: close another program that is using it"),
            c => bail!("what answers at {addr} is not a HyperDeck (it said {c} {})", hello.text),
        }
        Ok(d)
    }

    fn line(&mut self) -> Result<String> {
        let mut b = Vec::new();
        // bounded: something else on this port may never end a line
        let n = self.r.by_ref().take(8192).read_until(b'\n', &mut b).map_err(|e| anyhow!("the HyperDeck stopped answering: {e}"))?;
        if n == 0 {
            bail!("the HyperDeck closed the connection");
        }
        Ok(String::from_utf8_lossy(&b).trim_end_matches(['\r', '\n']).to_string())
    }

    fn answer(&mut self) -> Result<Answer> {
        let until = Instant::now() + WAIT;
        loop {
            if Instant::now() > until {
                bail!("the HyperDeck did not answer in a way Wyvern knows");
            }
            let l = self.line()?;
            let Some((code, text)) = l.split_once(' ').and_then(|(c, t)| Some((c.parse::<u16>().ok()?, t))) else { continue };
            let mut fields = HashMap::new();
            if text.ends_with(':') {
                loop {
                    let l = self.line()?;
                    if l.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = l.split_once(':') {
                        fields.insert(k.trim().to_lowercase(), v.trim().to_string());
                    }
                }
            }
            return Ok(Answer { code, text: text.trim_end_matches(':').to_string(), fields });
        }
    }

    /// Ask one thing. What the deck says on its own account (5xx) is passed over.
    fn ask(&mut self, what: &str) -> Result<Answer> {
        self.r.get_mut().write_all(format!("{what}\n").as_bytes())?;
        loop {
            let a = self.answer()?;
            match a.code {
                500..=599 => continue,
                111 => bail!("remote control is switched off on the HyperDeck: turn it on there (REM, or Remote in its menu)"),
                100..=199 => bail!("the HyperDeck refused: {}", a.text),
                _ => return Ok(a),
            }
        }
    }
}

impl Drop for Deck {
    fn drop(&mut self) {
        let _ = self.r.get_mut().write_all(b"quit\n");
    }
}

fn state(d: &mut Deck) -> Result<Value> {
    let info = d.ask("device info").map(|a| a.fields).unwrap_or_default();
    let conf = d.ask("configuration")?.fields;
    let doing = d.ask("transport info")?.fields;
    let slots = info.get("slot count").and_then(|n| n.parse::<u32>().ok()).unwrap_or(0).min(8);
    let mut media = Vec::new();
    let asks: Vec<String> = if slots == 0 { vec!["slot info".into()] } else { (1..=slots).map(|n| format!("slot info: slot id: {n}")).collect() };
    for q in asks {
        // a slot that cannot be asked about is one with nothing to say
        let Ok(a) = d.ask(&q) else { continue };
        let get = |k: &str| a.fields.get(k).cloned().unwrap_or_default();
        if get("status") == "empty" {
            continue;
        }
        media.push(json!({"slot": get("slot id"), "name": get("volume name"), "status": get("status"),
                          "ready": get("status") == "mounted", "seconds": get("recording time").parse::<i64>().ok()}));
    }
    let model = info.get("model").cloned().filter(|m| !m.is_empty()).unwrap_or_else(|| d.model.clone());
    Ok(json!({
        "model": model, "software": info.get("software version"),
        "name": conf.get("record prefix"),
        "recording": doing.get("status").map(|x| x == "record").unwrap_or(false),
        "media": media,
        "input": doing.get("input video format").filter(|x| !x.is_empty() && *x != "none"),
    }))
}

pub fn read(addr: SocketAddr) -> Result<Value> {
    state(&mut Deck::open(addr)?)
}

/// Set what recordings are named from here on, and read it back.
pub fn set_name(addr: SocketAddr, name: &str) -> Result<Value> {
    let mut d = Deck::open(addr)?;
    let now = state(&mut d)?;
    if now["recording"] == json!(true) {
        bail!("it is recording: its name is not changed until it stops");
    }
    if now["name"].is_null() {
        bail!("this HyperDeck's software has no recording prefix to set: update it, or name its recordings on the deck");
    }
    d.ask(&format!("configuration: record prefix: {name}"))?;
    let after = state(&mut d)?;
    if after["name"] != json!(name) {
        bail!("the HyperDeck took the name but still says {}", after["name"]);
    }
    Ok(after)
}

pub fn record(addr: SocketAddr, on: bool) -> Result<Value> {
    let mut d = Deck::open(addr)?;
    let is = state(&mut d)?["recording"] == json!(true);
    if is != on {
        d.ask(if on { "record" } else { "stop" })?;
    }
    // a deck answers before it has got going
    let until = Instant::now() + WAIT;
    loop {
        let now = state(&mut d)?;
        if (now["recording"] == json!(true)) == on {
            return Ok(now);
        }
        if Instant::now() > until {
            bail!("the HyperDeck was told to {} and has not", if on { "record" } else { "stop" });
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
pub mod fake {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub struct Fake {
        pub prefix: Option<String>,
        pub recording: bool,
        pub remote_off: bool,
        pub full: bool,
        pub said: Vec<String>,
    }

    /// A HyperDeck that answers as the protocol document says one does.
    pub fn start(f: Fake) -> (SocketAddr, Arc<Mutex<Fake>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (at, f) = (l.local_addr().unwrap(), Arc::new(Mutex::new(f)));
        let g = f.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let mut w = c.try_clone().unwrap();
                if g.lock().unwrap().full {
                    let _ = w.write_all(b"120 connection failed\r\n");
                    continue;
                }
                let _ = w.write_all(b"500 connection info:\r\nprotocol version: 1.12\r\nmodel: HyperDeck Studio HD Mini\r\n\r\n");
                for line in BufReader::new(c).lines().map_while(Result::ok) {
                    let mut f = g.lock().unwrap();
                    f.said.push(line.clone());
                    let rec = if f.recording { "record" } else { "stopped" };
                    let out = if line == "device info" {
                        "204 device info:\r\nprotocol version: 1.12\r\nmodel: HyperDeck Studio HD Mini\r\nslot count: 2\r\nsoftware version: 8.5\r\n\r\n".to_string()
                    } else if line == "configuration" {
                        let p = f.prefix.as_ref().map(|p| format!("record prefix: {p}\r\n")).unwrap_or_default();
                        // something said unasked, in front of the answer
                        format!("508 transport info:\r\nstatus: {rec}\r\n\r\n211 configuration:\r\naudio input: embedded\r\n{p}append timestamp: false\r\n\r\n")
                    } else if line == "transport info" {
                        format!("208 transport info:\r\nstatus: {rec}\r\nslot id: 1\r\ninput video format: 1080p25\r\n\r\n")
                    } else if line == "slot info: slot id: 1" {
                        "202 slot info:\r\nslot id: 1\r\nstatus: mounted\r\nvolume name: SSD A\r\nrecording time: 5400\r\n\r\n".into()
                    } else if line == "slot info: slot id: 2" {
                        "202 slot info:\r\nslot id: 2\r\nstatus: empty\r\n\r\n".into()
                    } else if f.remote_off {
                        "111 remote control disabled\r\n".into()
                    } else if let Some(p) = line.strip_prefix("configuration: record prefix: ") {
                        f.prefix = Some(p.into());
                        "200 ok\r\n".into()
                    } else if line == "record" || line == "stop" {
                        f.recording = line == "record";
                        "200 ok\r\n".into()
                    } else if line == "quit" {
                        break;
                    } else {
                        "100 syntax error\r\n".into()
                    };
                    drop(f);
                    let _ = w.write_all(out.as_bytes());
                }
            }
        });
        (at, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deck_is_read_named_and_run() {
        let (at, f) = fake::start(fake::Fake { prefix: Some("HyperDeck".into()), ..Default::default() });
        let now = read(at).unwrap();
        assert_eq!((now["model"].as_str(), now["name"].as_str(), now["recording"].as_bool(), now["input"].as_str()), (Some("HyperDeck Studio HD Mini"), Some("HyperDeck"), Some(false), Some("1080p25")));
        assert_eq!(now["media"], json!([{"slot": "1", "name": "SSD A", "status": "mounted", "ready": true, "seconds": 5400}]));
        assert_eq!(set_name(at, "MAIN_HD1").unwrap()["name"], json!("MAIN_HD1"));
        assert_eq!(record(at, true).unwrap()["recording"], json!(true));
        // not renamed under a recording
        assert!(set_name(at, "OTHER").unwrap_err().to_string().contains("recording"));
        assert_eq!(f.lock().unwrap().prefix.as_deref(), Some("MAIN_HD1"));
        assert_eq!(record(at, false).unwrap()["recording"], json!(false));
        // told to stop when it is not recording: nothing is sent that would stop a playback
        let before = f.lock().unwrap().said.iter().filter(|l| *l == "stop").count();
        record(at, false).unwrap();
        assert_eq!(f.lock().unwrap().said.iter().filter(|l| *l == "stop").count(), before);
    }

    #[test]
    fn a_deck_that_will_not_says_why() {
        let why = |f: fake::Fake| set_name(fake::start(f).0, "X").unwrap_err().to_string();
        assert!(why(fake::Fake { prefix: Some("A".into()), remote_off: true, ..Default::default() }).contains("remote control is switched off"));
        assert!(why(fake::Fake::default()).contains("no recording prefix"));
        assert!(why(fake::Fake { full: true, ..Default::default() }).contains("as many connections"));
        let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        assert!(read(gone).unwrap_err().to_string().contains("no HyperDeck answers"));
    }
}

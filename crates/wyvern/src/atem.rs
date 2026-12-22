//! ATEM switchers that record (the Mini Pro and Extreme ISO families, and others), over
//! the UDP protocol their own software uses, port 9910. Only what setting one up needs:
//! the recording's file name, its disks, and start and stop. A switcher takes few
//! clients, so each thing asked opens a session and gives it back.
//!
//! A datagram is a 12-byte header (flags and length, session, the last packet had, the
//! packet to send again from, zero, this packet's number) and a run of commands, each a
//! length, two zero bytes, a four-letter name and its body. On connecting, a switcher
//! sends everything it knows, ending with `InCm`.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const REL: u8 = 1;
const SYN: u8 = 2;
const RETX: u8 = 4;
const REQ: u8 = 8;
const ACK: u8 = 16;
const IDS: u16 = 0x8000;

fn u16at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map(|x| u16::from_be_bytes([x[0], x[1]])).unwrap_or(0)
}
fn u32at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]])).unwrap_or(0)
}
fn text(b: &[u8], at: usize, len: usize) -> String {
    let b = b.get(at..(at + len).min(b.len())).unwrap_or(&[]);
    String::from_utf8_lossy(&b[..b.iter().position(|x| *x == 0).unwrap_or(b.len())]).to_string()
}

fn datagram(flags: u8, session: u16, ack: u16, id: u16, body: &[u8]) -> Vec<u8> {
    let mut d = Vec::with_capacity(12 + body.len());
    d.extend((((flags as u16) << 11) | (12 + body.len()) as u16).to_be_bytes());
    d.extend(session.to_be_bytes());
    d.extend(ack.to_be_bytes());
    d.extend([0; 4]);
    d.extend(id.to_be_bytes());
    d.extend(body);
    d
}

fn command(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut c = ((8 + body.len()) as u16).to_be_bytes().to_vec();
    c.extend([0, 0]);
    c.extend(name);
    c.extend(body);
    c
}

#[derive(Default)]
struct Known {
    whole: bool,
    model: String,
    name: Option<String>,
    status: Option<u16>,
    all_inputs: Option<bool>,
    disks: BTreeMap<u32, (String, u32, u16)>,
}

impl Known {
    fn take(&mut self, name: &[u8], b: &[u8]) {
        match name {
            b"InCm" => self.whole = true,
            b"_pin" => self.model = text(b, 0, 44),
            b"RMSu" => self.name = Some(text(b, 0, 128)),
            b"RTMS" => self.status = Some(u16at(b, 0)),
            b"ISOi" => self.all_inputs = Some(b.first().copied().unwrap_or(0) != 0),
            b"RTMD" => {
                let st = u16at(b, 8);
                if st & 0x20 != 0 {
                    self.disks.remove(&u32at(b, 0));
                } else {
                    self.disks.insert(u32at(b, 0), (text(b, 10, 64), u32at(b, 4), st));
                }
            }
            _ => {}
        }
    }
    fn recording(&self) -> bool {
        // still writing while it stops
        self.status.unwrap_or(0) & 0x81 != 0
    }
    fn json(&self) -> Value {
        let st = self.status.unwrap_or(2);
        let trouble = [(4, "its disk is full"), (8, "it says its disk has an error"), (16, "its disk is not formatted"), (32, "it is dropping frames")]
            .iter().find(|(bit, _)| st & bit != 0).map(|(_, w)| *w);
        json!({
            "model": self.model, "name": self.name, "recording": self.recording(), "trouble": trouble, "iso": self.all_inputs,
            "media": self.disks.values().map(|(n, secs, st)| json!({
                "name": n, "status": if st & 2 != 0 { "not formatted" } else { "mounted" }, "ready": st & 2 == 0,
                "seconds": (*secs != u32::MAX).then_some(*secs)})).collect::<Vec<_>>(),
        })
    }
}

struct Atem {
    sock: UdpSocket,
    session: u16,
    had: u16,
    sent: u16,
    waiting: Option<(u16, Vec<u8>, Instant)>,
    open: bool,
    known: Known,
}

impl Atem {
    fn open(addr: SocketAddr) -> Result<Atem> {
        let sock = UdpSocket::bind(if addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" })?;
        sock.connect(addr)?;
        sock.set_read_timeout(Some(Duration::from_millis(50)))?;
        // any number does for the hello; the switcher gives the session its own
        let mine = (chrono::Utc::now().timestamp_subsec_nanos() as u16) & 0x7fff | 1;
        let mut a = Atem { sock, session: mine, had: 0, sent: 0, waiting: None, open: false, known: Known::default() };
        let until = Instant::now() + Duration::from_secs(8);
        let mut hello: Option<Instant> = None;
        let first = Instant::now();
        while !a.known.whole {
            if !a.open {
                if first.elapsed() > Duration::from_secs(3) {
                    bail!("no ATEM answers at {addr}");
                }
                if hello.is_none_or(|t| t.elapsed() > Duration::from_millis(700)) {
                    a.sock.send(&datagram(SYN, a.session, 0, 0, &[1, 0, 0, 0, 0, 0, 0, 0])).map_err(|e| anyhow!("no ATEM answers at {addr}: {e}"))?;
                    hello = Some(Instant::now());
                }
            }
            if Instant::now() > until {
                bail!("the ATEM answered but did not say all of what it knows: try again");
            }
            a.pump()?;
        }
        Ok(a)
    }

    /// Take one datagram, if there is one, and answer for it.
    fn pump(&mut self) -> Result<()> {
        if let Some((id, body, at)) = &mut self.waiting {
            if at.elapsed() > Duration::from_millis(200) {
                *at = Instant::now();
                let d = datagram(REL | RETX, self.session, 0, *id, body);
                let _ = self.sock.send(&d);
            }
        }
        let mut b = [0u8; 2048];
        let n = match self.sock.recv(&mut b) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(()),
            Err(e) => bail!("no ATEM answers there: {e}"),
        };
        if n < 12 || (u16at(&b, 0) & 0x7ff) as usize != n {
            return Ok(());
        }
        let (flags, id, body) = (b[0] >> 3, u16at(&b, 10), &b[12..n]);
        if flags & SYN != 0 {
            match body.first() {
                Some(2) if !self.open => {
                    self.open = true;
                    self.had = id;
                    self.session = u16at(&b, 2);
                }
                Some(2) => {}
                Some(3) => bail!("the ATEM has as many connections as it takes: close another program that is using it"),
                _ => {
                    self.open = false;
                    bail!("the ATEM closed the connection");
                }
            }
            self.sock.send(&datagram(ACK, u16at(&b, 2), id, 0, &[]))?;
            return Ok(());
        }
        if !self.open {
            return Ok(());
        }
        self.session = u16at(&b, 2);
        if flags & ACK != 0 {
            let ack = u16at(&b, 4);
            if self.waiting.as_ref().is_some_and(|(id, ..)| (ack.wrapping_sub(*id)) % IDS < IDS / 2) {
                self.waiting = None;
            }
        }
        if flags & REQ != 0 {
            if let Some((_, _, at)) = &mut self.waiting {
                *at = Instant::now() - Duration::from_secs(1);
            }
        }
        if flags & REL != 0 {
            let ahead = id.wrapping_sub(self.had) % IDS;
            if ahead == 1 {
                self.had = id;
                let mut o = 0;
                while o + 8 <= body.len() {
                    let len = u16at(body, o) as usize;
                    if len < 8 || o + len > body.len() {
                        break;
                    }
                    self.known.take(&body[o + 4..o + 8], &body[o + 8..o + len]);
                    o += len;
                }
            }
            // one that came before is acknowledged again; one from further on waits to be sent again
            self.sock.send(&datagram(ACK, self.session, self.had, 0, &[]))?;
        }
        Ok(())
    }

    /// Send a command, and wait until what the switcher says shows that it was done.
    fn tell(&mut self, name: &[u8; 4], body: &[u8], what: &str, done: impl Fn(&Known) -> bool) -> Result<()> {
        self.sent += 1;
        let c = command(name, body);
        self.sock.send(&datagram(REL, self.session, 0, self.sent, &c))?;
        self.waiting = Some((self.sent, c, Instant::now()));
        let until = Instant::now() + Duration::from_secs(4);
        while !done(&self.known) {
            if Instant::now() > until {
                bail!("the ATEM was told to {what} and {}", if self.waiting.is_some() { "did not answer" } else { "has not" });
            }
            self.pump()?;
        }
        Ok(())
    }

    fn records(&self) -> Result<()> {
        if self.known.name.is_none() {
            bail!("this ATEM ({}) does not record", self.known.model);
        }
        Ok(())
    }
}

impl Drop for Atem {
    fn drop(&mut self) {
        if self.open {
            // gives the place back at once, rather than when the switcher tires of waiting
            let _ = self.sock.send(&datagram(SYN, self.session, 0, 0, &[4, 0, 0, 0, 0, 0, 0, 0]));
        }
    }
}

pub fn read(addr: SocketAddr) -> Result<Value> {
    let a = Atem::open(addr)?;
    a.records()?;
    Ok(a.known.json())
}

/// Set the recording's file name, and see it said back.
pub fn set_name(addr: SocketAddr, name: &str) -> Result<Value> {
    let mut a = Atem::open(addr)?;
    a.records()?;
    if a.known.recording() {
        bail!("it is recording: its name is not changed until it stops");
    }
    if a.known.name.as_deref() != Some(name) {
        // the first byte says that only the name is being set: its disks are left as they are
        let mut b = [0u8; 144];
        b[0] = 1;
        let n = name.len().min(127);
        b[1..1 + n].copy_from_slice(&name.as_bytes()[..n]);
        a.tell(b"CRMS", &b, "change its recording name", |k| k.name.as_deref() == Some(name))?;
    }
    Ok(a.known.json())
}

pub fn record(addr: SocketAddr, on: bool) -> Result<Value> {
    let mut a = Atem::open(addr)?;
    a.records()?;
    if a.known.recording() != on {
        a.tell(b"RcTM", &[on as u8, 0, 0, 0], if on { "record" } else { "stop" }, |k| k.recording() == on)?;
    }
    Ok(a.known.json())
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub struct Fake {
        pub name: Option<String>,
        pub recording: bool,
        pub full: bool,
        pub closed: usize,
        /// Datagrams from the switcher to lose, counted down.
        pub lose: usize,
        pub sets: Vec<Vec<u8>>,
    }

    fn rmsu(n: &str) -> Vec<u8> {
        let mut b = vec![0u8; 140];
        b[..n.len()].copy_from_slice(n.as_bytes());
        command(b"RMSu", &b)
    }
    fn rtms(on: bool) -> Vec<u8> {
        command(b"RTMS", &[0, if on { 3 } else { 2 }, 0, 0, 0, 0, 14, 16])
    }

    /// A switcher with one client at a time: it resends what is not acknowledged.
    pub fn start(f: Fake) -> (SocketAddr, Arc<Mutex<Fake>>) {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.set_read_timeout(Some(Duration::from_millis(30))).unwrap();
        let (at, f) = (s.local_addr().unwrap(), Arc::new(Mutex::new(f)));
        let g = f.clone();
        std::thread::spawn(move || {
            let (mut to, mut out, mut acked, mut had) = (None, Vec::<Vec<u8>>::new(), 0usize, 0u16);
            let mut b = [0u8; 2048];
            loop {
                match s.recv_from(&mut b) {
                    Ok((n, from)) => {
                        let mut f = g.lock().unwrap();
                        let (flags, body) = (b[0] >> 3, b[12..n].to_vec());
                        if flags & SYN != 0 && body[0] == 1 {
                            if f.full {
                                let _ = s.send_to(&datagram(SYN, u16at(&b, 2), 0, 0, &[3, 0, 0, 0, 0, 0, 0, 0]), from);
                                continue;
                            }
                            let _ = s.send_to(&datagram(SYN, u16at(&b, 2), 0, 0, &[2, 0, 0, 1, 0, 0, 0, 0]), from);
                            to = Some(from);
                            (acked, had) = (0, 0);
                            let mut pin = vec![0u8; 44];
                            pin[..4].copy_from_slice(b"ATEM");
                            let mut disk = vec![0u8; 76];
                            disk[3] = 7;
                            disk[4..8].copy_from_slice(&3600u32.to_be_bytes());
                            disk[9] = 1;
                            disk[10..14].copy_from_slice(b"SSD1");
                            out = vec![command(b"_pin", &pin), f.name.as_deref().map(|n| [rmsu(n), rtms(f.recording)].concat()).unwrap_or_default(), command(b"RTMD", &disk), command(b"InCm", &[1, 0, 0, 0])];
                        } else if flags & SYN != 0 && body[0] == 4 {
                            f.closed += 1;
                            to = None;
                        } else {
                            if flags & ACK != 0 {
                                acked = acked.max(u16at(&b, 4) as usize);
                            }
                            if flags & REL != 0 {
                                let id = u16at(&b, 10);
                                let _ = s.send_to(&datagram(ACK, 0x8001, id, 0, &[]), from);
                                if id == had + 1 {
                                    had = id;
                                    match &body[4..8] {
                                        b"CRMS" => {
                                            f.sets.push(body[8..].to_vec());
                                            let n = text(&body[8..], 1, 128);
                                            out.push(rmsu(&n));
                                            f.name = Some(n);
                                        }
                                        b"RcTM" => {
                                            f.recording = body[8] == 1;
                                            out.push(rtms(f.recording));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    Err(_) if Arc::strong_count(&g) == 1 => return,
                    Err(_) => {}
                }
                if let Some(to) = to {
                    let mut f = g.lock().unwrap();
                    for (n, c) in out.iter().enumerate().skip(acked) {
                        if f.lose > 0 {
                            f.lose -= 1;
                            continue;
                        }
                        let _ = s.send_to(&datagram(REL, 0x8001, 0, n as u16 + 1, c), to);
                    }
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
    fn a_switcher_is_read_named_and_run() {
        // the first datagrams are lost on the way, and come again
        let (at, f) = fake::start(fake::Fake { name: Some("ATEM".into()), lose: 2, ..Default::default() });
        let now = read(at).unwrap();
        assert_eq!((now["model"].as_str(), now["name"].as_str(), now["recording"].as_bool()), (Some("ATEM"), Some("ATEM"), Some(false)));
        assert_eq!(now["media"], json!([{"name": "SSD1", "status": "mounted", "ready": true, "seconds": 3600}]));
        assert_eq!(set_name(at, "MAIN_PGM").unwrap()["name"], json!("MAIN_PGM"));
        {
            // only the name is set: the byte that says what is changing says nothing of the disks
            let f = f.lock().unwrap();
            assert_eq!((f.sets.len(), f.sets[0].len(), f.sets[0][0], &f.sets[0][1..10]), (1, 144, 1, &b"MAIN_PGM\0"[..]));
        }
        set_name(at, "MAIN_PGM").unwrap();
        assert_eq!(f.lock().unwrap().sets.len(), 1, "a name it already has is not sent again");
        assert_eq!(record(at, true).unwrap()["recording"], json!(true));
        assert!(set_name(at, "OTHER").unwrap_err().to_string().contains("recording"));
        assert_eq!(record(at, false).unwrap()["recording"], json!(false));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(f.lock().unwrap().closed, 6, "every session is given back");
    }

    #[test]
    fn a_switcher_that_will_not_says_why() {
        assert!(read(fake::start(fake::Fake { full: true, ..Default::default() }).0).unwrap_err().to_string().contains("as many connections"));
        assert!(read(fake::start(fake::Fake::default()).0).unwrap_err().to_string().contains("does not record"));
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        assert!(read(silent.local_addr().unwrap()).unwrap_err().to_string().contains("no ATEM answers"));
    }
}

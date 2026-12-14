//! Sound chains: the steps a voice track is made through, kept by name.
//!
//! A chain is a list of steps (cut the rumble, take off hiss, gate, even out, compress,
//! de-ess, shape with EQ) and the loudness and ceiling it ends at. Wyvern keeps a library
//! of them, one marked as the default; a show can choose another, and so can each space
//! of a show, since a hall and a small room do not want the same treatment. Wyvern's
//! own chain, the one every voice track was made through before there were chains, is
//! "Speech" and is the default until another is chosen.
//!
//! Every step is an ffmpeg audio filter with its values held inside a safe range. The
//! steps run after the sound has been brought to a working level (-23 LUFS, the level
//! the cleaning steps are tuned for), and before the two passes that set the loudness
//! and hold the peaks under the ceiling.

use crate::db::{self, f, i, s};
use anyhow::{bail, Result};
use rusqlite::Connection;
use serde_json::{json, Value};

/// The kinds of step, as the page offers them: kind, name, and the values each takes
/// (key, label, default, low, high).
pub fn kinds() -> Value {
    json!([
        {"kind": "highpass", "name": "Cut rumble", "help": "Takes away what is below the frequency: air conditioning, handling, the stage.",
         "values": [["f", "Below (Hz)", 80, 20, 400]]},
        {"kind": "lowpass", "name": "Cut top", "help": "Takes away what is above the frequency.",
         "values": [["f", "Above (Hz)", 16000, 3000, 20000]]},
        {"kind": "denoise", "name": "Take off hiss", "help": "Lowers a steady noise floor by this many dB.",
         "values": [["nr", "Reduce by (dB)", 12, 1, 40], ["floor", "Noise floor (dB)", -50, -80, -20]]},
        {"kind": "gate", "name": "Gate", "help": "Turns the sound down between words, under the threshold.",
         "values": [["threshold", "Threshold (dB)", -50, -80, -10], ["ratio", "Ratio", 2, 1, 9000], ["attack", "Attack (ms)", 10, 0.01, 9000], ["release", "Release (ms)", 250, 0.01, 9000]]},
        {"kind": "eq", "name": "EQ band", "help": "Raises or lowers a band of frequencies around the centre.",
         "values": [["f", "Centre (Hz)", 3000, 20, 20000], ["gain", "Gain (dB)", 2, -20, 20], ["q", "Width (Q)", 1, 0.1, 10]]},
        {"kind": "deess", "name": "De-ess", "help": "Softens harsh s and sh sounds.",
         "values": [["amount", "Amount (0 to 1)", 0.4, 0, 1]]},
        {"kind": "compress", "name": "Compress", "help": "Lowers what is over the threshold by the ratio.",
         "values": [["threshold", "Threshold (dB)", -20, -60, 0], ["ratio", "Ratio", 3, 1, 20], ["attack", "Attack (ms)", 10, 0.01, 2000], ["release", "Release (ms)", 200, 0.01, 9000], ["makeup", "Make-up (dB)", 0, 0, 36]]},
        {"kind": "even", "name": "Even out", "help": "Brings a quiet speaker and a loud one, and a speaker who moves off the microphone, to one level.",
         "values": [["frame", "Window (ms)", 400, 50, 8000], ["max_gain", "Most gain (dB)", 18, 1, 40]]},
        {"kind": "gain", "name": "Gain", "help": "Turns everything up or down by this much.",
         "values": [["db", "Gain (dB)", 0, -30, 30]]},
    ])
}

/// What a chain may end at.
pub const TARGET: (f64, f64) = (-36.0, -9.0);
pub const CEILING: (f64, f64) = (-12.0, 0.0);

/// The chains a new Wyvern starts with. The first is Wyvern's own chain from before
/// there were chains, and is the default.
pub fn builtin() -> Vec<Value> {
    vec![
        json!({"name": "Speech", "target": -17, "ceiling": -1.5, "is_default": 1,
               "notes": "Wyvern's own: rumble cut, hiss taken off, speakers evened out, -17 LUFS.",
               "steps": [{"kind": "highpass", "f": 80}, {"kind": "denoise", "nr": 12, "floor": -50}, {"kind": "even", "frame": 400, "max_gain": 18.06}]}),
        json!({"name": "Noisy hall", "target": -17, "ceiling": -1.5, "is_default": 0,
               "notes": "A big room with a hum or crowd under the speech: more cut, more hiss off, the gaps between words gated down.",
               "steps": [{"kind": "highpass", "f": 120}, {"kind": "denoise", "nr": 20, "floor": -45}, {"kind": "gate", "threshold": -48, "ratio": 2, "attack": 10, "release": 300},
                         {"kind": "even", "frame": 400, "max_gain": 15}]}),
        json!({"name": "Broadcast (EBU R128)", "target": -23, "ceiling": -1, "is_default": 0,
               "notes": "For broadcast delivery: -23 LUFS, peaks under -1 dBTP, gently compressed.",
               "steps": [{"kind": "highpass", "f": 80}, {"kind": "denoise", "nr": 10, "floor": -50}, {"kind": "compress", "threshold": -26, "ratio": 2.5, "attack": 15, "release": 250, "makeup": 0},
                         {"kind": "even", "frame": 500, "max_gain": 12}]}),
        json!({"name": "Online (-16 LUFS)", "target": -16, "ceiling": -1, "is_default": 0,
               "notes": "For YouTube, podcasts and the web: louder, with the esses softened and a touch of presence.",
               "steps": [{"kind": "highpass", "f": 90}, {"kind": "denoise", "nr": 12, "floor": -50}, {"kind": "deess", "amount": 0.4},
                         {"kind": "compress", "threshold": -22, "ratio": 3, "attack": 10, "release": 200, "makeup": 0}, {"kind": "eq", "f": 4000, "gain": 1.5, "q": 1},
                         {"kind": "even", "frame": 400, "max_gain": 18}]}),
    ]
}

/// SQL that puts the built-in chains in an empty library.
pub fn seed(c: &Connection) -> Result<()> {
    if db::one(c, "SELECT id FROM sound_chains LIMIT 1", &[])?.is_some() {
        return Ok(());
    }
    for ch in builtin() {
        db::insert(
            c,
            "INSERT INTO sound_chains (name, steps, target, ceiling, notes, is_default, created_at) VALUES (?,?,?,?,?,?,?)",
            &[ch["name"].clone(), ch["steps"].clone(), ch["target"].clone(), ch["ceiling"].clone(), ch["notes"].clone(), ch["is_default"].clone(), json!(db::now())],
        )?;
    }
    Ok(())
}

/// A chain as it is used: its name (and id, where it is one of the library's), the
/// checked steps, and where it ends.
#[derive(Clone, Debug, PartialEq)]
pub struct Chain {
    pub id: Option<i64>,
    pub name: String,
    pub steps: Vec<Value>,
    pub target: f64,
    pub ceiling: f64,
    /// why this chain: the space's, the show's, the default, ...
    pub from: String,
}

impl Chain {
    /// A short value that changes when what the chain does changes (not its name).
    pub fn key(&self) -> String {
        crate::timeline::short(&format!("{} {} {}", Value::Array(self.steps.clone()), self.target, self.ceiling))
    }

    pub fn describe(&self) -> Value {
        json!({"id": self.id, "name": self.name, "steps": self.steps, "target": self.target, "ceiling": self.ceiling, "from": self.from, "key": self.key()})
    }

    /// The ffmpeg filters of the steps, in order.
    pub fn filters(&self) -> Vec<String> {
        self.steps.iter().filter(|st| st["on"] != json!(false)).filter_map(filter).collect()
    }
}

fn lin(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// One step as an ffmpeg filter; nothing for a kind not known.
fn filter(st: &Value) -> Option<String> {
    let kind = s(st, "kind");
    let spec = kinds().as_array()?.iter().find(|k| k["kind"] == json!(kind))?.clone();
    // each value from the step, else its default, held to its range
    let v = |key: &str| -> f64 {
        let row = spec["values"].as_array().and_then(|a| a.iter().find(|r| r[0] == json!(key))).cloned().unwrap_or(Value::Null);
        let (def, lo, hi) = (row[2].as_f64().unwrap_or(0.0), row[3].as_f64().unwrap_or(f64::MIN), row[4].as_f64().unwrap_or(f64::MAX));
        f(st, key).filter(|x| x.is_finite()).unwrap_or(def).clamp(lo, hi)
    };
    Some(match kind.as_str() {
        "highpass" => format!("highpass=f={}", v("f")),
        "lowpass" => format!("lowpass=f={}", v("f")),
        "denoise" => format!("afftdn=nr={}:nf={}:tn=1", v("nr").clamp(0.01, 97.0), v("floor")),
        "gate" => format!("agate=threshold={:.6}:ratio={}:attack={}:release={}", lin(v("threshold")), v("ratio"), v("attack"), v("release")),
        "eq" => format!("equalizer=f={}:t=q:w={}:g={}", v("f"), v("q"), v("gain")),
        "deess" => format!("deesser=i={}", v("amount")),
        "compress" => format!("acompressor=threshold={:.6}:ratio={}:attack={}:release={}:makeup={:.4}", lin(v("threshold")), v("ratio"), v("attack"), v("release"), lin(v("makeup"))),
        // the window in ms; the most gain as a factor (18.06 dB is the 8 times Wyvern's own chain always used)
        "even" => format!("dynaudnorm=f={}:g=15:m={:.2}:p=0.7", v("frame").round(), lin(v("max_gain"))),
        "gain" => format!("volume={}dB", v("db")),
        _ => return None,
    })
}

/// Check a chain as sent from the page: every step a known kind, every value a number,
/// the loudness and ceiling in range. Gives the steps as they will be kept.
pub fn check(body: &Value) -> Result<Vec<Value>> {
    let known: Vec<String> = kinds().as_array().into_iter().flatten().map(|k| s(k, "kind")).collect();
    let mut out = Vec::new();
    for st in body["steps"].as_array().into_iter().flatten() {
        let kind = s(st, "kind");
        if !known.contains(&kind) {
            bail!("\"{kind}\" is not a kind of step");
        }
        for (k, v) in st.as_object().into_iter().flatten() {
            if k != "kind" && k != "on" && !v.is_number() {
                bail!("{kind}: {k} must be a number");
            }
        }
        out.push(st.clone());
    }
    for (key, (lo, hi)) in [("target", TARGET), ("ceiling", CEILING)] {
        if let Some(v) = body.get(key).filter(|v| !v.is_null()) {
            let x = v.as_f64().unwrap_or(f64::NAN);
            if !(lo..=hi).contains(&x) {
                bail!("{key} must be between {lo} and {hi}");
            }
        }
    }
    Ok(out)
}

fn from_row(r: &Value, from: &str) -> Chain {
    Chain {
        id: i(r, "id"),
        name: s(r, "name"),
        steps: r["steps"].as_array().cloned().unwrap_or_default(),
        target: f(r, "target").unwrap_or(-17.0).clamp(TARGET.0, TARGET.1),
        ceiling: f(r, "ceiling").unwrap_or(-1.5).clamp(CEILING.0, CEILING.1),
        from: from.into(),
    }
}

/// The chain Wyvern uses when nothing else is chosen: the library's default, else
/// Wyvern's own.
pub fn default_chain(c: &Connection) -> Result<Chain> {
    if let Some(r) = db::one(c, "SELECT * FROM sound_chains WHERE is_default=1 ORDER BY id LIMIT 1", &[])? {
        return Ok(from_row(&r, "Wyvern's default"));
    }
    Ok(from_row(&builtin()[0], "Wyvern's own"))
}

/// A show made before there were chains, whose voice settings were changed by hand:
/// those settings, as a chain.
fn legacy(own: &Value) -> Option<Chain> {
    let o = own.as_object()?;
    if o.contains_key("chain") || !["target", "highpass", "denoise", "even", "limit"].iter().any(|k| o.contains_key(*k)) {
        return None;
    }
    let mut steps = vec![json!({"kind": "highpass", "f": f(own, "highpass").unwrap_or(80.0)})];
    let nr = f(own, "denoise").unwrap_or(12.0);
    if nr > 0.0 {
        steps.push(json!({"kind": "denoise", "nr": nr, "floor": -50}));
    }
    if own["even"].as_bool().unwrap_or(true) {
        steps.push(json!({"kind": "even", "frame": 400, "max_gain": 18.06}));
    }
    Some(Chain { id: None, name: "This show's own settings".into(), steps, target: f(own, "target").unwrap_or(-17.0), ceiling: f(own, "limit").unwrap_or(-1.5), from: "the show's settings".into() })
}

fn by_id(c: &Connection, id: Option<i64>, from: &str) -> Result<Option<Chain>> {
    let Some(id) = id else { return Ok(None) };
    Ok(db::one(c, "SELECT * FROM sound_chains WHERE id=?", &[json!(id)])?.map(|r| from_row(&r, from)))
}

/// The chain for a recording of a show in a space: the space's choice, else the show's,
/// else the show's own settings from before chains, else Wyvern's default. A chosen chain
/// that has since been deleted falls through to the next.
pub fn for_space(c: &Connection, show: &Value, space_id: Option<i64>) -> Result<Chain> {
    let own = &show["finish"]["voice"];
    if let Some(sp) = space_id {
        let pick = own["spaces"][sp.to_string()].as_i64();
        if let Some(ch) = by_id(c, pick, "the space's choice")? {
            return Ok(ch);
        }
    }
    if let Some(ch) = by_id(c, own["chain"].as_i64(), "the show's choice")? {
        return Ok(ch);
    }
    if let Some(ch) = legacy(own) {
        return Ok(ch);
    }
    default_chain(c)
}

/// Make one chain the default; the one that was is no longer.
pub fn make_default(c: &Connection, id: i64) -> Result<()> {
    db::must(c, "SELECT id FROM sound_chains WHERE id=?", &[json!(id)], "sound chain")?;
    db::exec(c, "UPDATE sound_chains SET is_default=CASE WHEN id=? THEN 1 ELSE 0 END", &[json!(id)])?;
    Ok(())
}

/// The shows and spaces that chose a chain, in words: a chain in use is not deleted.
pub fn users(c: &Connection, id: i64) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for show in db::q(c, "SELECT id, name, finish FROM shows", &[])? {
        let v = &show["finish"]["voice"];
        if v["chain"].as_i64() == Some(id) {
            out.push(s(&show, "name"));
        }
        for (sp, ch) in v["spaces"].as_object().into_iter().flatten() {
            if ch.as_i64() == Some(id) {
                let name = db::one(c, "SELECT name FROM spaces WHERE id=?", &[json!(sp.parse::<i64>().unwrap_or(0))])?.map(|r| s(&r, "name")).unwrap_or_else(|| "a space".into());
                out.push(format!("{} › {name}", s(&show, "name")));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wyverns_own_chain_is_the_one_from_before() {
        let speech = from_row(&builtin()[0], "");
        assert_eq!(speech.filters(), vec!["highpass=f=80", "afftdn=nr=12:nf=-50:tn=1", "dynaudnorm=f=400:g=15:m=8.00:p=0.7"]);
        assert_eq!((speech.target, speech.ceiling), (-17.0, -1.5));
    }

    #[test]
    fn steps_are_held_to_their_range() {
        let ch = Chain { id: None, name: "x".into(), target: -17.0, ceiling: -1.0, from: String::new(), steps: vec![
            json!({"kind": "highpass", "f": 5}), json!({"kind": "gate", "threshold": -40}), json!({"kind": "compress", "ratio": 99, "makeup": 6}),
            json!({"kind": "eq", "f": 4000, "gain": 3, "on": false}), json!({"kind": "nonsense"}), json!({"kind": "deess"}),
        ]};
        assert_eq!(ch.filters(), vec![
            "highpass=f=20".to_string(),
            "agate=threshold=0.010000:ratio=2:attack=10:release=250".into(),
            "acompressor=threshold=0.100000:ratio=20:attack=10:release=200:makeup=1.9953".into(),
            "deesser=i=0.4".into(),
        ]);
        assert!(check(&json!({"steps": [{"kind": "nonsense"}]})).is_err());
        assert!(check(&json!({"steps": [{"kind": "gain", "db": "loud"}]})).is_err());
        assert!(check(&json!({"steps": [], "target": -3})).is_err());
        assert_eq!(check(&json!({"steps": [{"kind": "gain", "db": 3}], "target": -16, "ceiling": -1})).unwrap().len(), 1);
    }

    #[test]
    fn a_space_a_show_and_the_default_choose_in_that_order() {
        let c = crate::db::open_memory().unwrap();
        let ids: Vec<i64> = db::q(&c, "SELECT id FROM sound_chains ORDER BY id", &[]).unwrap().iter().filter_map(|r| r["id"].as_i64()).collect();
        assert_eq!(ids.len(), 4, "the built-in chains are in a new library");
        assert_eq!(for_space(&c, &json!({}), Some(3)).unwrap().name, "Speech");
        make_default(&c, ids[2]).unwrap();
        assert_eq!(for_space(&c, &json!({}), None).unwrap().name, "Broadcast (EBU R128)");
        let show = json!({"finish": {"voice": {"chain": ids[3], "spaces": {"3": ids[1]}}}});
        assert_eq!(for_space(&c, &show, Some(3)).unwrap().from, "the space's choice");
        assert_eq!(for_space(&c, &show, Some(3)).unwrap().name, "Noisy hall");
        assert_eq!(for_space(&c, &show, Some(4)).unwrap().name, "Online (-16 LUFS)");
        // a show whose voice settings were changed before there were chains keeps them
        let old = for_space(&c, &json!({"finish": {"voice": {"target": -20, "denoise": 0, "even": false}}}), None).unwrap();
        assert_eq!((old.target, old.filters()), (-20.0, vec!["highpass=f=80".to_string()]));
        // a chain that has gone falls through
        db::exec(&c, "DELETE FROM sound_chains WHERE id=?", &[json!(ids[1])]).unwrap();
        assert_eq!(for_space(&c, &show, Some(3)).unwrap().name, "Online (-16 LUFS)");
        assert_eq!(users(&c, ids[3]).unwrap().len(), 0, "shows are only in the database");
    }
}

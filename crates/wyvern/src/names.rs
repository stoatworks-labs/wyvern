//! Names that are the same name however a disk spells them.
//!
//! An accented letter can be stored as one character ("í") or as a letter and a mark
//! ("i" + "´"). macOS hands a name to a program as it was typed; an exFAT drive hands
//! the same name back in pieces; a drive from Windows may differ in capitals. Compared
//! byte for byte, "Paco Martínez" on the Mac and on the drive are two different
//! folders, and a copy that goes by the bytes makes a second folder beside the first or
//! sends everything again. So names are compared by a key that is the same for every
//! spelling: taken apart in full (Unicode's canonical decomposition, the marks in
//! their canonical order) and in small letters. When something is written beside a
//! name that is already on a drive, the drive's own spelling is the one used.

use crate::names_data::{COMBINING, COMPOSED, DECOMPOSED};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn class(c: char) -> u8 {
    let cp = c as u32;
    match COMBINING.binary_search_by(|(a, b, _)| if cp < *a { std::cmp::Ordering::Greater } else if cp > *b { std::cmp::Ordering::Less } else { std::cmp::Ordering::Equal }) {
        Ok(k) => COMBINING[k].2,
        Err(_) => 0,
    }
}

/// A string taken apart in full: every character that is a letter and its marks as
/// those, and the marks after each letter in their canonical order (NFD).
pub fn apart(v: &str) -> String {
    let mut out: Vec<char> = Vec::with_capacity(v.len());
    for c in v.chars() {
        let cp = c as u32;
        if (0xAC00..=0xD7A3).contains(&cp) {
            // a Hangul syllable: its two or three letters, by arithmetic
            let s = cp - 0xAC00;
            out.extend([0x1100 + s / 588, 0x1161 + (s % 588) / 28].iter().filter_map(|x| char::from_u32(*x)));
            if s % 28 != 0 {
                out.extend(char::from_u32(0x11A7 + s % 28));
            }
        } else if let Ok(k) = DECOMPOSED.binary_search_by_key(&cp, |(a, _)| *a) {
            out.extend(DECOMPOSED[k].1.chars());
        } else {
            out.push(c);
        }
    }
    // marks after one letter, in the order of their classes (a stable sort keeps equal ones as written)
    let mut k = 0;
    while k < out.len() {
        if class(out[k]) == 0 {
            k += 1;
            continue;
        }
        let end = (k..out.len()).find(|n| class(out[*n]) == 0).unwrap_or(out.len());
        out[k..end].sort_by_key(|c| class(*c));
        k = end;
    }
    out.into_iter().collect()
}

/// The one character two make, where Unicode puts them together.
fn pair(a: char, b: char) -> Option<char> {
    let (x, y) = (a as u32, b as u32);
    // Hangul: a leading consonant and a vowel, then a syllable without a final consonant and one
    if (0x1100..=0x1112).contains(&x) && (0x1161..=0x1175).contains(&y) {
        return char::from_u32(0xAC00 + ((x - 0x1100) * 21 + (y - 0x1161)) * 28);
    }
    if (0xAC00..=0xD7A3).contains(&x) && (x - 0xAC00) % 28 == 0 && (0x11A8..=0x11C2).contains(&y) {
        return char::from_u32(x + (y - 0x11A7));
    }
    COMPOSED.binary_search_by_key(&(x, y), |(p, q, _)| (*p, *q)).ok().and_then(|k| char::from_u32(COMPOSED[k].2))
}

/// A string put together in full: every letter and its marks as one character where
/// Unicode has one (NFC). What an exFAT or NTFS drive holds for a name written on a Mac,
/// and so what a name must be inside a zip that is to merge into folders on such a drive
/// from Windows, where "í" in one piece and in two are two different names.
pub fn whole(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    // the letter that marks are being put onto, the marks after it that did not go on, and the class of the last
    let (mut lead, mut marks, mut last): (Option<char>, Vec<char>, Option<u8>) = (None, Vec::new(), None);
    for c in apart(v).chars() {
        let cl = class(c);
        let Some(k) = lead else {
            if cl == 0 {
                lead = Some(c);
            } else {
                out.push(c);
            }
            continue;
        };
        // a mark is kept off the letter by one of its own class or a higher one standing between them
        let blocked = matches!(last, Some(l) if l >= cl);
        if !blocked {
            if let Some(made) = pair(k, c) {
                lead = Some(made);
                continue;
            }
        }
        if cl == 0 {
            out.push(k);
            out.extend(marks.drain(..));
            lead = Some(c);
            last = None;
        } else {
            marks.push(c);
            last = Some(cl);
        }
    }
    if let Some(k) = lead {
        out.push(k);
        out.extend(marks);
    }
    out
}

/// What a name is compared by: the same for every spelling of it a disk may hand back.
pub fn key(v: &str) -> String {
    apart(v).chars().flat_map(|c| c.to_lowercase()).collect()
}

/// The names in a folder of a drive, by key: what each is called there.
#[derive(Default)]
pub struct Listing {
    /// key -> (the name as the drive spells it, is a folder, size)
    pub by_key: HashMap<String, (String, bool, u64)>,
}

impl Listing {
    pub fn read(dir: &Path) -> Listing {
        let mut by_key = HashMap::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let md = e.metadata().ok();
            by_key.insert(key(&name), (name, md.as_ref().map(|m| m.is_dir()).unwrap_or(false), md.map(|m| m.len()).unwrap_or(0)));
        }
        Listing { by_key }
    }

    /// Where `name` is, or would be, in the folder `dir` this is the listing of: under
    /// the drive's own spelling if the name is there in any spelling.
    pub fn place(&self, dir: &Path, name: &str) -> PathBuf {
        dir.join(self.by_key.get(&key(name)).map(|x| x.0.as_str()).unwrap_or(name))
    }

    pub fn get(&self, name: &str) -> Option<&(String, bool, u64)> {
        self.by_key.get(&key(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names put together as Unicode puts them (NFC), against what Python's unicodedata makes of the same names:
    /// accents in one piece and in two, marks in either order, letters Unicode never composes, Hangul.
    #[test]
    fn names_are_put_together_as_unicode_does() {
        let cases: &[(&str, &str)] = &[
            ("Enrique Rami\u{301}rez", "Enrique Ram\u{ed}rez"),
            ("Enrique Ram\u{ed}rez", "Enrique Ram\u{ed}rez"),
            ("Ma\u{301}rton Hollo", "M\u{e1}rton Hollo"),
            ("M\u{e1}rton Hollo", "M\u{e1}rton Hollo"),
            ("Fa\u{301}bio Ferraz", "F\u{e1}bio Ferraz"),
            ("F\u{e1}bio Ferraz", "F\u{e1}bio Ferraz"),
            ("Jo\u{308}rg Mu\u{308}ller's show", "J\u{f6}rg M\u{fc}ller's show"),
            ("J\u{f6}rg M\u{fc}ller's show", "J\u{f6}rg M\u{fc}ller's show"),
            ("Nikos Andreadis", "Nikos Andreadis"),
            ("Vie\u{323}\u{302}t Nam e\u{302}\u{301} a\u{323}\u{302}", "Vi\u{1ec7}t Nam \u{1ebf} \u{1ead}"),
            ("Vi\u{1ec7}t Nam \u{1ebf} \u{1ead}", "Vi\u{1ec7}t Nam \u{1ebf} \u{1ead}"),
            ("\u{1112}\u{1161}\u{11ab}\u{1100}\u{116e}\u{11a8}\u{110b}\u{1165} \u{1107}\u{1161}\u{11af}\u{1111}\u{116d}", "\u{d55c}\u{ad6d}\u{c5b4} \u{bc1c}\u{d45c}"),
            ("\u{d55c}\u{ad6d}\u{c5b4} \u{bc1c}\u{d45c}", "\u{d55c}\u{ad6d}\u{c5b4} \u{bc1c}\u{d45c}"),
            ("A\u{30a}ngstro\u{308}m A\u{30a}", "\u{c5}ngstr\u{f6}m \u{c5}"),
            ("\u{c5}ngstr\u{f6}m \u{c5}", "\u{c5}ngstr\u{f6}m \u{c5}"),
            ("\u{915}\u{93c} \u{915}\u{93c}", "\u{915}\u{93c} \u{915}\u{93c}"),
            ("\u{958} \u{915}\u{93c}", "\u{915}\u{93c} \u{915}\u{93c}"),
            ("q\u{323}\u{307} a\u{323}\u{307} a\u{323}\u{307}", "q\u{323}\u{307} \u{1ea1}\u{307} \u{1ea1}\u{307}"),
            ("q\u{307}\u{323} a\u{323}\u{307} a\u{307}\u{323}", "q\u{323}\u{307} \u{1ea1}\u{307} \u{1ea1}\u{307}"),
            ("q\u{323}\u{307} \u{1ea1}\u{307} \u{1ea1}\u{307}", "q\u{323}\u{307} \u{1ea1}\u{307} \u{1ea1}\u{307}"),
            ("e\u{301}\u{301} o\u{308}\u{304}", "\u{e9}\u{301} \u{22b}"),
            ("\u{e9}\u{301} \u{22b}", "\u{e9}\u{301} \u{22b}"),
            ("\u{1100}\u{1161}\u{11a8} \u{1100}\u{1161}\u{11a8}", "\u{ac01} \u{ac01}"),
            ("\u{1100}\u{1161}\u{11a8} \u{ac00}\u{11a8}", "\u{ac01} \u{ac01}"),
            ("\u{ac01} \u{ac01}", "\u{ac01} \u{ac01}"),
            ("\u{3a9} A\u{30a} A\u{30a}", "\u{3a9} \u{c5} \u{c5}"),
            ("\u{2126} \u{212b} \u{c5}", "\u{3a9} \u{c5} \u{c5}"),
            ("\u{3a9} \u{c5} \u{c5}", "\u{3a9} \u{c5} \u{c5}"),
            ("D\u{323}\u{307} D\u{323}\u{307} D\u{323}\u{307}", "\u{1e0c}\u{307} \u{1e0c}\u{307} \u{1e0c}\u{307}"),
            ("D\u{307}\u{323} \u{1e0c}\u{307} \u{1e0a}\u{323}", "\u{1e0c}\u{307} \u{1e0c}\u{307} \u{1e0c}\u{307}"),
            ("\u{1e0c}\u{307} \u{1e0c}\u{307} \u{1e0c}\u{307}", "\u{1e0c}\u{307} \u{1e0c}\u{307} \u{1e0c}\u{307}"),
            ("1120 A Mu\u{308}ller \u{2013} Shaders", "1120 A M\u{fc}ller \u{2013} Shaders"),
            ("1120 A M\u{fc}ller \u{2013} Shaders", "1120 A M\u{fc}ller \u{2013} Shaders"),
            ("a\u{5ae}\u{300}\u{315}b", "\u{e0}\u{5ae}\u{315}b"),
            ("a\u{315}\u{300}\u{5ae}b", "\u{e0}\u{5ae}\u{315}b"),
            ("\u{e0}\u{5ae}\u{315}b", "\u{e0}\u{5ae}\u{315}b"),
            ("\u{308}\u{301} \u{308}\u{301} \u{3b1}\u{301} \u{3b1}\u{301}", "\u{308}\u{301} \u{308}\u{301} \u{3ac} \u{3ac}"),
            ("\u{344} \u{308}\u{301} \u{1f71} \u{3b1}\u{301}", "\u{308}\u{301} \u{308}\u{301} \u{3ac} \u{3ac}"),
            ("\u{308}\u{301} \u{308}\u{301} \u{3ac} \u{3ac}", "\u{308}\u{301} \u{308}\u{301} \u{3ac} \u{3ac}"),
            ("\u{f71}\u{f72} \u{f71}\u{f72}", "\u{f71}\u{f72} \u{f71}\u{f72}"),
            ("\u{f73} \u{f71}\u{f72}", "\u{f71}\u{f72} \u{f71}\u{f72}"),
            ("\u{9c7}\u{9be} \u{9c7}\u{9be}", "\u{9cb} \u{9cb}"),
            ("\u{9c7}\u{9be} \u{9cb}", "\u{9cb} \u{9cb}"),
            ("\u{9cb} \u{9cb}", "\u{9cb} \u{9cb}"),
        ];
        for (given, composed) in cases {
            assert_eq!(whole(given), *composed, "{:?}", given.chars().map(|c| format!("{:x}", c as u32)).collect::<Vec<_>>());
            // and taking it apart again gives what taking the name apart gives
            assert_eq!(apart(&whole(given)), apart(given));
        }
        assert_eq!(whole(""), "");
        assert_eq!(key(&whole("Enrique Rami\u{301}rez")), key("Enrique Ram\u{ed}rez"));
    }

    #[test]
    fn one_name_however_it_is_spelt() {
        // one character, or a letter and its mark: the same name
        let (whole, pieces) = ("Enrique Ram\u{ED}rez", "Enrique Rami\u{301}rez");
        assert_ne!(whole, pieces);
        assert_eq!(key(whole), key(pieces));
        assert_eq!(key("M\u{C1}RTON Br\u{E9}zai"), key("Ma\u{301}rton Bre\u{301}zai"));
        // two marks on one letter, in either order, and as one character
        assert_eq!((apart("\u{1EC7}"), key("e\u{302}\u{323}")), ("e\u{323}\u{302}".to_string(), key("\u{1EC7}")));
        // Hangul: a syllable, and its letters
        assert_eq!(key("\u{D55C}\u{AE00}"), key("\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}"));
        // different names stay different
        assert_ne!(key("Martinez"), key("Ram\u{ED}rez"));
        assert_eq!(key("Day 1/Room A"), "day 1/room a");
        assert!(crate::names_data::UNICODE.starts_with(char::is_numeric));
    }

    #[test]
    fn the_drive_s_spelling_is_the_one_used() {
        let dir = std::env::temp_dir().join(format!("wyvern-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // the drive has the folder with its accent in pieces, and a file in capitals
        std::fs::create_dir_all(dir.join("11.50 Kotlin - Enrique Rami\u{301}rez")).unwrap();
        std::fs::write(dir.join("NOTES.TXT"), b"x").unwrap();
        let l = Listing::read(&dir);
        // (on a disk that keeps one name for every spelling the listing has what the disk kept: found by key either way)
        let at = l.place(&dir, "11.50 Kotlin - Enrique Ram\u{ED}rez");
        assert!(at.is_dir());
        assert_eq!(key(&at.file_name().unwrap().to_string_lossy()), key("11.50 Kotlin - Enrique Ram\u{ED}rez"));
        assert_eq!(l.get("notes.txt").map(|x| (x.1, x.2)), Some((false, 1)));
        assert_eq!(l.place(&dir, "new folder"), dir.join("new folder"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

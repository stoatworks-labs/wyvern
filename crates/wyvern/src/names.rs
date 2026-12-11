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

use crate::names_data::{COMBINING, DECOMPOSED};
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

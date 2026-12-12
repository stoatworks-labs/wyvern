//! Nothing is deleted, and nothing is written over.
//!
//! A rule of Wyvern's design: data is never removed unless a person has asked for
//! exactly that. Where a file would be replaced (a note written again, a render made
//! again, a file on a drive that has changed) the one that is there is first set
//! aside, beside itself, under a name that says what it is: `name OLD.ext`, then
//! `name OLD 2.ext`, and so on. A file made again that comes out the same as the one
//! there changes nothing and leaves nothing behind.
//!
//! What Wyvern removes without being asked is only what is its own and holds nothing
//! of anybody's: files it was still writing when it stopped, and its marks and locks.

use std::io::Read;
use std::path::{Path, PathBuf};

fn parts(path: &Path) -> (String, String) {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.contains(' ') => (stem.to_string(), format!(".{ext}")),
        _ => (name, String::new()),
    }
}

/// A stem without the mark of having been set aside, if it carries one.
fn plain(stem: &str) -> &str {
    if let Some(s) = stem.strip_suffix(" OLD") {
        return s;
    }
    match stem.rsplit_once(" OLD ") {
        Some((s, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => s,
        _ => stem,
    }
}

/// Is this the name of something that was set aside?
pub fn is_old(name: &str) -> bool {
    let (stem, _) = parts(Path::new(name));
    plain(&stem).len() != stem.len()
}

/// The name a set-aside file had before: `name.ext` for `name OLD 2.ext`. None for a
/// name that carries no such mark.
pub fn plain_name(name: &str) -> Option<String> {
    let (stem, ext) = parts(Path::new(name));
    let base = plain(&stem);
    (base.len() != stem.len()).then(|| format!("{base}{ext}"))
}

/// The first free name to set `path` aside under: `name OLD.ext`, `name OLD 2.ext`…
/// Something already set aside moves on to the next free number, not to "OLD OLD".
pub fn old_name(path: &Path) -> PathBuf {
    let (stem, ext) = parts(path);
    let base = plain(&stem).to_string();
    let mut n = 1;
    loop {
        let to = path.with_file_name(if n == 1 { format!("{base} OLD{ext}") } else { format!("{base} OLD {n}{ext}") });
        if std::fs::symlink_metadata(&to).is_err() {
            return to;
        }
        n += 1;
    }
}

/// Set aside what is at `path`, if anything is. Where it went.
pub fn aside(path: &Path) -> std::io::Result<Option<PathBuf>> {
    if std::fs::symlink_metadata(path).is_err() {
        return Ok(None);
    }
    let to = old_name(path);
    std::fs::rename(path, &to)?;
    Ok(Some(to))
}

/// Do two files hold the same thing: the same size, and the same read side by side?
pub fn same(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else { return false };
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else { return false };
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    let mut left = ma.len();
    while left > 0 {
        let n = left.min(1 << 20) as usize;
        if fa.read_exact(&mut ba[..n]).is_err() || fb.read_exact(&mut bb[..n]).is_err() || ba[..n] != bb[..n] {
            return false;
        }
        left -= n as u64;
    }
    true
}

/// Has what is at `path` been kept already: is a file set aside from this name, in the
/// same folder, the same as it?
pub fn kept(path: &Path) -> bool {
    let (stem, ext) = parts(path);
    let base = plain(&stem).to_string();
    let Some(dir) = path.parent() else { return false };
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let p = e.path();
        let (s, x) = parts(&p);
        p != path && x.eq_ignore_ascii_case(&ext) && s != plain(&s) && plain(&s) == base && same(&p, path)
    })
}

/// What putting a file in its place came to.
#[derive(Debug, PartialEq)]
pub enum Put {
    /// nothing was there
    New,
    /// the same was there already: nothing changed
    Same,
    /// something else was there: it was set aside, here
    Replaced(PathBuf),
}

impl Put {
    /// Words for a note, if something was set aside.
    pub fn said(&self, name: &str) -> Option<String> {
        match self {
            Put::Replaced(old) => Some(format!("{name} was made again and is not the same as before: the one before is kept as “{}”.", old.file_name().unwrap_or_default().to_string_lossy())),
            _ => None,
        }
    }
}

/// Put the finished file `made` at `path`. The same thing already there stays, and
/// `made` (a second copy of it) goes; anything else there is set aside first.
pub fn replace(made: &Path, path: &Path) -> std::io::Result<Put> {
    if std::fs::symlink_metadata(path).is_err() {
        std::fs::rename(made, path)?;
        return Ok(Put::New);
    }
    if same(made, path) {
        std::fs::remove_file(made)?;
        return Ok(Put::Same);
    }
    let old = aside(path)?.unwrap_or_else(|| path.to_path_buf());
    std::fs::rename(made, path)?;
    Ok(Put::Replaced(old))
}

/// Write `bytes` at `path` whole or not at all: into a file beside it, then moved into
/// place, so that nothing that reads `path`, and no crash or power cut, finds half of it
/// or finds it emptied.
pub fn whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    let part = path.with_file_name(format!(".{name}.{}.part", std::process::id()));
    let put = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&part)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&part, path)
    };
    put().inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })
}

/// Write `bytes` at `path`. The same thing already there is left; anything else there
/// is set aside first.
pub fn write(path: &Path, bytes: &[u8]) -> std::io::Result<Put> {
    match std::fs::read(path) {
        Ok(have) if have == bytes => Ok(Put::Same),
        Ok(_) => {
            let old = aside(path)?.unwrap_or_else(|| path.to_path_buf());
            whole(path, bytes)?;
            Ok(Put::Replaced(old))
        }
        Err(_) if std::fs::symlink_metadata(path).is_ok() => {
            // there, and not a file that can be read: it is still not written over
            let old = aside(path)?.unwrap_or_else(|| path.to_path_buf());
            whole(path, bytes)?;
            Ok(Put::Replaced(old))
        }
        Err(_) => {
            whole(path, bytes)?;
            Ok(Put::New)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_written_whole_or_not_at_all() {
        let dir = std::env::temp_dir().join(format!("wyvern-whole-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.join("backup.json");
        whole(&state, b"one").unwrap();
        whole(&state, b"two, and longer").unwrap();
        assert_eq!(std::fs::read(&state).unwrap(), b"two, and longer");
        // nothing is left beside it
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // where it cannot be put, what was there is still there, whole
        let gone = dir.join("no such folder/backup.json");
        assert!(whole(&gone, b"x").is_err());
        let over = dir.join("a folder");
        std::fs::create_dir_all(over.join("inside")).unwrap();
        assert!(whole(&over, b"x").is_err());
        assert!(over.join("inside").is_dir());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_is_replaced_is_kept_under_a_name_that_says_so() {
        let dir = std::env::temp_dir().join(format!("wyvern-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let notes = dir.join("NOTES - 10.20 Compose.txt");
        assert_eq!(write(&notes, b"one").unwrap(), Put::New);
        // written again the same: nothing changes, nothing is left behind
        assert_eq!(write(&notes, b"one").unwrap(), Put::Same);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // written again and different: the one before is kept, and each one after it
        assert_eq!(write(&notes, b"two").unwrap(), Put::Replaced(dir.join("NOTES - 10.20 Compose OLD.txt")));
        assert_eq!(write(&notes, b"three").unwrap(), Put::Replaced(dir.join("NOTES - 10.20 Compose OLD 2.txt")));
        assert_eq!((std::fs::read(dir.join("NOTES - 10.20 Compose OLD.txt")).unwrap(), std::fs::read(dir.join("NOTES - 10.20 Compose OLD 2.txt")).unwrap(), std::fs::read(&notes).unwrap()), (b"one".to_vec(), b"two".to_vec(), b"three".to_vec()));
        assert_eq!((plain_name("NOTES - 10.20 Compose OLD 2.txt"), plain_name("a OLD.mov"), plain_name("THE OLD MILL.mov")), (Some("NOTES - 10.20 Compose.txt".to_string()), Some("a.mov".to_string()), None));
        assert!(is_old("NOTES - 10.20 Compose OLD.txt") && is_old("a OLD 12.mov") && !is_old("NOTES - 10.20 Compose.txt") && !is_old("THE OLD MILL.mov") && !is_old("OLD 2 take.mov"));
        // something already set aside moves on to the next number
        assert_eq!(old_name(&dir.join("NOTES - 10.20 Compose OLD.txt")), dir.join("NOTES - 10.20 Compose OLD 3.txt"));
        // a name with no ending, and one that starts with a dot
        assert_eq!((old_name(&dir.join("README")), old_name(&dir.join(".hidden"))), (dir.join("README OLD"), dir.join(".hidden OLD")));

        // a file made again: the same comes to nothing, another sets the first aside
        let (render, part) = (dir.join("programme.mp4"), dir.join(".programme.part.mp4"));
        std::fs::write(&part, vec![1u8; 70_000]).unwrap();
        assert_eq!(replace(&part, &render).unwrap(), Put::New);
        std::fs::write(&part, vec![1u8; 70_000]).unwrap();
        assert_eq!(replace(&part, &render).unwrap(), Put::Same);
        assert!(!part.exists());
        let mut other = vec![1u8; 70_000];
        other[69_999] = 2;
        std::fs::write(&part, &other).unwrap();
        let put = replace(&part, &render).unwrap();
        assert_eq!(put, Put::Replaced(dir.join("programme OLD.mp4")));
        assert_eq!(put.said("programme.mp4").unwrap(), "programme.mp4 was made again and is not the same as before: the one before is kept as “programme OLD.mp4”.");
        assert_eq!((std::fs::read(&render).unwrap(), std::fs::read(dir.join("programme OLD.mp4")).unwrap().len()), (other, 70_000));
        // what is at a name is known to be kept when a file set aside from it is the same
        assert!(!kept(&render));
        std::fs::copy(&render, dir.join("programme OLD 2.mp4")).unwrap();
        assert!(kept(&render) && !kept(&notes));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

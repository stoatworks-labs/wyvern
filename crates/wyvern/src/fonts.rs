//! Fonts. A deck names the fonts it wants; whether they are there is a property of the
//! machine that opens it. Wyvern keeps a font library per show: whatever is in it
//! travels to the show machines with the decks, so a font counts as covered when it is
//! embedded in the deck, in the library, or one of the fonts that ship with Office.

use crate::db::{self, s};
use crate::Ctx;
use anyhow::{anyhow, bail, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Names compare without case, spaces or punctuation: "Gill Sans MT" is "gillsansmt".
pub fn norm(v: &str) -> String {
    v.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// Fonts installed with Office on both Windows and macOS: safe to assume on a show
/// machine that has PowerPoint.
const OFFICE: &[&str] = &[
    "Arial", "Arial Black", "Arial Narrow", "Arial Rounded MT Bold", "Aptos", "Aptos Display", "Aptos Narrow", "Aptos Light",
    "Aptos SemiBold", "Aptos Black", "Aptos ExtraBold", "Aptos Mono", "Aptos Serif", "Bahnschrift", "Baskerville Old Face",
    "Bell MT", "Bernard MT Condensed", "Book Antiqua", "Bookman Old Style", "Bookshelf Symbol 7", "Britannic Bold",
    "Brush Script MT", "Calibri", "Calibri Light", "Calisto MT", "Cambria", "Cambria Math", "Candara", "Candara Light",
    "Century", "Century Gothic", "Century Schoolbook", "Comic Sans MS", "Consolas", "Constantia", "Cooper Black", "Copperplate Gothic Bold",
    "Copperplate Gothic Light", "Corbel", "Corbel Light", "Courier New", "Franklin Gothic Book", "Franklin Gothic Medium",
    "Franklin Gothic Demi", "Franklin Gothic Heavy", "Franklin Gothic Medium Cond", "Gabriola", "Garamond", "Georgia",
    "Gill Sans MT", "Gill Sans MT Condensed", "Goudy Old Style", "Haettenschweiler", "Impact", "Lucida Console",
    "Lucida Sans Unicode", "Lucida Sans", "Lucida Bright", "Lucida Handwriting", "Marlett", "Microsoft Sans Serif",
    "Modern No. 20", "Monotype Corsiva", "MS Gothic", "MS PGothic", "MS Mincho", "MS Reference Sans Serif", "MT Extra",
    "Palatino Linotype", "Perpetua", "Rockwell", "Rockwell Condensed", "Rockwell Extra Bold", "Segoe Print", "Segoe Script",
    "Segoe UI", "Segoe UI Light", "Segoe UI Semibold", "Segoe UI Symbol", "Segoe UI Emoji", "Stencil", "Sylfaen", "Symbol",
    "Tahoma", "Times New Roman", "Trebuchet MS", "Tw Cen MT", "Tw Cen MT Condensed", "Verdana", "Webdings", "Wide Latin",
    "Wingdings", "Wingdings 2", "Wingdings 3",
];

pub fn is_office(name: &str) -> bool {
    static SET: OnceLock<BTreeSet<String>> = OnceLock::new();
    SET.get_or_init(|| OFFICE.iter().map(|f| norm(f)).collect()).contains(&norm(name))
}

fn is_font_file(p: &Path) -> bool {
    matches!(p.extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).as_deref(), Some("ttf" | "otf" | "ttc" | "otc"))
}

/// Family names (and one style) of every face in a font file.
pub fn families(path: &Path) -> Vec<(String, String)> {
    let Ok(data) = std::fs::read(path) else { return vec![] };
    let mut out: Vec<(String, String)> = Vec::new();
    for idx in 0..ttf_parser::fonts_in_collection(&data).unwrap_or(1) {
        let Ok(raw) = ttf_parser::RawFace::parse(&data, idx) else { continue };
        let Some(table) = raw.table(ttf_parser::Tag::from_bytes(b"name")).and_then(ttf_parser::name::Table::parse) else { continue };
        let mut fams = BTreeSet::new();
        let mut style = String::new();
        for n in table.names {
            // Old Mac-encoded records are plain bytes; the rest decode as Unicode.
            let Some(text) = n.to_string().or_else(|| (n.platform_id == ttf_parser::PlatformId::Macintosh).then(|| n.name.iter().map(|b| *b as char).collect())) else { continue };
            let text = text.trim().to_string();
            if text.is_empty() {
                continue;
            }
            match n.name_id {
                1 | 16 | 4 => {
                    fams.insert(text);
                }
                2 if style.is_empty() => style = text,
                _ => {}
            }
        }
        for f in fams {
            if !out.iter().any(|(x, _)| *x == f) {
                out.push((f, style.clone()));
            }
        }
    }
    out
}

fn system_dirs() -> Vec<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut d: Vec<PathBuf> = if cfg!(target_os = "macos") {
        vec![
            "/System/Library/Fonts".into(),
            "/Library/Fonts".into(),
            home.join("Library/Fonts"),
            // Office for Mac keeps its own fonts inside each app.
            "/Applications/Microsoft PowerPoint.app/Contents/Resources/DFonts".into(),
            home.join("Library/Group Containers/UBF8T346G9.Office/FontCache/4/CloudFonts"),
        ]
    } else if cfg!(windows) {
        let mut v = vec![PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts")];
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            v.push(PathBuf::from(l).join("Microsoft/Windows/Fonts"));
        }
        v
    } else {
        vec!["/usr/share/fonts".into(), "/usr/local/share/fonts".into(), home.join(".fonts"), home.join(".local/share/fonts")]
    };
    d.retain(|p| p.is_dir());
    d
}

type Index = HashMap<String, Vec<PathBuf>>;

fn cache() -> &'static Mutex<Option<std::sync::Arc<Index>>> {
    static C: OnceLock<Mutex<Option<std::sync::Arc<Index>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// Every font family installed on this computer, by normalised name. Read once and
/// kept; `refresh` re-reads.
pub fn installed(refresh: bool) -> std::sync::Arc<Index> {
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(ix), false) = (guard.as_ref(), refresh) {
        return ix.clone();
    }
    let mut ix: Index = HashMap::new();
    for dir in system_dirs() {
        for e in walkdir::WalkDir::new(dir).into_iter().flatten().filter(|e| e.file_type().is_file() && is_font_file(e.path())) {
            for (fam, _) in families(e.path()) {
                let v = ix.entry(norm(&fam)).or_default();
                if !v.iter().any(|p| p == e.path()) {
                    v.push(e.path().to_path_buf());
                }
            }
        }
    }
    let ix = std::sync::Arc::new(ix);
    *guard = Some(ix.clone());
    ix
}

/// Copy a font file, or every font in a folder, into the show's library.
pub fn add(ctx: &Ctx, show_id: i64, path: &Path) -> Result<usize> {
    let files: Vec<PathBuf> = if path.is_dir() {
        walkdir::WalkDir::new(path).into_iter().flatten().filter(|e| e.file_type().is_file() && is_font_file(e.path())).map(|e| e.into_path()).collect()
    } else if path.is_file() && is_font_file(path) {
        vec![path.to_path_buf()]
    } else {
        bail!("{} is not a font file (.ttf, .otf, .ttc) or a folder of them", path.display());
    };
    let dir = ctx.data_dir.join("fonts").join(show_id.to_string());
    std::fs::create_dir_all(&dir)?;
    let mut n = 0;
    for f in files {
        let fams = families(&f);
        if fams.is_empty() {
            continue;
        }
        let name = f.file_name().unwrap_or_default().to_string_lossy().to_string();
        let dest = dir.join(&name);
        if f != dest {
            std::fs::copy(&f, &dest).map_err(|e| anyhow!("cannot copy {name}: {e}"))?;
        }
        let c = ctx.db();
        for (fam, style) in fams {
            n += db::exec(
                &c,
                "INSERT OR IGNORE INTO fonts (show_id, family, key, style, file_name, path, created_at) VALUES (?,?,?,?,?,?,?)",
                &[json!(show_id), json!(fam), json!(norm(&fam)), json!(style), json!(name), json!(dest.to_string_lossy()), json!(db::now())],
            )?;
        }
    }
    Ok(n)
}

/// Add a family to the library from the fonts installed on this computer.
pub fn add_installed(ctx: &Ctx, show_id: i64, family: &str) -> Result<usize> {
    let ix = installed(false);
    let files = ix.get(&norm(family)).ok_or_else(|| anyhow!("{family} is not installed on this computer"))?;
    let mut n = 0;
    for f in files {
        n += add(ctx, show_id, f)?;
    }
    Ok(n)
}

pub fn remove_file(ctx: &Ctx, show_id: i64, file_name: &str) -> Result<()> {
    let c = ctx.db();
    for r in db::q(&c, "SELECT path FROM fonts WHERE show_id=? AND file_name=?", &[json!(show_id), json!(file_name)])? {
        let _ = std::fs::remove_file(s(&r, "path"));
    }
    db::exec(&c, "DELETE FROM fonts WHERE show_id=? AND file_name=?", &[json!(show_id), json!(file_name)])?;
    Ok(())
}

pub fn library_keys(c: &Connection, show_id: i64) -> Result<BTreeSet<String>> {
    Ok(db::q(c, "SELECT DISTINCT key FROM fonts WHERE show_id=?", &[json!(show_id)])?.iter().map(|r| s(r, "key")).collect())
}

/// Where a font stands for one deck: "embedded", "library", "office", "here" (on this
/// computer only: add it to the library) or "missing".
pub fn state(font: &Value, lib: &BTreeSet<String>, ix: &Index, assume_office: bool) -> &'static str {
    let name = s(font, "name");
    let key = norm(&name);
    if font["embedded"] == json!(true) {
        "embedded"
    } else if lib.contains(&key) {
        "library"
    } else if assume_office && is_office(&name) {
        "office"
    } else if ix.contains_key(&key) {
        "here"
    } else {
        "missing"
    }
}

/// Every font the show's current decks use, who uses it and whether it is covered.
pub fn report(c: &Connection, show_id: i64) -> Result<Value> {
    let ix = installed(false);
    let lib = library_keys(c, show_id)?;
    let mut used: BTreeMap<String, (String, Vec<Value>, bool, bool)> = BTreeMap::new();
    for d in db::q(c, "SELECT * FROM decks WHERE show_id=? AND kind='deck'", &[json!(show_id)])? {
        let Some(v) = crate::decks::current_version(c, &d)? else { continue };
        for f in v["meta"]["fonts"].as_array().cloned().unwrap_or_default() {
            let name = s(&f, "name");
            let e = used.entry(norm(&name)).or_insert_with(|| (name.clone(), Vec::new(), true, true));
            e.1.push(json!({"deck_id": d["id"], "deck": d["name"], "version": v["version"], "slides": f["slides"], "where": f["where"], "embedded": f["embedded"]}));
            e.2 &= f["embedded"] == json!(true);
            e.3 &= s(&f, "where") != "slides";
        }
    }
    let fonts: Vec<Value> = used
        .into_iter()
        .map(|(key, (name, decks, all_embedded, indirect))| {
            let st = state(&json!({"name": name, "embedded": all_embedded}), &lib, &ix, true);
            json!({"name": name, "key": key, "decks": decks, "state": st, "installed_here": ix.contains_key(&key),
                   "in_library": lib.contains(&key), "office": is_office(&name), "embedded": all_embedded, "indirect": indirect})
        })
        .collect();
    let mut library: BTreeMap<String, Value> = BTreeMap::new();
    for r in db::q(c, "SELECT * FROM fonts WHERE show_id=? ORDER BY family", &[json!(show_id)])? {
        let e = library.entry(s(&r, "file_name")).or_insert_with(|| json!({"file_name": r["file_name"], "families": [], "style": r["style"]}));
        e["families"].as_array_mut().unwrap().push(r["family"].clone());
    }
    Ok(json!({"fonts": fonts, "library": library.into_values().collect::<Vec<_>>(), "installed_count": ix.len()}))
}

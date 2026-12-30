//! The shared core: one SQLite file holding shows, spaces, sessions, storage and
//! everything the recording strand hangs off them. Rows travel as JSON objects.

use anyhow::{anyhow, Result};
use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Map, Value};
use std::path::Path;

/// Columns stored as JSON text and handed out parsed.
const JSON_COLS: &[&str] = &[
    "dates", "checks", "steps", "type_ids", "probe", "inspect_summary", "detail", "deck_checks",
    "deck_options", "meta", "copies", "colour", "finish", "sync", "bounds", "layers", "options",
    "fixed", "ruled", "conditions", "actions", "was", "ticks", "reading",
];

pub struct Table {
    pub name: &'static str,
    pub cols: &'static [&'static str],
    pub by_show: bool,
    pub order: &'static str,
}

/// Tables the generic CRUD endpoints may touch, and the columns a client may set.
pub const TABLES: &[Table] = &[
    Table {
        name: "shows",
        cols: &[
            "name", "code", "venue", "venue_address", "start_date", "end_date", "dates",
            "folder_name", "standard_id", "cascade_id", "time_source", "unsorted_template",
            "auto_inspect", "checks", "notes", "deck_template", "delivery_template", "deck_checks",
            "deck_options",
        ],
        by_show: false,
        order: "start_date DESC, id DESC",
    },
    Table {
        name: "spaces",
        cols: &[
            "show_id", "name", "code", "kind", "notes", "sort_order", "aspect", "delivery_location_id",
            "delivery_path", "camera_mask",
        ],
        by_show: true,
        order: "sort_order, name",
    },
    Table {
        name: "sessions",
        cols: &[
            "show_id", "space_id", "external_id", "title", "date", "start_time", "end_time",
            "speakers", "summary", "requirements", "track", "record", "notes", "deck_expected",
            "cut_start", "cut_end", "cut_note", "slide_blacks", "slide_blacks_why",
        ],
        by_show: true,
        order: "date, start_time, space_id",
    },
    Table {
        name: "storage_locations",
        cols: &["name", "kind", "path", "notes", "enabled"],
        by_show: false,
        order: "id",
    },
    Table {
        name: "storage_standards",
        cols: &["name", "copies", "verify", "algo", "notes"],
        by_show: false,
        order: "id",
    },
    Table {
        name: "cascades",
        cols: &["name", "steps", "notes"],
        by_show: false,
        order: "id",
    },
    Table {
        name: "recording_types",
        cols: &[
            "show_id", "code", "name", "content", "patterns", "folder_template",
            "name_template", "sort_order",
        ],
        by_show: true,
        order: "sort_order, id",
    },
    Table {
        name: "inputs",
        cols: &["show_id", "space_id", "name", "type_id", "label", "sort_order"],
        by_show: true,
        order: "space_id, sort_order, id",
    },
    Table {
        name: "transcode_presets",
        cols: &[
            "show_id", "name", "type_ids", "args", "ext", "folder_template", "name_template",
            "auto", "enabled", "colour", "proxy",
        ],
        by_show: true,
        order: "id",
    },
    Table {
        name: "luts",
        cols: &["name", "notes"],
        by_show: false,
        order: "name, id",
    },
    Table {
        name: "sound_chains",
        cols: &["name", "steps", "target", "ceiling", "notes"],
        by_show: false,
        order: "is_default DESC, name, id",
    },
    Table {
        name: "intakes",
        cols: &["label", "watch", "space_id", "note"],
        by_show: true,
        order: "id DESC",
    },
    Table {
        name: "decks",
        cols: &["name", "notes"],
        by_show: true,
        order: "id",
    },
    Table {
        name: "offloads",
        cols: &["label", "note"],
        by_show: true,
        order: "id DESC",
    },
    Table {
        name: "recorders",
        cols: &["show_id", "name", "kind", "address", "space_id", "type_id", "name_template", "clock_error", "card_format", "notes", "sort_order"],
        by_show: true,
        order: "sort_order, id",
    },
    Table {
        name: "graphics",
        cols: &["role", "space_id", "session_id", "name", "note"],
        by_show: true,
        order: "role, space_id, name, id",
    },
    Table {
        name: "ingest_rules",
        cols: &["show_id", "strand", "name", "enabled", "sort_order", "match_all", "conditions", "actions", "stop", "notes"],
        by_show: true,
        order: "strand DESC, sort_order, id",
    },
    Table {
        name: "layouts",
        cols: &["show_id", "name", "width", "height", "fps", "layers", "options", "enabled"],
        by_show: true,
        order: "id",
    },
];

pub fn table(name: &str) -> Result<&'static Table> {
    TABLES
        .iter()
        .find(|t| t.name == name)
        .ok_or_else(|| anyhow!("unknown table {name}"))
}

const SCHEMA: &str = r#"
CREATE TABLE shows (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, code TEXT DEFAULT '', venue TEXT DEFAULT '',
  venue_address TEXT DEFAULT '', start_date TEXT, end_date TEXT, dates TEXT,
  folder_name TEXT NOT NULL, standard_id INTEGER, cascade_id INTEGER,
  time_source TEXT NOT NULL DEFAULT 'auto',
  unsorted_template TEXT NOT NULL DEFAULT '01_INGEST/_UNSORTED/{source}/{relpath}',
  auto_inspect INTEGER NOT NULL DEFAULT 1, checks TEXT, notes TEXT DEFAULT '',
  created_at TEXT NOT NULL DEFAULT (datetime('now','localtime')));
CREATE TABLE spaces (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  name TEXT NOT NULL, code TEXT DEFAULT '', kind TEXT DEFAULT 'theatre', notes TEXT DEFAULT '',
  sort_order INTEGER DEFAULT 0);
CREATE TABLE sessions (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  space_id INTEGER REFERENCES spaces(id) ON DELETE SET NULL, external_id TEXT DEFAULT '',
  title TEXT NOT NULL DEFAULT '', date TEXT, start_time TEXT, end_time TEXT,
  speakers TEXT DEFAULT '', summary TEXT DEFAULT '', requirements TEXT DEFAULT '',
  track TEXT DEFAULT '', record INTEGER NOT NULL DEFAULT 1, notes TEXT DEFAULT '');
CREATE TABLE storage_locations (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'local',
  path TEXT NOT NULL DEFAULT '', notes TEXT DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1);
CREATE TABLE storage_standards (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, copies INTEGER NOT NULL DEFAULT 1,
  verify TEXT NOT NULL DEFAULT 'checksum', algo TEXT NOT NULL DEFAULT 'xxh64',
  notes TEXT DEFAULT '');
CREATE TABLE cascades (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, steps TEXT NOT NULL DEFAULT '[]',
  notes TEXT DEFAULT '');
CREATE TABLE recording_types (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  code TEXT NOT NULL, name TEXT DEFAULT '', content TEXT NOT NULL DEFAULT 'programme',
  patterns TEXT DEFAULT '', folder_template TEXT NOT NULL, name_template TEXT NOT NULL DEFAULT '{original}',
  sort_order INTEGER DEFAULT 0);
CREATE TABLE transcode_presets (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  name TEXT NOT NULL, type_ids TEXT NOT NULL DEFAULT '[]', args TEXT NOT NULL, ext TEXT NOT NULL,
  folder_template TEXT NOT NULL, name_template TEXT NOT NULL DEFAULT '{stem}',
  auto INTEGER NOT NULL DEFAULT 0, enabled INTEGER NOT NULL DEFAULT 1);
CREATE TABLE offloads (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  source_path TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', space_id INTEGER, type_id INTEGER,
  auto_copy INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL DEFAULT 'scanning',
  note TEXT DEFAULT '', created_at TEXT NOT NULL);
CREATE TABLE assets (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  offload_id INTEGER REFERENCES offloads(id) ON DELETE SET NULL,
  source_path TEXT NOT NULL, rel_path TEXT NOT NULL, file_name TEXT NOT NULL,
  size INTEGER NOT NULL, mtime INTEGER NOT NULL, kind TEXT NOT NULL DEFAULT 'other',
  probe TEXT, duration REAL, width INTEGER, height INTEGER, fps REAL, vcodec TEXT, acodec TEXT,
  channels INTEGER, timecode TEXT, rec_start TEXT, rec_end TEXT,
  space_id INTEGER REFERENCES spaces(id) ON DELETE SET NULL,
  type_id INTEGER REFERENCES recording_types(id) ON DELETE SET NULL,
  session_id INTEGER REFERENCES sessions(id) ON DELETE SET NULL,
  sort_status TEXT NOT NULL DEFAULT 'unsorted', sort_note TEXT DEFAULT '', dest_rel TEXT,
  hash TEXT, hash_algo TEXT, status TEXT NOT NULL DEFAULT 'scanned', duplicate_of INTEGER,
  error TEXT, verdict TEXT, inspect_summary TEXT, inspected_at TEXT, created_at TEXT NOT NULL);
CREATE INDEX assets_show ON assets(show_id);
CREATE TABLE asset_copies (
  id INTEGER PRIMARY KEY, asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
  step INTEGER NOT NULL, location_id INTEGER, path TEXT NOT NULL, rel TEXT NOT NULL,
  status TEXT NOT NULL, method TEXT, hash TEXT, error TEXT, at TEXT,
  UNIQUE(asset_id, step));
CREATE TABLE events (
  id INTEGER PRIMARY KEY, asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
  check_id TEXT NOT NULL, start REAL, end REAL, confidence TEXT, detail TEXT, snapshot TEXT);
CREATE INDEX events_asset ON events(asset_id);
CREATE TABLE transcodes (
  id INTEGER PRIMARY KEY, asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
  preset_id INTEGER NOT NULL, status TEXT NOT NULL, out_path TEXT, error TEXT, at TEXT,
  UNIQUE(asset_id, preset_id));
CREATE TABLE jobs (
  id INTEGER PRIMARY KEY, kind TEXT NOT NULL, show_id INTEGER, asset_id INTEGER,
  offload_id INTEGER, ref_id INTEGER, status TEXT NOT NULL DEFAULT 'queued',
  progress REAL NOT NULL DEFAULT 0, message TEXT DEFAULT '', label TEXT DEFAULT '',
  created_at TEXT NOT NULL, started_at TEXT, finished_at TEXT);
CREATE INDEX jobs_status ON jobs(status);
INSERT INTO storage_standards (name, copies, verify, algo, notes) VALUES
  ('No backup', 1, 'none', 'xxh64', 'One copy, not verified. Fast, and nothing protects you.'),
  ('Two places', 2, 'size', 'xxh64', 'Two copies, each checked by size only.'),
  ('Two places, checksum verified', 2, 'checksum', 'xxh64', 'Two copies, each read back and compared by checksum.'),
  ('Three places, checksum verified', 3, 'checksum', 'xxh64', 'Three copies, each read back and compared by checksum.');
"#;

/// Version 2: the presentation strand.
const SCHEMA_2: &str = r#"
ALTER TABLE shows ADD COLUMN deck_template TEXT NOT NULL DEFAULT '03_PRESENTATIONS/Day{daynum}_{date}/{space}/{start}_{speakers}';
ALTER TABLE shows ADD COLUMN delivery_template TEXT NOT NULL DEFAULT 'Day{daynum}_{date}/{start} {speakers} - {title}';
ALTER TABLE shows ADD COLUMN deck_checks TEXT;
ALTER TABLE shows ADD COLUMN deck_options TEXT;
ALTER TABLE spaces ADD COLUMN aspect TEXT DEFAULT '16:9';
ALTER TABLE spaces ADD COLUMN delivery_location_id INTEGER;
ALTER TABLE spaces ADD COLUMN delivery_path TEXT DEFAULT '';
ALTER TABLE sessions ADD COLUMN deck_expected INTEGER NOT NULL DEFAULT 1;
CREATE TABLE intakes (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  source TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'folder', label TEXT NOT NULL DEFAULT '',
  watch INTEGER NOT NULL DEFAULT 0, space_id INTEGER, session_id INTEGER, status TEXT NOT NULL DEFAULT 'new',
  note TEXT DEFAULT '', last_scan TEXT, created_at TEXT NOT NULL);
CREATE TABLE decks (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  session_id INTEGER REFERENCES sessions(id) ON DELETE SET NULL, space_id INTEGER,
  kind TEXT NOT NULL DEFAULT 'deck', name TEXT NOT NULL, key TEXT NOT NULL, dir_rel TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'received', sort_status TEXT NOT NULL DEFAULT 'auto', sort_note TEXT DEFAULT '',
  approved_version_id INTEGER, delivered_version_id INTEGER, delivered_hash TEXT, delivered_path TEXT,
  delivered_at TEXT, notes TEXT DEFAULT '', created_at TEXT NOT NULL);
CREATE INDEX decks_show ON decks(show_id);
CREATE TABLE deck_versions (
  id INTEGER PRIMARY KEY, deck_id INTEGER NOT NULL REFERENCES decks(id) ON DELETE CASCADE,
  show_id INTEGER NOT NULL, intake_id INTEGER, version INTEGER NOT NULL, origin TEXT NOT NULL DEFAULT 'intake',
  source_path TEXT NOT NULL, file_name TEXT NOT NULL, format TEXT NOT NULL, size INTEGER NOT NULL,
  mtime INTEGER NOT NULL, hash TEXT NOT NULL, stored_rel TEXT NOT NULL, copies TEXT,
  status TEXT NOT NULL DEFAULT 'received', error TEXT, meta TEXT, verdict TEXT, inspect_summary TEXT,
  inspected_at TEXT, created_at TEXT NOT NULL);
CREATE INDEX deck_versions_deck ON deck_versions(deck_id);
CREATE TABLE deck_findings (
  id INTEGER PRIMARY KEY, version_id INTEGER NOT NULL REFERENCES deck_versions(id) ON DELETE CASCADE,
  check_id TEXT NOT NULL, confidence TEXT, slide INTEGER, detail TEXT);
CREATE TABLE deck_outputs (
  id INTEGER PRIMARY KEY, version_id INTEGER NOT NULL REFERENCES deck_versions(id) ON DELETE CASCADE,
  kind TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', path TEXT, status TEXT NOT NULL, error TEXT,
  detail TEXT, at TEXT, UNIQUE(version_id, kind, label));
CREATE TABLE fonts (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  family TEXT NOT NULL, key TEXT NOT NULL, style TEXT DEFAULT '', file_name TEXT NOT NULL, path TEXT NOT NULL,
  created_at TEXT NOT NULL, UNIQUE(show_id, file_name, family));
"#;

/// Version 3: colour. What each recording's colour was found to be (and what it has
/// been set to by hand), what a transcode preset does about it, and imported LUTs.
const SCHEMA_3: &str = r#"
ALTER TABLE assets ADD COLUMN colour TEXT;
ALTER TABLE assets ADD COLUMN colour_space TEXT;
ALTER TABLE transcode_presets ADD COLUMN colour TEXT;
ALTER TABLE transcodes ADD COLUMN note TEXT;
CREATE TABLE luts (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, file_name TEXT NOT NULL, size INTEGER NOT NULL,
  title TEXT DEFAULT '', notes TEXT DEFAULT '', created_at TEXT NOT NULL);
-- Shows that were here already get the preset a new show starts with (see seed_show),
-- in the folders their other presets use. It runs only when asked for.
INSERT INTO transcode_presets (show_id, name, args, ext, folder_template, name_template, colour)
SELECT s.id, 'ProRes 422 HQ, Rec.709 via ACES', '-c:v prores_ks -profile:v 3 -c:a pcm_s24le', 'mov',
       COALESCE((SELECT p.folder_template FROM transcode_presets p WHERE p.show_id=s.id ORDER BY p.id LIMIT 1), '02_TRANSCODES/{preset}/Day{daynum}_{date}/{space}'),
       '{stem}', '{"transform":"aces","from":"auto","to":"aces_rec709","pix":"yuv422p10le","matrix":"bt709","range":"limited"}'
FROM shows s;
"#;

/// Version 4: a file that goes with a recording (a camera's sidecar) is tied to it.
const SCHEMA_4: &str = r#"
ALTER TABLE assets ADD COLUMN companion_of INTEGER;
"#;

/// Version 5: finishing. A show's settings for the work done after recordings are safe.
const SCHEMA_5: &str = r#"
ALTER TABLE shows ADD COLUMN finish TEXT;
"#;

/// Version 6: where a recording's sound was found against the programme.
const SCHEMA_6: &str = r#"
ALTER TABLE assets ADD COLUMN sync TEXT;
"#;

/// Version 7: files made from recordings and for sessions (repaired sound, voice tracks,
/// patches, finished sessions, cut lists).
const SCHEMA_7: &str = r#"
CREATE TABLE outputs (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  asset_id INTEGER REFERENCES assets(id) ON DELETE CASCADE,
  session_id INTEGER REFERENCES sessions(id) ON DELETE CASCADE,
  kind TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', path TEXT,
  status TEXT NOT NULL DEFAULT 'done', error TEXT, detail TEXT, at TEXT);
CREATE INDEX outputs_show ON outputs(show_id, kind);
CREATE INDEX outputs_asset ON outputs(asset_id);
CREATE INDEX outputs_session ON outputs(session_id);
"#;

/// Version 8: where each talk starts and ends, the show's graphics, and the layouts
/// finished sessions are built to.
const SCHEMA_8: &str = r#"
ALTER TABLE sessions ADD COLUMN bounds TEXT;
ALTER TABLE sessions ADD COLUMN cut_start TEXT;
ALTER TABLE sessions ADD COLUMN cut_end TEXT;
ALTER TABLE sessions ADD COLUMN cut_note TEXT;
CREATE TABLE graphics (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  role TEXT NOT NULL DEFAULT 'other',
  space_id INTEGER REFERENCES spaces(id) ON DELETE SET NULL,
  session_id INTEGER REFERENCES sessions(id) ON DELETE SET NULL,
  name TEXT NOT NULL, path TEXT NOT NULL, width INTEGER, height INTEGER, duration REAL,
  note TEXT DEFAULT '', at TEXT);
CREATE INDEX graphics_show ON graphics(show_id, role);
CREATE TABLE layouts (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  name TEXT NOT NULL, width INTEGER NOT NULL DEFAULT 1920, height INTEGER NOT NULL DEFAULT 1080,
  fps REAL NOT NULL DEFAULT 25, layers TEXT, options TEXT, enabled INTEGER NOT NULL DEFAULT 1);
"#;

/// Version 9: what a person has set over what was worked out, what the show's ingest
/// filters set, a note on a recording, and the filters themselves. Recordings placed by
/// hand before this keep their places: all three are theirs.
/// Version 10: changes on the day. A session keeps how the schedule had it before it
/// changed (`was`), when and why; a cancelled session stays, marked.
const SCHEMA_10: &str = r#"
ALTER TABLE sessions ADD COLUMN cancelled INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN was TEXT;
ALTER TABLE sessions ADD COLUMN changed_at TEXT;
ALTER TABLE sessions ADD COLUMN change_note TEXT DEFAULT '';
"#;

/// Version 11: artwork is known by what is in it, and a piece that a later one has taken
/// the place of stays, marked.
const SCHEMA_11: &str = r#"
ALTER TABLE graphics ADD COLUMN hash TEXT;
ALTER TABLE graphics ADD COLUMN superseded_by INTEGER;
ALTER TABLE graphics ADD COLUMN superseded_at TEXT;
"#;

/// Version 12: a session can say what the black flashes in its slides are: left to what
/// was found (''), the deck's own ('leave') or faults all the same ('patch'), with why.
/// And a recording whose file was replaced at its source under the same name is marked
/// (status 'replaced') with the one that took its place.
const SCHEMA_12: &str = r#"
ALTER TABLE sessions ADD COLUMN slide_blacks TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN slide_blacks_why TEXT DEFAULT '';
ALTER TABLE assets ADD COLUMN replaced_by INTEGER;
"#;

/// Version 13: a part of a space's camera picture that the fault checks leave out (the
/// room's own screen in a locked-off shot): left, top, width, height, in percent.
/// When a job last said anything (`jobs.said_at`): a job that is stuck looks like one
/// that is running, and is told from it by its output having stopped.
/// And who a piece of artwork filed to a session was made for (the session's title and
/// speakers as they were when it was filed): a slot's artwork is the other speaker's
/// after a swap. Pieces already filed are taken to be for the session as it is now,
/// or as the schedule had it if they were read before it changed on the day.
/// Version 14: a chain of custody for every recording (each hash taken of it, where
/// and when, from the card to the last copy), what has been sent up to each remote
/// location, and presets that make proxies for editing.
const SCHEMA_14: &str = r#"
CREATE TABLE custody (
  id INTEGER PRIMARY KEY, asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
  at TEXT NOT NULL, event TEXT NOT NULL, step INTEGER, location_id INTEGER, path TEXT,
  algo TEXT, hash TEXT, ok INTEGER NOT NULL DEFAULT 1, note TEXT DEFAULT '');
CREATE INDEX custody_asset ON custody(asset_id);
CREATE TABLE uploads (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  location_id INTEGER NOT NULL, rel TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
  algo TEXT, hash TEXT, status TEXT NOT NULL, at TEXT NOT NULL,
  UNIQUE(show_id, location_id, rel));
ALTER TABLE transcode_presets ADD COLUMN proxy INTEGER NOT NULL DEFAULT 0;
INSERT INTO transcode_presets (show_id, name, args, ext, folder_template, name_template, proxy)
SELECT s.id, 'Proxy for editing (ProRes Proxy, half size)', '-vf scale=trunc(iw/4)*2:trunc(ih/4)*2 -c:v prores_ks -profile:v 0 -c:a pcm_s16le', 'mov', '{filed}/Proxy', '{stem}', 1
FROM shows s;
"#;

/// Version 15: ingest stations. A show held on a Wyvern server can be offloaded into from
/// another computer (a station): the station keeps a copy of the show, its rows tied to
/// the server's by `remote_id`, and sends each recording up; the server keeps where each
/// one was read (`station`) and the file as it arrived (`received`) until it is filed. A
/// server's password is kept apart from its location, so no page ever reads it back.
const SCHEMA_15: &str = r#"
ALTER TABLE shows ADD COLUMN remote TEXT;
ALTER TABLE spaces ADD COLUMN remote_id INTEGER;
ALTER TABLE sessions ADD COLUMN remote_id INTEGER;
ALTER TABLE recording_types ADD COLUMN remote_id INTEGER;
ALTER TABLE ingest_rules ADD COLUMN remote_id INTEGER;
ALTER TABLE offloads ADD COLUMN station TEXT;
ALTER TABLE assets ADD COLUMN station TEXT;
ALTER TABLE assets ADD COLUMN received TEXT;
CREATE TABLE station_secrets (location_id INTEGER PRIMARY KEY, password TEXT NOT NULL);
"#;

/// Version 16: the library of sound chains a voice track is made through; the chains a
/// new library starts with are put in by `chains::seed` when it is opened.
const SCHEMA_16: &str = r#"
CREATE TABLE sound_chains (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, steps TEXT NOT NULL DEFAULT '[]',
  target REAL NOT NULL DEFAULT -17, ceiling REAL NOT NULL DEFAULT -1.5, notes TEXT DEFAULT '',
  is_default INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime')));
"#;

/// Version 17: the machines that record at a show, and what each needs. An offload keeps
/// whose card it was: the recorder's name, its room, and the seconds its times are moved
/// by, as they were when the card was read.
const SCHEMA_17: &str = r#"
CREATE TABLE recorders (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  uid TEXT NOT NULL DEFAULT (lower(hex(randomblob(8)))), name TEXT NOT NULL, kind TEXT NOT NULL,
  address TEXT NOT NULL DEFAULT '', space_id INTEGER REFERENCES spaces(id) ON DELETE SET NULL,
  type_id INTEGER REFERENCES recording_types(id) ON DELETE SET NULL, name_template TEXT DEFAULT '',
  clock_error INTEGER NOT NULL DEFAULT 0, card_format TEXT NOT NULL DEFAULT '', remote_id INTEGER, ticks TEXT, reading TEXT, notes TEXT DEFAULT '',
  sort_order INTEGER NOT NULL DEFAULT 0);
CREATE INDEX recorders_show ON recorders(show_id);
ALTER TABLE offloads ADD COLUMN recorder TEXT NOT NULL DEFAULT '';
ALTER TABLE offloads ADD COLUMN recorder_space_id INTEGER;
ALTER TABLE offloads ADD COLUMN shift INTEGER NOT NULL DEFAULT 0;
"#;

/// Version 18: input maps. What each input of a space's recorder is, by the name in its
/// files. A recording keeps which input it is of, the number its recorder gave it, and,
/// where another was filed under its name first, which.
const SCHEMA_18: &str = r#"
CREATE TABLE inputs (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  space_id INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE, name TEXT NOT NULL,
  type_id INTEGER REFERENCES recording_types(id) ON DELETE SET NULL, label TEXT NOT NULL DEFAULT '',
  sort_order INTEGER NOT NULL DEFAULT 0, remote_id INTEGER);
CREATE INDEX inputs_space ON inputs(space_id);
ALTER TABLE assets ADD COLUMN input_id INTEGER REFERENCES inputs(id) ON DELETE SET NULL;
ALTER TABLE assets ADD COLUMN seq TEXT NOT NULL DEFAULT '';
ALTER TABLE assets ADD COLUMN clash INTEGER;
"#;

const SCHEMA_13: &str = r#"
ALTER TABLE spaces ADD COLUMN camera_mask TEXT DEFAULT '';
ALTER TABLE jobs ADD COLUMN said_at TEXT;
ALTER TABLE graphics ADD COLUMN for_title TEXT;
ALTER TABLE graphics ADD COLUMN for_speakers TEXT;
UPDATE graphics SET for_title=(SELECT title FROM sessions s WHERE s.id=graphics.session_id),
                    for_speakers=(SELECT speakers FROM sessions s WHERE s.id=graphics.session_id)
 WHERE session_id IS NOT NULL;
UPDATE graphics SET for_title=(SELECT json_extract(s.was, '$.title') FROM sessions s WHERE s.id=graphics.session_id),
                    for_speakers=(SELECT json_extract(s.was, '$.speakers') FROM sessions s WHERE s.id=graphics.session_id)
 WHERE session_id IS NOT NULL
   AND EXISTS (SELECT 1 FROM sessions s WHERE s.id=graphics.session_id AND s.was IS NOT NULL AND s.changed_at IS NOT NULL AND graphics.at < s.changed_at);
"#;

const SCHEMA_9: &str = r#"
ALTER TABLE assets ADD COLUMN fixed TEXT;
ALTER TABLE assets ADD COLUMN ruled TEXT;
ALTER TABLE assets ADD COLUMN note TEXT DEFAULT '';
UPDATE assets SET fixed=json_object('space_id', space_id, 'type_id', type_id, 'session_id', session_id) WHERE sort_status='manual';
CREATE TABLE ingest_rules (
  id INTEGER PRIMARY KEY, show_id INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
  strand TEXT NOT NULL DEFAULT 'recording', name TEXT NOT NULL DEFAULT '',
  enabled INTEGER NOT NULL DEFAULT 1, sort_order INTEGER NOT NULL DEFAULT 0,
  match_all INTEGER NOT NULL DEFAULT 1, conditions TEXT NOT NULL DEFAULT '[]',
  actions TEXT NOT NULL DEFAULT '{}', stop INTEGER NOT NULL DEFAULT 0, notes TEXT DEFAULT '');
CREATE INDEX ingest_rules_show ON ingest_rules(show_id, strand);
"#;

pub fn open(path: &Path) -> Result<Connection> {
    let c = Connection::open(path)?;
    c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")?;
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v < 1 {
        c.execute_batch(&format!("BEGIN; {SCHEMA} PRAGMA user_version=1; COMMIT;"))?;
    }
    if v < 2 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_2} PRAGMA user_version=2; COMMIT;"))?;
    }
    if v < 3 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_3} PRAGMA user_version=3; COMMIT;"))?;
    }
    if v < 4 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_4} PRAGMA user_version=4; COMMIT;"))?;
    }
    if v < 5 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_5} PRAGMA user_version=5; COMMIT;"))?;
    }
    if v < 6 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_6} PRAGMA user_version=6; COMMIT;"))?;
    }
    if v < 7 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_7} PRAGMA user_version=7; COMMIT;"))?;
    }
    if v < 8 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_8} PRAGMA user_version=8; COMMIT;"))?;
    }
    if v < 9 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_9} PRAGMA user_version=9; COMMIT;"))?;
    }
    if v < 10 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_10} PRAGMA user_version=10; COMMIT;"))?;
    }
    if v < 11 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_11} PRAGMA user_version=11; COMMIT;"))?;
    }
    if v < 12 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_12} PRAGMA user_version=12; COMMIT;"))?;
    }
    if v < 13 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_13} PRAGMA user_version=13; COMMIT;"))?;
    }
    if v < 14 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_14} PRAGMA user_version=14; COMMIT;"))?;
    }
    if v < 15 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_15} PRAGMA user_version=15; COMMIT;"))?;
    }
    if v < 16 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_16} PRAGMA user_version=16; COMMIT;"))?;
        crate::chains::seed(&c)?;
    }
    if v < 17 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_17} PRAGMA user_version=17; COMMIT;"))?;
    }
    if v < 18 {
        c.execute_batch(&format!("BEGIN; {SCHEMA_18} PRAGMA user_version=18; COMMIT;"))?;
    }
    // Anything that was mid-flight when the app last stopped goes back in the queue.
    c.execute("UPDATE jobs SET status='queued', progress=0 WHERE status='running'", [])?;
    Ok(c)
}

/// A database of its own in memory, at the latest version: for tests.
#[cfg(test)]
pub fn open_memory() -> Result<Connection> {
    open(Path::new(":memory:"))
}

pub fn now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn to_sql(v: &Value) -> Sql {
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(*b as i64),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Sql::Integer(i),
            None => Sql::Real(n.as_f64().unwrap_or(0.0)),
        },
        Value::String(s) => Sql::Text(s.clone()),
        other => Sql::Text(other.to_string()),
    }
}

/// Run a query and return each row as a JSON object.
pub fn q(c: &Connection, sql: &str, params: &[Value]) -> Result<Vec<Value>> {
    let mut st = c.prepare(sql)?;
    let names: Vec<String> = st.column_names().into_iter().map(|s| s.to_string()).collect();
    let mut rows = st.query(params_from_iter(params.iter().map(to_sql)))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let mut m = Map::new();
        for (i, n) in names.iter().enumerate() {
            let v = match r.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(i) => json!(i),
                ValueRef::Real(f) => json!(f),
                ValueRef::Text(t) => {
                    let s = String::from_utf8_lossy(t).to_string();
                    if JSON_COLS.contains(&n.as_str()) {
                        serde_json::from_str(&s).unwrap_or(Value::String(s))
                    } else {
                        Value::String(s)
                    }
                }
                ValueRef::Blob(_) => Value::Null,
            };
            m.insert(n.clone(), v);
        }
        out.push(Value::Object(m));
    }
    Ok(out)
}

pub fn one(c: &Connection, sql: &str, params: &[Value]) -> Result<Option<Value>> {
    Ok(q(c, sql, params)?.into_iter().next())
}

pub fn must(c: &Connection, sql: &str, params: &[Value], what: &str) -> Result<Value> {
    one(c, sql, params)?.ok_or_else(|| anyhow!("{what} not found"))
}

pub fn exec(c: &Connection, sql: &str, params: &[Value]) -> Result<usize> {
    Ok(c.execute(sql, params_from_iter(params.iter().map(to_sql)))?)
}

pub fn insert(c: &Connection, sql: &str, params: &[Value]) -> Result<i64> {
    exec(c, sql, params)?;
    Ok(c.last_insert_rowid())
}

/// Insert the whitelisted fields of `body` into `t`.
pub fn insert_row(c: &Connection, t: &Table, body: &Value) -> Result<i64> {
    let mut cols = Vec::new();
    let mut vals = Vec::new();
    for col in t.cols {
        if let Some(v) = body.get(*col) {
            cols.push(*col);
            vals.push(v.clone());
        }
    }
    if cols.is_empty() {
        return Err(anyhow!("nothing to insert"));
    }
    let marks = vec!["?"; cols.len()].join(",");
    insert(
        c,
        &format!("INSERT INTO {} ({}) VALUES ({})", t.name, cols.join(","), marks),
        &vals,
    )
}

pub fn update_row(c: &Connection, t: &Table, id: i64, body: &Value) -> Result<()> {
    let mut sets = Vec::new();
    let mut vals = Vec::new();
    for col in t.cols {
        if let Some(v) = body.get(*col) {
            sets.push(format!("{col}=?"));
            vals.push(v.clone());
        }
    }
    if sets.is_empty() {
        return Ok(());
    }
    vals.push(json!(id));
    exec(
        c,
        &format!("UPDATE {} SET {} WHERE id=?", t.name, sets.join(",")),
        &vals,
    )?;
    Ok(())
}

pub fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

pub fn i(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(|x| x.as_i64())
}

pub fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| x.as_f64())
}

/// The days a show runs on: the explicit list if given, otherwise start..=end.
pub fn show_dates(show: &Value) -> Vec<String> {
    if let Some(a) = show.get("dates").and_then(|d| d.as_array()) {
        let v: Vec<String> = a.iter().filter_map(|x| x.as_str().map(String::from)).collect();
        if !v.is_empty() {
            return v;
        }
    }
    let p = |k: &str| chrono::NaiveDate::parse_from_str(&s(show, k), "%Y-%m-%d").ok();
    match (p("start_date"), p("end_date").or(p("start_date"))) {
        (Some(a), Some(b)) if b >= a && (b - a).num_days() < 60 => a
            .iter_days()
            .take((b - a).num_days() as usize + 1)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .collect(),
        (Some(a), _) => vec![a.format("%Y-%m-%d").to_string()],
        _ => vec![],
    }
}

/// What a new show starts with: recording types, transcode presets, default checks.
pub fn seed_show(c: &Connection, show_id: i64) -> Result<()> {
    let folder = "01_INGEST/Day{daynum}_{date}/{space}/{type}";
    let types = [
        ("PGM", "Programme", "programme", "PROGRAM,PROGRAMME,MIX,TX"),
        ("CAM-ISO", "Camera ISO", "camera", "CAM,CAMERA,ISO"),
        ("SLIDES-ISO", "Slides ISO", "slides", "SLIDES,SLIDE,PPT,GFX,GRAPHICS"),
        ("AUDIO", "Audio", "audio", "WAV,SOUND,MULTITRACK"),
    ];
    for (n, (code, name, content, pat)) in types.iter().enumerate() {
        exec(
            c,
            "INSERT INTO recording_types (show_id, code, name, content, patterns, folder_template, name_template, sort_order) VALUES (?,?,?,?,?,?,?,?)",
            &[json!(show_id), json!(code), json!(name), json!(content), json!(pat), json!(folder), json!("{original}"), json!(n)],
        )?;
    }
    let tfolder = "02_TRANSCODES/{preset}/Day{daynum}_{date}/{space}";
    let presets = [
        ("Proxy H.264 1080p", "-c:v libx264 -preset veryfast -crf 23 -vf scale=-2:1080 -pix_fmt yuv420p -c:a aac -b:a 160k -movflags +faststart", "mp4"),
        ("ProRes 422 LT", "-c:v prores_ks -profile:v 1 -c:a pcm_s24le", "mov"),
        ("Audio WAV 48k", "-vn -c:a pcm_s24le -ar 48000", "wav"),
        ("Review MP3", "-vn -c:a libmp3lame -b:a 128k", "mp3"),
    ];
    for (name, args, ext) in presets {
        exec(
            c,
            "INSERT INTO transcode_presets (show_id, name, args, ext, folder_template, name_template) VALUES (?,?,?,?,?,?)",
            &[json!(show_id), json!(name), json!(args), json!(ext), json!(tfolder), json!("{stem}")],
        )?;
    }
    // A proxy goes in a Proxy folder beside the recording it is of, under the same name:
    // where DaVinci Resolve looks for one, and what a remote editor is sent first.
    exec(
        c,
        "INSERT INTO transcode_presets (show_id, name, args, ext, folder_template, name_template, proxy) VALUES (?,?,?,?,?,?,1)",
        &[json!(show_id), json!("Proxy for editing (ProRes Proxy, half size)"), json!("-vf scale=trunc(iw/4)*2:trunc(ih/4)*2 -c:v prores_ks -profile:v 0 -c:a pcm_s16le"), json!("mov"), json!("{filed}/Proxy"), json!("{stem}")],
    )?;
    // Log camera recordings to a finished Rec.709 picture; recordings that already are
    // one pass through it untouched.
    exec(
        c,
        "INSERT INTO transcode_presets (show_id, name, args, ext, folder_template, name_template, colour) VALUES (?,?,?,?,?,?,?)",
        &[
            json!(show_id), json!("ProRes 422 HQ, Rec.709 via ACES"), json!("-c:v prores_ks -profile:v 3 -c:a pcm_s24le"), json!("mov"),
            json!(tfolder), json!("{stem}"),
            json!({"transform": "aces", "from": "auto", "to": "aces_rec709", "pix": "yuv422p10le", "matrix": "bt709", "range": "limited"}),
        ],
    )?;
    Ok(())
}

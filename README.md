# Wyvern

Event content management. A local server with a browser UI, run from the menu bar /
system tray. Two strands of work sit on one shared core:

- **Shared core** — shows, dates and venue, spaces (theatres / stages / zones), sessions
  with times, speakers, summaries and production requirements, CSV schedule import with
  column mapping, and storage: locations, standards and cascades.
- **Recording** — offload from recording media, metadata analysis, automatic sorting with
  manual override, inspection for capture faults, a per-type storage scheme inside the
  show folder, and transcode presets.
- **Presentation** and **signage** — not built yet.

Everything is in one SQLite file (`wyvern.db`) in the data folder.

## Run

Needs Rust, and `ffmpeg` + `ffprobe` on the machine (`brew install ffmpeg`). `rclone` is
only needed for cloud and rclone storage locations.

```bash
cargo run --release
```

Opens `http://127.0.0.1:47600/` and puts an icon in the menu bar (Open / Quit).

| Flag | |
| --- | --- |
| `--bind HOST:PORT` | address to serve on (default `127.0.0.1:47600`) |
| `--data-dir DIR` | where the database and inspection snapshots live (default: the OS app-data folder, `wyvern/`) |
| `--headless` | no tray icon; run until interrupted |
| `--no-open` | do not open the browser at start |

There is no login: keep it bound to localhost unless the network is trusted.

`WYVERN_STATIC=crates/wyvern/static` serves the UI from disk instead of the copy compiled
into the binary, for UI work without rebuilding.

## How recording works

1. **Storage** — add locations (local, DAS, NAS mount, cloud or rclone remote), pick a
   standard (how many copies, verified how) and a cascade (write to X, then copy to Y).
2. **Offload** — point at a card or folder. Every file is read with ffprobe, sorted, and
   copied through the cascade. Copies are written to a temporary name, hashed while
   being written (xxHash64 or SHA-256), renamed, then read back and compared. The source
   is never changed. A recording is *safe* once it has as many verified copies as the
   standard asks; an offload whose files are all safe says the source can be wiped.
3. **Sorting** — space and type come from folder and file names on the source (space
   names and codes, type codes and their "also recognised by" words), then the offload's
   defaults. The session is the one in that space the recording overlaps most.
   Anything unplaced is still copied, under `_UNSORTED`, and moves into place when sorted
   by hand. A card seen twice is recognised and not copied again.
4. **Inspection** — every frame is reduced to a 32x18 grid and searched for black, flat
   colour, region dropouts, flicker, stutter and freezes; plus missing frames, decode
   errors, audio dropouts and silence, clipping, dead channels, loudness, track-length
   and format mismatches, and recordings that do not cover their session. Each check can
   be switched off and tuned per show. Findings come with before | during | after frames.
5. **Transcode** — ffmpeg presets, run on demand or automatically after offload, always
   from a copy on storage.

## Layout

```
crates/wyvern/src
  db.rs         schema, generic row access            (shared core)
  csvimport.rs  schedule CSV: mapping and import      (shared core)
  storage.rs    cascade copies, hashing, rclone, refiling
  scheme.rs     folder / file-name templates
  probe.rs      ffprobe metadata, recording time
  sort.rs       automatic sorting
  inspect.rs    the checks
  transcode.rs  ffmpeg presets
  jobs.rs       persistent work queue and workers
  api.rs        HTTP API, embedded UI
  tray.rs       menu-bar icon
crates/wyvern/static   the UI (plain JS, no build step)
```

## Known gaps

- Cloud / rclone copies and job cancellation are written but have not been exercised.
- Only tested on macOS.
- Recording times are read in this computer's time zone, not a per-show one.
- Speakers are stored as names on the session, not as their own records.
- Transcodes are not moved when a recording is re-filed.
- No MHL export; the recordings index CSV carries each file's checksum.

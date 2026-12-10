# Wyvern

Event content management. A local server with a browser UI, run from the menu bar /
system tray. Two strands of work sit on one shared core:

- **Shared core** — shows, dates and venue, spaces (theatres / stages / zones), sessions
  with times, speakers, summaries and production requirements, CSV schedule import with
  column mapping, and storage: locations, standards and cascades.
- **Recording** — offload from recording media, metadata analysis, automatic sorting with
  manual override, inspection for capture faults, a per-type storage scheme inside the
  show folder, and transcode presets.
- **Presentation** — intake of decks from folders, sticks, rclone remotes, links and
  uploads; matching to sessions; versions; inspection; a font library; optimised copies;
  download of online video; PDF and speaker-notes conversion; delivery to show machines.
  Wyvern stops at delivery: PowerPoint, Keynote or Presentation Commander presents.
- **Signage** — not built yet.

Everything is in one SQLite file (`wyvern.db`) in the data folder.

## Run

Needs Rust, and `ffmpeg` + `ffprobe` on the machine (`brew install ffmpeg`). `rclone` is
only needed for cloud and rclone storage locations and rclone intake.

The presentation strand also uses, when they are there:

| Tool | For |
| --- | --- |
| `curl` | bringing decks in from links, and direct links to video files |
| `yt-dlp` | online video on slides (YouTube, Vimeo…); `brew install yt-dlp` |
| `presentation-converter`, or LibreOffice (`soffice`) | deck to PDF. The command is set per show under Deck checks |
| `pdfinfo`, `pdffonts` (poppler) | inspecting PDF decks |

Without one of them the step that needs it fails with a message saying what to install;
nothing else is held up.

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

## How presentation works

1. **Intake** — a source is a folder or stick (read with everything under it, optionally
   watched every 30 seconds), an rclone remote such as a Nextcloud file drop (pulled down
   first), a link (Google Slides, Google Drive, Dropbox, OneDrive / SharePoint and direct
   links, when shared with anyone who has the link), or files dropped on the page. Nothing
   at the source is changed.
2. **Matching** — each file is matched to a session by what its name and folders say:
   session ID, speaker names, words of the title, the space, the date and the start time.
   A file that matches nothing is kept under `_UNSORTED` and placed by hand; its folder
   on storage moves with it.
3. **Versions** — a deck belongs to a session and each arriving file is a version, stored
   through the show's cascade at `<deck folder>/vN/`. A file already in the show is
   recognised by its checksum and skipped. Standalone video and audio for a session are
   kept as media beside its deck.
4. **Inspection** — `.pptx` files are read directly: slide shape against the space's
   screen, hidden and timed slides, fonts that will not be on the show machine, media
   linked to files on the presenter's computer, online video, web add-ins, macros,
   embedded documents, video that will not play on both Windows and Mac, and media
   heavier than it needs to be. PDFs are checked for shape and fonts. Each check can be
   switched off and tuned per show.
5. **Fonts** — every font the decks use, and whether it is embedded, ships with Office, is
   in the show's font library, is only on this computer, or is missing. Library fonts
   travel with the decks.
6. **Optimised copies** — a second `.pptx` with video re-encoded to H.264 / AAC MP4, and
   video and pictures above the show's limits reduced. The result is read back and
   compared with the original before it is kept. The original is never changed.
7. **Web content** — video a slide plays from the web is downloaded beside the deck. The
   deck is not re-linked to it: the file is there to play from if the network is not.
8. **Conversion** — a PDF through the configured converter, and a `.notes.json`
   speaker-notes sidecar in the format Presentation Commander reads.
9. **Delivery** — each space has a target (any storage location) and decks are approved,
   then copied there in running order with the fonts and downloaded video they need,
   verified. A deck edited on the show machine comes back as a new version and is never
   overwritten without being asked.

## Layout

```
crates/wyvern/src
  db.rs         schema, generic row access            (shared core)
  csvimport.rs  schedule CSV: mapping and import      (shared core)
  storage.rs    cascade copies, hashing, rclone, refiling
  scheme.rs     folder / file-name templates
  jobs.rs       persistent work queue and workers
  api.rs        HTTP API, embedded UI
  tray.rs       menu-bar icon
  probe.rs      ffprobe metadata, recording time      (recording)
  sort.rs       automatic sorting
  inspect.rs    the checks
  transcode.rs  ffmpeg presets
  decks.rs      intake, matching, versions, delivery  (presentation)
  pptx.rs       reading .pptx files, notes sidecar
  deckcheck.rs  the deck checks
  deckmedia.rs  optimised copies, web video, conversion
  fonts.rs      fonts on this computer, the show's font library
  deckapi.rs    HTTP API for the presentation strand
crates/wyvern/static   the UI (plain JS, no build step)
```

## Known gaps

- Presentation: reading and optimising were tested on decks saved by PowerPoint for Mac
  and exported from Canva. Two optimised copies were opened in PowerPoint for Mac: both
  loaded without a repair prompt, and a re-encoded video played on its slide. Not yet
  checked: a video renamed from `.mov` to `.mp4` playing on a slide, and anything in
  PowerPoint on Windows.
- Link intake was tested with a direct link only, not Google Slides, Dropbox or OneDrive.
- Online-video download (`yt-dlp`), PDF conversion and rclone intake and delivery are
  written but have not been run: the tools were not on the machine it was built on.
- Keynote decks are stored and delivered but only their media is inspected; a Keynote
  package folder (rather than a single file) is skipped. `.ppt` and `.odp` are stored
  but cannot be looked inside.
- Fonts are copied to show machines, not installed there.
- A deck is not re-filed when its session's time or speakers change, only when it is
  matched again. Removing a deck or source removes it from Wyvern, not from storage.
- Edits made on a show machine reached over rclone cannot be detected.
- Cloud / rclone copies and job cancellation are written but have not been exercised.
- Only tested on macOS.
- Recording times are read in this computer's time zone, not a per-show one.
- Speakers are stored as names on the session, not as their own records.
- Transcodes are not moved when a recording is re-filed.
- No MHL export; the recordings index CSV carries each file's checksum.

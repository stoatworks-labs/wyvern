<p align="center"><img src="packaging/branding/wyvern-logo.png" alt="Wyvern, by Stoatworks Labs" width="320"></p>

# Wyvern

Event content management. A local server with a browser UI, run from the menu bar /
system tray. Two strands of work sit on one shared core:

- **Shared core** — shows, dates and venue, spaces (theatres / stages / zones), sessions
  with times, speakers, summaries and production requirements, CSV schedule import with
  column mapping, and storage: locations, standards and cascades.
- **Recording** — recorder setup (HyperDecks and ATEMs named and checked over the
  network, a list of what to do for everything else, cards formatted and marked with
  whose they are), offload from recording media, metadata analysis, automatic sorting with
  manual override, inspection for capture faults, colour investigation, a per-type
  storage scheme inside the show folder, and transcode presets that can transform
  colour through ACES, apply a LUT, and convert between RGB and YUV.
- **Presentation** — intake of decks from folders, sticks, rclone remotes, links and
  uploads; matching to sessions; versions; inspection; a font library; optimised copies;
  download of online video; PDF and speaker-notes conversion; delivery to show machines.
  Wyvern stops at delivery: PowerPoint, Keynote or Presentation Commander presents.
- **Across both** — ingest filters (rules of your own on file names and metadata, that
  place, re-time or leave out what comes in), corrections (anything Wyvern worked out
  can be set by hand, one thing or many at once, and handed back), and reports (a
  record of the event with pictures of every recording and piece of content).
- **Signage** — not built yet.

Everything is in one SQLite file (`wyvern.db`) in the data folder.

**Status: 0.2.0.** Early. The recording and finishing strands have been run end to end
on one real two-day conference, and the cache and cloud steps against a real Nextcloud
and a real SMB share; see *Known gaps* for what has not been tried. MIT
licence (see `LICENSE`).

<!-- downloads:start -->

## Download

**[v0.4.0](https://github.com/stoatworks-labs/wyvern/releases/tag/v0.4.0)**: prebuilt for macOS and Windows, and as source for a server.

| Build | Download | Size |
| --- | --- | --- |
| macOS, universal · .dmg disk image | [`Wyvern-0.4.0-macos.dmg`](https://github.com/stoatworks-labs/wyvern/releases/download/v0.4.0/Wyvern-0.4.0-macos.dmg) | 12.8 MB |
| macOS, universal · .tar.gz archive | [`wyvern-0.4.0-macos-universal.tar.gz`](https://github.com/stoatworks-labs/wyvern/releases/download/v0.4.0/wyvern-0.4.0-macos-universal.tar.gz) | 10.3 MB |
| Windows x64 · .exe installer | [`Wyvern-0.4.0-windows-setup.exe`](https://github.com/stoatworks-labs/wyvern/releases/download/v0.4.0/Wyvern-0.4.0-windows-setup.exe) | 3.8 MB |
| Windows x64 · .zip archive | [`wyvern-0.4.0-windows-x86_64.zip`](https://github.com/stoatworks-labs/wyvern/releases/download/v0.4.0/wyvern-0.4.0-windows-x86_64.zip) | 4.9 MB |
| Server · source with Dockerfile and compose.yaml | [`wyvern-0.4.0-docker.tar.gz`](https://github.com/stoatworks-labs/wyvern/releases/download/v0.4.0/wyvern-0.4.0-docker.tar.gz) | 1.0 MB |

<!-- downloads:end -->

## Install

**macOS** (Apple silicon and Intel): download `Wyvern-0.4.0-macos.dmg` from the release
page, open it and drag Wyvern to Applications. It runs in the menu bar, with no Dock
icon. It is signed with a Developer ID and notarised by Apple. It needs `ffmpeg` and
`ffprobe` (below). For a terminal, or headless on a Mac, the same program is in
`wyvern-0.4.0-macos-universal.tar.gz`.

**Headless, on a server**: `wyvern-0.4.0-docker.tar.gz` is the source with its
`Dockerfile` and `compose.yaml`: unpack it, change `compose.yaml` to your paths, and
`docker compose up -d` (see [Headless, in a container](#headless-in-a-container)).

**Windows** (x86-64; tested on Windows 11): download `Wyvern-0.4.0-windows-setup.exe` and run
it. It installs for you alone, with no administrator needed, adds Wyvern to the Start
menu and, if you leave it ticked, to sign-in. Wyvern then runs in the tray, with no
window of its own. The installer is not signed, so Windows SmartScreen may warn the
first time: *More info › Run anyway*. It needs `ffmpeg` and `ffprobe` on the PATH
(`winget install Gyan.FFmpeg`). Uninstalling (Settings › Apps) leaves Wyvern's data in
`%APPDATA%\wyvern`. The same program is in `wyvern-0.4.0-windows-x86_64.zip` as a folder with
no installer, which is what [Stoatworks Burrow](https://github.com/stoatworks-labs/burrow)
installs.

**Linux** (with a desktop): build from source as below.

## Run

Needs Rust, and `ffmpeg` + `ffprobe` on the machine (`brew install ffmpeg`). `rclone` is
only needed for cloud and rclone storage locations and rclone intake.

The presentation strand also uses, when they are there:

| Tool | For |
| --- | --- |
| `curl` | bringing decks in from links, and direct links to video files; sending to the server from an ingest station |
| `yt-dlp` | online video on slides (YouTube, Vimeo…); `brew install yt-dlp` |
| `presentation-converter`, or LibreOffice (`soffice`) | deck to PDF. The command is set per show under Deck checks |
| `pdfinfo`, `pdffonts` (poppler) | inspecting PDF decks |
| `pdftoppm` (poppler) | pictures of the pages of a PDF deck, in reports |
| Chrome, Chromium, Edge or Brave | printing a report to PDF. Found where it is usually installed, or named under Reports › Settings |

Without one of them the step that needs it fails with a message saying what to install;
nothing else is held up.

```bash
cargo run --release
```

Opens `http://127.0.0.1:47600/` and puts an icon in the menu bar (Open / Quit).

| Flag | Environment | |
| --- | --- | --- |
| `--bind HOST:PORT` | `WYVERN_BIND` | address to serve on (default `127.0.0.1:47600`) |
| `--data-dir DIR` | `WYVERN_DATA_DIR` | where the database and inspection snapshots live (default: the OS app-data folder, `wyvern/`) |
| `--headless` | `WYVERN_HEADLESS=1` | no tray icon and no browser opened; run until stopped (Ctrl-C or SIGTERM) |
| `--no-open` | | do not open the browser at start |
| `--media-root DIR` (repeatable) | `WYVERN_MEDIA_ROOTS` (`:`-separated) | folders whose folders are the drives and cards offered to offload from; the folder picker starts in the first. Default `/Volumes` on a Mac, `/media`, `/mnt` and `/run/media` elsewhere |
| `--password-file FILE` | `WYVERN_PASSWORD`, `WYVERN_PASSWORD_FILE` | the UI's password |
| `--no-auth` | `WYVERN_NO_AUTH=1` | serve beyond this machine with no password |

A flag wins over the environment. On `127.0.0.1` nothing else can reach the UI, and it
asks for nothing. Bound to anything else, it asks for the password (HTTP Basic: the
browser asks once, with any user name) everywhere but `/healthz`, and it will not start
without one unless `--no-auth` says the network in front of it does the checking. A
change is only taken from Wyvern's own page, so another site cannot post to it with a
password the browser has kept. It is plain HTTP: across anything but a network you
trust, put it behind a proxy that does TLS.

`wyvern health [HOST:PORT]` asks a running Wyvern whether it is up (exit 0 if so), for
a container's health check.

### Headless, in a container

The repository builds an image with no tray: the server, the browser UI, `ffmpeg`,
`ffprobe` and `rclone` on Debian, as user 1000. LibreOffice (deck to PDF) is large and
is added only with `--build-arg LIBREOFFICE=1`.

```bash
docker build -t wyvern .
echo 'a long password' > wyvern_password.txt
docker compose up -d
```

[`compose.yaml`](compose.yaml) is the example to change, written for Unraid: the
password as a secret, the database in `./data`, `/mnt/disks` (where Unassigned Devices
mounts card readers) as the media root, a share at `/storage`, and rclone's config in
`./rclone`. Paths in Wyvern are the container's, so a storage location is
`/storage/...`, and its folder must exist before the first copy. A card put in after
the container started shows up only if its mount propagates (`rslave`), which needs the
host folder to be a shared mount; Docker refuses one that is not, at start.

**How it was checked**, on an Unraid 7.3.2 server (Docker 29.5, x86_64): the image built
there from the repository, and ran from a compose file like the example as user 99:100
with the password as a secret. Driven from another computer across the LAN:

- `/healthz` answered without the password; everything else asked for it, refused a
  wrong one, and refused a change posted as if from another site.
- `ffmpeg`, `ffprobe` and `rclone` were found in the image, and the card in the media
  root was offered.
- A show with a schedule; a card of four camera clips and two sound files offloaded
  through a cache that clears, a "NAS" folder and a `:local:` rclone remote read back:
  all six filed to their sessions, proved on both, cleared from the cache; the black put
  in one clip found, and its frames served.
- Every file written was owned by 99:100. `docker stop` ended it cleanly (exit 0, not
  killed), and after a restart the show was all there.

The first try failed as it should: the storage folders did not exist yet, and every copy
said so rather than writing anywhere else.

`WYVERN_STATIC=crates/wyvern/static` serves the UI from disk instead of the copy compiled
into the binary, for UI work without rebuilding.

`wyvern lut --from slog3_sgamut3cine --to aces_rec709 --size 65 > s-log3.cube` writes a
LUT without starting the server; `wyvern lut --list` names the colour spaces.

## How recording works

1. **Storage** — add locations (local, DAS, NAS mount, cloud or rclone remote), pick a
   standard (how many copies, verified how) and a cascade (write to X, then copy to Y).
   For footage that is already where it is kept (a job brought in before Wyvern, or a
   drive that is the archive), a location *where the footage already is* is a folder on
   the same disk: what goes there is cloned (APFS, or a Linux disk with reflinks), which
   takes no room and leaves the originals as they are. Each clone is still read through
   for its hash, and is recorded as made by cloning: it is not a second copy, and the
   cache is never cleared on the strength of one.
2. **Offload** — point at a card or folder. Every file is read with ffprobe, sorted, and
   copied through the cascade. Copies are written to a temporary name, hashed while
   being written (xxHash64 or SHA-256), renamed, then read back and compared. The source
   is never changed. A recording is *safe* once it has as many verified copies as the
   standard asks; an offload whose files are all safe says the source can be wiped.
3. **Sorting** — space and type come from folder and file names on the source (space
   names and codes, type codes and their "also recognised by" words), then the offload's
   defaults. The session is the one in that space the recording overlaps most.
   Anything unplaced is still copied, under `_UNSORTED`, and moves into place when sorted
   by hand. A card seen twice is recognised and not copied again. A file a camera wrote
   to go with a clip (`C0001M01.XML` beside `C0001.MP4`) is filed beside that clip, and
   follows it if the clip is renamed or moved. What is on a source and is not footage
   is passed over, and the offload says how much: a **proxy** (a file in a `Proxy`
   folder beside the clip it is of, which DaVinci Resolve writes next to every file a
   cloud project is shown and some cameras write themselves) and a copying tool's own
   records (`ascmhl`, `Transfer Logs`, `.mhl`). A folder that only happens to be named
   `Proxy` is footage.
4. **Inspection** — every frame is reduced to a 32x18 grid and searched for black, flat
   colour, region dropouts, flicker, stutter and freezes; plus missing frames, decode
   errors, audio dropouts and silence, clipping, dead channels, loudness, track-length
   and format mismatches, and recordings that do not cover their session. Each check can
   be switched off and tuned per show. Findings come with before | during | after frames.
   On a Mac the picture is decoded by the hardware decoder; a file it fails on (it drops
   frames of some Sony XAVC S clips and reports each as an error) is read again in
   software, and says so in its notes. A pass that comes back with fewer frames than the
   file holds is not a result, whatever it reported: it is read again in software, and
   if that is short too the recording is not passed as clean. It carries a finding that
   says how much of it could not be looked at.
5. **Colour** — what each recording is in: pixel format, bit depth, matrix, range and
   colour space, and whether its levels agree with its flags. See below.
6. **Transcode** — ffmpeg presets, run on demand or automatically after offload, always
   from a copy on storage. A preset can also say what is done about colour.

## Cache, cloud services and the chain of custody

A cascade can start with fast local storage used as a **cache**, Offshoot style. The card
is copied there, read back, and is free to go. Every other step follows from the cache in
the background:

- A later drive or NAS gets an *onward* copy, one job a recording, read from the cache
  and held to the hash taken when the card was first read.
- A **cloud service** (Box, Google Drive, Dropbox, OneDrive, Nextcloud, S3: anything
  `rclone` reaches; add it with `rclone config`, then as a "Cloud service" location
  named `remote:path`) is sent to by one upload job a step. A cloud step is never the
  card job's business, so a slow connection never holds a card. Each step chooses what
  goes, in what order:
  - *everything, in one go*;
  - *proxies and what has no proxy first, then the originals*: sound, stills, reports
    and proxies reach an editor elsewhere within minutes, the camera originals after;
  - *proxies and what has no proxy only*, as Blackmagic Cloud does: the originals stay
    here.

  Also sent, unless the step says not, is what Wyvern makes: sound, proxies, split
  pieces, reports. The editor's folders, the one copy and drive updates are not sent,
  because they are clones of the recordings. A send can be limited in speed with
  rclone's `--bwlimit` (e.g. `20M`, or `08:00,10M 19:00,off`). Every five minutes each
  remote is sent what it lacks.
- Every file sent is listed on the remote with the remote's own hash (SHA-1, MD5,
  QuickXorHash, Dropbox's: whatever it keeps). The same hash is taken here and the two
  are compared. Before that, a recording's copy here is hashed again from the disk with
  the card's own hash: a copy that has gone bad since it was proved does not prove
  anything on the remote. A remote that keeps no hash (an SMB share, an encrypted remote) has
  every file read back after it is sent and hashed here (SHA-1), as a copy to a drive
  is. That is a second transfer. A step can turn it off, and its copies are then
  checked by size, said to be, and not counted towards clearing a cache.
- **Nothing on a remote is written over.** What a newer file replaces is moved to
  `.wyvern-replaced/<show>/<time>/` beside the show's folder there.
- **Proxies** come from the preset *Proxy for editing (ProRes Proxy, half size)*. It
  writes into a `Proxy` folder beside each recording, under the recording's own name,
  which is where DaVinci Resolve looks for one. Run it on recordings, or set it to run
  by itself.

**Chain of custody.** Every hash taken of a recording is kept: when it was read from the
card, each copy read back, each remote's match, a clearing, a bringing back. Each entry
says where and when, and whether it matched. A recording's page shows it under *Chain of
custody*.

**Clearing the cache** is off unless the cache step says so. Even then a recording's
cached copy is removed only when:

- the show's standard checks by checksum;
- there is a hash from the card;
- the other steps hold as many proved copies as the standard asks, each tied to the
  card's hash.

The cache itself does not count towards that number. The cache step can also say when a
safe recording goes:

- *kept for some hours* after it was put in the cache, so the day's footage is still on
  fast storage for a while;
- *only when the cache is filling*: fewer than so many GB free on it. The oldest safe
  recordings go first, and only until there is that much free again. A filling cache is
  cleared whatever the hours, because a full cache stops the next card.

Left empty, a recording goes as soon as it is safe. Nothing is cleared while other work
on the show that may be reading the cache (an inspection, a transcode, a render) is
waiting or running; the cache is looked at again as each piece of it ends. Kept
recordings are looked at again every five minutes. A cleared copy can be brought back
(*Bring back*, on the recording) from any proved copy, the NAS or the cloud, and is
proved against the card's hash again.

## Recorders: setting them up, and their cards

*Recording → Recorders* lists every machine that records at the show: its space, what
it should name its recordings, and what is left to do before it is ready.

- **HyperDecks and ATEMs that record** are asked over the network what they are, what
  disks they have and how long is left on them. *Set its name* sets what recordings are
  named from then on and reads it back; it is refused while they are recording. They
  can be started and stopped. Nothing else about them is changed.
- **Everything else** (Tascam, Zoom, Sony, Canon, Atomos and others) has a list to tick:
  the card, the name where the machine takes one (cut to fit: six characters on a
  Tascam, five on a Canon), the clock, and a test recording.
- **The clock.** Where a machine's clock cannot be set, say what it shows, and the times
  of its recordings are moved by the difference at offload.
- **Marks.** Wyvern can put one small file, `WYVERN.TXT`, in the root of a card, saying
  whose it is. At offload the mark is read back: the recordings are filed to that
  recorder's space, and their times put right. A space set by hand or by a filter still
  wins. *Recorder* on the Offload page chooses another, or none. The mark itself is not
  offloaded. A mark from another show is not used. Formatting a card takes its mark off.

**Formatting cards** (on a Mac only, of cards in the computer Wyvern runs on): *Cards…*
formats a card as its recorder wants it, marks it and ejects it. What each wants is in
`cards.rs`, from its maker's own words:

| Recorder | Format | What the maker says of formatting on a computer |
| --- | --- | --- |
| HyperDeck, ATEM | Mac OS Extended (Journaled); exFAT can be chosen | fine, and says how |
| Tascam DR-40X | FAT16 to 2 GB, FAT32 to 32 GB, exFAT above; to 128 GB | always format in the recorder; it may refuse the card. It offers to make its own system file |
| Zoom | FAT32 to 32 GB; above that, choose it | must be formatted again in the recorder. The format it uses is not stated |
| Sony | FAT32 to 32 GB; exFAT above, and CFexpress Type A | format in the camera |
| Canon | FAT32 to 32 GB; exFAT above, and CFexpress | format in the camera |
| Atomos | exFAT | recommends the recorder |

For all but Blackmagic, then, **try one card formatted here in the machine first**: a
line for it is added to the recorder's list. If it is refused, format in the recorder
and use *Only mark*. *Card format* in a recorder's settings overrides the table.

Formatting takes everything off a card, so it is refused for a disk that is part of the
computer, is formatted as a Mac's own disk or a Time Machine backup, has a storage
location or Wyvern's own data on it, or is still being offloaded. Every file on the card
is held against what Wyvern has: if any lacks the verified copies its show's standard
asks for, the card's name has to be typed. The card is looked at again just before, and
one that has been changed for another, or recorded to, is refused.

A station has its server's recorders, so cards can be made ready there. What was ticked
or measured at a station stays at it.

### How this was checked

Against stand-ins, not machines: a HyperDeck that answers as Blackmagic's protocol
document says, and an ATEM that replays the state of a real Mini Extreme ISO G2
(from the ATEM Gateway's tests), with the name command's length and opening bytes the
same as atem-connection's. Formatting was run for four kinds of recorder on a disk image, and
once through the page, then a recording an hour out was put on the card, offloaded,
filed to the right session and the card offered as safe to format. The image test is
`cargo test -- --ignored a_card_is_formatted`.

## Input maps: multicorders and ISO recorders

A multicorder (vMix's MultiCorder, an ATEM that records every input, a stack of
HyperDecks) writes a file for each input and names it after the input: `Cam 1`, `Cam 2`.
*Recording → Input map* says what each of those is, theatre by theatre, because the
fourth input is the slides in one room and a camera in the next:

| Name in the file | It is | Called |
| --- | --- | --- |
| Cam 1 | CAM-ISO | Wide |
| Cam 2, Camera 2 | CAM-ISO | Lectern |
| Cam 4 | SLIDES-ISO | Slides |
| PGM | PGM | |

- **The theatre comes first**, as for any recording: set by hand, by a filter, by the
  recorder the card is marked with, by the path, or as said at offload. Its map is then
  read. A map can be copied from another theatre; what is already there stays.
- **Names are matched by whole words and whole numbers**, and the longest wins: `Cam 1`
  is in `Show CAM 1 07` and `cam01_0007`, and is not in `Cam 11`. The file's name is read
  first, then the folders it was in, then the label of the card. A file that fits two
  inputs equally well is given to neither, and says so.
- **A type set by hand or by a filter wins** over the map, and the map wins over the words
  in the path. An input can be set by hand on a recording. A file with only sound, from
  an input that is a camera or slides, is filed as sound.
- **The recorder's number is kept as it wrote it**, with its noughts and its gaps, and is
  never counted again. Files keep their own names unless the storage scheme says
  otherwise; there, `{input}` is what the input is called and `{seq}` the number, as in
  `{space_code}_{input}_{seq}`. A date and time in the name are not taken for a number:
  where there is no number, `{seq}` is the time the recording started. Where a recorder
  began again at 1 and two files would have one name, the second gets `_2` as before,
  and is marked on the Recordings page.
- **Inputs that ran together are kept apart** in what is made from them. An editor's
  timeline has a track for each, in the map's order (*Camera - Wide*, *Camera -
  Lectern*). A camera layer of a finished session takes the input it names, or else the
  first in the map that covers the talk, and says which others there were. In a theatre
  with no input of that name the layer takes the theatre's own first choice, and says
  so, unless it is set to its own recording only: then the box is black. The
  Deliverables table says when one input stopped, though another ran on. Recordings that
  ran together and are in no map cannot be told apart: only the one that started last is
  used, and the folder's notes and the build say so.
- **Try some names** shows where files would go, from names typed in or a folder, before
  anything is copied. It is the sorting itself that is run, and then taken back.

Checked with a made-up card of eight clips from two theatres, previewed and then
offloaded: each went where the preview said. Four inputs of one flat colour each, all
running through one session, were then built to three layouts, and the frames had the
colour of the input asked for; the FCPXML and Premiere XML of the same session had a
track for each input, but were not opened in Final Cut, Premiere or Resolve. The names were written as vMix and Blackmagic
are said to write them; **no real multicorder's files have been tried yet**.

## Ingest stations: offloading on a laptop for a show held on a server

When Wyvern runs on a server (a NAS, a machine in the rack) and the cards are read
somewhere else, a laptop in the room say, the laptop runs Wyvern too, as an *ingest
station* for the server's show. The card is read once, on the laptop, and the server's
chain of custody starts there.

1. On the laptop, under **Storage**, add a location of the kind *Wyvern server* with the
   server's address (`http://nas.local:47600`), then *Password…* for the server's
   password. It is kept on the laptop only, apart from the location, and no page shows
   it again.
2. *Take on a show…* lists the server's shows. Choose one, and the storage on the laptop
   the cards are copied to first. The laptop makes a show of its own that stands for
   the server's: the server's rooms, recording types, sessions and filters, brought
   down again every five minutes while the server answers, so cards are sorted on the
   laptop as they would be on the server. Its cascade is the laptop's storage (a cache),
   then the server.
3. Offload as usual. The card is read and hashed, copied to the laptop and proved, and
   can go back in the recorder. Each recording is then sent to the server with the hash
   taken when the card was read. The server writes what arrives to a part file beside
   the show's folder on its first storage, hashing as it goes, and takes it only if it
   arrives whole and matches; otherwise nothing of it is kept, and the laptop sends it
   again. The server then files it as a card read there is (a move on the same disk,
   not a second copy) and proves its copy against the same hash.

The recording's chain of custody on the server reads: *read from the card* (at the
station, with its name), *sent from the station, read here and matched the card*, then
the server's own copies. On the laptop it ends with *sent to the server, read there and
matched the card's hash*, and that counts as a proved copy elsewhere: with *clear* set on
the laptop's storage (or ticked when the show is taken on), a recording leaves the
laptop once the server has it, and not before.

While the server cannot be reached nothing is lost: recordings wait on the laptop, and
the laptop asks the server every half minute whether it answers. Once it does, whatever
is still to go is sent, in the order it was read. A recording sent twice (the link
dropped before the server's answer came back) is known by the station, name, size and
hash, and taken once. Several stations can send to one show at once, one a room. The
storage page on the laptop shows whether the server answers and how much is still to
go, with *Send now* and *Bring the schedule down again*.

The station's name is the computer's name, or `WYVERN_STATION`. The sending is done by
`curl`, which every Mac, every Windows since 10 and the Docker image have, with the
password passed in a file only the user can read, never on a command line. Decks are not
sent this way: they go to a server through its own page (*Upload*), as before.

### How this was checked

Two Wyverns on one Mac, a server with a password and a station, with a card of
generated clips:

- the station took on the server's show and its schedule (rooms, types, sessions, a
  filter, with the server's ids made its own); the card was offloaded on the station and
  each recording arrived on the server, was filed and proved against the card's hash,
  byte for byte the same as the card;
- the server was stopped, a second card offloaded on the station (safe there, its
  sending failed and was not retried in a loop), and the server started again: the
  station had caught up six seconds later;
- a recording sent again after its answer was lost was taken once ("the server already
  had it");
- a damaged file and a short one sent to the server were refused, nothing of them kept;
  a sending from a page on another site was refused;
- with clearing set, the laptop's copy went only once the server held a proved one;
- the page: the location, the password, taking a show on (twice: the one already there
  is kept), and the station's state.

## Colour

**Investigation.** The colour space of a recording is taken, in this order, from what was
set by hand, the camera's own metadata (the `…M01.XML` a Sony camera writes beside each
clip, the camera data in every frame of an MXF file, and gamma words in the file's tags),
the file's flags, and otherwise assumed to be ordinary video. The frame data matters
because a Sony MXF's header says Rec.709 whatever the camera was set to, and a PXW-FS7's
sidecar says nothing about colour: its S-Log3 clips are only labelled in their frames.
Where a camera names S-Log3 and no gamut, S-Gamut3.Cine is assumed and said to be.
A Sony camera's frame data also names the monitor LUT on its output ("LC-709typA",
say); it is read when the recording is log.
Matrix and range come from the flags, or from the picture size when there are none. Up to 24 frames spread through the recording are then measured in the file's
own pixel format, and these checks (group *Colour* on the Checks page) look at the result:

| Check | Raised when |
| --- | --- |
| Levels do not match the range | a "video range" file has picture well below black or far above white, or a "full range" file never leaves the video range |
| Colour flags look wrong | the flags contradict each other or the picture, such as an HD file flagged BT.601 |
| Colour differs from the rest | a recording is not in the format and colour space most recordings of its type in the show are |
| Looks like log, not flagged | a camera recording is flat and thin with nothing to say it is log. A hint, not a measurement |
| Log, with another look on the camera's output | a camera recorded a log curve while its output went through a monitor LUT, so anything fed from that output (a live mix, a programme recording) has a look this file does not |
| Fewer bits than the file has | a 10-bit file's samples all sit on 8-bit steps. Only found when the recorder kept the picture exactly; a lossy codec smears the evidence |
| Colour not stated | the file has no colour flags at all. Off by default |

The Colour page lists the show's recordings by what they are, with the findings, and a
colour space can be set by hand for one recording or many.

**Transforms.** Every transform goes through ACES2065-1: the source curve is decoded to
scene-linear light, taken to ACES, and then either rendered for a Rec.709 or sRGB screen
with the ACES 1.x output transform (RRT and ODT, 100 nits, dim surround) or re-encoded in
another camera space. Sources: Rec.709, sRGB, Rec.2020, HLG, S-Log3 (S-Gamut3 and
S-Gamut3.Cine), S-Log2, LogC3, LogC4, V-Log, Canon Log 2 and 3, Blackmagic Film Gen 5,
Log3G10, F-Log, F-Log2, Apple Log, ACEScct and ACEScc. A transform is applied as a LUT:

- a transcode preset set to *Transform through ACES* builds the LUT for each recording's
  own colour space and applies it with ffmpeg. Recordings that are already Rec.709 or
  sRGB pass through untouched, so one preset can be run over a whole show;
- a preset can instead apply a `.cube` file from the LUT library. What the LUT expects
  and what it gives are set separately: a picture with black at 0 and white at 1, or
  code values. A camera maker's log LUT as an editor uses it (Sony's S-Log3 LUTs supplied
  with DaVinci Resolve, for one) expects code values and gives a picture; the same LUT
  made for a LUT box gives code values back;
- a preset set to *Match the live mix* is for a log camera that was recorded beside a
  live mix. The camera's output, and so the mix, carried the camera's monitor LUT; the
  neutral ACES rendering does not look like that, and the maker's own LUT for that look
  does. For each log recording whose camera names its monitor LUT the preset applies
  the maker's LUT of that name from the LUT library (`SLog3SGamut3.CineToLC-709TypeA`
  for S-Log3 / S-Gamut3.Cine shown through LC-709 type A), read at data levels, after
  an offset of -0.02. Recordings that are already Rec.709 pass through; a log recording
  whose camera names no look goes through ACES, and the note says so. Wyvern does not
  carry the makers' LUTs: the Colour page lists each look the show's cameras used, says
  whether its LUT is in the library, and where it finds the file on this computer (in
  DaVinci Resolve's own LUT folders) takes it in at a click. A preset run without the
  LUT fails and names the file it wants. An editor's folder carries the LUT beside a
  log camera clip, with a line in its notes: the LUT, the offset, and that the clip is
  read at data levels;
- either kind of preset can add an offset to red, green and blue just before the LUT:
  an exposure trim on a log picture, as the Offset control of a grading program is;
- the Colour page and `wyvern lut` write `.cube` files to take to a monitor, a LUT box or
  an editor.

**Camera grades, set in the editing program.** A show can give its camera clips a
grade: a LUT and an ASC CDL (slope, offset and power for red, green and blue, then
saturation). Each space can have its own. Wyvern does not render the grade into any
file; it gives it to the editing program, where it can be changed like any other:

- the **Resolve link** sets it on the first node of each camera clip it lays (the CDL,
  then the LUT, as Resolve applies them on one node). *Send the grades to Resolve
  again* on the Colour page changes the grade on the timelines Wyvern built in the
  project Resolve has open, after writing that project to a `.drp` file. A clip whose
  first node has a LUT Wyvern did not put there is left alone and named. A CDL changed
  by hand on the first node is written over, so grade on the nodes after it. Resolve
  takes a LUT only from its own LUT folders, so a LUT from Wyvern's library is copied
  into a folder `Wyvern` among them (on a Mac,
  `/Library/Application Support/Blackmagic Design/DaVinci Resolve/LUT/Wyvern`), under
  its own name; a different file there by that name is kept, and the copy takes a
  name of its own beside it;
- an **editor's folder** has a `.cdl` file and the LUT beside each graded camera clip,
  for Final Cut Pro and Premiere Pro, which cannot take a grade from a timeline. The
  notes give the numbers.

The LUT can be *the maker's* (the default: for a log clip whose camera named the look
on its output, the maker's LUT for that look, with an offset of -0.02 ahead of it, as
*Match the live mix* uses), *none*, or any LUT in the library.

**RGB and YUV.** A preset can also set the pixel format (YUV 4:2:0, 4:2:2 or 4:4:4 at 8
to 12 bits, or RGB at 8 to 16), the matrix (BT.601, BT.709, BT.2020) and the range,
converting from whatever each recording was found to be, and writes the matching flags
into the result. What was done is noted against each transcode.

### How the colour maths was checked

- **Against OpenColorIO.** 31 transforms, 12 colours each, were compared with OpenColorIO
  2.4.2 and its built-in `studio-config-v2.2.0_aces-v1.3_ocio-v2.4`. They agree within
  0.0002 of full scale between camera spaces and within 0.001 through the output
  transform. The reference values are in `colour_reference.rs` and run as a unit test.
- **Through ffmpeg.** Unit tests push known colours through the real filter chains and
  compare the code values that come out with the standards' own arithmetic: YUV to RGB
  and back within 2 codes of 1023, and 8-bit matrix and range changes within 1 code of
  255 with white within half a code.
- **End to end.** Transcodes made by the app from S-Log3 files (a test pattern, and a
  real scene re-encoded as S-Log3) were read back and compared with OpenColorIO: flat
  patches of the pattern were within 1.3 codes of 1023, and 144 patches of the scene 0.3
  on average, 3.7 at worst. Matrix, range and bit-depth conversions were within 2.8
  codes of 1023. The colour investigation was run on real Sony PXW-FX9 clips and on
  files made with deliberately wrong flags and levels.

- **The look a camera showed.** On the reference job's S-Log3 clip from a PXW-FS7
  (read where it lies; `cargo test -- --ignored real_look`) the camera's picture was
  compared with the same camera inside that room's programme recording, at eight
  moments five minutes apart, placed by sound. Mean red, green and blue stood apart by
  7.9 percent of full scale as recorded, 9.4 through ACES, 3.2 through the maker's LUT
  alone, 4.7 through it read at video levels and 1.7 through the preset (the job's own
  figures: 6 to 7 down to 2.4 to 3.2). On the scratch copy of the job the clip was
  offloaded, its monitor LUT read ("SonyProf2:LC-709typA", in the first frame, about
  4 MB into the file), the finding raised, the preset refused for want of the LUT by
  name, the LUT taken from Resolve's folder, the transcode made and looked at beside
  the programme, and the session's editor's folder made with the LUT beside the clip
  and the line in its notes.

Three things ffmpeg (8.1) does had to be worked around, and are tested for:

- its scaler puts white about 0.4% out between video-range YUV and 16-bit RGB. Black and
  white are measured once for each conversion and a levels step corrects them;
- it loses about 1% of gain when it changes matrix or range in the same step as it goes
  to or from 8 bits, so depth is changed first and matrix and range at 10 bits or more;
- output flags given as options are overridden by the frames' own, so they are set in the
  filter chain.

**What a LUT costs.** A LUT is exact at its points and interpolated between them, and is
furthest out in the channel nearest black of a very saturated colour. For its own
transcodes Wyvern uses 129 points a side in two stages (a 3D LUT that is not clipped,
then a 1D one for the display's gamma): of 240 very saturated colours nine in ten were
within 0.8 codes of 1023 of the exact transform, and the worst 7. One clipped LUT of the
same size, which is what a `.cube` file to take away has to be, was 20 out at worst, and
a 33-point one 19 out on the pure colours of a test pattern. For anything but a monitor,
download 65 points.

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

## How finishing works

Finishing is what is done to recordings once they are safe: everything between the
offload and the edit. Each step is a fixed method with its settings on the show, so the
same recordings give the same result every time, and nothing here writes to a recording:
what is made goes beside them, in the show folder.

1. **Boxes** — a programme recording is usually a picture of several things: a camera in
   one box, the slides in another, artwork around them. Say where the boxes are
   (Finishing → Set-up), by hand or from the artwork itself: a PNG made to sit over the
   programme, whose fully see-through rectangles are the boxes. Inspection of a programme
   recording then looks at each box by itself, in the same pass over the file. A slide
   box that drops to black for a few frames with slides either side is reported as black
   flashes, with the frame numbers (the fault of a failing HDMI link or switcher input,
   which a whole-frame check cannot see behind the artwork). A camera box that stands
   still for half a second or more while the recording runs on is reported as a freeze.
2. **Place by sound** — a camera's clock says roughly when a clip started: seconds out,
   sometimes an hour, and some clips have no clock at all. The room's sound is on the
   camera and on the programme recording alike, so five minutes of the programme's sound
   are looked for in each camera or slide recording by cross-correlation, within two
   minutes of where the clock puts it (fifteen with no clock, and an hour either way).
   The match figure is how far the best place stands above the rest: 4 or more is
   trusted. A recording that is placed takes its true start, to the millisecond, and is
   sorted again by it, so it lands on the right session.
3. **Sound** — two things made from a programme recording's sound. *Dropouts*: a few
   hundredths of a second of digital silence in the middle of speech, where a capture
   device and a recorder drifted apart. A hole is a dropout when it stands alone in sound
   (sound right before and after, no other silence within two seconds), or when it has
   the fault's own length and falls on the steady rhythm the fault recurs at; muted
   microphones and gated pauses are left alone. Each is filled by carrying the waveform
   on from both sides (one pitch period, repeated) and cross-fading the two, as a phone
   hides a lost packet. *Voice track*: the repaired sound as one channel, put through a
   *sound chain* and brought to the chain's loudness under its true-peak ceiling (see
   *Sound chains* below). Both are WAV files of the recording's own length, so they drop into
   an edit where its sound is. A recording with nothing to repair gets no repaired file.
   The repair also takes *sound from the camera* where the recording's own is no use:
   see *Faults* below. A voice track is made again by itself when the repaired sound it
   was made from changes.
   **Sound chains.** A chain is a list of steps, in order: high-pass and low-pass
   filters, hiss taken off, a gate, an EQ band, a de-esser, a compressor, evening out
   quiet and loud speakers, and gain. Each step can be switched off without being taken
   out. A chain also sets the loudness it ends at (-36 to -9 LUFS) and its ceiling.
   Chains are kept in one library for every show, under *Sound chains…* on the Sound
   page. Wyvern comes with four: *Speech* (rumble cut at 80 Hz, 12 dB of hiss taken off,
   speakers evened out, -17 LUFS under -1.5 dBFS, the same as before chains), *Noisy
   hall*, *Broadcast (EBU R128)* at -23 LUFS, and *Online* at -16. Any of them can be
   changed, copied or made the default. A show picks a chain, each space can pick its
   own, and the default is used where nothing is picked. A show that set its voice
   settings before chains keeps them as a chain of its own. *Try 30 s* plays a stretch
   of a recording as recorded and through the chain being edited, before it is saved.
   Every voice track records the chain it was made through. When a chain is changed or
   another is picked, the Sound page counts the voice tracks made through another chain
   and makes them again when asked; the one made before is kept as `… OLD.wav`. The
   default chain, and a chain a show or space has picked, cannot be deleted.
4. **Graphics** — the artwork that goes over, under and around the pictures. Read a
   folder of it: each file is given a role from its folder and name (overlay, title
   card, background, header, footer, holding slide), a space where a folder names one,
   and a session where its name names a speaker or where it is numbered in the day's
   running order. Where a name and a number disagree the name wins, and says so. A
   role comes from the nearest folder that names exactly one: a top folder called
   "Overlays, Speaker Cards, Break Slides" says nothing. A pack that came as a `.zip`
   is read as it is (unpacked into Wyvern's own folder: on a Mac with `ditto`, which
   copes with accented names).

   **A pack sent again** is compared by what is in each file, not by its name. A file
   the show already holds, under any name, is left. One that differs takes the place of
   what it replaces (the piece of its name, and the piece of its role for its session):
   that one stays in the list marked *superseded*, its file kept where it was, or
   beside the new one as `name OLD` where the two share a name. What was made with the
   earlier artwork is listed, to be made again. A file that is the same as a piece
   already replaced is not taken for new: reading an older folder does not undo what
   came after it, and the page says which pieces those were. A replaced piece is put
   back into use by hand (*Use this one again*), and forgetting a piece gives back what
   it replaced.
5. **Talks** — where each talk really starts and ends, from the programme's sound: the
   level of every second, and the main block of continuous sound around the session's
   slot, with pauses bridged. Break music is kept out by the holding slides: while the
   slide box shows one, that second is not the talk. An edge that falls at the very
   start or end of a recording is marked, because sound cannot tell a speaker from
   walk-in music there. A start or end set by hand wins, with its reason kept.
   **Split all-day** does the same for a recorder that was left running, an ATEM Mini
   Extreme ISO above all, and cuts the recording into a file for each session. The
   clock and the schedule put each session in the file; within a window around each
   changeover the edge is then moved to a stretch without talk (quiet, or a holding
   slide up while walk-in music plays), to the moment the picture in a chosen box
   changes outright (the background art), and, with tesseract, kept out of a talk
   whose title or speaker is still read on screen. Every recording started with the
   one looked at (the ISO of each input) is cut at the same times, by copying (no new
   encode, so a piece starts at a key frame). The page says how each edge was found;
   an edge set by hand is kept when the rest is found again. The recordings are never
   changed, and a piece made again sets the one before aside.
6. **Outputs** — a finished session built from its parts. A layout is a list of layers,
   bottom to top: a colour, artwork (background, overlay, header, footer), the camera in
   one box, the slides in another, the programme. A new layout starts from the show's
   boxes. For each session the camera and slide recordings are taken where their sound
   placed them on the day's clock (or, where there is none, that box of the programme
   picture is used instead), cut to the talk with a few seconds either side, laid under
   the session's own artwork, given a title card ahead and the voice track beneath, and
   written by one ffmpeg command. Where the recorder was restarted mid-talk the files
   are joined with black for what is missing. Black flashes that inspection found in
   the slide box are hidden by holding the last good frame. *Look* builds one frame of
   a session, to set a layout up without waiting for a whole one.
7. **Deliverables** — every session against everything it needs: programme recording,
   what inspection found inside the talk, camera and slide recordings, repaired sound,
   voice track, the talk's start and end, artwork, each finished output. A cell is
   green (there, nothing found), amber (there, but look), red (missing or failed) or
   grey (not expected, or not done yet), and the row takes its worst. Sort by any
   column, search, filter by day, space or colour, download the table as CSV. Click a
   session for the recordings, findings (with their pictures) and files behind each
   colour; recordings and finished files play in the page. The same table downloads as
   a spreadsheet: an overview, and a page a space.
8. **Hand-off** — what goes to whoever finishes the job. Each session gets a folder
   with its recordings (clones: a second copy that takes no room until it leaves the
   disk), its repaired sound, voice track and artwork, any finished file, and its
   timeline: the programme with its sound, the camera and slide recordings and the
   overlay in place above it but switched off, the repaired sound and the voice track
   beneath, and any sound recorded apart from the programme (a desk's own recording)
   in place beneath them but switched off, all at the time of day, with markers where the talk starts and ends, where
   inspection found something and where a dropout was filled. For each burst of black
   flashes in the slide box a *patch clip* is made (the programme's own frames with the
   box held on its last good frame) and laid on a track of its own straight over the
   programme; so are a clip that holds the slide when the box goes black to the end of
   a recording, and one that holds the picture across a break between two recordings
   (*Faults* below). The timeline is written as FCPXML for **Final Cut Pro** (DaVinci Resolve
   reads it too; in Final Cut each recording is also a whole clip of the event, to be
   found in the browser), as the older Final Cut XML that **Premiere Pro** reads, as a CMX 3600
   cut list for each track, and as plain JSON. A `NOTES` file says in words what is on
   each track, what was found, and where nothing was recorded. *One copy of every
   recording* files each recording once under the session it mostly covers
   (`<day>/<space>/<session>/<programme, camera…>`), again as clones, with the files
   its camera wrote beside it; a recording moves inside it if the schedule changes.
   Each day is proved, can be marked final, and is copied out to drives: see
   *What leaves the building* below.
9. **DaVinci Resolve** — the same timeline built straight into a Resolve project
   through Resolve's own scripting API. Nothing decides anything as it goes: Wyvern
   works the timeline out, writes it down as a request, and one fixed script
   (`static/resolve_link.py`, kept inside the program and run with Resolve's own
   Python) carries it out and says what happened. The project can be in whichever
   **project library** Resolve has open, in another local library by name, on a
   **project server**, or in **Blackmagic Cloud**; it is opened if it is there and
   created if it is not (optionally from a `.drp` project file with your settings and
   grades, and in a folder of the library), and a `.drp` can be written afterwards for
   a machine that is not on that library. Files are brought into bins by day, space and
   session; a timeline that is already there is left alone unless you say to replace
   it; a project whose frame rate does not match is refused, not built wrong. *Check
   the link* asks Resolve which it is, which library it has open and which it knows,
   and changes nothing.

   The link allows for what a real Resolve Studio 21.1 was found to do on the job
   Wyvern is modelled on (a two-day conference finished by scripts, whose findings were
   handed over):

   - **One request at a time.** Two scripts at once lock a cloud project up. Every
     request, *Check the link* included, takes a turn; a second one waits, or says who
     has the turn. Another Wyvern on the same computer is kept out by a file that names
     the one whose turn it is.
   - **No answer is not a failure.** A call Resolve swallows never comes back. After
     the time allowed (30 minutes a timeline unless set otherwise) Wyvern stops waiting
     and marks the session *not known*, not failed. Before every build it first asks
     Resolve, briefly, whether it is answering at all, and it gives a Resolve that has
     only just been started a minute and a half before asking it for a project (asked
     sooner, Resolve can stall for good).
   - **A build that stopped half-way is found again.** The first thing put on a new
     timeline is a marker on its first frame saying Wyvern is building it; the last
     thing done is to change that marker to say it is built. A timeline still carrying
     the first is cleared and built afresh whenever the session is sent again. One
     carrying neither is somebody's own and is left alone unless replacing is on.
   - **Read back.** After a build every clip is read back from Resolve (its track, where
     it starts and ends, which file it is, how far into the file it starts) and compared
     with what was asked, and so is every track's switch. What differs is listed with
     the session and turns its badge amber. *Read back* does the same at any later time
     and changes nothing.
   - **Switches.** A track is switched off only on the Edit page (Resolve says yes on
     any page and does nothing on the others), with the timeline open, and the switch
     is read back afterwards.
   - **Stills.** Resolve lays a still at one standard length whatever is asked, and
     scripting cannot trim one. A still is laid end to end and folded into one clip in
     the session's own bin; the last piece is a whole one, and how far it runs past
     the end is said.
   - **Nothing of yours is closed or lost.** Switching project library closes the open
     project, and so does opening another: unless *May close the project that is open*
     is ticked, Wyvern stops and says so with nothing changed. The *Untitled Project*
     Resolve opens when it starts is never saved by Wyvern (saving it brings up a dialog
     that waits for somebody at Resolve): empty, it is let go without asking; with work
     in it, Wyvern stops and says to save it under a name first. Before a timeline is
     replaced the project is written to a `.drp` in the data folder
     (`resolve/backups`).
   - **Files are not made again under their names.** Resolve goes on reading the copy of
     a file it first took in. In an editor's folder a file that has been made again
     goes in beside the one before it as `name r2`, `name r3`…, the timelines point at
     the newest, and the notes say which to use. If Resolve is pointed at the storage
     instead, a file that has changed since it was shown is said with the session.
   - **Markers** are counted from the start of the timeline and each carries a tag of
     Wyvern's. Each track's clips go to Resolve in one call, not one call a clip.
10. **Final Cut Pro** — the show kept up to date in a Final Cut library as the job goes
   on (*Hand-off* page, *Final Cut Pro*). Final Cut lets nothing outside it change a
   library: what goes in goes in as FCPXML, and an import only ever adds. So Wyvern
   sends, each time, only what is new:
   - **Recordings**, once each is filed and its inspection is done: a clip of the
     show's event, linked where it is filed (never copied into the library), with
     keywords for its type and its session (Final Cut makes a keyword collection of
     each: *Camera ISO*, *1115 Main Stage …*) and a marker wherever inspection found
     something. A recording Final Cut already has is not taken in twice.
   - **Timelines**, each time an editor's folder is made: the session's timeline as a
     project of its own, `<session> v1`, then `v2` when the folder is made again and the
     timeline has changed, beside the one before. A project an editor has worked on is
     never touched. Folders made while Final Cut was not ticked send their timelines
     when it is (Wyvern keeps each folder's timeline in its data folder, `handoff/`);
     a folder made before Wyvern did that is made again to send its timeline.
   - **Changes are held back.** Final Cut asks before it takes in a clip it already has:
     *Replace* puts in the clip as it now is and loses what anyone added to that clip in
     the event (its own markers, keywords, ratings); *Keep Both* adds it again. So a
     recording that changes after it was sent (filed under another session, something
     new found in it) is listed on the page and sent only when *Send the changes* is
     pressed, with that said first.

   Each update is a file of its own, kept in the show folder (`10_FINALCUT`), and opened
   in Final Cut in the background; it names the library (made there if there is none),
   so Final Cut does not ask where to put it. On a computer without Final Cut (Wyvern in
   a container) the files are only written, to be opened on a Mac in the order they
   were made (File > Import > XML). *Send everything again* is for a library made
   afresh.
11. **Premiere Pro** — the show kept up to date in the open Premiere project, by a panel
   of Wyvern's inside Premiere (Premiere Pro 25.6 or later). Unlike Final Cut, Premiere
   lets a panel change a project: bring files in, make bins, move items, add markers.
   The panel is handed out by Wyvern (*Hand-off* page, *Download the panel*:
   `wyvern.ccx`); opened on the computer with Premiere, Creative Cloud installs it,
   saying it is not from the Marketplace. In Premiere it is *Window › UXP Plugins ›
   Wyvern*: Wyvern's address (and password, if it has one), the show, then *Bring up to
   date*, or *Keep this project up to date* to do so every 30 seconds.
   - **Recordings** go into bins for their session and type (`<show>/<session>/<type>`),
     linked where they are filed, as soon as they are filed.
   - **Findings** are markers on the clip, red, with the length of what was found; each
     carries a tag of Wyvern's, so it is marked once however often the panel runs.
   - **Filed again**: a recording filed under another session or type moves to its new
     bin, if it is still in one of Wyvern's; one an editor has moved is left where it is.
   - **Timelines**: each session's Premiere XML, as its editor's folder last has it, goes
     into a bin of its own, `<show>/Timelines/<session> v1`. A folder made again whose
     timeline has changed is `v2`, beside the one before (the version is one more than
     the earlier timelines kept in the folder as `OLD`).

   Wyvern keeps nothing of what the panel has done: each time, the panel reads the
   project as it is and Wyvern says what the show holds, so only what is missing is
   brought in. If Wyvern runs on a server, the panel is given its address and password
   and told under which path the storage is on the editor's computer (`/mnt/storage`
   there is `/Volumes/Storage` here): recordings are looked for and brought in under
   that path, and each timeline comes from Wyvern as a copy naming its files there,
   kept in the panel's own folder.

### How finishing was checked

Against a real two-day conference job, done by hand and by script before Wyvern had any
of this, whose results were kept. Recordings were copied to a scratch show and the
originals only read.

- **Boxes**: seven programme recordings of 29 to 48 minutes. Black flashes in the slide
  box were the same as the job's own list in every file, frame for frame (518 in one
  recording, 231 in another, none found where none were listed). Camera-box freezes
  were the same faults but not always the same frames: runs differ by two to four
  frames at their ends where the picture is almost but not quite still, so one
  recording lists 61 short freezes against the job's 28. Inspection with two boxes took
  140 to 270 seconds a recording.
- **Place by sound**: seven camera clips from five rooms, among them one whose clock was
  an hour and 52 seconds out and one with no clock. All seven starts were the same as
  the job's to the millisecond, with the same match figures.
- **Dropouts**: the same seven programme recordings, six of them in the job's log. With
  one setting for all of them, the holes filled were the same as the job's in five (8,
  7, 7, 30, and none where it found none), and 18 against 17 in the sixth, a room whose
  fault was 21 ms long rather than 70: the extra one is a hole of the fault's length on
  its rhythm. The job had needed that room run apart with its own settings.
- **Voice track**: measured loudness of the sources (-57 to -26 LUFS) was the job's own
  figure in six of the seven, and 0.4 dB from it in the seventh, where the job measured
  one channel and Wyvern folds two. Every track came out between -17.0 and -17.3 LUFS
  with a true peak of -1.3 to -1.5 dBFS and a loudness range of 5 to 8 LU.
- **Graphics**: the job's 91 overlays and 91 title cards were each placed on a session,
  166 by speaker name and running-order number together and 16 by number alone; its
  four holding slides were told apart from them. The pack the client sent again (a
  `.zip` of 164 files) was read into the scratch job set back to how it stood before:
  137 files were held already, 24 took the place of earlier ones (12 overlays and 12
  title cards, each the pair the job's own log of that pack lists), one was new and two
  lectern pictures were "other". The log's 25th change is a card changed under an
  unchanged name: that case is in the unit test, and was run here the other way round
  (the older card read from the job's kept folder, the pack read again and left as it
  was, the newer card put back from the page). The twelve older cards, read after the
  pack, were left replaced. A session's editor's folder made again carried the new
  overlay, and its timelines name it.
- **Talks**: all 43 programme recordings of the first day, 39 sessions in the job's own
  list. 36 came out the same to the second with the same edges, one within two seconds;
  the other two are the sessions the job had set by hand, where the sound alone gives
  what it gave the job. Listening to 43 recordings and looking for holding slides took
  seven minutes.
- **Outputs**: one 39-minute session built whole from a camera recording placed by its
  sound, the slide box of the programme, the speaker's overlay and title card and the
  voice track: 58,100 frames in ten minutes, the length asked for to the frame, sound at
  -17.4 LUFS. Its frames were looked at, not compared with the job's own export.

- **Hand-off**: folders for all 40 sessions of the first day that have a programme
  recording were made in 38 seconds, 195 patch clips among them. Every FCPXML passes
  Final Cut Pro's own description of the format (its `FCPXMLv1_10.dtd`, with xmllint),
  every Premiere XML is well formed, and every file a timeline names is in its folder.
  A hand-off FCPXML was imported into Final Cut Pro 12.3 (File > Import > XML, into a new
  library): a 45-minute session with a 25p programme, cameras at 50p and 29.97p, a slide
  recording and the desk's WAV. It came in without a warning, at 25p, starting at
  11:14:55:00; every clip at its time of day with its media linked, the cameras, slides
  and sound in place and switched off, the marker on the black, and the five recordings
  as clips of the event. Clips that start partway into a 50p or 29.97p file, at the
  timeline's 25p frames, came in without a warning too. Imported a second time into the
  same library, the project came in beside the first as "… 1".
  The Premiere XML of a session was imported into Premiere Pro 2027 (27.0.1, File >
  Import, into a new project): it came in without a warning as a 25p sequence starting at
  11:14:55:00, each recording at its own rate (50p, 29.97p, 25p, 48 kHz) and linked;
  the programme on V1 and A1/A2 switched on, the cameras, slides and the desk's WAV (from
  5 s into the file) in place and switched off, every clip at its frame, and the marker
  on the black.
- **Final Cut Pro, kept up to date**: the link was run against Final Cut Pro 12.3 on the
  same made-up show, reading what each library held from the library itself. Turned on,
  it sent the show's 11 recordings to a library that was not there yet: Final Cut made
  it without asking, with 11 clips linked where they are filed, 9 keyword collections
  and every finding as a marker (two findings at the same moment had become one marker:
  they now go a frame apart). A new card offloaded afterwards was copied, then
  inspected, and its recording reached Final Cut by itself once the inspection was done:
  12 clips, its two findings marked, nothing asked. A session's folder made again sent
  its timeline as the project `… v1`, nothing asked and no clip added to the event. Sent
  again whole, the 11 recordings Final Cut already had made it ask *Replace*, *Keep Both*
  or *Cancel*, even for a clip whose only change was a keyword, though an earlier test
  in another library had taken the same clips in without asking; *Replace* kept 11
  clips and put in the markers as sent. That is why changes are held back.
- **Premiere Pro, kept up to date**: the panel was installed in Premiere Pro 2027
  (27.0.1) with Adobe's own installer, and run on a project that already held an
  imported session. The first run brought in the show's 12 recordings into bins by
  session and type (each at its own rate, linked), 9 markers, red, at the times found
  (a black at 12 s on the camera is at 12 s), and the five sessions' timelines, each in
  its bin, session 4's as `v3` (its folder had been made three times, with changes).
  It took two seconds. Run again, it changed nothing. After a recording was filed under
  no session and something more was found on another, it moved the one and added one
  marker. After a session's end was moved and its folder made again, its timeline came
  in as `v2` beside `v1`. A folder made again with nothing changed in its timeline
  stays as it was, and is not sent to Final Cut again either. Then against a copy of the
  same show with a password, and seeing the storage under another path, as a server
  would: with no password the panel says Wyvern needs it; with it, it finds the show.
  With the two paths given, the 12 recordings were found where they already were (none
  brought in twice), and a session's new timeline used the clips the project already
  had under this Mac's path. Without the copy (before it was added), the timeline's
  clips came in again under the server's path: offline, on a real server.
  For the sessions the job patched, Wyvern made the same patches: 140 and 49 in the
  two worst, one each in three more, two in a sixth once its end was set by hand as
  the job had set it; each starts within a second of the job's own. Two patches were
  checked frame by frame: the slide box is black for 3 of 27 frames and 18 of 125 in
  the programme and for none in the patch, and the camera box beside it is the
  programme's own (37 dB or better). The job also made two "gap hold" clips over
  breaks in a recording; Wyvern does not (its notes say where nothing was recorded).
  The backup layout filed 50 recordings, and a second run changed nothing. The
  spreadsheet opens in the system's own preview with its colours.
- **Resolve link**: tested against a **stand-in** for Resolve's scripting module
  (`tests/fake_resolve`), not against Resolve. The stand-in answers each call the way
  Resolve's documentation says Resolve does and, where the job's hand-over says a real
  Resolve 21.1 does otherwise, the way it was found to (a still always at the standard
  length; a switch that only takes on the Edit page and only reads true on the open
  timeline; markers counted from the timeline's start; folding clips clearing the in
  and out marks; a call that never comes back). It keeps what it was asked to build so
  tests can read it back: a local library, a switch to a project server (refused while
  somebody's project is open, done once Wyvern may close it), a Blackmagic Cloud
  project opened or made, a project started from a `.drp` and written to one, a camera
  at 50 frames a second in a 25 timeline, a still laid end to end and folded into one
  clip in its bin, a still whose last piece overhangs, a Resolve left on the Deliver
  page, one that will not change page (the switches are reported as not set), a build
  cut short after two calls (not known; three clips and the "building" mark left; the
  next send clears and rebuilds it), a project file written before a replace, a clip
  removed afterwards (found by reading back), a timeline with no mark of Wyvern's (left
  alone), a file that has gone, a frame-rate mismatch, Resolve not running, two
  requests at once. On the scratch copy of the job two sessions were then replaced
  through the page (5 of 5 and 146 of 146 clips read back as asked, a project file
  written before each), one was sent to a stand-in that stopped answering (marked not
  known after the six seconds allowed, read back as 2 of 5 with the building mark) and
  sent again with replacing off (cleared and rebuilt, 5 of 5). The calls and their
  order follow the scripts that built this job's timelines in a real Resolve 21, and
  the link has been reviewed line by line by the session that ran them. Project
  servers and Blackmagic Cloud cannot be tried on the machine it was built on.
- **Camera grades in a real Resolve Studio 21.1**, in a project of their own in the
  local library: a session with an S-Log3 camera clip was built (4 of 4 clips read
  back as asked) with the maker's LUT from Wyvern's library and a CDL on the camera
  clip's first node. Resolve refused the LUT where it was (it takes LUTs only from its
  own LUT folders, a full path into them included), so the link now copies it among
  them and sets it from there. The grade was read on the Color page: the LUT on the
  node and the CDL as Resolve's own wheels show it. *Send the grades to Resolve again*
  changed it on the camera track while that track was switched off, as the link
  leaves it, and left the clip alone once a LUT had been put on it by hand. Resolve
  cannot give a CDL back to a script, and its CDL list export (EDL) takes the clip of
  whichever track it chooses, so the Color page is the way to check one.

## Ingest filters

*Ingest filters* (under the show) are rules of your own, read in order for every file
that comes in. A filter is conditions and what to do when they hold.

- **Conditions** look at the file name (whole, without its ending, or the ending), its
  folder and path on the source, the source and its label, and its size; for recordings
  also what ffprobe found (kind, length, width, height, frame rate, picture and sound
  codec, profile, pixel format, channels, timecode, container, camera, any tag by name)
  and the date and time of day it was recorded; for content also its format. A
  condition can be *is*, *is not*, *contains*, *does not contain*, *starts with*, *ends
  with*, *is like* a pattern (`*` any run of characters, `?` any one), *is empty*, *is
  filled*, or more than, less than, at least, at most, between. Case is ignored, and
  `|` separates alternatives (`CLIP|XDROOT`). A filter holds when all of its conditions
  do, or any, as you choose.
- **What it does**, for recordings: leave the file out, set its space, type or session,
  say which clock to read its time from, and move its time by an amount (a recorder an
  hour slow). For content: leave the file out, give it a session, or give it a space.
- Filters are read top to bottom. Where two set the same thing the later one wins,
  unless an earlier one says to stop there. One can be switched off without removing
  it.
- **Try it** in the editor says how many of the things already in the show the filter
  matches, and names some, before it is saved. **Apply to what is already here** reads
  every recording again through the filters as they now stand and says what changed;
  take a filter away and what it did is undone.
- A recording a filter leaves out is listed but not copied; one that was already copied
  is not touched. Content a filter leaves out is not brought in, and the source says so.
- Content filters are read when a folder, stick, remote or link is read, not for files
  added in the browser.

## Corrections

Everything Wyvern works out for itself can be set by hand, and what is set by hand
stays set: a later scan, filter, or placing by sound does not change it.

- **One recording**: its drawer. Space, type, session (or *not in a session*), when it
  was recorded, colour space, left out or brought back, and a note. Each thing set by
  hand is listed there with a cross that hands it back to Wyvern.
- **Many**: tick them on Recordings and choose *Correct…*. What is set there is set for
  every one; anything left alone stays as it is for each. Time can be set, or moved
  (`-5m`, `1h 2m 3s`, `0:00:21`), which is how a recorder with a wrong clock is put
  right across a day. *Auto-sort again* hands everything back.
- **Content**: *Correct…* on a deck's drawer or with several ticked on Decks: its
  session (or none, or matched again from its name), the space of content that has no
  session, whether it is a deck or media to play, and a note.
- Who wins: for where a recording belongs, your hand, then a filter, then names and
  times. For when it was recorded, your hand, then its sound (when it was placed by
  sound against another recording), then its clock as a filter or the show says to read
  it, moved by whatever a filter says. The sorting note on each recording says which
  it was ("type by the filter “Clips on a camera card”", "time set by hand").
- Files already on storage are re-filed when what they are filed by changes. Notes are
  printed in reports.

## Changes on the day

A schedule is edited freely while an event is planned. Once footage is being filed and
folders made under a session's name, a change is a different thing: what was made under
the old name is still on disk and in somebody's project, and a session that did not
happen is not a session whose recording is missing. So on *Spaces & schedule* a session
has **Change on the day…** beside its ordinary editing:

- **What changed** — title, speakers, space, date, times — and **what happened**, in a
  few words. The session as the schedule had it is kept beside it (from the first
  change, not the latest), with when it changed. The schedule, the Deliverables board
  and Hand-off mark the session *changed* and say what it was.
- **Cancelled.** The session stays in the schedule, marked. Nothing is expected for it:
  it is not listed as missing a recording or a deck (a report lists it as cancelled,
  with why), what the board would show red or amber for it reads *cancelled*, it claims
  no recording (whatever rolled in its slot is filed as not in a session), and "every
  session" leaves it out when folders, timelines and finished files are made.
- **Recordings find their sessions again** by the schedule as it now is, and are named
  after them; those already copied are refiled the usual way. What was set by hand
  stays as set.
- **A folder already made under the old name is left where it is.** When the editor's
  folder is made again it goes under the new name, and the old one gets a `READ ME -
  this session changed.txt` saying what happened and where the folder now is (as seen
  from the old one: the folders may be opened on another computer). Nothing in it is
  removed, so a project that uses its files goes on working. The new folder's notes
  say the same. In *One copy of every recording* the recordings move to the session's
  new folder, and the folder they left gets a `READ ME - recordings moved.txt` listing
  what went where; a day marked final is not touched.
- **Back to how it was** undoes the change; setting a session back by hand to what the
  schedule had does the same.

**Not recorded at the client's request** is a state of its own, beside *on* and
*cancelled*: a session that took place and that the client asked not to have filmed.
It is not missing and not cancelled. Nothing is owed for it: the board, the report, the
editor's notes and the list of decks awaited say so, and where there is nothing its
cells read "not needed" with the reason, not "not yet". A recording that runs through
such a session is flagged, because that is something to be told.

**Artwork is for a speaker and a title, not for a slot.** Each piece filed to a session
keeps who it was made for (the session's title and speakers when it was filed; if the
session had already changed and the file's name carries the earlier speaker's name,
that speaker). After a swap the overlay the slot had is the other speaker's: it is not
laid on the new speaker's timeline or finished file, the board's Artwork cell says
"made for another speaker" with the piece and both names, and the editor's notes say
it. Reading the same pack again does not make it the new speaker's. Setting the
piece's session again by hand on the Artwork page says it is right after all.

**Names.** Windows cannot open a folder whose name ends in a full stop or a space, and
a speaker who is "Jr." or a title cut to length at a full stop makes one. No part of any
path Wyvern makes ends in either, wherever the name came from, and none is one of the
names Windows keeps for its devices (`CON`, `NUL`, `COM1`…).

## Faults

What went wrong on the job Wyvern is modelled on, and what is now done about each
without anybody being asked. All of it is in the repair of a recording's sound (*Sound*
page) and the making of an editor's folder (*Hand-off*); each can be switched off in
the show's finishing settings (`camera_sound`, `handoff`).

**Sound from the camera.** The camera in a room is usually fed from the same desk as
the recorder, so where the recorder's sound is missing the camera has a second copy of
the same thing. A camera clip is used only when it was placed by its sound and the
match is trusted. Three faults:

- *Far too quiet.* The recorder was fed 20 dB or more under its usual level: the sound
  is there, but in the noise and chopped to silence between words, and gain does not
  give a usable track. It is told by measuring, not from a count or one long
  correlation: the recording's speech level (the louder half of its 0.4 s blocks)
  against its camera's over the same minute and a half, compared with the same pair on
  the space's other recordings, the same day's where there are any. The level is the
  middle of five looks spread through the recording, none of them at dead sound. More
  than 12 dB under the space's usual is the fault; 18 when there is only one other
  recording to compare with, because two good recordings of one room measured 11 dB
  apart. The camera's sound is then laid over every stretch a camera clip covers, at
  the level the recorder usually gets, and the recording is marked **sound replaced**
  everywhere it appears: the Sound page, the Deliverables table, the timeline's
  markers, the editor's notes. The talk finder listens to the replaced sound.
- *Dead.* Digital silence for three seconds or more while the camera has sound. It is
  filled from the camera, set to the level of the programme sound either side of it
  (or the space's usual level when nothing beside it is live).
- *A break.* The recorder stopped and started again within 40 seconds. The repaired
  sound file runs on past its recording by the length of the break, with the camera's
  sound in it, and on the timeline the repaired sound runs across the join.

Joins fade over 20 ms; a peak the gain would push past full scale is eased under it,
not cut off. Where no camera covers a stretch the recording's own sound is left and
that is said. With nothing to compare a recording with, nothing is decided.

**The slide held to the end.** A laptop unplugged before the recorder stops leaves the
slide box black to the end of the recording, often with the speaker still talking.
Black for longer than a flash is otherwise left alone (a slide can be black on
purpose), but black that lasts to the recording's end, for up to two minutes, gets a
clip: the programme's own frames, with the slide box held as it was **one second
before** the black. Not the last frame before it: the last frames before a cable comes
out are already tearing. The notes say to switch the clip off if the black was meant.

**A frame held across a break.** Where two recordings of a session are up to 40
seconds apart and the first ran to its end, a clip holds its last whole frame (the one
before the last, by the file's own count of its frames) across the break, a second
longer than the break as a handle.

A patch clip that is already there is used again only if it has the frames now wanted;
otherwise it is made again and the one before kept as `OLD`.

**A computer on its battery** is said on the Hand-off page above the drives: a long
copy started on one can run it flat part-way.

**A page turned through black is the deck's own.** A dark deck that animates its page
turn, and a laptop going between its editing view and its slideshow, put one or two
black frames in the slide box at every change. A capture dropout falls anywhere and the
same slide comes back; these fall only where the slide changes. So each flash carries
how far the picture before it is from the picture after it (the slide box as a 32 by 18
grid, three frames either side, mean difference out of 255), and a burst in which every
flash is across a change of 3 or more is called a page turn: low confidence, so not on
the board or the timeline as a fault, and **not patched**. A burst with any flash that
returns to the same slide is a dropout and is patched as before. On the Talks page a
session can overrule either way, with the reason: *the deck's own, leave them all* or
*faults all the same, patch them*. The editor's notes say how many flashes were left,
why, and that nobody has looked at them unless somebody said so.

**Where a talk's level is reached.** The level detector starts a talk on the room's
murmur when a recording is quiet, and a time set by hand "where the sound starts" can
be off-microphone sound two minutes before the first word. So a start, found or set,
is checked against the talk's own usual level: the first whole minute whose median is
within 3 dB of it, then the biggest step up near that minute. A start more than 8 dB
under the usual level, whose level is not reached for 15 seconds or more, is flagged
on the board, the Talks page and in the notes with the time the level is reached.
Where the camera's sound was laid into the programme's, the talk is found in the
repaired sound, not in the dead original.

**Dead sound at an edge.** A talk that begins or ends where the recording's sound is
dead (a minute or more of it, well inside the slot) is not cut clean: it may have
begun, or run on, in the dead part. The board and the notes say which.

**A part of a camera's picture can be left out.** The room's own projection screen in
the corner of a locked-off camera changes slide, and reads as flicker or as part of
the picture dropping out; so does a speaker's arm crossing it. A space has *Left out
of camera checks* (left, top, width, height, in percent): that part is painted black
before the whole picture is measured for camera recordings of that space, and the
inspection says what was left out. Over six tenths of the picture is refused: a check
that looked at little must not read as a pass.

**A finding nobody has looked at is a place to look.** The Hand-off page lists what
the detectors found on the job by kind, each with *I have looked at one*. Until that
is said for a kind, the editor's notes mark every finding of it with a star and say
so underneath: found by a detector, not yet looked at by a person on this job, a place
to look and not a fault.

**Where a finding falls.** In the editor's notes, a finding in the seconds kept before
the talk starts or after it ends says so; and patch clips that fall after the last
word are said to be most likely the laptop being unplugged, not the feed losing lock.

### How this was checked

- **Far too quiet**, on the job's own faulty recording (read where it lies, nothing
  written beside it; `cargo test -- --ignored real_recordings`): 21.6 dB under its
  camera where the room's other recording that day sits 6.3 dB over, so replaced, with
  the camera laid over the same 41 min 7 s from 220.08 s in that the job's own script
  chose. Afterwards the laid-in sound was matched against the recording's own quiet
  sound at five places 37 minutes apart: the same words (0.88 to 0.995 alike), within
  5 ms of the same time, 30 dB louder. Of 118 million samples 3,712 were eased; none
  was cut off.
- **Dead sound and a break**, on the scratch copy of the first day: Wyvern found by
  itself what the job's script had found in one room. 229.5 s of dead programme sound
  from 28:58 into one recording (the job: 229.44 s from the same tenth of a second),
  the 3.1 s break after it (the job measured 3.26 s, see *Known gaps*), and the whole
  of the next recording dead; all filled from the same camera clip, at levels within
  2.3 dB of the job's. Two dead stretches that no camera covers were reported and left.
  Seven recordings with a camera to compare with measured from 2.3 dB under to 27.6 dB
  over their cameras; none was taken for the fault, including one 11 dB under its
  room's other recording.
- **The picture across that break**: the clip Wyvern made holds the same frame as the
  job's own (mean difference 0.06 of 255 over the whole frame), is 105 frames against
  the job's 107, and sits on the timeline for the 3.2 s between the two recordings
  with the repaired sound running across under it.
- **The slide held to the end**, on the job's two recordings where a laptop was
  unplugged (`cargo test -- --ignored real_holds`): 294 and 987 frames, the same
  stretches as the job's. Frames of the first were looked at beside the recording's
  own: a clean slide, then a torn frame with a green line through it, then black; the
  clip shows the clean slide in all of them with the camera box still live.
- Six unit tests: a quiet recording replaced and one at its usual level left; a
  recording 10 dB down left; dead sound and a break filled to within a few samples of
  where they are; a recording dead from end to end called dead, not quiet; which
  black is held and which break is bridged; both clips made and looked at frame by
  frame, and made again only when they must be; a pass short of its frames refused;
  what a Mac says of its power read.
- **Not checked**: a scan that comes back short has not been seen on this machine
  since the software fallback went in (the rule is tested on numbers only).
- **Page turns**, on four of the job's own recordings, read where they lie
  (`WYVERN_TURNS_REAL=<list> cargo test -- --ignored real_turns`, ten minutes): the
  dark deck the job found by eye to be turning its own pages, 33 flashes, all 33 across
  a change (6.9 to 17.3), all left; the talk with real dropouts, 231 flashes (the job's
  own log: 231), 218 of them back to the same slide (0.0 to 2.6), no burst called a
  turn, all patched, 851 black frames (the job: 851); a talk with two flashes, one of
  each. A fourth talk's 14 flashes, which the job patched as faults, are all across a
  change (15.7 to 41.7): frames show the laptop going between Keynote's editor and its
  slideshow. Wyvern leaves them and says so; a person can overrule it.
- **Where the level is reached**, on the scratch copy of the reference job: 39 talks
  found, five starts flagged, between 18 and 78 seconds under their level. The rule
  was first written another way and gave wrong times on the job's real murmur
  recording; the one described is the one that matched it.
- **The camera mask**: a made clip of a room with a bright screen in one corner that
  goes dark for five frames. Unmasked, part of the picture is reported as dropping out;
  with that corner left out nothing is, and the inspection says what was left out.
  Not tried on a real camera recording.
- Unit tests for the rest: an edge against dead sound, a page turn left and a dropout
  patched, what the notes say of a finding outside the talk and of a kind nobody has
  looked at.

## What leaves the building

The last hours of a show day are a deadline: the client's drives leave with the
recordings on them, and the editor's drive leaves with the folders. Everything here
comes from doing that for real, on the job Wyvern is modelled on.

**The order.** *Get tonight's folders ready* (Hand-off page) queues only what has to
leave, in the order it has to be ready: the one copy of every recording is brought up
to date and proved, then every editor's folder not made yet is made. Nothing else is
started; sound repair, colour and Resolve can wait for the morning. With *Start a copy
as soon as something is ready* ticked, each batch goes to the drives the moment it is
whole, without being asked.

**Proved, not assumed.** After every run each day of the one copy that changed is
proved, and the page says either *everything matches* or exactly what does not. It
means: every recording Wyvern has for the day is in the folder once, under its own name
and at its own size; nothing else is there; and each is the same as its recording byte
for byte. A clone that still shares its disk blocks with the recording is the same by
construction, and that is checked directly (macOS, `F_LOG2PHYS_EXT`: 110 GB is proved
in about a second); anything that is not such a clone is read in full and compared.

**Final days.** A day that has been proved can be marked final. From then on nothing
in it is rebuilt, moved or renamed, whatever changes in the schedule, because somebody
may be copying it or have copied it. Footage that turns up later *waits*: the page
says how many files have come in. *Add what has come in…* shows the dry run (how many
files, how large, which folders would be new) and adds them only on that say-so, which
is for the number shown: if more has come in since, it asks again. An add only adds;
a file already at the name of one that waits is not written over, and is said. The day
is proved again afterwards, stays final, and the folders that are new are listed,
because those are what still has to reach the drives.

**Copies out to drives.** Name the show's drives (a name, the folder on the drive, and
what goes there). *Send what it lacks* copies only what the drive does not have:

- A file is on the drive if it is at the same place with the same size. Names are
  compared however the drive spells them: an exFAT drive hands "Martínez" back as
  "Rami" + an accent + "rez", a Windows drive may differ in capitals, and a copy that
  goes by the bytes makes a second folder beside the first. Wyvern compares names taken
  apart in full (Unicode's canonical decomposition, from tables generated by
  `tools/gen_names.py`) and in small letters, and writes into the folder under the
  drive's own spelling.
- Each file is written under a temporary name past the system's cache, flushed all the
  way to the disk (`F_FULLFSYNC`), read back from the disk (`F_NOCACHE`) and compared
  before it is given its name and its time. A copy read back through the cache comes
  back from memory and proves nothing. A file that fails is removed and reported.
- A large file on the drive at another size is somebody's copy in progress, or
  somebody's file: it is left alone and listed. A file that is there empty is replaced.
  A note, a list or a timeline that has changed is sent again, and the one that was on
  the drive is kept there as `name OLD.ext`.
- One copy at a time to a drive, whichever Wyvern is writing (a lock on the volume);
  drives side by side.
- If another program (OffShoot, Finder, a copy of your own) has files open where a
  copy is going, Wyvern waits until nothing has been open there for two minutes.
- A folder that is still being made is passed over and come back for: a batch goes as
  soon as it is whole, and never half-made. And the other way about: a folder is not
  made again, and a day is not added to, while a copy is inside it.
- A drive that is not plugged in is never written to somewhere else: the folder named
  must already be there.

*Where it stands* reads a drive without writing anything and says, day by day,
complete, not started, or how many files and gigabytes are still to go, with a time at
the rate last measured on that drive. A drive on a USB 2 link is said (`ioreg`, the
slowest link between the drive and the computer): 480 Mb/s is about 40 MB/s at best,
shared with everything else on the hub, and a different port is ten times faster.

**Nothing is deleted, and nothing is written over.** This is a rule of the whole
program (`keep.rs`): data is never removed unless a person asked for exactly that.
Where a file would be replaced, the one that is there is first set aside beside itself
as `name OLD.ext`, then `name OLD 2.ext`, and so on: a timeline or a note made again in
an editor's folder, a render, a transcode, a repaired sound file or a voice track made
again, the list of a day's contents, a report, a READ ME that no longer holds. A file
made again that comes out the same changes nothing and leaves nothing behind. On a
drive it is the same, and what was set aside here is set aside there by renaming the
drive's own file (it is not sent twice), so a drive is never left holding the old
programme under the new one's name. What Wyvern removes without being asked is only
its own: files it was still writing when it stopped, and its marks and locks. Deleting
a report, a LUT or a font from its page is a request, and does delete it.

### How this was checked

- 13 unit tests on scratch folders: only what is lacking is sent, each file the same
  and with its time; nothing hidden, half-written or a proxy goes; a changed note is
  sent again with the one before kept; a large file of another size is left; an empty
  one replaced; a folder spelt in pieces and in capitals is written into, not doubled;
  a folder being made is passed over and then sent; whatever makes a folder waits for a
  copy inside it; another program with a file open is waited for, and then the quiet
  asked for; one writer a volume; a slow link is said; what is set aside here is
  renamed on the drive; a final day is only added to and only when asked; a day follows
  the schedule until it is final; every way a day can fail to match is named.
- On the scratch copy of the reference job (57 recordings and sidecars, 110 GB; 573
  files of editor's folders, 115 GB): the one copy was brought up to date (the seven
  camera sidecars joined their clips), proved in two seconds (56 clones known by their
  disk blocks), and marked final; an unproved day was refused. Two files were then made
  "late": an ordinary run left the day alone and said two were waiting; an add for the
  wrong number was refused; the add for two added two, proved the day again and left it
  final, with each list of contents before kept as `CONTENTS OLD.txt`.
- Both folders were then sent to a scratch folder standing in for a drive: 117.7 GB in
  62 files and 123.5 GB in 573 files, at about 1.2 GB a second including the read back.
  Compared afterwards by a separate script: no file missing, none hidden or
  half-written, every time kept, and SHA-256 of every file up to 2.8 GB (56 files,
  50.7 GB) the same on both sides. Put there beforehand: a 12 MB file under the name of
  a 342 MB recording (left alone and listed), an empty file (replaced) and a session
  folder with its accent in pieces (written into; no second folder). Sent again:
  nothing copied. A drive that was not there failed saying so and made no folder.
- A copy to a second scratch drive waited while `tail -f` held a file open there, and
  started five seconds after it let go; a copy to the first, on the same volume, waited
  its turn. Stopped part-way, it left 98 whole files and nothing else.
- With copies starting by themselves, a session's speaker was changed and its folder
  made again: the copy followed unasked, sent the three small files that were new, and
  on the drive the old READ ME took its `OLD` name by rename.
- **Not checked:** a real exFAT or NTFS drive, and a real USB 2 link (the external
  drives on this machine were in use by the job itself; the name handling is tested
  against names written in both spellings, and the link reading against this Mac's own
  `ioreg` output). The clone check is macOS only: elsewhere every file is read.

## After a thing is made

What is made does not stay true by itself: a file is replaced, a talk's times are
corrected, a drive leaves and something is made after it. All of this comes from the
last day and a half of the job Wyvern is modelled on.

**A file replaced under its own name.** A recording that arrives first as a copy taken
while the recorder ran, then whole under the same name and path, is a new recording:
it gets a row of its own, and the one before is marked *replaced* and points to it.
Nothing measured from the short one (its length, its inspection, where its talk is)
describes the whole one, because none of it is carried over; what a person had set by
hand for it (session, space, kind) is. In storage the earlier file is set aside as
`name OLD.ext`, never written over.

**What each thing was made from.** An editor's folder, a finished file and a timeline
in Resolve each keep what they were made from: the talk's times, each track's files
(name, size, time, where it is cut), what inspection had found, what is done about
the slide blacks, the layout. *Deliverables* compares that with now: a thing made
before a change is amber, "behind", and says what is no longer as it was ("the talk's
start or end", "the voice track", "what inspection found"). Making it again brings it
up to date; the one there is kept.

**The drive leaves when its owner says so.** The last act of every copy out is a
record of exactly what the drive holds: every file's place, size and time, and a
checksum of the small ones. It is taken while the copy still holds the drive, kept in
Wyvern's data folder, one file a copy, never written over. A drive that is not there
is refused; nothing is made under `/Volumes` and nothing waits for it.

**An update for a drive that has gone.** *Make an update…* (Hand-off page, beside the
drive) compares the folder here with that record and with every update made since,
and writes a zip of what is new or changed to `09_UPDATES/<drive>` in the show folder:

- laid out from the top of the drive, so it merges into the folders that are there;
- names put together as an exFAT or NTFS drive holds them (a Mac hands "é" over as
  two characters; Wyvern's own table of Unicode's composed forms puts them together,
  made from Python's `unicodedata` 16.0.0 and checked against it);
- pictures and sound stored as they are, text squeezed, each file's time kept;
- a READ ME inside and beside it: what it is, its number, that updates go on in order,
  the command for a Mac (`ditto -x -k "<zip>" "/Volumes/<drive>"`; a double-click
  does *not* merge a zip into folders that are there, it makes a second folder), what
  to do on Windows, and every file it adds or replaces. Where the earlier version of
  a file was kept here as `OLD`, that goes too.

The zip is written under a temporary name, read back and counted before it gets its
name; one of the same name is set aside, not written over. Each update is kept with
what it carried, so the next carries only what came after; a new copy to the drive
starts the list again. With nothing new, no zip is made and that is said. *Sent…*
notes how an update went (by what route, to whom, the link, a note) against what it
carried. Wyvern does not send anything itself. A link is pasted in from somewhere
else, and on the job the transfer's link was thought copied while the clipboard still
held a link to something else: so a link that is not a web address, or one given for
WeTransfer that does not go to WeTransfer, is questioned and not noted until Save is
pressed again; it is then noted as given, with the doubt beside it.

**Resolve, when its library goes.** When the network under a cloud or server project
goes, Resolve gives no error: it goes on answering, saves nothing and writes half a
project file. The link asks Resolve for its project library before anything, after
the project is opened, after the timeline is built, after the save and after the
project file is written; the first step found to have run without one stops
everything after it and says which. A save that did not happen is a failure, not a
note. Every send asks first, so a run of sessions stops at once and asks nothing more
of a Resolve in that state.

**In and Out marks.** A timeline is built with In and Out marks round what was asked
for (set last: folding clips into one clears them), so a render of the marked range
ends where the programme does even when a still runs on. A restart of Resolve was
seen to clear the marks of 78 timelines of 80. Wyvern keeps what it set; *Put In/Out
marks back* sets them again on the timelines of the open project that have none, one
call each, and saves. Marks that are there, moved or not, are left. Reading a
timeline back says whether its marks are as set, moved or gone, and waits and reads
again before calling a track switch wrong: a timeline only just opened can still read
as the one before.

**Smaller things.** Every file a long job depends on is written whole or not at all
(a temporary file, then a rename), and every text file with its encoding named: a
Python started by another program is not in UTF-8 and one accented name emptied a
state file. A running job that has said nothing for 25 minutes says so on the Activity
page: a job that is stuck looks like one that is running.

### How this was checked

- Unit tests on scratch folders: a file replaced under its name takes the place of
  the one before and keeps what was set by hand; what changed since a thing was made
  is named; a drive is recorded, a note is written again, a track made again at the
  same length and a new session's timeline arrives, and the update carries those four
  and nothing else, unpacks with `ditto` into the folders that are there with the
  times kept, after which nothing is left to send; the next update carries only what
  came after; a zip of the same name is kept as `OLD`; one stopped part-way leaves
  nothing. 44 names put together and compared with Python's answer.
- On the scratch copy of the reference job: the editor's folders were copied to a
  folder standing in for a drive (60 files copied, 577 there already) and the record
  taken, 637 files; one session's folder was then made again with a new note; the
  update carried 10 files (6 new, 4 in place of the one there, 539 MB), unpacked with
  `ditto` to the same bytes at the right places; marked as sent; asked for again, it
  said there was nothing new; a drive with no record was refused.
- The link, by unit test: a WeTransfer link is taken, with or without its `https://`;
  a link to a video site given for WeTransfer, a file's name and a sentence are
  questioned and nothing is noted; said to be right, it is noted with the doubt. And
  on a page, against a made-up update in an empty show: a video-site link was
  questioned in the dialog and noted with its doubt on the second Save; a file's name
  was questioned, changed for a WeTransfer link and noted without a word.
- A folder made before a change was marked behind on *Deliverables* when the session's
  slide blacks were set to be left, and not once that was undone. With seven of its 79
  sessions carrying what they were made from, the board loaded in 0.03 s; with every
  session carrying it, it has not been timed.
- The Resolve link against the stand-in only: a library that goes after the second
  clip is laid stops the send before the save, and nothing is saved or exported; one
  gone beforehand has nothing opened or made; through the running app, two sends to a
  stand-in with no library both failed saying so and asked nothing of it, and built
  once it was back. Marks: set at build, cleared in the stand-in's state as a restart
  does, put back on the one timeline that had none, the one moved by hand left.
- **Not checked:** an update on a real exFAT or NTFS drive (the reference job proved
  the same layout and command on a scratch exFAT image; here it was APFS). What a real
  Resolve gives for its library when a cloud project loses its network is taken from
  the job's script, which tests the same call for an empty answer; nothing was run
  against a real Resolve, and `SetMarkInOut` is used as the job's scripts use it.

## Reports

*Reports* (under the show) makes a record of the event to hand over or file, in the
manner of a camera report: every recording, every piece of content, or both together,
each with pictures of it, where it is filed, and what is known about it.

- **Three kinds**: recordings, content, or both.
- **In the order you choose**: any of day, space, session and type, in any order, each a
  level of headings with its own count, length and size (day › space › session, space ›
  day › session, space › type, one list…). Days and spaces can be left out.
- **Pictures**: one, three or five of each. Frames from through a recording, captioned
  with the time of day of each; the shape of the sound of a sound file; pages from
  through a PDF deck; the first slide of a PowerPoint, Keynote or OpenDocument deck
  (the picture the deck carries of itself, or failing that the one macOS draws); frames
  of media; artwork as a sheet of tiles on grey so that transparent overlays show.
  Pictures are kept in the data folder, so making a report again takes seconds.
- **For each recording**: name, type, where it is filed (or where it is on its source if
  it has not been copied), whether it is safe and how many copies there are, when it was
  recorded and for how long, picture and sound format, container, bitrate and size,
  colour, camera, start timecode, checksum, what inspection found, how it was placed by
  sound, files that came with it, and your note.
- **For each deck**: file and size, slides, shape, format, version and when it arrived,
  whether it is approved or delivered, what made it, fonts, video and sound inside,
  online video, speaker notes, checksum, what the checks found, where it came from.
- **The cover** has the totals for each heading of the first two levels, and *To look
  at*: every recording with issues or not yet safe, and every session that should have
  had a recording or a deck and has none. Those sessions are also marked in place.
- Optional: sessions with nothing, what the checks found, checksums, finished files,
  artwork, recordings left out, the PDF.
- **Three files** each time, in `09_REPORTS` in the show's folder: one HTML page that
  carries its own pictures (it can be mailed or opened anywhere), the same printed to
  A4 landscape PDF with numbered pages, and a CSV with a line for each thing and a
  column for each fact. *See what will be in it* shows the headings and counts first. A
  report made again under the same title replaces the last.

### How filters, corrections and reports were checked

On the scratch copy of the first day of the same job: 57 recordings, nine pieces of
test content brought in from a folder, and the job's 186 pieces of artwork.

- **Nothing moves by itself**: with no filters and nothing set by hand, all 57
  recordings had the same space, type, session, times, state and place on storage after
  the change as before it.
- **Filters**: "length under a minute, leave it out" matched one stub of 50 and left it
  out. "Folder contains CLIP or XDROOT and 50 frames a second, type camera ISO" matched
  the six camera clips. A filter moving one room's recorder on by half an hour moved its
  recording from 12:18 to 12:48, out of its session; removing the filter put it back. A
  filter moving a room's files an hour left alone the one that had been placed by its
  sound. A filter with a condition that cannot be met ("more than" with no number) is
  refused with the reason. For content, a headshot PDF was left out by its folder name
  and a sponsor loop was given a space by its name.
- **Corrections**: two recordings were given a type, moved five minutes earlier and
  given a note in one go; they were re-filed under the new type; handing the time back
  on one restored its clock time; *Auto-sort again* returned both to exactly what they
  had been, notes kept. Two pieces of content were given a space together, and one a
  session.
- **Reports**: a report of day one of both kinds by day, space and session (49
  recordings, seven decks, one finished file, 31 hours, 110 GB) came to 29 A4 pages,
  3.5 MB as a page and as a PDF; recordings alone by space, day and session, 25 pages;
  content with artwork by space and type, 39 pages. Pages of each PDF were looked at.
  The 147 frames of the 49 recordings took under half a minute to make the first time;
  made again, a report takes one or two seconds. A six-page PDF deck showed pages 1, 4
  and 6; a deck carrying a picture of itself showed it. The CSV had a line for each of
  the 91 things and a column for each of 36 facts.
- **Not shown working**: four of the test decks were written by a script, carry no
  picture of themselves, and are ones the macOS preview cannot draw either, so they
  print as "no picture could be made of it". The preview did draw a deck saved by
  PowerPoint when tried by hand, but that path has not been seen working through
  Wyvern.

## Layout

```
crates/wyvern/src
  db.rs         schema, generic row access            (shared core)
  csvimport.rs  schedule CSV: mapping and import      (shared core)
  storage.rs    cascade copies, hashing, rclone, refiling
  offshoot.rs   cache, onward copies, cloud uploads, chain of custody
  recorders.rs  recorder setup: names, lists, clocks, and marks on cards
  inputs.rs     input maps: what each input of a theatre's ISO recorder is, and its number
  cards.rs      what format each recorder's card wants, and formatting one
  hyperdeck.rs  HyperDecks over their Ethernet protocol
  atem.rs       ATEMs that record, over their UDP protocol
  station.rs    ingest stations: a show on a server offloaded into from a laptop
  scheme.rs     folder / file-name templates
  jobs.rs       persistent work queue and workers
  api.rs        HTTP API, embedded UI
  tray.rs       menu-bar icon
  probe.rs      ffprobe metadata, recording time      (recording)
  sort.rs       automatic sorting, and what is set by hand
  changes.rs    changes on the day: a session as the schedule had it, cancelled sessions
  rules.rs      ingest filters                        (both strands)
  report.rs     reports: what is in one, its pictures, the page, PDF and CSV
  inspect.rs    the checks
  colour.rs     colour spaces, ACES transforms, LUTs
  colourscan.rs what colour a recording is in, and its levels
  convert.rs    the ffmpeg chain for a preset's colour settings
  look.rs       the look a log camera's output carried, and the maker's LUT for it
  colourapi.rs  HTTP API for colour and the LUT library
  transcode.rs  ffmpeg presets
  finish.rs     finishing settings, boxes, what has been made   (finishing)
  dsp.rs        sound as samples: decoding, FFT, cross-correlation
  sync.rs       placing a recording by its sound
  soundfix.rs   dropout repair, voice track
  camsound.rs   a programme recording's sound taken from its camera: too quiet, dead, a break
  graphics.rs   artwork: roles, which session each piece is for, a pack sent again
  talks.rs      where each talk starts and ends
  split.rs      a recording that ran all day: where each session is in it, and its pieces
  render.rs     layouts, and building a session from its parts
  board.rs      what there is for each session: the Deliverables table
  timeline.rs   a session as a timeline: EDL, FCPXML, Premiere XML, JSON
  handoff.rs    the editor's folders, slide patches, status sheet
  onecopy.rs    one copy of every recording: built, proved, final days, late footage
  push.rs       copies out to drives: only what is lacking, every file proved
  held.rs       what a drive held when it left, and an update zip for it once it has gone
  names.rs      names that are the same however a disk spells them (names_data.rs: tables)
  keep.rs       nothing deleted or written over: what is replaced is kept as "name OLD"
  resolve.rs    the link to DaVinci Resolve
  finalcut.rs   the link to Final Cut Pro: what is new, sent as it comes
  premiere.rs   what a Premiere project of the show should hold, for Wyvern's panel
                (static/premiere: the panel itself)
  finishapi.rs  HTTP API for finishing
  decks.rs      intake, matching, versions, delivery  (presentation)
  pptx.rs       reading .pptx files, notes sidecar
  deckcheck.rs  the deck checks
  deckmedia.rs  optimised copies, web video, conversion
  fonts.rs      fonts on this computer, the show's font library
  deckapi.rs    HTTP API for the presentation strand
crates/wyvern/static   the UI (plain JS, no build step; manage.js is filters,
                       corrections and reports; recorders.js is recorder setup;
                       inputs.js is input maps), and
                       resolve_link.py
crates/wyvern/tests/fake_resolve   a stand-in for Resolve's scripting module
packaging
  macos/build.sh     Wyvern.app (universal) in a disk image, and the bare binary;
                     signed and notarised where this Mac is set up to sign
  branding/          the logo as vectors (wyvern-logo.svg, wyvern-mark.svg), and
                     make.py, which makes the icons from them: run it after changing
                     either. Large icons use the mark's lines; small ones (16-32 px,
                     the tray, the browser tab) use it filled in, where lines would
                     run together
  macos/icon.py      the app icon: the mark in white on navy
  windows/build.sh   wyvern.exe, cross-built with cargo-xwin, in an NSIS installer
                     and in a zip (the folder Burrow installs)
```

## The dry run before 0.1.0

Before the first release the whole of Wyvern was run once, end to end, over the
recordings of the two-day conference it is modelled on: six rooms, 79 sessions, 937
files (about 2 TB), copied from the job's own delivery to a scratch show. The originals
were only read. Everything ran on one laptop beside the job's own finishing, at low
priority.

What ran, and how it went:

- **Copy into storage**: all 937 files (692 other files, 163 video, 52 sound files, 15
  duplicates). The first pass found a deadlock: a copy held the database while it
  copied, and every page and job stopped. Fixed before anything else, with a test that
  hangs on the old code.
- **Artwork**: 170 pieces found, 162 added. All 79 speaker cards and 79 overlays matched
  their sessions; the holding slides and the lectern art were told apart. Two sessions
  on day 2 shared a speaker in the schedule while the artwork had a card for each of
  two different speakers: Wyvern took the newer card as replacing the older, as
  designed, and said so. The fault was in the schedule.
- **Inspection**: 230 recordings, 9 to 10 minutes for an hour of camera MXF, about four
  and a half hours in all. 219 came out *issues found*. Most of that is loudness: camera
  and desk sound recorded at about -47 LUFS, which is ordinary for a scratch track and is
  what the voice track is for. The allowed range (-35 to -10) suits a programme mix, not
  a camera, so the flag should be per kind of recording. Not yet changed: it is a
  judgement for whoever runs the show.
- **Placed by sound**: 80 camera files. 75 were placed with confidence, and each camera
  was out by the same amount on every file: 105, 80, 21, 13 and 10 seconds, and one room
  an hour fast (3,655 s, a clock left on summer time). Four were unsure. One of those
  agreed with its camera's offset and was right. Three disagreed, and those placements
  were wrong; Wyvern had marked them unsure. One file overlapped no programme recording.
  Not yet done: using a camera's steady offset to check an unsure placement, which would
  have placed all three correctly.
- **Sound repair and voice**: 148 recordings, 146 at the first go. The two that failed
  found a fault. Two recordings had come in under one name (filed as `x.mp4` and
  `x_2.mp4`), and repaired sound and voice tracks were named from the name it came in
  with, so both wanted one file. A 5 MB stray took the repaired-sound name of the
  8-hour recording beside it. Fixed: everything made from a recording is named for the
  name it has in storage. The two were made again, and the wrong file was kept as `OLD`.
  Voice tracks: 143 made, 5 with nothing to make.
- **DaVinci Resolve** (Studio 21.1, a local project library, a project of its own): all
  79 sessions built in under ten minutes, 318 clips read back exactly as asked, with
  switches, marks and 1,595 markers. Nothing crashed. Two faults were found and fixed:
  - A project Resolve has just made is not in its project list until it has been saved,
    so Wyvern took the show's own new project for somebody else's and refused to touch
    it.
  - A session nothing was recorded of (the last talk of a day, after the room's recorder
    had stopped) was built as an empty timeline and called built. The editor's folders
    already said "there is no recording for this session"; the link now says the same.
- **Editor's folders**: 78 of 79, made as clones in seconds; the 79th is the session
  nothing was recorded of.
- **One copy**: 644 files, all clones, proved day by day; one day marked final. The sound
  desks' own multitrack files had no clock set: one desk's were dated 31 December 2024,
  another's two days before the show. With no session to go to, they were filed under
  those dates. They needed placing by hand, or by sound.
- **Copies out**: a 20 GB stand-in drive was sent the editor's folders, 935 GB. It filled,
  and 932 files then failed one by one. Fixed: a copy out now measures the room on the
  drive first, and stops before writing if it will not fit. The drive check says so
  too. An update for that drive would have been an 851 GB zip on a disk with 352 GB
  free; it is now measured the same way. Not covered: a whole copy out of this size to a
  real drive, and an update after one.
- **Reports**: recordings, and recordings with content. 124-page PDF, made in seconds.
- **Finished session**: one session through a layout, the speaker's own card and the
  overlay over camera and slides. 38.7 minutes rendered in 5 minutes 22 seconds, 1080p25,
  237 MB.
- **Split all-day** was tried on two rooms' all-day recordings while it was being built
  (see *Split all-day* under *How finishing works*).

Every fault found was fixed with a test that fails on the code before it. The full suite
stands at 127 passing.

## Known gaps

- Input maps: tried on names made up to look like a multicorder's, not on files from
  one. Two halves of a word run together (`TheatreCam1`) are one word, so are not `Cam 1`. A layout has no way to cut between
  inputs: a layer shows one for the whole talk. Splitting an all-day recording names its
  pieces after the recordings, so give inputs that share a file name different ones in
  the storage scheme.
- Recorders: no real HyperDeck, ATEM, card or card reader has been tried yet, nor has any
  recorder been given a card formatted here. A HyperDeck's or ATEM's clock is not set or
  read. Sony, Canon, Zoom and Atomos machines are not controlled. A template with a type
  names a recorder after one type, though an ATEM records several.
- Ingest stations: what is set by hand on the station after a recording was sent (its
  session, its room) is not sent again; set it on the server. A station's own show
  takes the server's schedule as it is, and changes made to that schedule on the
  station are written over at the next bring-down. Checked with two Wyverns on one
  Mac, not yet across a real network or between a Mac and Windows.
- Headless and in a container: run on one Unraid server (x86_64), not yet on arm64 or
  another Linux, and with a card in a folder rather than a card reader put in while it
  ran (mount propagation). The password is one,
  shared, with no users or roles, over plain HTTP unless a proxy adds TLS. The warnings
  that a copy is running on battery or over a slow USB link ask the Mac (`pmset`,
  `ioreg`) and are simply absent elsewhere.
- Reports: the PDF needs Chrome, Chromium, Edge or Brave on the computer; without one
  the report is still made and its page prints from any browser. A PowerPoint, Keynote
  or OpenDocument deck is shown by its first slide only (make a PDF of it for more), and
  one with no picture of itself inside has a picture only on a Mac, and only if macOS
  can draw it; when it cannot, that deck is not tried again until its file changes or
  the `thumbs` folder in the data folder is emptied. Pictures are made from a copy on
  storage that this computer can read as a folder, or from the source if it is still
  attached: not from cloud or rclone storage. A report carries its pictures inside it,
  so a long event makes a large page (about 60 KB a recording at three pictures).
- Ingest filters: content filters are not read for files added in the browser. A filter
  cannot rename a file or set its colour space. Dates and times of day in conditions
  are in this computer's time zone. Filters for content were tried on folder intake
  only.
- Corrections: a recording's start can be set, not its end apart from its start. For
  content only the session, space, kind and note can be set.
- Changes on the day: a change is recorded by hand on the schedule page. A session
  edited the ordinary way, or changed by importing the schedule again, is not kept as
  a change. A deck's folder and a finished file made under the old name are not given
  a READ ME: only the editor's folder and the one-copy layout are. A timeline already
  in Resolve under the old name is left there; sending the session again builds one
  under the new name.
- Resolve link: run against a real DaVinci Resolve Studio 21.1 on a local project
  library only (see *The dry run before 0.1.0*). Project servers and Blackmagic Cloud
  go through the same calls but have had no real test at all; a library must already be connected in Resolve's Project Manager, and for
  Blackmagic Cloud Resolve must be signed in with the cloud library open. Resolve has to
  be running on the same computer as Wyvern. One request at a time is kept between
  Wyverns, not against other scripts run in Resolve by hand. A still's overhang is
  said, not trimmed. The link builds timelines only: it sets no grade, no level, no
  Fairlight processing and starts no render. A file that has changed under its name
  since Resolve was shown it is said when Resolve is pointed at the storage, and given
  a new name only in an editor's folder.
- Final Cut Pro and Premiere Pro: the FCPXML has been imported into Final Cut Pro 12.3
  and the Premiere XML into Premiere Pro 2027, each for one session of made-up
  recordings, not for a real show's. Both carry tracks, clips,
  switched-off tracks and markers; neither carries grades, levels or the output
  layouts.
- Final Cut Pro, kept up to date: run on one Mac, against made-up recordings. It only
  adds: a recording that changes after it was sent waits for *Send the changes*, and
  Final Cut then asks about each (a library that has said *Do not ask again* does what
  was chosen then, without asking). Not tried: a changed recording sent again from
  another place (filed again under another folder), and an update opened by hand out
  of order. The timelines that go are the editor's folders' (slide patches
  included), pointing at the files in those folders; the clips of the event point at
  the recordings where they are filed.
- Premiere Pro, kept up to date: run on one Mac, against made-up recordings, with Wyvern
  on the same Mac. Premiere keeps open the
  files of the timelines it has taken in, and Wyvern makes an editor's folder again
  only once nothing has files open in it: while the project is open, making that
  session's folder again waits. The panel only adds and moves: a recording Wyvern no
  longer has, or a finding taken back, stays in the project. Premiere takes in a
  timeline's recordings once: one the project already holds from the same place is
  not brought in again beside the timeline.
- Hand-off: clones need a disk that can make them (APFS, or reflinks on Linux);
  elsewhere each is a full copy.
- Faults: the recording after a break starts where its own clock says, which is good
  to a second; the reference job measured that start against the camera's sound (3.26 s
  where the clocks say 3.2). A lost signal in the slide box that comes back to the same
  slide after more than a flash is reported, not hidden. A recording is only compared
  with others of its own space, so the first recording of a room, or a room with no
  camera placed by its sound, cannot be told to be too quiet: its level is shown and
  nothing is decided.
- Copies out: not run against a real exFAT drive or a USB 2 link (see *How this was
  checked*). A copy that is stopped does not record how far it got: *Where it stands*
  says. Whether another program has files open is asked of `lsof`; where that cannot
  be asked, the copy goes ahead. Files kept as `OLD` are never cleared out by Wyvern:
  that is by design, and on a long job they add up.
- Finishing, outputs: a layer's colour conversion can be set through the API but not yet
  on the page. Title cards are supplied pictures: text is not drawn. A mono voice track
  goes to both sides 3 dB down, so the file measures what the voice track did.
- Finishing, talks: the job this was checked against also moved a start to clear a
  wrong overlay left up from the session before. That is not done: set it by hand.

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
- Cloud services have been run against a real Nextcloud (WebDAV, SHA-1 kept) and a real
  SMB share on a NAS (no hash kept, so read back), each with a synthetic card: sent in
  order, proved, the cache cleared, a recording brought back and matched. Not yet against
  Box, Google Drive, Dropbox or OneDrive. Job cancellation has not been exercised.
- Clearing a cache when it is filling is decided on the free space `df` gives for the
  cache's drive; where that cannot be told, nothing is cleared for room.
- Only tested on macOS.
- Recording times are read in this computer's time zone, not a per-show one.
- Speakers are stored as names on the session, not as their own records.
- Transcodes are not moved when a recording is re-filed.
- Finishing: camera-box freezes are found where the box is still to within a twelfth
  of its usual movement; where a picture is nearly still the ends of a run are a
  judgement, and a few frames either way change how many short freezes are listed.
- Finishing: the dropout repair fills holes of 15 to 90 ms. It was checked on one kind
  of fault (a capture device dropping a block of fixed length every few minutes). Sound
  that is gated, with no hole standing alone, needs the fault's length set by hand
  unless eight or more holes of one length keep step through the recording.
- Finishing: the voice track is ffmpeg's own filters (`afftdn`, `dynaudnorm`,
  `alimiter`), not a speech-trained isolator. It evens out and cleans; it does not
  remove a room.
- Colour: the output transform is ACES 1.x for a 100-nit Rec.709 or sRGB screen. There is
  no ACES 2.0 and no HDR output; PQ (HDR10) recordings are recognised but cannot be
  transformed.
- Colour: S-Log2, F-Log, F-Log2, HLG, Rec.2020 and Canon Log 3 with BT.709 or BT.2020
  primaries were not compared with another implementation: their curves were only
  checked to run both ways and to put a grey card where the makers say.
- Colour: camera metadata was read from real Sony clips only (sidecars of a PXW-FX9 and
  PXW-Z200, frame data of a PXW-FS7, PXW-FX9 and PXW-Z200). In frame data the labels for
  Rec.709, S-Cinetone and one of Sony's two S-Log3 labels were checked against those
  clips; S-Log2, the other S-Log3 label, HLG, PQ and the S-Gamut labels are from the
  published lists. Other makers' recordings are known by their flags or tags, or set by
  hand.
- Colour: the ACES output transform is a neutral rendering, not a camera's own look;
  *Match the live mix* is for that. The monitor LUT is read from Sony MXF frame data
  only, and one name has been seen in a real file ("SonyProf2:LC-709typA", from a
  PXW-FS7): Sony's other looks are matched to their LUT names by the same rule,
  untried. The offset of -0.02 is what one job found for one camera; a preset can set
  another. Wyvern carries no maker's LUTs: the file has to be on the computer, or be
  brought to it.
- Graphics: which of two pieces is the newer is decided by the order they are read in,
  not by dates in the files. Unpacking a `.zip` anywhere but on a Mac uses a built-in
  reader that has not been run.
- Captions and a who-speaks-when list are not made: Wyvern has no transcriber.
- Sending: Wyvern makes the update and notes where it went; it does not upload to a
  transfer service or write the message that goes with the link. Only WeTransfer's
  addresses are known to it: a link given for any other route is checked only for
  being a web address.
- Sound recorders that drop blocks (a desk recording to a USB stick that loses a
  second or two every half minute): such a file is not followed two minutes at a time
  to place it, so it is placed badly or not at all, and Wyvern does not say that this
  is why.
- A talk given wholly outside its published slot, on the recording of the session
  before, is found only if its times are set by hand; the one copy of every recording
  files recordings by the schedule, so set the times (or record a change on the day)
  before a day is made final.
- A person's report against a check that passed ("the overlay is wrong") has nowhere
  to be recorded against that check; a change on the day or a note is the nearest.
- Page turns are told from dropouts by what is either side of the black. A fault that
  happens to fall exactly on a slide change is called a page turn and left.
- A shared sheet that people also type into is not something Wyvern writes to: its
  status is its own pages and the files it makes.
- Colour: only the colour space can be set by hand. A recording with a wrong range or
  matrix flag is reported, and still converted as flagged.
- Colour: a LUT that gives code values, into a video-range result, clips anything it
  puts below code 64 or above 940.
- No MHL export; the recordings index CSV carries each file's checksum.

//! Wyvern: event content management. A local server with a browser UI, run from the
//! tray. The shared core (shows, spaces, sessions, storage) lives in `db`; the recording
//! strand is `probe`, `sort`, `storage`, `inspect` and `transcode`; the presentation
//! strand is `decks`, `pptx`, `deckcheck`, `fonts` and `deckmedia`. `jobs` drives both.

mod api;
mod board;
mod camsound;
mod changes;
mod colour;
mod colourapi;
mod colourscan;
mod convert;
mod csvimport;
mod db;
mod deckapi;
mod deckcheck;
mod deckmedia;
mod decks;
mod dsp;
mod finish;
mod finishapi;
mod fonts;
mod graphics;
mod handoff;
mod held;
mod inspect;
mod jobs;
mod keep;
mod look;
mod names;
mod names_data;
mod offshoot;
mod onecopy;
mod pptx;
mod probe;
mod push;
mod render;
mod report;
mod resolve;
mod rules;
mod scheme;
mod sort;
mod split;
mod soundfix;
mod storage;
mod sync;
mod talks;
mod timeline;
mod transcode;
#[cfg(feature = "tray")]
mod tray;

use anyhow::Result;
use rusqlite::Connection;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

pub struct Ctx {
    db: Mutex<Connection>,
    pub data_dir: PathBuf,
    /// Jobs the user has asked to stop; workers check between chunks and frames.
    pub cancels: Mutex<HashSet<i64>>,
}

impl Ctx {
    pub fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn cancelled(&self, job: i64) -> bool {
        self.cancels.lock().unwrap().contains(&job)
    }
}

/// Find an external tool. Apps started from the Finder or the tray get a bare PATH, so
/// the usual Homebrew and MacPorts folders are searched as well.
pub fn tool(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin", "/usr/bin"] {
        dirs.push(d.into());
    }
    let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    dirs.into_iter().map(|d| d.join(&exe)).find(|p| p.is_file())
}

pub fn tool_cmd(name: &str) -> Result<std::process::Command> {
    let p = tool(name).ok_or_else(|| anyhow::anyhow!("{name} is not installed (not found on PATH)"))?;
    let mut c = std::process::Command::new(p);
    c.stdin(std::process::Stdio::null());
    Ok(c)
}

struct Args {
    bind: String,
    data_dir: Option<PathBuf>,
    headless: bool,
    open: bool,
}

fn parse_args() -> Result<Args> {
    let mut a = Args { bind: "127.0.0.1:47600".into(), data_dir: None, headless: false, open: true };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--bind" => a.bind = it.next().ok_or_else(|| anyhow::anyhow!("--bind needs host:port"))?,
            "--data-dir" => a.data_dir = it.next().map(PathBuf::from),
            "--headless" => a.headless = true,
            "--no-open" => a.open = false,
            "-h" | "--help" => {
                println!(
                    "wyvern {}\n\n  --bind HOST:PORT   address to serve the UI on (default 127.0.0.1:47600)\n  --data-dir DIR     where the database and snapshots live\n  --headless         no tray icon; run until interrupted\n  --no-open          do not open the browser at start",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            other => anyhow::bail!("unknown argument {other}"),
        }
    }
    Ok(a)
}

/// `wyvern lut`: write a colour transform as a .cube LUT on standard output.
fn lut_command(args: &[String]) -> Result<()> {
    let (mut from, mut to, mut size, mut full_in, mut full_out) = (String::new(), "aces_rec709".to_string(), 33usize, false, false);
    let mut it = args.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--from" => from = it.next().cloned().unwrap_or_default(),
            "--to" => to = it.next().cloned().unwrap_or_default(),
            "--size" => size = it.next().and_then(|v| v.parse().ok()).ok_or_else(|| anyhow::anyhow!("--size needs a number"))?,
            "--full-in" => full_in = true,
            "--full-out" => full_out = true,
            "--list" => {
                for s in colour::SPACES {
                    println!("{:<20} {}", s.id, s.name);
                }
                for (id, name) in colour::TARGETS {
                    println!("{id:<20} {name} (as --to only)");
                }
                return Ok(());
            }
            other => anyhow::bail!("unknown argument {other}\n\nwyvern lut --from SPACE [--to SPACE] [--size 33] [--full-in] [--full-out]\nwyvern lut --list"),
        }
    }
    print!("{}", colour::lut(&from, &to, !full_in, !full_out, size)?);
    Ok(())
}

fn main() -> Result<()> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(|a| a == "lut").unwrap_or(false) {
        return lut_command(&argv[1..]);
    }
    let args = parse_args()?;
    let data_dir = args
        .data_dir
        .clone()
        .unwrap_or_else(|| dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("wyvern"));
    std::fs::create_dir_all(data_dir.join("snapshots"))?;
    let conn = db::open(&data_dir.join("wyvern.db"))?;
    let ctx = Arc::new(Ctx { db: Mutex::new(conn), data_dir, cancels: Mutex::new(HashSet::new()) });

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    // Bind before anything else so a taken port is reported at once.
    let listener = rt
        .block_on(tokio::net::TcpListener::bind(&args.bind))
        .map_err(|e| anyhow::anyhow!("cannot listen on {}: {e}", args.bind))?;
    let local = listener.local_addr()?;
    let url = format!("http://{local}/");
    println!("wyvern {} listening on {url}", env!("CARGO_PKG_VERSION"));
    println!("data: {}", ctx.data_dir.display());

    jobs::start_workers(ctx.clone());
    decks::start_watcher(ctx.clone());
    offshoot::start_sender(ctx.clone());
    let app = api::router(ctx.clone());
    rt.spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            eprintln!("server stopped: {e}");
        }
    });
    if args.open {
        let _ = open::that(&url);
    }

    #[cfg(feature = "tray")]
    if !args.headless {
        tray::run(url); // never returns
    }
    let _ = args.headless;
    rt.block_on(async {
        let _ = tokio::signal::ctrl_c().await;
    });
    Ok(())
}

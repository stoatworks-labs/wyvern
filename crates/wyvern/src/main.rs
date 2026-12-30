//! Wyvern: event content management. A local server with a browser UI, run from the
//! tray. The shared core (shows, spaces, sessions, storage) lives in `db`; the recording
//! strand is `probe`, `sort`, `storage`, `inspect` and `transcode`; the presentation
//! strand is `decks`, `pptx`, `deckcheck`, `fonts` and `deckmedia`. `jobs` drives both.

// On Windows the tray program is a windowed one: started from the Start menu, it opens
// no console window beside its icon. Started from a terminal, it writes to that one.
#![cfg_attr(all(windows, feature = "tray"), windows_subsystem = "windows")]

mod access;
mod api;
mod atem;
mod cards;
mod board;
mod camsound;
mod chains;
mod chainsapi;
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
mod finalcut;
mod finish;
mod premiere;
mod finishapi;
mod fonts;
mod grade;
mod graphics;
mod handoff;
mod held;
mod hyperdeck;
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
mod recorders;
mod render;
mod report;
mod resolve;
mod rules;
mod scheme;
mod inputs;
mod sort;
mod station;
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

/// A Wyvern of its own in a folder, for tests that go through the API's functions.
#[cfg(test)]
pub fn test_ctx(dir: &std::path::Path) -> Ctx {
    Ctx { db: Mutex::new(db::open(&dir.join("wyvern.db")).unwrap()), data_dir: dir.into(), cancels: Default::default() }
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

/// A command to run another program. On Windows Wyvern is a windowed program, and each
/// console program it starts (ffprobe, ffmpeg, rclone…) would otherwise flash a console
/// window of its own; this keeps them hidden. Every program Wyvern runs goes through here.
pub fn cmd(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut c = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

pub fn tool_cmd(name: &str) -> Result<std::process::Command> {
    let p = tool(name).ok_or_else(|| anyhow::anyhow!("{name} is not installed (not found on PATH)"))?;
    let mut c = cmd(p);
    c.stdin(std::process::Stdio::null());
    Ok(c)
}

struct Args {
    bind: String,
    data_dir: Option<PathBuf>,
    headless: bool,
    open: bool,
    password: Option<String>,
    no_auth: bool,
    media_roots: Vec<PathBuf>,
}

const HELP: &str = "\
  --bind HOST:PORT        address to serve the UI on (default 127.0.0.1:47600)
  --data-dir DIR          where the database and snapshots live
  --headless              no tray icon and no browser opened; run until stopped
  --no-open               do not open the browser at start
  --media-root DIR        a folder whose folders are drives and cards to offload
                          from (repeat it for more; default /Volumes on a Mac,
                          /media, /mnt and /run/media elsewhere)
  --password-file FILE    the UI's password, read from a file
  --no-auth               serve beyond this machine with no password

Every option can be set in the environment instead, which a container wants:
  WYVERN_BIND, WYVERN_DATA_DIR, WYVERN_HEADLESS=1, WYVERN_MEDIA_ROOTS (separated
  by ':'), WYVERN_PASSWORD or WYVERN_PASSWORD_FILE, WYVERN_NO_AUTH=1.
A flag wins over the environment.

Served on anything but this machine (127.0.0.1, ::1), Wyvern asks for the password
and refuses to start without one unless --no-auth is given.";

fn env_on(key: &str) -> bool {
    std::env::var(key).map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")).unwrap_or(false)
}

fn read_password(file: &std::path::Path) -> Result<String> {
    let s = std::fs::read_to_string(file).map_err(|e| anyhow::anyhow!("cannot read the password file {}: {e}", file.display()))?;
    // a secrets file usually ends in a newline that is not part of the password
    Ok(s.trim_end_matches(['\n', '\r']).to_string())
}

fn parse_args() -> Result<Args> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let mut a = Args {
        bind: env("WYVERN_BIND").unwrap_or_else(|| "127.0.0.1:47600".into()),
        data_dir: env("WYVERN_DATA_DIR").map(PathBuf::from),
        headless: env_on("WYVERN_HEADLESS"),
        open: true,
        password: env("WYVERN_PASSWORD"),
        no_auth: env_on("WYVERN_NO_AUTH"),
        media_roots: env("WYVERN_MEDIA_ROOTS").map(|v| std::env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()).collect()).unwrap_or_default(),
    };
    if a.password.is_none() {
        if let Some(f) = env("WYVERN_PASSWORD_FILE") {
            a.password = Some(read_password(std::path::Path::new(&f))?);
        }
    }
    let mut roots_from_flags = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--bind" => a.bind = it.next().ok_or_else(|| anyhow::anyhow!("--bind needs host:port"))?,
            "--data-dir" => a.data_dir = it.next().map(PathBuf::from),
            "--headless" => a.headless = true,
            "--no-open" => a.open = false,
            "--no-auth" => a.no_auth = true,
            "--media-root" => roots_from_flags.push(it.next().map(PathBuf::from).ok_or_else(|| anyhow::anyhow!("--media-root needs a folder"))?),
            "--password-file" => {
                let f = it.next().ok_or_else(|| anyhow::anyhow!("--password-file needs a file"))?;
                a.password = Some(read_password(std::path::Path::new(&f))?);
            }
            "-h" | "--help" => {
                println!("wyvern {}\n\n{HELP}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => anyhow::bail!("unknown argument {other}\n\n{HELP}"),
        }
    }
    if !roots_from_flags.is_empty() {
        a.media_roots = roots_from_flags;
    }
    if a.headless {
        a.open = false;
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

/// `wyvern health [HOST:PORT]`: ask a running Wyvern whether it is up, for a container's
/// health check (the image carries no curl). Exits non-zero if it does not answer.
fn health_command(at: Option<&str>) -> Result<()> {
    use std::io::{Read, Write};
    let bind = at.map(String::from).or_else(|| std::env::var("WYVERN_BIND").ok()).unwrap_or_else(|| "127.0.0.1:47600".into());
    // a server bound to every address is asked on this machine's own
    let addr = bind.replace("0.0.0.0", "127.0.0.1").replace("[::]", "[::1]");
    let sock: std::net::SocketAddr = addr.parse().map_err(|e| anyhow::anyhow!("{addr}: {e}"))?;
    let mut s = std::net::TcpStream::connect_timeout(&sock, std::time::Duration::from_secs(3))?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    write!(s, "GET /healthz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")?;
    let mut reply = String::new();
    s.read_to_string(&mut reply)?;
    if reply.starts_with("HTTP/1.1 200") {
        println!("ok");
        Ok(())
    } else {
        anyhow::bail!("unhealthy: {}", reply.lines().next().unwrap_or("no answer"))
    }
}

fn main() -> Result<()> {
    #[cfg(all(windows, feature = "tray"))]
    // SAFETY: a plain Win32 call with a constant; failing (no terminal) changes nothing
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(|a| a == "lut").unwrap_or(false) {
        return lut_command(&argv[1..]);
    }
    if argv.first().map(|a| a == "health").unwrap_or(false) {
        return health_command(argv.get(1).map(String::as_str));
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
    let access = access::Access::new(args.password.clone());
    access::check_bind(&local, &access, args.no_auth)?;
    api::set_media_roots(args.media_roots.clone());
    let url = format!("http://{local}/");
    println!("wyvern {} listening on {url}", env!("CARGO_PKG_VERSION"));
    println!("data: {}", ctx.data_dir.display());
    println!("access: {}", if access.has_password() { "password" } else if local.ip().is_loopback() { "this machine only" } else { "open (--no-auth)" });

    jobs::start_workers(ctx.clone());
    decks::start_watcher(ctx.clone());
    offshoot::start_sender(ctx.clone());
    station::start(ctx.clone());
    let app = api::router(ctx.clone()).layer(axum::middleware::from_fn_with_state(access, access::guard));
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
    // Ctrl-C, or the SIGTERM a container is stopped with. Work that was running is
    // queued again when Wyvern next starts.
    rt.block_on(async {
        #[cfg(unix)]
        {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    });
    println!("stopping");
    Ok(())
}

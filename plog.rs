//! PolNet's log: PolNet.log in %LOCALAPPDATA%\PolNet (the previous run's log
//! is kept as PolNet.old.log), plus an in-memory tail that Diagnose puts in
//! its report. The app's Log screen shows the file, copies it, or saves it to
//! the Desktop, so nobody has to go looking for the folder.
//!
//! tun2proxy's own messages come through the `log` crate. Its warnings and
//! errors go to the file (rate-limited, a dead link can produce thousands);
//! its per-connection "Beginning / Ending" lines only update counters and a
//! short in-memory tail, so the file stays small.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// tun2proxy sessions open right now, estimated from its log (Beginning
/// minus Ending). Approximate: a session that fails early logs no Ending.
pub static SESSIONS: AtomicI64 = AtomicI64::new(0);
/// Sessions started since the tunnel came up.
pub static SESSIONS_TOTAL: AtomicU64 = AtomicU64::new(0);
/// How many times tun2proxy said "Too many sessions ... dropping new
/// session": every new connection is being thrown away.
pub static SESSIONS_DROPPED: AtomicU64 = AtomicU64::new(0);

const TAIL_LINES: usize = 600;
const SESSION_TAIL_LINES: usize = 200;
const MAX_FILE: u64 = 4 * 1024 * 1024;

static FILE: Mutex<Option<File>> = Mutex::new(None);
static TAIL: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static SESSION_TAIL: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// (window start, lines written in it, lines suppressed in it)
static RATE: Mutex<Option<(Instant, u32, u32)>> = Mutex::new(None);

/// PolNet's data folder: %LOCALAPPDATA%\PolNet (log, window position, data
/// usage). Always writable, unlike the exe's folder, which may sit in
/// Program Files or in a temporary folder when run straight from the zip.
/// Falls back to the exe's folder.
pub fn dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        if let Some(base) = std::env::var_os("LOCALAPPDATA") {
            let d = PathBuf::from(base).join("PolNet");
            if std::fs::create_dir_all(&d).is_ok() {
                return d;
            }
        }
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."))
    })
    .clone()
}

pub fn old_path() -> PathBuf {
    dir().join("PolNet.old.log")
}

/// The user's Desktop (follows OneDrive / a moved Desktop folder), or the
/// data folder if it can't be found.
pub fn desktop() -> PathBuf {
    if let Ok(out) = crate::adb::run_program(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", "[Environment]::GetFolderPath('Desktop')"],
        std::time::Duration::from_secs(10),
    ) {
        let p = PathBuf::from(out.trim());
        if !out.trim().is_empty() && p.is_dir() {
            return p;
        }
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let p = PathBuf::from(home).join("Desktop");
        if p.is_dir() {
            return p;
        }
    }
    dir()
}

/// Previous run's log, then this run's, as one text (for the Log screen).
pub fn read_all() -> String {
    let mut s = String::new();
    if let Ok(old) = std::fs::read(old_path()) {
        s.push_str("==================== previous run (PolNet.old.log) ====================\r\n");
        s.push_str(&String::from_utf8_lossy(&old));
        s.push_str("\r\n==================== this run (PolNet.log) ====================\r\n");
    }
    match std::fs::read(path()) {
        Ok(cur) => s.push_str(&String::from_utf8_lossy(&cur)),
        Err(_) => s.push_str(&tail_text()),
    }
    s
}

pub fn path() -> PathBuf {
    dir().join("PolNet.log")
}

pub fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

/// Opens the log file and hooks tun2proxy's logging into it.
pub fn init() {
    let p = path();
    if let Ok(meta) = std::fs::metadata(&p) {
        if meta.len() > 0 {
            let _ = std::fs::rename(&p, old_path());
        }
    }
    if let Ok(f) = OpenOptions::new().create(true).append(true).open(&p) {
        *FILE.lock().unwrap() = Some(f);
    }
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);
}

/// Writes one line to the log file and the in-memory tail.
pub fn line(msg: impl AsRef<str>) {
    let text = format!("{} {}", now(), msg.as_ref());
    {
        let mut f = FILE.lock().unwrap();
        if let Some(file) = f.as_mut() {
            let _ = writeln!(file, "{text}");
            let _ = file.flush();
            // Keep it from growing without bound over days of use.
            if file.metadata().map(|m| m.len() > MAX_FILE).unwrap_or(false) {
                *f = None;
                let _ = std::fs::rename(path(), old_path());
                *f = OpenOptions::new().create(true).append(true).open(path()).ok();
            }
        }
    }
    push(&TAIL, text, TAIL_LINES);
}

fn push(q: &Mutex<VecDeque<String>>, s: String, max: usize) {
    let mut q = q.lock().unwrap();
    if q.len() >= max {
        q.pop_front();
    }
    q.push_back(s);
}

pub fn tail_text() -> String {
    TAIL.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\r\n")
}

pub fn session_tail_text() -> String {
    SESSION_TAIL.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\r\n")
}

/// Called when a new tunnel starts.
pub fn reset_sessions() {
    SESSIONS.store(0, Ordering::Relaxed);
    SESSIONS_TOTAL.store(0, Ordering::Relaxed);
}

/// At most 30 tun2proxy lines per 10 s go to the file.
fn rate_ok() -> bool {
    let mut r = RATE.lock().unwrap();
    let now = Instant::now();
    match r.as_mut() {
        Some((start, written, suppressed)) if now.duration_since(*start).as_secs() < 10 => {
            if *written < 30 {
                *written += 1;
                true
            } else {
                *suppressed += 1;
                false
            }
        }
        other => {
            let dropped = other.map(|t| t.2).unwrap_or(0);
            *r = Some((now, 1, 0));
            drop(r);
            if dropped > 0 {
                line(format!("[tun2proxy] ({dropped} more lines suppressed)"));
            }
            true
        }
    }
}

struct Logger;
static LOGGER: Logger = Logger;

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        let ours = m.target().starts_with("tun2proxy") || m.target().starts_with("polnet");
        if ours { m.level() <= log::Level::Info } else { m.level() <= log::Level::Warn }
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let msg = record.args().to_string();
        if record.level() == log::Level::Info && record.target().starts_with("tun2proxy") {
            if msg.starts_with("Beginning ") || msg.starts_with("[UdpGw] Beginning") {
                SESSIONS.fetch_add(1, Ordering::Relaxed);
                SESSIONS_TOTAL.fetch_add(1, Ordering::Relaxed);
                push(&SESSION_TAIL, format!("{} {msg}", now()), SESSION_TAIL_LINES);
                return;
            }
            if msg.starts_with("Ending ") || msg.starts_with("[UdpGw] Ending") {
                if SESSIONS.fetch_sub(1, Ordering::Relaxed) <= 0 {
                    SESSIONS.fetch_add(1, Ordering::Relaxed);
                }
                push(&SESSION_TAIL, format!("{} {msg}", now()), SESSION_TAIL_LINES);
                return;
            }
        }
        // A TCP session that fails after "Beginning" logs an error and no
        // "Ending"; count it as ended so the open-session estimate stays right.
        if record.level() == log::Level::Error && msg.starts_with('#') && msg.contains(" TCP ") && msg.contains(" error ") {
            if SESSIONS.fetch_sub(1, Ordering::Relaxed) <= 0 {
                SESSIONS.fetch_add(1, Ordering::Relaxed);
            }
        }
        if msg.contains("Too many sessions") {
            SESSIONS_DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        if rate_ok() {
            line(format!("[{} {}] {msg}", record.level(), record.target()));
        }
    }

    fn flush(&self) {}
}

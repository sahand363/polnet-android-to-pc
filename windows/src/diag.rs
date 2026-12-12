//! Diagnose: one text file with everything needed to see why a connection
//! is stuck, written next to PolNet.exe (polnet-diag-YYYYMMDD-HHMMSS.txt).
//! Run it while the problem is happening, before closing anything.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::adb::{self, PACKAGE};
use crate::checks;
use crate::plog;

const SHORT: Duration = Duration::from_secs(8);

pub struct Snapshot {
    pub phase: String,
    pub phone: Option<String>,
    pub phone_version: Option<String>,
    pub serial: Option<String>,
    pub public_ip: Option<(String, String)>,
}

pub fn run(snap: Snapshot) -> Result<PathBuf, String> {
    plog::line("Diagnose: collecting");
    let mut r = String::new();
    let _ = writeln!(r, "PolNet diagnostics  {}", plog::now());
    let _ = writeln!(r, "PolNet {}  ·  phone app {}", crate::VERSION, snap.phone_version.as_deref().unwrap_or("?"));
    let _ = writeln!(r, "State: {}", snap.phase);
    let _ = writeln!(r, "Phone: {} ({})", snap.phone.as_deref().unwrap_or("-"), snap.serial.as_deref().unwrap_or("-"));
    let _ = writeln!(r, "Public IP: {}", snap.public_ip.as_ref().map(|(i, c)| format!("{i} {c}")).unwrap_or_else(|| "-".into()));
    let _ = writeln!(
        r,
        "Traffic: {} KB up, {} KB down  ·  tun2proxy sessions ~{} open, {} since start, session-limit hits {}",
        crate::tunnel::TX.load(Ordering::Relaxed) / 1024,
        crate::tunnel::RX.load(Ordering::Relaxed) / 1024,
        plog::SESSIONS.load(Ordering::Relaxed),
        plog::SESSIONS_TOTAL.load(Ordering::Relaxed),
        plog::SESSIONS_DROPPED.load(Ordering::Relaxed),
    );

    section(&mut r, "Checks");
    let _ = writeln!(r, "phone app answers on 127.0.0.1:{}: {}", crate::PHONE_PORT, checks::phone_proxy_ok());
    let _ = writeln!(
        r,
        "phone path (through adb to the phone, then its VPN): {}",
        match checks::phone_internet() {
            Ok(ms) => format!("ok ({ms} ms)"),
            Err(e) => format!("FAILED: {e}"),
        }
    );
    let _ = writeln!(r, "tunnel path (what PC apps use): {}", checks::tunnel_check().summary());
    let t = Instant::now();
    let sys = std::net::ToSocketAddrs::to_socket_addrs(&(checks::CHECK_HOST, 80))
        .map(|a| a.map(|x| x.ip().to_string()).collect::<Vec<_>>().join(", "));
    let _ = writeln!(
        r,
        "Windows resolver for {}: {} ({} ms)",
        checks::CHECK_HOST,
        match sys {
            Ok(a) => a,
            Err(e) => format!("FAILED: {e}"),
        },
        t.elapsed().as_millis()
    );
    let _ = writeln!(r, "PolNet adapter present: {}", crate::tunnel::adapter_present());

    section(&mut r, "adb");
    cmd(&mut r, "adb version", adb::run_timeout(&["version"], SHORT));
    cmd(&mut r, "adb devices -l", adb::run_timeout(&["devices", "-l"], SHORT));
    cmd(&mut r, "adb forward --list", adb::run_timeout(&["forward", "--list"], SHORT));
    cmd(&mut r, "adb.exe processes", adb::run_program("tasklist", &["/FI", "IMAGENAME eq adb.exe"], SHORT));

    if let Some(serial) = snap.serial.as_deref() {
        section(&mut r, "Phone");
        let sh = |c: &str| adb::run_on_timeout(serial, &["shell", c], SHORT);
        cmd(&mut r, "android version", sh("getprop ro.build.version.release; getprop ro.product.manufacturer"));
        let pid = sh(&format!("pidof {PACKAGE}")).unwrap_or_default().trim().to_string();
        let _ = writeln!(r, "PolNet pid: {}", if pid.is_empty() { "not running" } else { &pid });
        if !pid.is_empty() {
            cmd(&mut r, "process status", sh(&format!("grep -E 'State|Threads|VmRSS' /proc/{pid}/status")));
        }
        cmd(&mut r, "service", sh(&format!("dumpsys activity services {PACKAGE} | head -40")));
        cmd(&mut r, "VPN / network", sh("dumpsys connectivity | grep -iE 'VPN|Active default network' | head -30"));
        cmd(&mut r, "standby bucket", sh(&format!("am get-standby-bucket {PACKAGE}")));
        cmd(&mut r, "phone app log (logcat PolNet)", adb::run_on_timeout(serial, &["logcat", "-d", "-t", "800", "-s", "PolNet"], SHORT));
    }

    section(&mut r, "Windows network");
    cmd(&mut r, "netsh interface ipv4 show interfaces", adb::run_program("netsh", &["interface", "ipv4", "show", "interfaces"], SHORT));
    cmd(&mut r, "route print -4", adb::run_program("route", &["print", "-4"], SHORT));
    cmd(&mut r, "netsh interface ipv4 show dnsservers", adb::run_program("netsh", &["interface", "ipv4", "show", "dnsservers"], SHORT));
    cmd(&mut r, "route print -6", adb::run_program("route", &["print", "-6"], SHORT));
    cmd(
        &mut r,
        "NRPT rules (DNS leak guard)",
        adb::run_program(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", "Get-DnsClientNrptRule | Format-List Namespace,NameServers,Comment"],
            Duration::from_secs(20),
        ),
    );
    cmd(&mut r, "ipconfig /all", adb::run_program("ipconfig", &["/all"], SHORT));

    section(&mut r, "PolNet log (this run, newest last)");
    r.push_str(&plog::tail_text());
    r.push_str("\r\n");
    section(&mut r, "tun2proxy connections (newest last)");
    r.push_str(&plog::session_tail_text());
    r.push_str("\r\n");

    let file = plog::dir().join(format!("polnet-diag-{}.txt", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let text = r.replace("\r\n", "\n").replace('\n', "\r\n");
    std::fs::write(&file, text).map_err(|e| format!("could not write {}: {e}", file.display()))?;
    plog::line(format!("Diagnose: saved {}", file.display()));
    Ok(file)
}

fn section(r: &mut String, title: &str) {
    let _ = write!(r, "\n==================== {title} ====================\n");
}

fn cmd(r: &mut String, title: &str, out: Result<String, String>) {
    let _ = writeln!(r, "--- {title}");
    match out {
        Ok(s) => r.push_str(s.trim_end()),
        Err(e) => {
            let _ = write!(r, "FAILED: {}", e.trim_end());
        }
    }
    r.push('\n');
}

/// Opens Explorer with the file selected.
pub fn reveal(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
}

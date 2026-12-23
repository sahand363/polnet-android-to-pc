//! Connect / disconnect flow, run off the UI thread.
//!
//! Connect: find phone -> (install app) -> start phone app -> adb forward ->
//! check the phone proxy answers -> Wintun + routes -> look up public IP.
//! While connected, a watchdog first tries to heal (re-forward, restart the
//! phone app); if that fails it drops the tunnel so the PC never sits on a dead
//! default route, and the controller keeps retrying until the user taps Stop.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::adb::{self, DeviceState};
use crate::checks::{phone_internet, phone_proxy_ok, tunnel_check};
use crate::plog;
use crate::tunnel::{Tunnel, RX, TX};
use crate::{PHONE_PORT, UDPGW_PORT};

/// Why a live connection was dropped, and whether the adb server should be
/// restarted before connecting again (what End-task on adb.exe did by hand).
pub struct Lost {
    pub reason: String,
    pub reset_adb: bool,
    /// Tear the tunnel down and build a new one. When false the tunnel (and
    /// its routes) stays up while adb / the phone are fixed: traffic waits in
    /// the tunnel instead of leaking out of Wi-Fi/Ethernet (a kill switch),
    /// and it resumes by itself once the phone answers again.
    pub rebuild_tunnel: bool,
}

static IP_LOOKUP_RUNNING: AtomicBool = AtomicBool::new(false);

/// Looks up the public IP in the background, unless a lookup is running.
fn start_ip_lookup(state: &Arc<Mutex<State>>) {
    if IP_LOOKUP_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let st = state.clone();
    std::thread::spawn(move || {
        let ip = crate::ipinfo::lookup();
        match &ip {
            Some((ip, country)) => plog::line(format!("Public IP: {ip} ({country})")),
            None => plog::line("Public IP lookup failed"),
        }
        {
            let mut s = st.lock().unwrap();
            if s.phase == Phase::Connected {
                s.public_ip = ip;
            }
        }
        IP_LOOKUP_RUNNING.store(false, Ordering::SeqCst);
    });
}

#[derive(Clone, PartialEq)]
pub enum Phase {
    Idle,
    Working(String),
    Connected,
    #[allow(dead_code)]
    Error(String),
    /// Lost or failed; trying again automatically until the user stops it.
    Retrying(String),
}

/// Seconds to wait before retry number n (1-based): quick at first, then
/// once a minute.
fn retry_delay(n: u32) -> u64 {
    match n {
        1 => 5,
        2 => 15,
        3 => 30,
        _ => 60,
    }
}

pub struct State {
    pub phase: Phase,
    pub phone: Option<String>,
    pub public_ip: Option<(String, String)>,
    /// Version of the app on the phone, once seen.
    pub phone_version: Option<String>,
    /// adb serial of the phone in use, for Diagnose.
    pub serial: Option<String>,
}

pub struct Controller {
    pub state: Arc<Mutex<State>>,
    tunnel: Arc<Mutex<Option<Tunnel>>>,
    generation: Arc<Mutex<u64>>,
}

impl Controller {
    pub fn new() -> Self {
        Controller {
            state: Arc::new(Mutex::new(State { phase: Phase::Idle, phone: None, public_ip: None, phone_version: None, serial: None })),
            tunnel: Arc::new(Mutex::new(None)),
            generation: Arc::new(Mutex::new(0)),
        }
    }

    pub fn phase(&self) -> Phase {
        self.state.lock().unwrap().phase.clone()
    }

    pub fn connect(&self) {
        let gen = {
            let mut g = self.generation.lock().unwrap();
            *g += 1;
            *g
        };
        let state = self.state.clone();
        let tunnel = self.tunnel.clone();
        let generation = self.generation.clone();
        set(&state, Phase::Working("Looking for your phone…".into()));
        plog::line(format!("=== Connect pressed (PolNet {})", crate::VERSION));
        std::thread::spawn(move || {
            let alive = |generation: &Arc<Mutex<u64>>| *generation.lock().unwrap() == gen;
            let mut attempt: u32 = 0;
            loop {
                let mut reset_adb = false;
                let mut rebuild_tunnel = false;
                let reason = match connect_flow(&state, &tunnel) {
                    Ok(serial) => {
                        if !alive(&generation) {
                            return;
                        }
                        attempt = 0;
                        set(&state, Phase::Connected);
                        plog::line("Connected");
                        start_ip_lookup(&state);
                        match watchdog(&serial, &state, &tunnel, &generation, gen) {
                            Some(lost) => {
                                reset_adb = lost.reset_adb;
                                rebuild_tunnel = lost.rebuild_tunnel;
                                lost.reason
                            }
                            None => return, // user disconnected or reconnected
                        }
                    }
                    Err(e) => e,
                };
                plog::line(format!("Connection lost / failed: {reason}"));
                if rebuild_tunnel {
                    if let Some(mut t) = tunnel.lock().unwrap().take() {
                        t.stop();
                    }
                } else if tunnel.lock().unwrap().is_some() {
                    plog::line("Tunnel: kept up while the phone link is fixed (nothing leaks meanwhile)");
                }
                let sn = state.lock().unwrap().serial.clone();
                adb::remove_forward(sn.as_deref(), PHONE_PORT);
                if !alive(&generation) {
                    return;
                }
                state.lock().unwrap().public_ip = None;

                attempt += 1;
                // Second failure in a row, or the watchdog saw adb stall: kick
                // the USB link / adb server, the software version of
                // re-plugging the cable.
                if reset_adb || attempt % 2 == 0 {
                    set(&state, Phase::Working("Resetting the USB link…".into()));
                    adb::reset();
                }
                let mut left = retry_delay(attempt);
                while left > 0 {
                    if !alive(&generation) {
                        return;
                    }
                    set(&state, Phase::Retrying(format!("{reason}\nRetrying in {left}s…")));
                    std::thread::sleep(Duration::from_secs(1));
                    left -= 1;
                }
                if !alive(&generation) {
                    return;
                }
                set(&state, Phase::Working("Reconnecting…".into()));
            }
        });
    }

    pub fn disconnect(&self) {
        *self.generation.lock().unwrap() += 1;
        plog::line("=== Disconnect pressed");
        set(&self.state, Phase::Working("Disconnecting…".into()));
        let state = self.state.clone();
        let tunnel = self.tunnel.clone();
        std::thread::spawn(move || {
            if let Some(mut t) = tunnel.lock().unwrap().take() {
                t.stop();
            }
            crate::tunnel::dns_guard_off();
            let sn = state.lock().unwrap().serial.clone();
            adb::remove_forward(sn.as_deref(), PHONE_PORT);
            let mut s = state.lock().unwrap();
            s.phase = Phase::Idle;
            s.public_ip = None;
        });
    }

    /// Writes a Diagnose report in the background. `status` gets progress
    /// text for the UI, then the result.
    pub fn diagnose(&self, status: Arc<Mutex<Option<String>>>) {
        let snap = {
            let s = self.state.lock().unwrap();
            crate::diag::Snapshot {
                phase: match &s.phase {
                    Phase::Idle => "idle".into(),
                    Phase::Working(m) => format!("working: {m}"),
                    Phase::Connected => "connected".into(),
                    Phase::Error(e) => format!("error: {e}"),
                    Phase::Retrying(m) => format!("retrying: {m}"),
                },
                phone: s.phone.clone(),
                phone_version: s.phone_version.clone(),
                serial: s.serial.clone(),
                public_ip: s.public_ip.clone(),
            }
        };
        *status.lock().unwrap() = Some("Collecting diagnostics… (up to a minute)".into());
        std::thread::spawn(move || {
            let msg = match crate::diag::run(snap) {
                Ok(path) => {
                    crate::diag::reveal(&path);
                    format!("Saved {}", path.display())
                }
                Err(e) => format!("Diagnose failed: {e}"),
            };
            *status.lock().unwrap() = Some(msg);
        });
    }

    /// Called when the window closes.
    pub fn shutdown(&self) {
        *self.generation.lock().unwrap() += 1;
        plog::line("=== Window closed");
        if let Some(mut t) = self.tunnel.lock().unwrap().take() {
            t.stop();
        }
        crate::tunnel::dns_guard_off();
        let sn = self.state.lock().unwrap().serial.clone();
        adb::remove_forward(sn.as_deref(), PHONE_PORT);
    }
}

fn set(state: &Arc<Mutex<State>>, phase: Phase) {
    state.lock().unwrap().phase = phase;
}

fn connect_flow(state: &Arc<Mutex<State>>, tunnel: &Arc<Mutex<Option<Tunnel>>>) -> Result<String, String> {
    let serial = find_phone(state)?;
    let model = adb::model(&serial);
    plog::line(format!("Phone: {model} ({serial})"));
    {
        let mut s = state.lock().unwrap();
        s.phone = Some(model.clone());
        s.serial = Some(serial.clone());
    }

    adb::remove_old_app(&serial);
    let installed = adb::installed_version(&serial);
    let outdated = installed.as_deref() != Some(crate::VERSION);
    if outdated {
        match adb::bundled_apk() {
            Some(apk) => {
                let what = if installed.is_some() { "Updating" } else { "Installing" };
                set(state, Phase::Working(format!("{what} PolNet on {model}…")));
                adb::install(&serial, &apk).map_err(|e| format!("Could not install the phone app: {e}"))?;
            }
            None if installed.is_none() => return Err("Install the PolNet app on your phone first.".into()),
            None => {}
        }
    }
    state.lock().unwrap().phone_version = adb::installed_version(&serial);

    adb::keep_alive(&serial);

    set(state, Phase::Working(format!("Linking to {model}…")));
    adb::forward(&serial, PHONE_PORT).map_err(|e| format!("adb forward failed: {e}"))?;

    if !phone_proxy_ok() {
        set(state, Phase::Working("Starting PolNet on your phone…".into()));
        adb::start_app(&serial).map_err(|e| format!("Could not open the phone app: {e}"))?;
        let mut ok = false;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(250));
            if phone_proxy_ok() {
                ok = true;
                break;
            }
        }
        if !ok {
            return Err("The phone app did not start. Open PolNet on the phone and tap Start.".into());
        }
    }

    // A tunnel kept up through a phone-side reconnect is reused; one whose
    // tun2proxy has exited is replaced.
    let reuse = {
        let mut g = tunnel.lock().unwrap();
        match g.as_ref() {
            Some(t) if t.exited().is_none() => true,
            Some(_) => {
                if let Some(mut t) = g.take() {
                    t.stop();
                }
                false
            }
            None => false,
        }
    };
    if reuse {
        plog::line("Tunnel: reusing the tunnel that stayed up");
    } else {
        set(state, Phase::Working("Bringing up the connection…".into()));
        let t = Tunnel::start(PHONE_PORT, UDPGW_PORT)?;
        *tunnel.lock().unwrap() = Some(t);
    }
    crate::tunnel::dns_guard_on();
    Ok(serial)
}

const NO_PHONE: &str = "No phone found. Plug it in with USB and turn on USB debugging (Developer options).";

/// Finds the phone, recovering the USB link on the way when it isn't seen:
/// first a fresh adb server, then (what re-plugging the cable does) a restart
/// of the phone's USB device in Windows. A phone left plugged in while the PC
/// was shut down often needs that.
fn find_phone(state: &Arc<Mutex<State>>) -> Result<String, String> {
    for step in 0..3 {
        match adb::find_device()? {
            DeviceState::Ready(s) => return Ok(s),
            DeviceState::Unauthorized => {
                return Err("Tap \"Allow\" on the USB debugging prompt on your phone, then connect again.".into())
            }
            DeviceState::Offline | DeviceState::None => {}
        }
        match step {
            0 => {
                set(state, Phase::Working("Phone not seen yet, restarting adb…".into()));
                adb::reset();
            }
            1 => {
                set(state, Phase::Working("Restarting the phone's USB connection…".into()));
                if !adb::usb_restart() {
                    break;
                }
                // Windows needs a few seconds to bring the phone back.
                for _ in 0..12 {
                    std::thread::sleep(Duration::from_secs(1));
                    if let Ok(DeviceState::Ready(s)) = adb::find_device() {
                        return Ok(s);
                    }
                }
                adb::reset();
            }
            _ => {}
        }
    }
    Err(NO_PHONE.into())
}

/// Watches a live connection. Returns None when the user disconnected or
/// reconnected, or Some(Lost) when the connection should be rebuilt.
///
/// Every ~20 s (every ~6 s while something is failing) it tests both paths
/// (see checks.rs) and logs the result, so PolNet.log shows what broke:
/// - tunnel path OK: all good (even if the phone-path test hiccuped);
/// - phone path OK, tunnel path failing: PC side -> rebuild the tunnel;
/// - both failing: adb / phone / VPN -> wake the phone, then reconnect with
///   a fresh adb server.
/// tun2proxy reporting its session limit means stuck connections piled up
/// (typically a stalled adb link): reconnect with a fresh adb server at once.
fn watchdog(
    serial: &str,
    state: &Arc<Mutex<State>>,
    tunnel: &Arc<Mutex<Option<Tunnel>>>,
    generation: &Arc<Mutex<u64>>,
    gen: u64,
) -> Option<Lost> {
    let mut misses = 0;
    let mut tick: u32 = 0;
    let mut phone_fails = 0;
    let mut tunnel_fails = 0;
    let mut offline_fails = 0;
    let dropped_seen = plog::SESSIONS_DROPPED.load(Ordering::Relaxed);
    let mut last_tx = TX.load(Ordering::Relaxed);
    let mut last_rx = RX.load(Ordering::Relaxed);
    let lost = |reason: &str, reset_adb: bool, rebuild_tunnel: bool| {
        Some(Lost { reason: reason.to_string(), reset_adb, rebuild_tunnel })
    };
    loop {
        std::thread::sleep(Duration::from_secs(2));
        tick += 1;
        if *generation.lock().unwrap() != gen {
            return None;
        }
        let exited = tunnel.lock().unwrap().as_ref().and_then(|t| t.exited());
        if let Some(reason) = exited {
            return lost(&format!("Connection stopped: {reason}"), false, true);
        }

        let dropped = plog::SESSIONS_DROPPED.load(Ordering::Relaxed);
        if dropped > dropped_seen {
            plog::line(format!(
                "Watchdog: tun2proxy hit its session limit (~{} open, {} since start): connections are stuck. Reconnecting with a fresh adb server.",
                plog::SESSIONS.load(Ordering::Relaxed),
                plog::SESSIONS_TOTAL.load(Ordering::Relaxed)
            ));
            return lost("Too many stuck connections. Reconnecting.", true, true);
        }

        if !adb::is_present(serial) {
            return lost("Phone disconnected.", false, false);
        }

        if !phone_proxy_ok() {
            misses += 1;
            plog::line(format!("Watchdog: phone app not answering on port {PHONE_PORT} (miss {misses})"));
            // The phone (or its battery saver) killed the app: keep the tunnel,
            // re-link and reopen the app, and give it a few seconds to come back.
            if misses == 2 || misses == 5 {
                set(state, Phase::Retrying("Phone app stopped, restarting it…".into()));
                let _ = adb::forward(serial, PHONE_PORT);
                adb::keep_alive(serial);
                let _ = adb::start_app(serial);
            }
            if misses >= 8 {
                return lost("The phone app stopped and could not be restarted.", true, false);
            }
            continue;
        }
        if misses > 0 {
            plog::line("Watchdog: phone app answering again");
            set(state, Phase::Connected);
        }
        misses = 0;

        let failing = phone_fails > 0 || tunnel_fails > 0 || offline_fails > 0;
        let every = if failing { 3 } else { 10 };
        if tick % every == 0 {
            // Both tests at once: each can take several seconds when broken.
            let phone_t = std::thread::spawn(phone_internet);
            let tun = tunnel_check();
            let phone = phone_t.join().unwrap_or_else(|_| Err(crate::checks::PhoneErr { msg: "check crashed".into(), phone_offline: false }));
            let (tx, rx) = (TX.load(Ordering::Relaxed), RX.load(Ordering::Relaxed));
            let report = format!(
                "Check: phone path {}; tunnel path {}; traffic +{} KB up +{} KB down; sessions ~{} open, {} since start",
                match &phone {
                    Ok(ms) => format!("ok ({ms} ms)"),
                    Err(e) => format!("FAILED: {e}"),
                },
                tun.summary(),
                tx.saturating_sub(last_tx) / 1024,
                rx.saturating_sub(last_rx) / 1024,
                plog::SESSIONS.load(Ordering::Relaxed),
                plog::SESSIONS_TOTAL.load(Ordering::Relaxed),
            );
            last_tx = tx;
            last_rx = rx;
            if *generation.lock().unwrap() != gen {
                return None;
            }
            match (phone.is_ok(), tun.ok()) {
                (_, true) => {
                    if failing || phone.is_err() {
                        plog::line(format!("{report} -> working"));
                    } else if tick % 150 == 0 {
                        plog::line(report); // a heartbeat every ~5 min
                    }
                    if failing {
                        set(state, Phase::Connected);
                    }
                    phone_fails = 0;
                    tunnel_fails = 0;
                    offline_fails = 0;
                }
                (true, false) => {
                    phone_fails = 0;
                    offline_fails = 0;
                    tunnel_fails += 1;
                    plog::line(format!("{report} -> PC side failing ({tunnel_fails})"));
                    if tunnel_fails == 1 {
                        set(state, Phase::Retrying("The phone has internet, but it isn't reaching this PC. Checking…".into()));
                    }
                    if tunnel_fails >= 3 {
                        return lost("The PC side of the connection stopped working. Rebuilding it.", false, true);
                    }
                }
                (false, false) if phone.as_ref().err().map(|e| e.phone_offline).unwrap_or(false) => {
                    // The phone app answers but the phone itself has no way
                    // out (its VPN dropped or is reconnecting). Rebuilding the
                    // tunnel or restarting adb would only get in the way: say
                    // so and keep checking until the phone is back online.
                    tunnel_fails = 0;
                    phone_fails = 0;
                    offline_fails += 1;
                    plog::line(format!("{report} -> the phone itself has no internet ({offline_fails}), waiting"));
                    if offline_fails == 1 {
                        set(state, Phase::Retrying("Your phone has no internet right now. Check the VPN on the phone.\nWaiting for it to come back…".into()));
                    }
                    if offline_fails == 3 {
                        // A sleeping phone can hold its VPN down: wake it once.
                        adb::wake(serial);
                        adb::keep_alive(serial);
                    }
                }
                (false, false) => {
                    tunnel_fails = 0;
                    offline_fails = 0;
                    phone_fails += 1;
                    plog::line(format!("{report} -> phone side failing ({phone_fails})"));
                    if phone_fails == 2 {
                        set(state, Phase::Retrying("No internet through the phone, waking it…".into()));
                        adb::wake(serial);
                        adb::keep_alive(serial);
                    }
                    if phone_fails >= 5 {
                        // Same as the manual fix: drop everything, restart adb, connect again.
                        adb::wake(serial);
                        return lost("No internet through the phone. Reconnecting.", true, false);
                    }
                }
            }
        }

        // The first public-IP lookup can fail while things settle: keep trying.
        if tick % 5 == 0 && state.lock().unwrap().public_ip.is_none() {
            start_ip_lookup(state);
        }
        if *generation.lock().unwrap() != gen {
            return None;
        }
    }
}

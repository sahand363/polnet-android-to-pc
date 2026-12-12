//! The Windows side of the bridge: a Wintun adapter whose packets tun2proxy
//! turns into SOCKS5 connections to 127.0.0.1:PHONE_PORT (adb-forwarded to the
//! phone app). The routes and DNS are set here, not by tun2proxy's `setup`,
//! because the PC may have no other network at all (no default gateway).
//!
//! Safety net: the routes are bound to the Wintun adapter and are not
//! persistent, so when the adapter goes away (Disconnect, app closed or
//! crashed) Windows removes them and the PC's own network is untouched.

use std::net::SocketAddr;
use std::os::raw::c_void;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use tun2proxy::{ArgDns, Args, CancellationToken, ProxyParameters};

/// Gateway of tun2proxy's adapter (tproxy-config TUN_GATEWAY). It is also the
/// adapter's DNS server: tun2proxy rewrites DNS sent to a private address to
/// DNS_SERVER and carries it as DNS-over-TCP through the phone, so names
/// resolve to REAL addresses on the phone's VPN (no 198.18.x fake IPs, which
/// broke apps such as X1 that resolve and pin a server address first).
const TUN_GATEWAY: &str = "10.0.0.1";
/// The adapter's own address (tproxy-config TUN_IPV4). The watchdog binds its
/// checks to it so they are sure to go through the tunnel.
pub const TUN_IP: [u8; 4] = [10, 0, 0, 33];
pub const TUN_GATEWAY_IP: [u8; 4] = [10, 0, 0, 1];
const DNS_SERVER: [u8; 4] = [1, 1, 1, 1];
/// IPv6 address given to our adapter (a private ULA). With it and a ::/0
/// route, IPv6 traffic goes into the tunnel too instead of leaking out of
/// Wi-Fi/Ethernet. Because it is a private address, Windows still prefers
/// IPv4 for normal sites.
const TUN_IP6: &str = "fd50:6f6c::33/64";
/// Marks our NRPT rule so we only ever remove our own.
const NRPT_COMMENT: &str = "PolNet";

/// Interface metric of our adapter. One real 0.0.0.0/0 route (not the 0/1 +
/// 128/1 split) at a low metric: it beats Wi-Fi/Ethernet (metric 5+), while a
/// VPN client on top of us (X1/Xray TUN, metric 0) still wins, and Xray's
/// "autoOutboundsInterface: auto", which only looks at /0 routes, can find us.
const IF_METRIC: &str = "metric=2";

pub static TX: AtomicU64 = AtomicU64::new(0);
pub static RX: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn traffic_cb(status: *const tun2proxy::TrafficStatus, _ctx: *mut c_void) {
    if let Some(s) = unsafe { status.as_ref() } {
        TX.store(s.tx, Ordering::Relaxed);
        RX.store(s.rx, Ordering::Relaxed);
    }
}

pub struct Tunnel {
    token: CancellationToken,
    thread: Option<JoinHandle<()>>,
    exited: mpsc::Receiver<String>,
}

impl Tunnel {
    pub fn start(port: u16, udpgw_port: u16) -> Result<Tunnel, String> {
        crate::plog::line("Tunnel: starting");
        crate::plog::reset_sessions();
        if adapter_present() {
            // Left by the previous tunnel (its thread did not finish in time) or
            // by a crashed run. Give Windows a moment to remove it.
            crate::plog::line("Tunnel: an old PolNet adapter is still there, waiting for it to go");
            if !wait_adapter_gone(Duration::from_secs(8)) {
                crate::plog::line("Tunnel: old adapter still present after 8 s, continuing anyway");
            }
        }
        let proxy = ProxyParameters::try_from(format!("socks5://127.0.0.1:{port}").as_str())
            .map_err(|e| format!("bad proxy address: {e}"))?;
        let mut args = Args::default();
        args.proxy(proxy);
        args.tun(crate::ADAPTER.to_string());
        args.dns(ArgDns::OverTcp);
        args.dns_addr(std::net::IpAddr::from(DNS_SERVER));
        args.setup(false);
        args.udpgw_server(SocketAddr::from(([127, 0, 0, 1], udpgw_port)));
        args.max_sessions = 4000;
        args.verbosity(log::LevelFilter::Warn);

        unsafe { tun2proxy::tun2proxy_set_traffic_status_callback(1, Some(traffic_cb), std::ptr::null_mut()) };

        let token = CancellationToken::new();
        let (tx, exited) = mpsc::channel::<String>();
        let tok = token.clone();
        let thread = std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(format!("runtime: {e}"));
                    return;
                }
            };
            let res = rt.block_on(tun2proxy::general_run_async(args, tun2proxy::DEFAULT_MTU, false, tok));
            let msg = match res {
                Ok(n) => format!("stopped ({n} sessions handled)"),
                Err(e) => e.to_string(),
            };
            crate::plog::line(format!("Tunnel: tun2proxy exited: {msg}"));
            let _ = tx.send(msg);
        });

        let mut tunnel = Tunnel { token, thread: Some(thread), exited };

        // Wait for the adapter to appear, then route everything into it.
        let mut ready = false;
        for _ in 0..60 {
            if let Ok(msg) = tunnel.exited.try_recv() {
                crate::plog::line(format!("Tunnel: adapter creation failed: {msg}"));
                tunnel.stop();
                return Err(format!("Could not create the network adapter: {msg}. Is wintun.dll next to PolNet.exe?"));
            }
            if netsh(&["interface", "ipv4", "set", "interface", crate::ADAPTER, IF_METRIC, "forwarding=disabled"]).is_ok() {
                ready = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if !ready {
            crate::plog::line("Tunnel: adapter did not come up within 15 s");
            tunnel.stop();
            return Err("The network adapter did not come up.".into());
        }
        // A previous run that was killed (End task, crash) can leave the adapter
        // and its routes behind; adding them again fails with "The object
        // already exists". Clear them first, and treat "exists" as success.
        remove_routes();
        let steps: [&[&str]; 2] = [
            &["interface", "ipv4", "add", "route", "0.0.0.0/0", crate::ADAPTER, TUN_GATEWAY, "metric=1", "store=active"],
            &["interface", "ipv4", "set", "dnsservers", crate::ADAPTER, "static", TUN_GATEWAY, "register=none", "validate=no"],
        ];
        for step in steps {
            // The adapter's address can land a moment after the adapter.
            let mut last = Ok(());
            for _ in 0..12 {
                last = netsh(step);
                if let Err(e) = &last {
                    let l = e.to_lowercase();
                    if l.contains("already exists") || l.contains("object exists") {
                        last = Ok(());
                    }
                }
                if last.is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            if let Err(e) = last {
                crate::plog::line(format!("Tunnel: netsh {} failed: {e}", step.join(" ")));
                tunnel.stop();
                return Err(format!("Routing setup failed: {e}"));
            }
        }
        // IPv6: route it into the tunnel too, so it cannot bypass the phone.
        // Best effort: an adapter without IPv6 just keeps IPv6 off.
        let v6: [&[&str]; 3] = [
            &["interface", "ipv6", "set", "interface", crate::ADAPTER, IF_METRIC, "forwarding=disabled"],
            &["interface", "ipv6", "add", "address", crate::ADAPTER, TUN_IP6, "store=active"],
            &["interface", "ipv6", "add", "route", "::/0", crate::ADAPTER, "metric=1", "store=active"],
        ];
        let mut v6_ok = true;
        for step in v6 {
            if let Err(e) = netsh(step) {
                let l = e.to_lowercase();
                if !(l.contains("already exists") || l.contains("object exists")) {
                    crate::plog::line(format!("Tunnel: IPv6 step failed (netsh {}): {e}", step.join(" ")));
                    v6_ok = false;
                    break;
                }
            }
        }
        let _ = hidden("ipconfig", &["/flushdns"]);
        crate::plog::line(format!("Tunnel: up (adapter, route and DNS set; IPv6 {})", if v6_ok { "routed into the tunnel" } else { "NOT routed" }));
        Ok(tunnel)
    }

    /// Some(reason) once the tunnel has stopped on its own.
    pub fn exited(&self) -> Option<String> {
        self.exited.try_recv().ok()
    }

    pub fn stop(&mut self) {
        let Some(t) = self.thread.take() else { return };
        crate::plog::line("Tunnel: stopping");
        remove_routes();
        self.token.cancel();
        // tun2proxy force-exits within ~2 s; don't hang the UI much longer.
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        while !t.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !t.is_finished() {
            crate::plog::line("Tunnel: tun2proxy did not stop within 6 s (adapter may linger)");
        }
        if !wait_adapter_gone(Duration::from_secs(5)) {
            crate::plog::line("Tunnel: PolNet adapter still present 5 s after stop");
        } else {
            crate::plog::line("Tunnel: stopped, adapter removed");
        }
        let _ = hidden("ipconfig", &["/flushdns"]);
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.stop();
    }
}

/// True while a network interface named PolNet exists.
pub fn adapter_present() -> bool {
    crate::adb::run_program("netsh", &["interface", "ipv4", "show", "interfaces"], Duration::from_secs(5))
        .map(|out| out.lines().any(|l| l.trim_end().ends_with(crate::ADAPTER) && l.split_whitespace().last() == Some(crate::ADAPTER)))
        .unwrap_or(false)
}

fn wait_adapter_gone(max: Duration) -> bool {
    let deadline = std::time::Instant::now() + max;
    loop {
        if !adapter_present() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Removes our default route, and the 0/1 + 128/1 split routes of older
/// versions, if they exist (errors ignored).
pub fn remove_routes() {
    for prefix in ["0.0.0.0/0", "0.0.0.0/1", "128.0.0.0/1"] {
        let _ = netsh(&["interface", "ipv4", "delete", "route", prefix, crate::ADAPTER, TUN_GATEWAY]);
        let _ = netsh(&["interface", "ipv4", "delete", "route", prefix, crate::ADAPTER]);
    }
    let _ = netsh(&["interface", "ipv6", "delete", "route", "::/0", crate::ADAPTER]);
}

static DNS_GUARD: std::sync::Mutex<bool> = std::sync::Mutex::new(false);

/// DNS leak guard. Windows normally asks EVERY network's DNS server at once
/// (Wi-Fi/Ethernet too), so names leak to the local network even with the
/// tunnel up. An NRPT rule for "." makes Windows send all lookups to the
/// tunnel's DNS (10.0.0.1) only. It stays on while PolNet reconnects (no DNS
/// at all beats leaking), and is removed on Disconnect / close.
pub fn dns_guard_on() {
    let mut on = DNS_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    if *on {
        return;
    }
    let script = format!(
        "$ErrorActionPreference='Stop'; \
         Get-DnsClientNrptRule | Where-Object {{ $_.Comment -eq '{c}' }} | Remove-DnsClientNrptRule -Force; \
         Add-DnsClientNrptRule -Namespace '.' -NameServers '{gw}' -Comment '{c}' | Out-Null; \
         Clear-DnsClientCache",
        c = NRPT_COMMENT,
        gw = TUN_GATEWAY
    );
    match powershell(&script) {
        Ok(_) => {
            *on = true;
            crate::plog::line("DNS leak guard: on (all lookups go through the phone)");
        }
        Err(e) => crate::plog::line(format!("DNS leak guard: could not be turned on: {e}")),
    }
}

/// Removes our NRPT rule (if any).
pub fn dns_guard_off() {
    let mut on = DNS_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let script = format!(
        "Get-DnsClientNrptRule | Where-Object {{ $_.Comment -eq '{c}' }} | Remove-DnsClientNrptRule -Force; Clear-DnsClientCache",
        c = NRPT_COMMENT
    );
    match powershell(&script) {
        Ok(_) => {
            if *on {
                crate::plog::line("DNS leak guard: off");
            }
        }
        Err(e) => crate::plog::line(format!("DNS leak guard: could not be removed: {e}")),
    }
    *on = false;
}

/// At startup: a run that was killed (End task / crash) can leave the NRPT
/// rule behind, which would send every lookup to a dead 10.0.0.1 and leave the
/// PC with no DNS. Cheap registry check first, PowerShell only if needed.
pub fn dns_guard_cleanup_leftover() {
    let found = crate::adb::run_program(
        "reg",
        &["query", r"HKLM\SYSTEM\CurrentControlSet\Services\Dnscache\Parameters\DnsPolicyConfig", "/s", "/f", NRPT_COMMENT, "/d"],
        Duration::from_secs(5),
    )
    .map(|out| out.contains(NRPT_COMMENT))
    .unwrap_or(false);
    if found {
        crate::plog::line("DNS leak guard: removing a rule left by an earlier run");
        dns_guard_off();
    }
}

fn powershell(script: &str) -> Result<String, String> {
    crate::adb::run_program(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script],
        Duration::from_secs(25),
    )
}

fn netsh(args: &[&str]) -> Result<(), String> {
    hidden("netsh", args)
}

fn hidden(program: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{} {}",
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

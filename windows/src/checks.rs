//! Health checks used by the watchdog and by Diagnose.
//!
//! There are two paths to test, and they fail differently:
//! - phone path: straight to the phone app through `adb forward`
//!   (127.0.0.1:PHONE_PORT). Proves adb, the phone app and the phone's VPN.
//! - tunnel path: what PC apps actually use. DNS to the adapter's gateway and
//!   HTTP to the answer, both bound to the adapter's address so they go
//!   through Wintun and tun2proxy. Proves the PC side as well.
//!
//! Phone path OK but tunnel path failing means the problem is on the PC
//! (tun2proxy, routes, DNS); both failing means adb / phone / VPN.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

use crate::tunnel::{TUN_GATEWAY_IP, TUN_IP};
use crate::PHONE_PORT;

pub const CHECK_HOST: &str = "connectivitycheck.gstatic.com";

/// SOCKS5 greeting through the forwarded port: proves adb forward works and
/// the phone app is listening.
pub fn phone_proxy_ok() -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], PHONE_PORT));
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(800)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    if s.write_all(&[5, 1, 0]).is_err() {
        return false;
    }
    let mut buf = [0u8; 2];
    s.read_exact(&mut buf).is_ok() && buf == [5, 0]
}

/// Why the phone-path check failed.
pub struct PhoneErr {
    pub msg: String,
    /// True when the phone app answered (so adb and the app are fine) but
    /// could not reach the internet itself: the phone's VPN or connection is
    /// down. Restarting adb or the tunnel does not help then.
    pub phone_offline: bool,
}

impl std::fmt::Display for PhoneErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

/// Phone path, end to end: through the phone proxy (and so the phone's VPN),
/// fetch Google's connectivity-check page and expect "204".
pub fn phone_internet() -> Result<u128, PhoneErr> {
    let link = |msg: String| PhoneErr { msg, phone_offline: false };
    let offline = |msg: String| PhoneErr { msg, phone_offline: true };
    let start = Instant::now();
    let addr = SocketAddr::from(([127, 0, 0, 1], PHONE_PORT));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| link(format!("connect to phone port: {e}")))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(12)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    let host = CHECK_HOST.as_bytes();
    let mut req = vec![5, 1, 0, 5, 1, 0, 3, host.len() as u8];
    req.extend_from_slice(host);
    req.extend_from_slice(&80u16.to_be_bytes());
    s.write_all(&req).map_err(|e| link(format!("write: {e}")))?;
    let mut greet = [0u8; 2];
    s.read_exact(&mut greet).map_err(|e| link(format!("no SOCKS greeting: {e}")))?;
    if greet != [5, 0] {
        return Err(link(format!("bad SOCKS greeting {greet:?}")));
    }
    // From here on the phone app is clearly alive; a failure is the phone's
    // own way out (VPN / mobile data / Wi-Fi).
    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).map_err(|e| offline(format!("phone could not open a connection out ({e})")))?;
    if rep[1] != 0 {
        let why = match rep[1] {
            4 => "host not found: no DNS on the phone",
            5 => "connection refused or failed",
            _ => "failed",
        };
        return Err(offline(format!("phone could not reach {CHECK_HOST}: {why} (SOCKS code {})", rep[1])));
    }
    http_204(&mut s).map_err(offline)?;
    Ok(start.elapsed().as_millis())
}

/// Result of a tunnel-path check, step by step.
pub struct TunnelCheck {
    pub dns: Result<(Ipv4Addr, u128), String>,
    pub http: Result<u128, String>,
    /// False when the adapter address could not be bound (no tunnel up), so
    /// the check went out whatever route Windows picked.
    pub bound: bool,
}

impl TunnelCheck {
    pub fn ok(&self) -> bool {
        self.dns.is_ok() && self.http.is_ok()
    }
    pub fn summary(&self) -> String {
        let dns = match &self.dns {
            Ok((ip, ms)) => format!("DNS ok {ip} ({ms} ms)"),
            Err(e) => format!("DNS FAILED: {e}"),
        };
        let http = match &self.http {
            Ok(ms) => format!("HTTP ok ({ms} ms)"),
            Err(e) => format!("HTTP FAILED: {e}"),
        };
        format!("{dns}; {http}{}", if self.bound { "" } else { " [not bound to adapter]" })
    }
}

/// Tunnel path: DNS via the adapter's gateway, then HTTP to the answer.
pub fn tunnel_check() -> TunnelCheck {
    let bound = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::from(TUN_IP), 0)).is_ok();
    let dns = dns_a(CHECK_HOST);
    let http = match &dns {
        Ok((ip, _)) => tunnel_http(*ip),
        Err(_) => Err("skipped (no DNS answer)".into()),
    };
    TunnelCheck { dns, http, bound }
}

/// One raw DNS A query to the adapter's gateway (tun2proxy carries it over
/// TCP through the phone). Skips Windows' DNS cache and its habit of asking
/// every adapter's DNS server at once.
pub fn dns_a(name: &str) -> Result<(Ipv4Addr, u128), String> {
    let start = Instant::now();
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::from(TUN_IP), 0))
        .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
        .map_err(|e| format!("bind: {e}"))?;
    sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let id = (start.elapsed().as_nanos() as u16) ^ (std::process::id() as u16) ^ 0x5a5a;
    let mut q = Vec::with_capacity(64);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    sock.send_to(&q, SocketAddrV4::new(Ipv4Addr::from(TUN_GATEWAY_IP), 53))
        .map_err(|e| format!("send: {e}"))?;
    let mut buf = [0u8; 1500];
    let n = loop {
        let (n, _) = sock.recv_from(&mut buf).map_err(|e| {
            if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
                "no answer in 5 s".to_string()
            } else {
                format!("recv: {e}")
            }
        })?;
        if n >= 12 && buf[0..2] == id.to_be_bytes() {
            break n;
        }
    };
    let r = &buf[..n];
    let rcode = r[3] & 0x0f;
    if rcode != 0 {
        return Err(format!("DNS error code {rcode}"));
    }
    let qd = u16::from_be_bytes([r[4], r[5]]) as usize;
    let an = u16::from_be_bytes([r[6], r[7]]) as usize;
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(r, i).ok_or("bad answer")? + 4;
    }
    for _ in 0..an {
        i = skip_name(r, i).ok_or("bad answer")?;
        if i + 10 > r.len() {
            break;
        }
        let typ = u16::from_be_bytes([r[i], r[i + 1]]);
        let len = u16::from_be_bytes([r[i + 8], r[i + 9]]) as usize;
        i += 10;
        if typ == 1 && len == 4 && i + 4 <= r.len() {
            return Ok((Ipv4Addr::new(r[i], r[i + 1], r[i + 2], r[i + 3]), start.elapsed().as_millis()));
        }
        i += len;
    }
    Err("answer had no IPv4 address".into())
}

fn skip_name(r: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let l = *r.get(i)? as usize;
        if l == 0 {
            return Some(i + 1);
        }
        if l & 0xc0 == 0xc0 {
            return Some(i + 2);
        }
        i += 1 + l;
    }
}

/// HTTP GET /generate_204 to `ip`, from the adapter's address when possible.
fn tunnel_http(ip: Ipv4Addr) -> Result<u128, String> {
    use socket2::{Domain, Protocol, SockAddr, Socket, Type};
    let start = Instant::now();
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).map_err(|e| format!("socket: {e}"))?;
    let _ = sock.bind(&SockAddr::from(SocketAddrV4::new(Ipv4Addr::from(TUN_IP), 0)));
    sock.connect_timeout(&SockAddr::from(SocketAddrV4::new(ip, 80)), Duration::from_secs(6))
        .map_err(|e| format!("connect {ip}:80: {e}"))?;
    let mut s: TcpStream = sock.into();
    let _ = s.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    http_204(&mut s)?;
    Ok(start.elapsed().as_millis())
}

fn http_204(s: &mut TcpStream) -> Result<(), String> {
    let req = format!("GET /generate_204 HTTP/1.1\r\nHost: {CHECK_HOST}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).map_err(|e| format!("write: {e}"))?;
    let mut buf = [0u8; 64];
    let mut got = 0;
    while got < 12 {
        match s.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) => return Err(format!("no HTTP answer: {e}")),
        }
    }
    let head = String::from_utf8_lossy(&buf[..got]).to_string();
    if head.contains(" 204") {
        Ok(())
    } else if got == 0 {
        Err("connection closed with no answer".into())
    } else {
        Err(format!("unexpected answer: {}", head.lines().next().unwrap_or("").trim()))
    }
}

# PolNet

[![build](https://github.com/sahand363/polnet-android-to-pc/actions/workflows/build.yml/badge.svg)](https://github.com/sahand363/polnet-android-to-pc/actions/workflows/build.yml) · [Releases](https://github.com/sahand363/polnet-android-to-pc/releases)

Use your Android phone's internet on a Windows PC over a USB cable, **after
the phone's VPN**. If the phone runs v2rayNG, WireGuard, OpenVPN or any
other VPN app, the PC gets the same free internet. Nothing needs root.

```
PC apps ─▶ Wintun "PolNet" ─▶ tun2proxy (SOCKS5 + udpgw)
        ─▶ adb forward (USB) ─▶ PolNet app (SOCKS5) ─▶ phone VPN ─▶ internet
```

## Why not plain USB tethering?

Android's built-in USB tethering and hotspot are NAT'd in the kernel and
**skip the VPN**. PolNet works like PdaNet: the phone app opens every
connection itself. Those are ordinary app sockets, so Android sends them
through whatever VPN is active. DNS is answered by the phone's own resolver
(through its VPN), and while connected Windows is told to send every lookup
into the tunnel only (an NRPT rule), so names never leak to the local network.

## Leak protection

- **DNS:** while connected, an NRPT rule for `.` sends all of Windows' lookups
  to the tunnel (10.0.0.1). Without it Windows also asks the Wi-Fi/Ethernet
  DNS server at the same time. The rule is removed on Disconnect or when the
  window closes; if PolNet was killed, the next start removes it. It can be
  checked with `Get-DnsClientNrptRule` in PowerShell (comment `PolNet`).
- **IPv6:** routed into the tunnel too (`::/0` on the PolNet adapter), so it
  can't go around the phone.
- **Reconnects:** when only the phone side needs fixing (adb reset, phone
  replugged, phone app restarted), the tunnel stays up, so traffic waits in it
  instead of going out over Wi-Fi/Ethernet. Disconnect gives the PC its own
  network back.
- **LAN mode:** only devices connected to the phone's hotspot (or USB
  tethering) are served; devices on a Wi-Fi the phone itself joined (a café)
  are refused. Clients can't reach services on the phone itself (127.0.0.1).

## Use it

1. **Phone:** turn on Developer options and USB debugging. Install
   `PolNet.apk`; the Windows app can also install it for you. Connect
   your VPN.
2. **PC:** unzip `PolNet-windows-x64.zip` and keep all the files
   together. Run `PolNet.exe`; it asks for admin rights, which the
   network adapter needs.
3. Plug in the phone, accept "Allow USB debugging?" the first time, and
   press **Connect**.

The Windows app finds the phone and installs or opens the phone app. It
forwards the port over USB, creates the adapter and routes all traffic
through it. It then shows the public IP and country the internet sees, which
tells you the VPN is in use.

**Disconnect**, closing the app or unplugging the phone removes the adapter.
Its routes go with it, and the PC's own network is never changed.

### Wi‑Fi / hotspot

In the phone app, turn on **Also share on Wi‑Fi / hotspot**. Any device on
the phone's hotspot can then use it as a SOCKS5 proxy at
`<phone IP>:18181`, and that traffic also goes through the VPN. The hotspot
password is the gate: devices on a Wi-Fi network the phone has joined are
refused, so turning this on in a café doesn't share your VPN with the café.

## When it's connected but nothing works

PolNet keeps a log, `PolNet.log`, next to `PolNet.exe` (the previous run's is `PolNet.old.log`). While it's connected, the Windows app tests two paths every ~20 s:

- **phone path**: straight to the phone app through adb. Proves adb, the phone app and the phone's VPN.
- **tunnel path**: DNS and HTTP through the PolNet adapter, the way PC apps go. Proves the PC side too.

If the phone path works but the tunnel path doesn't, it rebuilds the tunnel. If the phone app answers but the phone itself can't get online (its VPN dropped), it says so and waits, without touching adb or the tunnel. If the phone app doesn't answer properly, it wakes the phone and reconnects with a fresh adb server. If tun2proxy says it hit its session limit (stuck connections piled up), it reconnects at once. Every check and every adb command goes in the log.

When something is stuck, press **Diagnose** before closing anything. It saves `polnet-diag-<date>-<time>.txt` next to the exe with the checks, adb and route state, the phone app's own log (`adb logcat -s PolNet`) and the recent PolNet log, and opens the folder.

## What's inside

| Part | Tech |
|---|---|
| `android/` | Kotlin, no libraries. A foreground service with a SOCKS5 server (CONNECT) plus a udpgw server for UDP over TCP (games, calls, QUIC). It shows whether this app's traffic goes through a VPN. |
| `windows/` | Rust + egui (one-button UI) + [tun2proxy](https://github.com/tun2proxy/tun2proxy) (Wintun + userspace TCP/IP, virtual DNS, udpgw client). It uses the bundled `adb`. |

Ports: the phone listens on 127.0.0.1:18181 (and 0.0.0.0 when sharing on
Wi‑Fi). A SOCKS CONNECT to 127.0.0.1:7300 is the UDP gateway.

## Build

GitHub Actions (`.github/workflows/build.yml`) builds the APK on Ubuntu,
then the exe on Windows. It packages
`PolNet.exe + wintun.dll + adb\ + PolNet.apk` into one zip, and a
`v*` tag publishes a release.

Local builds:

- Android: open `android/` in Android Studio, or run `gradle assembleRelease`.
- Windows: `cd windows && cargo build --release`, then put `wintun.dll`
  (from wintun.net) and `adb\adb.exe, AdbWinApi.dll, AdbWinUsbApi.dll` next
  to the exe.

## Signing the phone app

CI signs the APK with a fixed release key from two repository secrets,
`POLNET_KEYSTORE_B64` (the PKCS12 keystore, base64) and
`POLNET_KEYSTORE_PASSWORD` (alias `polnet`). With the same key on every build
the Windows app updates the phone app in place. Without the secrets CI falls
back to the debug key and warns; then every update needs an uninstall, which
the Windows app does by itself (the phone app's settings are lost).

## Known limits (v0.1)

- IPv6 works only if the phone's VPN carries IPv6; otherwise apps fall back
  to IPv4.
- A VPN client running on the PC on top of PolNet (for example X1's TUN mode)
  also gets its DNS answered through the phone while the DNS guard is on.
- ping (ICMP) doesn't work through the tunnel, by design: everything is
  sockets on the phone.
- Some phones need their OEM USB driver on Windows (Samsung, Xiaomi…) before
  `adb` sees them.
- A VPN with split tunnelling must not exclude PolNet. The phone app
  warns you when its traffic isn't on a VPN.

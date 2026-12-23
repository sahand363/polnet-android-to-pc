//! Thin wrapper around the bundled adb.exe (adb\adb.exe next to the app,
//! falling back to adb on PATH). Every call runs without a console window.

use std::path::PathBuf;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const PACKAGE: &str = "com.sahand363.polnet";
/// The app's old id (PhoneBridge). Removed on connect: it would hold the
/// same port 18181.
pub const OLD_PACKAGE: &str = "com.sahfar.phonebridge";

pub fn remove_old_app(serial: &str) {
    if run_on(serial, &["shell", "pm", "path", OLD_PACKAGE]).map(|s| s.contains("package:")).unwrap_or(false) {
        let _ = run_on(serial, &["uninstall", OLD_PACKAGE]);
    }
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn adb_path() -> PathBuf {
    let bundled = exe_dir().join("adb").join(if cfg!(windows) { "adb.exe" } else { "adb" });
    if bundled.exists() {
        bundled
    } else {
        PathBuf::from("adb")
    }
}

/// Path of the phone APK shipped next to the exe, if any.
pub fn bundled_apk() -> Option<PathBuf> {
    let p = exe_dir().join("PolNet.apk");
    p.exists().then_some(p)
}

fn run(args: &[&str]) -> Result<String, String> {
    let secs = if args.contains(&"install") { 180 } else { 20 };
    run_timeout(args, Duration::from_secs(secs))
}

/// Runs adb, killing it if it hangs (a wedged USB link can make adb block
/// forever, which used to freeze the whole connect flow). Every call is
/// logged with how long it took, except quick successful `devices` polls,
/// which the watchdog makes every 2 s.
pub fn run_timeout(args: &[&str], timeout: Duration) -> Result<String, String> {
    let start = Instant::now();
    let res = run_program(&adb_path().to_string_lossy(), args, timeout)
        .map_err(|e| if e.starts_with("spawn:") { format!("Could not run adb ({e}). Keep the adb folder next to PolNet.exe.") } else { e });
    let ms = start.elapsed().as_millis();
    let quiet_poll = args.contains(&"devices") && res.is_ok() && ms < 3000;
    if !quiet_poll {
        let what = args.join(" ");
        match &res {
            Ok(_) => crate::plog::line(format!("adb {what} -> ok ({ms} ms)")),
            Err(e) => crate::plog::line(format!("adb {what} -> FAILED ({ms} ms): {}", one_line(e))),
        }
    }
    res
}

fn one_line(s: &str) -> String {
    let s = s.replace(['\r', '\n'], " ");
    if s.len() > 300 { format!("{}…", &s[..s.floor_char_boundary(300)]) } else { s }
}

/// Runs any program without a console window, with a time limit. Returns
/// stdout on success, stdout+stderr on failure.
pub fn run_program(program: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn: {e}"))?;
    let mut so = child.stdout.take();
    let mut se = child.stderr.take();
    let t_out = std::thread::spawn(move || {
        let mut v = Vec::new();
        if let Some(o) = so.as_mut() {
            let _ = o.read_to_end(&mut v);
        }
        v
    });
    let t_err = std::thread::spawn(move || {
        let mut v = Vec::new();
        if let Some(e) = se.as_mut() {
            let _ = e.read_to_end(&mut v);
        }
        v
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} timed out after {} s", args.first().copied().unwrap_or(program), timeout.as_secs()));
            }
            Err(e) => return Err(format!("{program}: {e}")),
        }
    };
    // `adb start-server` can leave a daemon holding the pipes; don't wait on it.
    let stdout = String::from_utf8_lossy(&join_quick(t_out)).to_string();
    let stderr = String::from_utf8_lossy(&join_quick(t_err)).to_string();
    if status.success() {
        Ok(stdout)
    } else {
        Err(format!("{}{}", stdout.trim(), stderr.trim()))
    }
}

fn join_quick(t: std::thread::JoinHandle<Vec<u8>>) -> Vec<u8> {
    let start = Instant::now();
    while !t.is_finished() && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    if t.is_finished() { t.join().unwrap_or_default() } else { Vec::new() }
}

/// Kicks the USB link and restarts the adb server: what unplugging and
/// re-plugging the cable does by hand. Also clears a stale adb.exe left over
/// from an earlier PolNet run (closing the app does not stop it).
pub fn reset() {
    crate::plog::line("Resetting the USB link (adb reconnect + restart adb server)");
    let _ = run_timeout(&["reconnect"], Duration::from_secs(8));
    let _ = run_timeout(&["reconnect", "offline"], Duration::from_secs(8));
    std::thread::sleep(Duration::from_secs(2));
    let _ = run_timeout(&["kill-server"], Duration::from_secs(8));
    std::thread::sleep(Duration::from_millis(500));
    let _ = run_timeout(&["start-server"], Duration::from_secs(15));
}

/// Stops a leftover adb server at startup so each run begins clean.
pub fn kill_server() {
    let _ = run_timeout(&["kill-server"], Duration::from_secs(5));
}

/// Like run_on, with its own time limit (Diagnose uses short ones).
pub fn run_on_timeout(serial: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut all = vec!["-s", serial];
    all.extend_from_slice(args);
    run_timeout(&all, timeout)
}

pub fn run_on(serial: &str, args: &[&str]) -> Result<String, String> {
    let mut all = vec!["-s", serial];
    all.extend_from_slice(args);
    run(&all)
}

pub enum DeviceState {
    Ready(String),
    Unauthorized,
    /// Listed but "offline": the USB link is wedged.
    Offline,
    None,
}

/// First connected phone. `unauthorized` means the "Allow USB debugging?"
/// prompt on the phone has not been accepted yet.
pub fn find_device() -> Result<DeviceState, String> {
    let _ = run(&["start-server"]);
    let out = run(&["devices"])?;
    let mut unauthorized = false;
    let mut offline = false;
    for line in out.lines().skip(1) {
        let mut parts = line.split_whitespace();
        let (Some(serial), Some(state)) = (parts.next(), parts.next()) else { continue };
        match state {
            "device" => return Ok(DeviceState::Ready(serial.to_string())),
            "unauthorized" => unauthorized = true,
            "offline" => offline = true,
            _ => {}
        }
    }
    Ok(if unauthorized {
        DeviceState::Unauthorized
    } else if offline {
        DeviceState::Offline
    } else {
        DeviceState::None
    })
}

pub fn is_present(serial: &str) -> bool {
    run(&["devices"])
        .map(|o| o.lines().any(|l| l.starts_with(serial) && l.contains("\tdevice")))
        .unwrap_or(false)
}

pub fn model(serial: &str) -> String {
    run_on(serial, &["shell", "getprop", "ro.product.model"])
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Android phone".into())
}

/// versionName of the installed phone app, if it is installed.
pub fn installed_version(serial: &str) -> Option<String> {
    let out = run_on(serial, &["shell", "dumpsys", "package", PACKAGE]).ok()?;
    out.lines()
        .find_map(|l| l.trim().strip_prefix("versionName="))
        .map(|v| v.trim().to_string())
}

/// Installs or updates the phone app. CI builds are signed with a fresh debug
/// key, so an update can be refused for a signature mismatch: then uninstall
/// the old one first.
pub fn install(serial: &str, apk: &std::path::Path) -> Result<(), String> {
    let apk = apk.to_string_lossy().to_string();
    match run_on(serial, &["install", "-r", "-d", &apk]) {
        Ok(_) => Ok(()),
        Err(e) if e.contains("INCOMPATIBLE") || e.contains("signatures") || e.contains("SIGNATURE") => {
            let _ = run_on(serial, &["uninstall", PACKAGE]);
            run_on(serial, &["install", &apk]).map(|_| ())
        }
        Err(e) => Err(e),
    }
}

/// Starts the phone's proxy service directly (works with the screen locked),
/// then also opens the app, which starts it on phones where that is refused.
pub fn start_app(serial: &str) -> Result<(), String> {
    let service = format!("{PACKAGE}/.BridgeService");
    let svc = run_on(serial, &["shell", "am", "start-foreground-service", "-n", &service])
        .or_else(|_| run_on(serial, &["shell", "am", "startservice", "-n", &service]));
    let component = format!("{PACKAGE}/.MainActivity");
    let act = run_on(serial, &["shell", "am", "start", "-n", &component, "--ez", "autostart", "true"]);
    match (svc, act) {
        (Err(_), Err(e)) => Err(e),
        _ => Ok(()),
    }
}

/// Asks Android (through adb's shell privileges) not to put the phone app to
/// sleep or kill it in the background: battery-optimisation whitelist,
/// background-run app-op, and the "active" standby bucket. Best effort: some
/// commands don't exist on older Android versions or OEM builds.
pub fn keep_alive(serial: &str) {
    let _ = run_on(serial, &["shell", "dumpsys", "deviceidle", "whitelist", &format!("+{PACKAGE}")]);
    let _ = run_on(serial, &["shell", "cmd", "appops", "set", PACKAGE, "RUN_ANY_IN_BACKGROUND", "allow"]);
    let _ = run_on(serial, &["shell", "cmd", "appops", "set", PACKAGE, "RUN_IN_BACKGROUND", "allow"]);
    let _ = run_on(serial, &["shell", "am", "set-standby-bucket", PACKAGE, "active"]);
}

/// Turns the phone screen on (like pressing the power button). Waking the
/// phone often brings a stalled VPN / network back.
pub fn wake(serial: &str) {
    let _ = run_on(serial, &["shell", "input", "keyevent", "KEYCODE_WAKEUP"]);
}

pub fn forward(serial: &str, port: u16) -> Result<(), String> {
    let spec = format!("tcp:{port}");
    run_on(serial, &["forward", &spec, &spec]).map(|_| ())
}

/// Removes our port forward. With more than one device attached adb needs
/// to be told which one, or it refuses ("more than one device/emulator").
pub fn remove_forward(serial: Option<&str>, port: u16) {
    let spec = format!("tcp:{port}");
    let _ = match serial {
        Some(sn) => run(&["-s", sn, "forward", "--remove", &spec]),
        None => run(&["forward", "--remove", &spec]),
    };
}

static LAST_USB_RESTART: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// What re-plugging the cable does, in software: asks Windows to restart the
/// phone's USB device (and any USB device stuck in an error state, such as
/// "Unknown USB Device (Device Descriptor Request Failed)", which is what a
/// phone left plugged in through a shutdown often turns into). Needs admin
/// rights, which PolNet has. At most once every 90 s. Returns false when it
/// was skipped for that reason.
pub fn usb_restart() -> bool {
    {
        let mut last = LAST_USB_RESTART.lock().unwrap_or_else(|e| e.into_inner());
        if last.map(|t| t.elapsed() < Duration::from_secs(90)).unwrap_or(false) {
            return false;
        }
        *last = Some(Instant::now());
    }
    crate::plog::line("USB: restarting the phone's USB device (like re-plugging the cable)");
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$ids = @()
$phones = Get-PnpDevice -PresentOnly | Where-Object {
  $_.Class -eq 'AndroidUsbDeviceClass' -or $_.Class -eq 'WPD' -or $_.FriendlyName -match 'ADB|Android'
}
foreach ($d in $phones) {
  $p = (Get-PnpDeviceProperty -InstanceId $d.InstanceId -KeyName DEVPKEY_Device_Parent).Data
  if ($p -like 'USB\VID_*') { $ids += $p } elseif ($d.InstanceId -like 'USB\VID_*') { $ids += $d.InstanceId }
}
$stuck = Get-PnpDevice -PresentOnly | Where-Object { $_.InstanceId -like 'USB\*' -and $_.Status -eq 'Error' }
foreach ($d in $stuck) { $ids += $d.InstanceId }
$ids = $ids | Sort-Object -Unique
foreach ($i in $ids) {
  pnputil /restart-device "$i" | Out-Null
  if ($LASTEXITCODE -ne 0) {
    Disable-PnpDevice -InstanceId $i -Confirm:$false
    Start-Sleep -Milliseconds 800
    Enable-PnpDevice -InstanceId $i -Confirm:$false
  }
  Write-Output "restarted $i"
}
pnputil /scan-devices | Out-Null
if ($ids.Count -eq 0) { Write-Output 'no phone USB device found to restart (rescanned USB)' }
"#;
    match run_program("powershell", &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script], Duration::from_secs(60)) {
        Ok(out) => crate::plog::line(format!("USB: {}", one_line(out.trim()))),
        Err(e) => crate::plog::line(format!("USB: restart failed: {}", one_line(&e))),
    }
    true
}

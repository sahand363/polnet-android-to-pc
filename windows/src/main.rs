#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod adb;
mod checks;
mod controller;
mod diag;
mod ipinfo;
mod plog;
mod tunnel;
mod ui;
mod usage;
mod winstate;

/// TCP port the phone app listens on (127.0.0.1 on the phone), forwarded
/// over USB with `adb forward`.
pub const PHONE_PORT: u16 = 18181;
/// Magic udpgw destination: a SOCKS CONNECT to 127.0.0.1:7300 is handled by
/// the phone app itself as a UDP gateway (UDP carried over the TCP link).
pub const UDPGW_PORT: u16 = 7300;
/// App version, the same string the phone app shows (set by CI).
pub const VERSION: &str = env!("PB_VERSION");
/// Name of the Wintun adapter.
pub const ADAPTER: &str = "PolNet";

fn main() -> eframe::Result<()> {
    // wintun.dll and adb\ live next to the exe; an elevated start can begin
    // in System32, so anchor the working directory first.
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        let _ = std::env::set_current_dir(dir);
    }
    plog::init();
    plog::line(format!("PolNet {VERSION} started"));
    // Leftovers from a run that was killed (End task / crash) would otherwise
    // keep sending all traffic into a dead adapter.
    tunnel::remove_routes();
    tunnel::dns_guard_cleanup_leftover();
    // If PolNet crashes, don't leave the PC routed into a dead adapter or
    // with every DNS lookup pointed at it.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        plog::line(format!("PANIC: {info}"));
        tunnel::remove_routes();
        tunnel::dns_guard_off();
        default_hook(info);
    }));
    // An adb server left from an earlier run can be stuck on a dead USB link.
    std::thread::spawn(adb::kill_server);
    let geom = winstate::load();
    // OpenGL first. A fresh Windows with no graphics driver yet (only the
    // "Microsoft Basic Display Adapter") has no usable OpenGL, and the window
    // then never appears. So if OpenGL fails, PolNet starts itself again with
    // Direct3D (wgpu), which also works on that basic driver. A second window
    // system can't be started in the same process, hence the restart.
    let use_wgpu = std::env::args().any(|a| a == "--wgpu");
    let renderer = if use_wgpu { eframe::Renderer::Wgpu } else { eframe::Renderer::Glow };
    plog::line(format!("UI: starting with {}", if use_wgpu { "Direct3D (wgpu)" } else { "OpenGL" }));
    let result = eframe::run_native("PolNet", options(geom, renderer), Box::new(move |cc| Ok(Box::new(ui::App::new(cc, geom)))));
    if let Err(e) = &result {
        plog::line(format!("UI: could not open the window: {e}"));
        if !use_wgpu {
            plog::line("UI: trying again with Direct3D");
            if let Ok(exe) = std::env::current_exe() {
                match std::process::Command::new(exe).arg("--wgpu").spawn() {
                    Ok(_) => return Ok(()),
                    Err(e) => plog::line(format!("UI: restart failed: {e}")),
                }
            }
        }
        error_box(&format!(
            "PolNet could not open its window.\n\n{e}\n\nInstalling the graphics driver for this PC usually fixes it.\nLog: {}",
            plog::path().display()
        ));
    }
    result
}

fn options(geom: winstate::Geom, renderer: eframe::Renderer) -> eframe::NativeOptions {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("PolNet {VERSION}"))
        .with_inner_size(geom.size())
        .with_min_inner_size(winstate::MIN_SIZE);
    if geom.has_pos() {
        viewport = viewport.with_position([geom.x, geom.y]);
    }
    eframe::NativeOptions {
        viewport,
        renderer,
        // PolNet keeps the window's place itself (winstate.rs).
        persist_window: false,
        ..Default::default()
    }
}

/// A plain Windows message box, for errors before there is a window.
#[cfg(windows)]
fn error_box(text: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (t, c) = (wide(text), wide("PolNet"));
    const MB_ICONERROR: u32 = 0x10;
    unsafe {
        MessageBoxW(0, t.as_ptr(), c.as_ptr(), MB_ICONERROR);
    }
}

#[cfg(not(windows))]
fn error_box(text: &str) {
    eprintln!("{text}");
}

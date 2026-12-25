//! Minimal dark UI: one big round button, a status line, live speed, data
//! used and the public IP / country the internet sees. Also a mini mode (a
//! small strip with status, speed and data used) and a Log screen that shows
//! the log with Copy and Save-to-Desktop buttons.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use egui::{pos2, vec2, Align2, Color32, FontId, Pos2, RichText, Sense, Shape, Stroke, Vec2, ViewportCommand};

use crate::controller::{Controller, Phase};
use crate::tunnel::{RX, TX};
use crate::usage::{self, Usage};
use crate::winstate::{self, Geom};

/// Lines of the log shown on the Log screen (Copy and Save take all of it).
const LOG_VIEW_LINES: usize = 3000;

#[derive(PartialEq)]
enum Screen {
    Main,
    Log,
}

const BG: Color32 = Color32::from_rgb(14, 15, 19);
const CARD: Color32 = Color32::from_rgb(24, 26, 32);
const MUTED: Color32 = Color32::from_rgb(138, 143, 156);
const TEXT: Color32 = Color32::from_rgb(232, 234, 240);
const ACCENT: Color32 = Color32::from_rgb(52, 211, 153); // connected (green)
const WORK: Color32 = Color32::from_rgb(96, 165, 250); // working (blue)
const IDLE: Color32 = Color32::from_rgb(70, 74, 86);
const ERROR: Color32 = Color32::from_rgb(248, 113, 113);
/// Traffic graph colours: download green, upload red.
const DOWN: Color32 = ACCENT;
const UP: Color32 = ERROR;
/// Seconds of history in the traffic graph.
const HISTORY: usize = 60;

pub struct App {
    ctl: Controller,
    last_sample: Instant,
    last_tx: u64,
    last_rx: u64,
    up_rate: f64,
    down_rate: f64,
    /// Last [HISTORY] seconds as (download, upload) bytes per second.
    history: VecDeque<(f64, f64)>,
    /// Diagnose progress / result line; None until it is first used.
    diag: Arc<Mutex<Option<String>>>,
    usage: Usage,
    /// Window place and size, saved when they change.
    geom: Geom,
    saved_geom: Geom,
    last_geom_save: Instant,
    /// Size changes are ignored for a moment after switching mini mode, until
    /// the window has taken its new size.
    switched_at: Instant,
    screen: Screen,
    /// Log screen: the whole log, the part shown, and a status line.
    log_full: String,
    log_view: String,
    log_msg: Option<String>,
    /// Basic graphics mode: no graphics driver (Windows draws with the CPU),
    /// so no animations, no soft edges and at most one redraw a second.
    lite: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, geom: Geom) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG;
        visuals.window_fill = BG;
        let lite = std::env::args().any(|a| a == "--lite") || software_renderer(cc);
        if lite {
            crate::plog::line("UI: no graphics driver, basic graphics mode (low CPU)");
            visuals.window_shadow = egui::Shadow::NONE;
            visuals.popup_shadow = egui::Shadow::NONE;
            cc.egui_ctx.tessellation_options_mut(|o| {
                o.feathering = false;
            });
            cc.egui_ctx.style_mut(|st| st.animation_time = 0.0);
        }
        cc.egui_ctx.set_visuals(visuals);
        App {
            ctl: Controller::new(),
            last_sample: Instant::now(),
            last_tx: TX.load(Ordering::Relaxed),
            last_rx: RX.load(Ordering::Relaxed),
            up_rate: 0.0,
            down_rate: 0.0,
            history: VecDeque::with_capacity(HISTORY),
            diag: Arc::new(Mutex::new(None)),
            usage: Usage::load(),
            geom,
            saved_geom: geom,
            last_geom_save: Instant::now(),
            switched_at: Instant::now(),
            screen: Screen::Main,
            log_full: String::new(),
            log_view: String::new(),
            log_msg: None,
            lite,
        }
    }

    fn sample_rates(&mut self) {
        let dt = self.last_sample.elapsed().as_secs_f64();
        if dt < 1.0 {
            return;
        }
        let (tx, rx) = (TX.load(Ordering::Relaxed), RX.load(Ordering::Relaxed));
        // A rebuilt tunnel starts its counters from zero again.
        let d_up = if tx >= self.last_tx { tx - self.last_tx } else { tx };
        let d_down = if rx >= self.last_rx { rx - self.last_rx } else { rx };
        self.usage.add(d_up + d_down);
        let up = d_up as f64 / dt;
        let down = d_down as f64 / dt;
        // light smoothing so the numbers don't jump around
        self.up_rate = self.up_rate * 0.4 + up * 0.6;
        self.down_rate = self.down_rate * 0.4 + down * 0.6;
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back((down, up));
        self.last_tx = tx;
        self.last_rx = rx;
        self.last_sample = Instant::now();
    }
}

impl App {
    /// Notes the window's place and size (only for a normal, visible window)
    /// and saves them a moment after they change.
    fn track_window(&mut self, ctx: &egui::Context) {
        let (outer, inner, minimized, maximized, fullscreen, ppp) = ctx.input(|i| {
            let v = i.viewport();
            (
                v.outer_rect,
                v.inner_rect,
                v.minimized.unwrap_or(false),
                v.maximized.unwrap_or(false),
                v.fullscreen.unwrap_or(false),
                i.pixels_per_point,
            )
        });
        if !(minimized || maximized || fullscreen) {
            if let Some(o) = outer {
                // Windows parks minimised windows at -32000.
                if o.min.x > -10000.0 && o.min.y > -10000.0 {
                    self.geom.x = o.min.x;
                    self.geom.y = o.min.y;
                    self.geom.ppp = ppp;
                }
            }
            if let Some(r) = inner {
                let settled = self.switched_at.elapsed().as_millis() > 800;
                if settled && r.width() >= winstate::MIN_SIZE[0] && r.height() >= winstate::MIN_SIZE[1] {
                    if self.geom.mini {
                        self.geom.mw = r.width();
                        self.geom.mh = r.height();
                    } else if r.width() >= 300.0 && r.height() >= 300.0 {
                        self.geom.w = r.width();
                        self.geom.h = r.height();
                    }
                }
            }
        }
        if self.geom != self.saved_geom && self.last_geom_save.elapsed().as_secs_f32() > 1.5 {
            winstate::save(&self.geom);
            self.saved_geom = self.geom;
            self.last_geom_save = Instant::now();
        }
    }

    fn set_mini(&mut self, ctx: &egui::Context, on: bool) {
        if self.geom.mini == on {
            return;
        }
        self.geom.mini = on;
        self.switched_at = Instant::now();
        let [w, h] = self.geom.size();
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(w, h)));
        winstate::save(&self.geom);
        self.saved_geom = self.geom;
    }

    fn open_log(&mut self, ctx: &egui::Context) {
        self.set_mini(ctx, false);
        self.reload_log();
        self.log_msg = None;
        self.screen = Screen::Log;
    }

    fn reload_log(&mut self) {
        self.log_full = crate::plog::read_all();
        let lines: Vec<&str> = self.log_full.lines().collect();
        let from = lines.len().saturating_sub(LOG_VIEW_LINES);
        let mut view = String::new();
        if from > 0 {
            view.push_str(&format!("(showing the last {LOG_VIEW_LINES} lines; Copy and Save take all {} lines)\n", lines.len()));
        }
        view.push_str(&lines[from..].join("\n"));
        self.log_view = view;
    }

    fn log_screen(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.add(small_button("< Back")).clicked() {
                self.screen = Screen::Main;
            }
            ui.label(RichText::new("Log").size(16.0).strong().color(TEXT));
        });
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if ui.add(small_button("Copy all")).on_hover_text("Copies the whole log, ready to paste anywhere").clicked() {
                ctx.copy_text(self.log_full.clone());
                self.log_msg = Some("Copied. Paste it with Ctrl+V.".into());
            }
            if ui.add(small_button("Save to Desktop")).clicked() {
                let file = crate::plog::desktop()
                    .join(format!("PolNet-log-{}.txt", chrono::Local::now().format("%Y%m%d-%H%M%S")));
                let text = self.log_full.replace("\r\n", "\n").replace('\n', "\r\n");
                self.log_msg = Some(match std::fs::write(&file, text) {
                    Ok(()) => {
                        crate::diag::reveal(&file);
                        format!("Saved {}", file.display())
                    }
                    Err(e) => format!("Could not save {}: {e}", file.display()),
                });
            }
            if ui.add(small_button("Refresh")).clicked() {
                self.reload_log();
            }
            if ui.add(small_button("Open folder")).clicked() {
                crate::diag::reveal(&crate::plog::path());
            }
        });
        ui.add_space(4.0);
        // Selectable, so the full path can be copied too.
        ui.label(RichText::new(crate::plog::path().display().to_string()).size(10.5).color(MUTED));
        if let Some(m) = &self.log_msg {
            ui.label(RichText::new(m).size(11.0).color(ACCENT));
        }
        ui.add_space(6.0);
        egui::Frame::new().fill(CARD).corner_radius(8.0).inner_margin(6.0).show(ui, |ui| {
            egui::ScrollArea::both().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                let mut text: &str = &self.log_view;
                ui.add(
                    egui::TextEdit::multiline(&mut text)
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY)
                        .frame(false),
                );
            });
        });
    }

    fn mini_screen(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, phase: &Phase) {
        let (color, label) = match phase {
            Phase::Idle | Phase::Error(_) => (IDLE, "Not connected"),
            Phase::Working(_) => (WORK, "Working…"),
            Phase::Connected => (ACCENT, "Connected"),
            Phase::Retrying(_) => (WORK, "Retrying…"),
        };
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 5.0, color);
            ui.label(RichText::new(label).size(13.0).strong().color(TEXT));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(small_button("Full")).on_hover_text("Full size").clicked() {
                    self.set_mini(ctx, false);
                }
                let (txt, enabled) = match phase {
                    Phase::Idle | Phase::Error(_) => ("Connect", true),
                    Phase::Connected | Phase::Retrying(_) => ("Stop", true),
                    Phase::Working(_) => ("…", false),
                };
                if ui.add_enabled(enabled, small_button(txt)).clicked() {
                    match phase {
                        Phase::Idle | Phase::Error(_) => self.ctl.connect(),
                        _ => self.ctl.disconnect(),
                    }
                }
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("↓ {}", rate(self.down_rate))).size(14.0).strong().color(DOWN));
            ui.add_space(10.0);
            ui.label(RichText::new(format!("↑ {}", rate(self.up_rate))).size(14.0).strong().color(UP));
        });
        ui.label(
            RichText::new(format!("Today {}  ·  session {}", usage::size(self.usage.today), usage::size(self.usage.session)))
                .size(11.5)
                .color(MUTED),
        );
    }
}

fn small_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_string()).size(12.0).color(MUTED)).fill(CARD).corner_radius(8.0)
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sample_rates();
        self.track_window(ctx);
        let phase = self.ctl.phase();
        let (phone, ip, phone_ver) = {
            let s = self.ctl.state.lock().unwrap();
            (s.phone.clone(), s.public_ip.clone(), s.phone_version.clone())
        };
        // In basic graphics mode the pulsing and spinning are frozen.
        let t = if self.lite { 0.0 } else { ctx.input(|i| i.time) as f32 };

        if self.geom.mini || self.screen == Screen::Log {
            let margin = if self.geom.mini { 10.0 } else { 16.0 };
            egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(margin)).show(ctx, |ui| {
                if self.geom.mini {
                    self.mini_screen(ctx, ui, &phase);
                } else {
                    self.log_screen(ctx, ui);
                }
            });
            let busy = !matches!(phase, Phase::Idle | Phase::Error(_));
            let ms = if busy && !self.lite { 500 } else { 1000 };
            ctx.request_repaint_after(std::time::Duration::from_millis(ms));
            return;
        }

        let mut go_mini = false;
        let mut go_log = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(24.0))
            .show(ctx, |ui| {
                // Mini mode, top right.
                let corner = ui.max_rect().right_top() + vec2(0.0, -8.0);
                let mini_rect = egui::Rect::from_min_size(corner - vec2(44.0, 0.0), vec2(44.0, 24.0));
                if ui
                    .put(mini_rect, small_button("Mini"))
                    .on_hover_text("Mini mode: a small window with status, speed and data used")
                    .clicked()
                {
                    go_mini = true;
                }
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(6.0);
                    ui.label(RichText::new("PolNet").size(20.0).strong().color(TEXT));
                    ui.label(RichText::new("Your phone's internet, after its VPN").size(12.5).color(MUTED));
                    let (ver, ver_color) = match &phone_ver {
                        Some(p) if p == crate::VERSION => (format!("v{}  ·  phone app v{p}", crate::VERSION), MUTED),
                        Some(p) => (format!("v{}  ·  phone app v{p}  (versions differ!)", crate::VERSION), ERROR),
                        None => (format!("v{}", crate::VERSION), MUTED),
                    };
                    ui.label(RichText::new(ver).size(11.0).color(ver_color));
                    ui.add_space(34.0);

                    // ---- the button ----
                    let size = 176.0;
                    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
                    let c = rect.center();
                    let p = ui.painter();
                    let (color, label) = match &phase {
                        Phase::Idle | Phase::Error(_) => (IDLE, "CONNECT"),
                        Phase::Working(_) => (WORK, "…"),
                        Phase::Connected => (ACCENT, "CONNECTED"),
                        Phase::Retrying(_) => (WORK, "RETRYING"),
                    };
                    let hover = resp.hovered() && !matches!(phase, Phase::Working(_));
                    // soft halo
                    let pulse = match phase {
                        Phase::Working(_) => 0.5 + 0.5 * (t * 3.0).sin(),
                        Phase::Connected => 0.5 + 0.5 * (t * 1.2).sin(),
                        _ => 0.0,
                    };
                    for i in 0..3 {
                        let r = size / 2.0 + 4.0 + i as f32 * 7.0 + pulse * 4.0;
                        let a = (40.0 - i as f32 * 12.0) * (0.4 + pulse * 0.6);
                        p.circle_stroke(c, r, Stroke::new(2.0_f32, color.gamma_multiply(a / 255.0 * 4.0)));
                    }
                    p.circle_filled(c, size / 2.0, CARD);
                    p.circle_stroke(c, size / 2.0 - 1.0, Stroke::new(if hover { 4.0_f32 } else { 3.0 }, color));
                    if let Phase::Working(_) = phase {
                        // spinner arc
                        let n = 28;
                        let start = t * 4.0;
                        let pts: Vec<egui::Pos2> = (0..=n)
                            .map(|k| {
                                let a = start + k as f32 / n as f32 * 1.6;
                                c + Vec2::angled(a) * (size / 2.0 - 14.0)
                            })
                            .collect();
                        p.add(egui::Shape::line(pts, Stroke::new(4.0_f32, WORK)));
                    } else {
                        p.circle_filled(c - Vec2::new(0.0, 26.0), 7.0, color);
                        p.text(c + Vec2::new(0.0, 10.0), Align2::CENTER_CENTER, label, FontId::proportional(17.0), TEXT);
                        let sub = match phase {
                            Phase::Connected => "tap to disconnect",
                            Phase::Retrying(_) => "tap to stop",
                            _ => "tap to start",
                        };
                        p.text(c + Vec2::new(0.0, 34.0), Align2::CENTER_CENTER, sub, FontId::proportional(11.5), MUTED);
                    }
                    if resp.clicked() {
                        match phase {
                            Phase::Idle | Phase::Error(_) => self.ctl.connect(),
                            Phase::Connected | Phase::Retrying(_) => self.ctl.disconnect(),
                            Phase::Working(_) => {}
                        }
                    }
                    if hover {
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    }

                    ui.add_space(34.0);

                    // ---- status ----
                    let (status, status_color) = match &phase {
                        Phase::Idle => ("Plug in your phone and tap Connect".to_string(), MUTED),
                        Phase::Working(m) => (m.clone(), WORK),
                        Phase::Connected => (
                            format!("Connected via {}", phone.clone().unwrap_or_else(|| "phone".into())),
                            ACCENT,
                        ),
                        Phase::Error(e) => (e.clone(), ERROR),
                        Phase::Retrying(m) => (m.clone(), WORK),
                    };
                    ui.label(RichText::new(status).size(13.5).color(status_color));

                    if phase == Phase::Connected {
                        ui.add_space(18.0);
                        egui::Frame::new()
                            .fill(CARD)
                            .corner_radius(14.0)
                            .inner_margin(egui::Margin::symmetric(18, 14))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.columns(2, |cols| {
                                    stat(&mut cols[0], "↓ Download", &rate(self.down_rate), DOWN);
                                    stat(&mut cols[1], "↑ Upload", &rate(self.up_rate), UP);
                                });
                                ui.add_space(8.0);
                                traffic_graph(ui, &self.history);
                                ui.add_space(10.0);
                                ui.separator();
                                ui.add_space(6.0);
                                let ip_text = match &ip {
                                    Some((ip, country)) => format!("{ip}  ·  {country}"),
                                    None => "checking public IP…".into(),
                                };
                                ui.vertical_centered(|ui| {
                                    ui.label(RichText::new("Internet sees you as").size(11.0).color(MUTED));
                                    ui.label(RichText::new(ip_text).size(13.5).color(TEXT));
                                });
                            });
                    }

                    // ---- data used ----
                    ui.add_space(14.0);
                    ui.label(
                        RichText::new(format!(
                            "Data used  ·  session {}  ·  today {}  ·  total {}",
                            usage::size(self.usage.session),
                            usage::size(self.usage.today),
                            usage::size(self.usage.total)
                        ))
                        .size(11.5)
                        .color(MUTED),
                    );

                    // ---- troubleshooting ----
                    ui.add_space(18.0);
                    let diag_msg = self.diag.lock().unwrap().clone();
                    let collecting = diag_msg.as_deref().map(|m| m.starts_with("Collecting")).unwrap_or(false);
                    ui.horizontal(|ui| {
                        let w = 230.0;
                        ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                        let diag_btn = ui.add_enabled(
                            !collecting,
                            egui::Button::new(RichText::new("Diagnose").size(12.0).color(MUTED)).fill(CARD).corner_radius(8.0),
                        );
                        if diag_btn.on_hover_text("Saves a report of what is wrong right now. Use it while the problem is happening.").clicked() {
                            self.ctl.diagnose(self.diag.clone());
                        }
                        ui.add_space(8.0);
                        let log_btn = ui.add(egui::Button::new(RichText::new("Log").size(12.0).color(MUTED)).fill(CARD).corner_radius(8.0));
                        if log_btn.on_hover_text("Shows the log, with Copy and Save to Desktop").clicked() {
                            go_log = true;
                        }
                    });
                    if let Some(m) = diag_msg {
                        ui.add_space(6.0);
                        ui.label(RichText::new(m).size(11.0).color(MUTED));
                    }
                });
                });
            });

        if go_mini {
            self.set_mini(ctx, true);
        }
        if go_log {
            self.open_log(ctx);
        }

        // keep animations and rates live
        // Connecting gets smooth animation; once connected a slower pulse is
        // enough. With no graphics driver, one redraw a second (speed and data
        // still update every second, and clicks redraw at once).
        let ms = if self.lite {
            1000
        } else {
            match phase {
                Phase::Working(_) | Phase::Retrying(_) => 33,
                Phase::Connected => 100,
                _ => 500,
            }
        };
        ctx.request_repaint_after(std::time::Duration::from_millis(ms));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        winstate::save(&self.geom);
        self.usage.save();
        self.ctl.shutdown();
    }
}

fn stat(ui: &mut egui::Ui, title: &str, value: &str, color: Color32) {
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(title).size(11.0).color(color));
        ui.label(RichText::new(value).size(17.0).strong().color(TEXT));
    });
}

/// Last minute of traffic: download and upload lines with the area under
/// each filled, scaled to the busiest second (at least 16 KB/s).
fn traffic_graph(ui: &mut egui::Ui, hist: &VecDeque<(f64, f64)>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 72.0), Sense::hover());
    let p = ui.painter_at(rect);
    let top = rect.top() + 14.0;
    for k in 1..4 {
        let y = top + (rect.bottom() - top) * k as f32 / 4.0;
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.0_f32, Color32::from_white_alpha(10)));
    }
    let max = hist.iter().map(|&(d, u)| d.max(u)).fold(16.0 * 1024.0, f64::max);
    p.text(rect.left_top(), Align2::LEFT_TOP, format!("max {}", rate(max)), FontId::proportional(9.5), MUTED);
    if hist.len() < 2 {
        return;
    }
    let step = rect.width() / (HISTORY - 1) as f32;
    let n = hist.len();
    let x_of = |i: usize| rect.right() - (n - 1 - i) as f32 * step;
    let y_of = |v: f64| rect.bottom() - (v / max) as f32 * (rect.bottom() - top);
    for (pick, color) in [(0usize, DOWN), (1, UP)] {
        let pts: Vec<Pos2> = hist
            .iter()
            .enumerate()
            .map(|(i, &(d, u))| pos2(x_of(i), y_of(if pick == 0 { d } else { u })))
            .collect();
        // Area under the line, one convex quad per second (clockwise on screen).
        for w in pts.windows(2) {
            let quad = vec![w[0], w[1], pos2(w[1].x, rect.bottom()), pos2(w[0].x, rect.bottom())];
            p.add(Shape::convex_polygon(quad, color.gamma_multiply(0.16), Stroke::NONE));
        }
        p.add(Shape::line(pts, Stroke::new(1.6_f32, color)));
    }
}

fn rate(bps: f64) -> String {
    if bps >= 1_048_576.0 {
        format!("{:.1} MB/s", bps / 1_048_576.0)
    } else if bps >= 1024.0 {
        format!("{:.0} KB/s", bps / 1024.0)
    } else {
        format!("{:.0} B/s", bps)
    }
}

/// True when Windows has no graphics driver and Direct3D runs on the CPU
/// ("Microsoft Basic Render Driver" / WARP).
fn software_renderer(cc: &eframe::CreationContext<'_>) -> bool {
    let Some(rs) = cc.wgpu_render_state.as_ref() else { return false };
    let info = rs.adapter.get_info();
    crate::plog::line(format!("UI: graphics adapter: {} ({:?}, {:?})", info.name, info.device_type, info.backend));
    info.device_type == eframe::wgpu::DeviceType::Cpu || info.name.contains("Basic Render")
}

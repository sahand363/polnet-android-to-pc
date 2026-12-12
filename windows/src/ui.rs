//! Minimal dark UI: one big round button, a status line, live speed and the
//! public IP / country the internet sees.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use egui::{Align2, Color32, FontId, RichText, Sense, Stroke, Vec2};

use crate::controller::{Controller, Phase};
use crate::tunnel::{RX, TX};

const BG: Color32 = Color32::from_rgb(14, 15, 19);
const CARD: Color32 = Color32::from_rgb(24, 26, 32);
const MUTED: Color32 = Color32::from_rgb(138, 143, 156);
const TEXT: Color32 = Color32::from_rgb(232, 234, 240);
const ACCENT: Color32 = Color32::from_rgb(52, 211, 153); // connected (green)
const WORK: Color32 = Color32::from_rgb(96, 165, 250); // working (blue)
const IDLE: Color32 = Color32::from_rgb(70, 74, 86);
const ERROR: Color32 = Color32::from_rgb(248, 113, 113);

pub struct App {
    ctl: Controller,
    last_sample: Instant,
    last_tx: u64,
    last_rx: u64,
    up_rate: f64,
    down_rate: f64,
    /// Diagnose progress / result line; None until it is first used.
    diag: Arc<Mutex<Option<String>>>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG;
        visuals.window_fill = BG;
        cc.egui_ctx.set_visuals(visuals);
        App {
            ctl: Controller::new(),
            last_sample: Instant::now(),
            last_tx: TX.load(Ordering::Relaxed),
            last_rx: RX.load(Ordering::Relaxed),
            up_rate: 0.0,
            down_rate: 0.0,
            diag: Arc::new(Mutex::new(None)),
        }
    }

    fn sample_rates(&mut self) {
        let dt = self.last_sample.elapsed().as_secs_f64();
        if dt < 1.0 {
            return;
        }
        let (tx, rx) = (TX.load(Ordering::Relaxed), RX.load(Ordering::Relaxed));
        let up = tx.saturating_sub(self.last_tx) as f64 / dt;
        let down = rx.saturating_sub(self.last_rx) as f64 / dt;
        // light smoothing so the numbers don't jump around
        self.up_rate = self.up_rate * 0.4 + up * 0.6;
        self.down_rate = self.down_rate * 0.4 + down * 0.6;
        self.last_tx = tx;
        self.last_rx = rx;
        self.last_sample = Instant::now();
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sample_rates();
        let phase = self.ctl.phase();
        let (phone, ip, phone_ver) = {
            let s = self.ctl.state.lock().unwrap();
            (s.phone.clone(), s.public_ip.clone(), s.phone_version.clone())
        };
        let t = ctx.input(|i| i.time) as f32;

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(24.0))
            .show(ctx, |ui| {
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
                                    stat(&mut cols[0], "↓ Download", &rate(self.down_rate));
                                    stat(&mut cols[1], "↑ Upload", &rate(self.up_rate));
                                });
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

                    // ---- troubleshooting ----
                    ui.add_space(22.0);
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
                        let log_btn = ui.add(egui::Button::new(RichText::new("Open log").size(12.0).color(MUTED)).fill(CARD).corner_radius(8.0));
                        if log_btn.clicked() {
                            crate::diag::reveal(&crate::plog::path());
                        }
                    });
                    if let Some(m) = diag_msg {
                        ui.add_space(6.0);
                        ui.label(RichText::new(m).size(11.0).color(MUTED));
                    }
                });
            });

        // keep animations and rates live
        let busy = !matches!(phase, Phase::Idle | Phase::Error(_));
        ctx.request_repaint_after(std::time::Duration::from_millis(if busy { 33 } else { 500 }));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.ctl.shutdown();
    }
}

fn stat(ui: &mut egui::Ui, title: &str, value: &str) {
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(title).size(11.0).color(MUTED));
        ui.label(RichText::new(value).size(17.0).strong().color(TEXT));
    });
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

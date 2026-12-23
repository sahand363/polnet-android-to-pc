//! Remembers where the window was, how big it was, and whether it was in
//! mini mode, in %LOCALAPPDATA%\PolNet\window.txt.
//!
//! eframe's own window persistence is turned off: it could save the geometry
//! of a minimised window (Windows parks those at -32000,-32000 with a tiny
//! size), and the next start then opened a small window at the left edge.
//! Here only a normal, visible window is ever saved, and a saved position is
//! used only if it is still on a monitor.

use std::path::PathBuf;

pub const NORMAL_SIZE: [f32; 2] = [360.0, 620.0];
pub const MINI_SIZE: [f32; 2] = [250.0, 118.0];
/// Smallest the window can be made (mini mode needs it this small).
pub const MIN_SIZE: [f32; 2] = [210.0, 96.0];

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Geom {
    /// Outer top-left corner in points; NaN when unknown (let Windows place it).
    pub x: f32,
    pub y: f32,
    /// Inner size in normal mode.
    pub w: f32,
    pub h: f32,
    /// Inner size in mini mode.
    pub mw: f32,
    pub mh: f32,
    pub mini: bool,
    /// Pixels per point when it was saved (to check the position on screen).
    pub ppp: f32,
}

impl Default for Geom {
    fn default() -> Self {
        Geom {
            x: f32::NAN,
            y: f32::NAN,
            w: NORMAL_SIZE[0],
            h: NORMAL_SIZE[1],
            mw: MINI_SIZE[0],
            mh: MINI_SIZE[1],
            mini: false,
            ppp: 1.0,
        }
    }
}

impl Geom {
    pub fn size(&self) -> [f32; 2] {
        if self.mini {
            [self.mw, self.mh]
        } else {
            [self.w, self.h]
        }
    }
    pub fn has_pos(&self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

fn file() -> PathBuf {
    crate::plog::dir().join("window.txt")
}

pub fn load() -> Geom {
    let d = Geom::default();
    let Ok(text) = std::fs::read_to_string(file()) else { return d };
    let v: Vec<f32> = text.split_whitespace().filter_map(|t| t.parse().ok()).collect();
    if v.len() < 8 {
        return d;
    }
    let ok_w = |w: f32, min: f32| w.is_finite() && w >= min && w <= 8000.0;
    let mut g = Geom {
        x: v[0],
        y: v[1],
        w: if ok_w(v[2], 300.0) { v[2] } else { d.w },
        h: if ok_w(v[3], 300.0) { v[3] } else { d.h },
        mw: if ok_w(v[4], MIN_SIZE[0]) { v[4] } else { d.mw },
        mh: if ok_w(v[5], MIN_SIZE[1]) { v[5] } else { d.mh },
        mini: v[6] >= 0.5,
        ppp: if v[7].is_finite() && v[7] > 0.25 && v[7] < 8.0 { v[7] } else { 1.0 },
    };
    if !g.has_pos() || !on_screen(g.x, g.y, g.ppp) {
        g.x = f32::NAN;
        g.y = f32::NAN;
    }
    g
}

pub fn save(g: &Geom) {
    let text = format!("{} {} {} {} {} {} {} {}\n", g.x, g.y, g.w, g.h, g.mw, g.mh, if g.mini { 1 } else { 0 }, g.ppp);
    let _ = std::fs::write(file(), text);
}

/// True when a point a little inside the window's title bar is on a monitor
/// that is connected now.
#[cfg(windows)]
fn on_screen(x: f32, y: f32, ppp: f32) -> bool {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    extern "system" {
        fn MonitorFromPoint(pt: Point, flags: u32) -> isize;
    }
    const MONITOR_DEFAULTTONULL: u32 = 0;
    let pt = Point { x: ((x + 40.0) * ppp) as i32, y: ((y + 12.0) * ppp) as i32 };
    unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONULL) != 0 }
}

#[cfg(not(windows))]
fn on_screen(x: f32, y: f32, _ppp: f32) -> bool {
    x > -1000.0 && y > -1000.0
}

//! Data used through PolNet (download + upload), counted from tun2proxy's
//! traffic counters: this session, today, and since the first run. Kept in
//! %LOCALAPPDATA%\PolNet\usage.txt so "today" and "total" survive restarts.

use std::path::PathBuf;
use std::time::{Duration, Instant};

pub struct Usage {
    pub session: u64,
    pub today: u64,
    pub total: u64,
    day: String,
    last_save: Instant,
    dirty: bool,
}

fn file() -> PathBuf {
    crate::plog::dir().join("usage.txt")
}

fn today_str() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

impl Usage {
    pub fn load() -> Usage {
        let day = today_str();
        let mut u = Usage { session: 0, today: 0, total: 0, day: day.clone(), last_save: Instant::now(), dirty: false };
        if let Ok(text) = std::fs::read_to_string(file()) {
            let parts: Vec<&str> = text.split_whitespace().collect();
            if parts.len() >= 3 {
                u.total = parts[2].parse().unwrap_or(0);
                if parts[0] == day {
                    u.today = parts[1].parse().unwrap_or(0);
                }
            }
        }
        u
    }

    pub fn add(&mut self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let day = today_str();
        if day != self.day {
            self.day = day;
            self.today = 0;
        }
        self.session += bytes;
        self.today += bytes;
        self.total += bytes;
        self.dirty = true;
        if self.last_save.elapsed() > Duration::from_secs(15) {
            self.save();
        }
    }

    pub fn save(&mut self) {
        if !self.dirty {
            return;
        }
        let _ = std::fs::write(file(), format!("{} {} {}\n", self.day, self.today, self.total));
        self.dirty = false;
        self.last_save = Instant::now();
    }
}

/// 1.2 GB, 340 MB, 12 KB.
pub fn size(b: u64) -> String {
    let b = b as f64;
    if b >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.2} GB", b / (1024.0 * 1024.0 * 1024.0))
    } else if b >= 1024.0 * 1024.0 {
        format!("{:.1} MB", b / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KB", b / 1024.0)
    }
}

//! Files that survive shutdowns:
//!   cycle.json   where the current update cycle is (phase, progress, timestamps)
//!   status.json  result of the last wake that did something, readable by any
//!                user (and later by a shell plugin that shows it)
//! Both are written atomically (temp file + rename), so a power cut mid-write
//! leaves the previous version intact.

use crate::news::Post;
use crate::pacman::Pending;
use crate::problem::Problem;
use chrono::{DateTime, FixedOffset, Local};
use serde::{Deserialize, Serialize};

pub const DIR: &str = "/var/lib/osm-update";
pub const STATUS: &str = "/var/lib/osm-update/status.json";
pub const CYCLE: &str = "/var/lib/osm-update/cycle.json";

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    UpToDate,
    Installed,
    Held,
    /// Still downloading or waiting for AC; continues on the next wake.
    InProgress,
    Failed,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub time: String,
    pub outcome: Outcome,
    /// One human sentence, also used as the notification text.
    pub summary: String,
    pub pending: Vec<Pending>,
    /// "package (matched rule)"
    pub held_by: Vec<String>,
    pub news: Vec<Post>,
    pub restart_needed: Vec<String>,
    pub new_pacnew: Vec<String>,
    pub problem: Option<Problem>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone, Copy, Default)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Last cycle finished; waiting until cycle_days after its start.
    #[default]
    Done,
    /// Downloading piece by piece across wakes, then installing.
    Downloading,
    /// Everything downloaded but a hold rule or news needs you.
    Held,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct Cycle {
    pub phase: Phase,
    /// When the current (or last) cycle started. The next one is due
    /// cycle_days after this.
    pub started: Option<String>,
    /// Last time the number of downloaded packages went up.
    pub last_progress: Option<String>,
    pub downloaded: usize,
    pub total: usize,
    /// Last thing that went wrong on a wake (network down, etc.).
    pub last_error: Option<String>,
    /// One notification per cycle and kind, so a problem is never repeated hourly.
    pub notified_held: bool,
    pub notified_stuck: bool,
    pub notified_failed: bool,
}

impl Cycle {
    pub fn load() -> Cycle {
        std::fs::read_to_string(CYCLE).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        write_atomic(CYCLE, &serde_json::to_string_pretty(self).unwrap_or_default());
    }

    pub fn start_new(&mut self) {
        *self = Cycle { phase: Phase::Downloading, started: Some(now()), ..Default::default() };
    }

    pub fn started_at(&self) -> Option<DateTime<FixedOffset>> {
        parse(self.started.as_deref())
    }

    pub fn progress_at(&self) -> Option<DateTime<FixedOffset>> {
        parse(self.last_progress.as_deref()).or_else(|| self.started_at())
    }
}

pub fn now() -> String {
    Local::now().to_rfc3339()
}

fn parse(s: Option<&str>) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(s?).ok()
}

/// Days elapsed since `t` (0 if in the future or unknown).
pub fn days_since(t: Option<DateTime<FixedOffset>>) -> f64 {
    t.map(|t| (Local::now().fixed_offset() - t).num_seconds().max(0) as f64 / 86400.0).unwrap_or(f64::INFINITY)
}

fn write_atomic(path: &str, text: &str) {
    let res = std::fs::create_dir_all(DIR).and_then(|_| {
        let tmp = format!("{path}.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    });
    if let Err(e) = res {
        eprintln!("note: could not write {path}: {e} (run as root to save state)");
    }
}

pub fn write(status: &Status) {
    write_atomic(STATUS, &serde_json::to_string_pretty(status).unwrap_or_default());
}

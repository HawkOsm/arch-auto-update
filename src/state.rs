//! Files that survive shutdowns, in the state directory
//! (/var/lib/osm-update, or a temp dir in tests):
//!   cycle.json   where the current update cycle is (phase, progress, timestamps)
//!   status.json  result of the last wake that did something, readable by any
//!                user (and later by a shell plugin that shows it)
//! Both are written atomically (temp file + rename), so a power cut mid-write
//! leaves the previous version intact.

use crate::problem::Problem;
use crate::update_cycle::{Pending, Post, Time};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DIR: &str = "/var/lib/osm-update";
pub const STATUS_FILE: &str = "status.json";
pub const CYCLE_FILE: &str = "cycle.json";

pub fn status_path(dir: &Path) -> PathBuf {
    dir.join(STATUS_FILE)
}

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
    /// A hold rule, news, or a failed install needs you.
    Held,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct CycleState {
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
    /// Set while a stale pacman lock (interrupted install) has been reported;
    /// cleared as soon as the lock is gone, so the next interruption is reported too.
    #[serde(default)]
    pub notified_interrupted: bool,
}

impl CycleState {
    /// A missing or unreadable file means "no cycle yet": the safe default
    /// (it starts a fresh cycle, which only downloads and re-checks).
    pub fn load(dir: &Path) -> CycleState {
        std::fs::read_to_string(dir.join(CYCLE_FILE)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) {
        write_atomic(dir, CYCLE_FILE, &serde_json::to_string_pretty(self).unwrap_or_default());
    }

    pub fn start_new(&mut self, now: Time) {
        *self = CycleState { phase: Phase::Downloading, started: Some(now.to_rfc3339()), ..Default::default() };
    }

    pub fn started_at(&self) -> Option<Time> {
        parse(self.started.as_deref())
    }

    pub fn progress_at(&self) -> Option<Time> {
        parse(self.last_progress.as_deref()).or_else(|| self.started_at())
    }
}

fn parse(s: Option<&str>) -> Option<Time> {
    DateTime::parse_from_rfc3339(s?).ok()
}

/// Days from `t` to `now` (0 if in the future, infinite if unknown).
pub fn days_since(now: Time, t: Option<Time>) -> f64 {
    t.map(|t| (now - t).num_seconds().max(0) as f64 / 86400.0).unwrap_or(f64::INFINITY)
}

fn write_atomic(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    let res = std::fs::create_dir_all(dir).and_then(|_| {
        let tmp = dir.join(format!("{name}.tmp"));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)
    });
    if let Err(e) = res {
        eprintln!("note: could not write {}: {e} (run as root to save state)", path.display());
    }
}

pub fn write(dir: &Path, status: &Status) {
    write_atomic(dir, STATUS_FILE, &serde_json::to_string_pretty(status).unwrap_or_default());
}

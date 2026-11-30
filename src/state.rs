//! Status file: the result of the last run, readable by any user (and later
//! by a shell plugin that shows it).

use crate::news::Post;
use crate::pacman::Pending;
use crate::problem::Problem;
use serde::{Deserialize, Serialize};

pub const DIR: &str = "/var/lib/osm-update";
pub const STATUS: &str = "/var/lib/osm-update/status.json";

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    UpToDate,
    Installed,
    Held,
    Deferred,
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

pub fn write(status: &Status) {
    let res = std::fs::create_dir_all(DIR).and_then(|_| {
        let json = serde_json::to_string_pretty(status).unwrap_or_default();
        let tmp = format!("{STATUS}.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, STATUS)
    });
    if let Err(e) = res {
        eprintln!("note: could not write {STATUS}: {e} (run as root to save the status)");
    }
}


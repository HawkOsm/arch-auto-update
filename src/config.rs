//! Rules, read from /etc/osm-update/config.toml (built-in defaults if missing).

use crate::problem::{Problem, Res};
use serde::Deserialize;
use std::path::Path;

pub const DEFAULT_PATH: &str = "/etc/osm-update/config.toml";

/// Built-in defaults, used when the config file is missing. Same file the
/// installer copies to /etc/osm-update/config.toml.
pub const DEFAULT_TOML: &str = include_str!("../deploy/config.toml");

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub cycle_days: u64,
    pub max_minutes_per_run: u64,
    pub hold: Vec<String>,
    pub require_ac: bool,
    pub download_on_battery: bool,
    pub min_free_gib: u64,
    pub check_news: bool,
    pub notify_user: String,
    pub notify_on_success: bool,
    pub stuck_notify_days: u64,
    pub yield_to_traffic: bool,
    pub busy_kbps: u64,
    pub busy_seconds: u64,
    pub idle_seconds: u64,
    pub resumable_downloads: bool,
}

impl Config {
    pub fn load(path: &Path) -> Res<(Config, bool)> {
        let (text, from_file) = match std::fs::read_to_string(path) {
            Ok(t) => (t, true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (DEFAULT_TOML.to_string(), false),
            Err(e) => {
                return Err(Problem::new(
                    format!("cannot read the config file {}", path.display()),
                    e.to_string(),
                    format!("check its permissions: ls -l {}", path.display()),
                ));
            }
        };
        let cfg: Config = toml::from_str(&text).map_err(|e| {
            Problem::new(
                format!("the config file {} is not valid", path.display()),
                e.to_string(),
                "fix the line shown above; compare with the defaults in the update-handler README",
            )
        })?;
        if cfg.cycle_days == 0 || cfg.max_minutes_per_run == 0 {
            return Err(Problem::new(
                format!("the config file {} has a zero time setting", path.display()),
                "cycle_days and max_minutes_per_run must be at least 1",
                "edit them in the config file (defaults: cycle_days = 7, max_minutes_per_run = 30)",
            ));
        }
        Ok((cfg, from_file))
    }

    /// Patterns in `hold` that match this package name.
    pub fn held_by(&self, pkg: &str) -> Option<&str> {
        self.hold.iter().find(|p| glob(p, pkg)).map(|s| s.as_str())
    }
}

/// Minimal `*` wildcard match.
pub fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(part) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(idx) => rest = &rest[idx + part.len()..],
                None => return false,
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn globs() {
        assert!(glob("nvidia*", "nvidia-open-dkms"));
        assert!(glob("linux", "linux"));
        assert!(!glob("linux", "linux-api-headers"));
        assert!(glob("*-dkms", "nvidia-open-dkms"));
        assert!(glob("qt6-*", "qt6-base"));
        assert!(!glob("tuxedo-*", "tuxedo"));
    }
    #[test]
    fn defaults_parse() {
        let c: Config = toml::from_str(DEFAULT_TOML).unwrap();
        assert_eq!((c.cycle_days, c.max_minutes_per_run), (7, 30));
        assert!(c.held_by("linux-lts").is_some());
        assert!(c.held_by("firefox").is_none());
    }
}

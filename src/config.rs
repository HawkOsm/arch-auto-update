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
    pub hold: Vec<String>,
    pub install_window: String,
    pub require_ac: bool,
    pub min_free_gib: u64,
    pub check_news: bool,
    pub notify_user: String,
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
                ))
            }
        };
        let cfg: Config = toml::from_str(&text).map_err(|e| {
            Problem::new(
                format!("the config file {} is not valid", path.display()),
                e.to_string(),
                "fix the line shown above; compare with the defaults in the update-handler README",
            )
        })?;
        cfg.window()?; // validate early
        Ok((cfg, from_file))
    }

    /// Parsed install window as minutes since midnight (start, end).
    pub fn window(&self) -> Res<(u32, u32)> {
        let bad = || {
            Problem::new(
                format!("install_window = \"{}\" is not a valid time range", self.install_window),
                "it must look like \"HH:MM-HH:MM\", e.g. \"02:00-07:00\"",
                "edit install_window in the config file",
            )
        };
        let (a, b) = self.install_window.split_once('-').ok_or_else(bad)?;
        let parse = |s: &str| -> Option<u32> {
            let (h, m) = s.trim().split_once(':')?;
            let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
            (h < 24 && m < 60).then_some(h * 60 + m)
        };
        Ok((parse(a).ok_or_else(bad)?, parse(b).ok_or_else(bad)?))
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
        assert_eq!(c.window().unwrap(), (120, 420));
        assert!(c.held_by("linux-lts").is_some());
        assert!(c.held_by("firefox").is_none());
    }
}

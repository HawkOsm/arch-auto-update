//! Talking to pacman: pending updates (via checkupdates' private database),
//! pre-downloading, and the full upgrade.

use crate::problem::{Problem, Res};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Pending {
    pub name: String,
    pub from: String,
    pub to: String,
}

pub const LOCK: &str = "/var/lib/pacman/db.lck";

pub fn ensure_unlocked() -> Res<()> {
    if Path::new(LOCK).exists() {
        return Err(Problem::new(
            "pacman is busy (its database is locked)",
            format!("{LOCK} exists: another pacman/yay is running, or one crashed and left the lock behind"),
            "if no pacman or yay is running (check: pgrep -a 'pacman|yay'), remove the stale lock with: sudo rm /var/lib/pacman/db.lck",
        ));
    }
    Ok(())
}

fn need_checkupdates() -> Res<()> {
    if !Path::new("/usr/bin/checkupdates").exists() {
        return Err(Problem::new(
            "checkupdates is not installed",
            "osm-update uses it to list updates without syncing your real package database (which would risk a partial upgrade)",
            "install it with your next full upgrade: sudo pacman -Syu pacman-contrib",
        ));
    }
    Ok(())
}

/// Pending repo updates. Never touches the real sync database.
pub fn pending() -> Res<Vec<Pending>> {
    need_checkupdates()?;
    let out = Command::new("checkupdates").output().map_err(|e| {
        Problem::new("could not start checkupdates", e.to_string(), "check that /usr/bin/checkupdates is executable")
    })?;
    match out.status.code() {
        Some(2) => return Ok(vec![]), // documented: no updates
        Some(0) => {}
        _ => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(Problem::new(
                "could not check for updates",
                if err.is_empty() { "checkupdates failed without a message".into() } else { err },
                "usually no network or the mirrors are down. Check: ping -c 3 archlinux.org; if mirrors are stale refresh them (fixes/apply-root-fixes.sh step 4)",
            ));
        }
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text
        .lines()
        .filter_map(|l| {
            // format: "name oldver -> newver"
            let mut it = l.split_whitespace();
            let (name, from, arrow, to) = (it.next()?, it.next()?, it.next()?, it.next()?);
            (arrow == "->").then(|| Pending { name: name.into(), from: from.into(), to: to.into() })
        })
        .collect())
}

/// Download pending updates into the pacman cache. Root only. Safe: it does
/// not sync the real database or install anything.
pub fn predownload() -> Res<()> {
    need_checkupdates()?;
    let st = Command::new("checkupdates").arg("-d").status().map_err(|e| {
        Problem::new("could not start checkupdates -d", e.to_string(), "check that /usr/bin/checkupdates is executable")
    })?;
    match st.code() {
        Some(0) | Some(2) => Ok(()),
        c => Err(Problem::new(
            "pre-downloading updates failed",
            format!("checkupdates -d exited with {c:?}; see the lines printed above"),
            "most often a network drop or a full disk. Re-run: sudo osm-update run",
        )),
    }
}

/// Full system upgrade. The only way packages are ever installed.
pub fn upgrade() -> Res<()> {
    ensure_unlocked()?;
    let st = Command::new("pacman").args(["-Syu", "--noconfirm"]).status().map_err(|e| {
        Problem::new("could not start pacman", e.to_string(), "is /usr/bin/pacman present and are you root?")
    })?;
    if st.success() {
        return Ok(());
    }
    Err(Problem::new(
        "the system upgrade did not finish",
        format!(
            "pacman exited with {:?}. With --noconfirm pacman answers 'no' to anything risky \
             (removing a conflicting package, importing a key), so it stopped instead of guessing. \
             Nothing was half-installed: pacman applies a transaction all-or-nothing",
            st.code()
        ),
        "run it yourself to see and answer the question: sudo pacman -Syu",
    ))
}

/// Timestamp text of the last completed full upgrade, from pacman.log.
pub fn last_full_upgrade() -> Option<chrono::DateTime<chrono::FixedOffset>> {
    let log = std::fs::read_to_string("/var/log/pacman.log").ok()?;
    let mut last = None;
    let mut in_upgrade = None;
    for line in log.lines() {
        if line.contains("[PACMAN] starting full system upgrade") {
            in_upgrade = line.get(1..25).map(str::to_string);
        } else if line.contains("[ALPM] transaction completed") {
            if let Some(ts) = in_upgrade.take() {
                last = Some(ts);
            }
        }
    }
    chrono::DateTime::parse_from_str(&last?, "%Y-%m-%dT%H:%M:%S%z").ok()
}

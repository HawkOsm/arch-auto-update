//! The rest of the real machine: power, disk space, new .pacnew files,
//! programs running old code, and desktop notifications.

use crate::problem::{Problem, Res};
use std::collections::BTreeMap;
use std::fs;
use std::process::Command;

/// true if this process runs as root (user id 0, from the kernel's
/// /proc/self/status). If that can't be read: false, the harmless answer
/// (preview mode changes nothing).
pub fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("Uid:")).map(|l| l.split_whitespace().nth(1) == Some("0")))
        .unwrap_or(false)
}

/// true if on AC (or the machine has no mains supply entry at all).
pub fn on_ac() -> bool {
    let Ok(dir) = fs::read_dir("/sys/class/power_supply") else { return true };
    let mut saw_mains = false;
    for e in dir.flatten() {
        let p = e.path();
        if fs::read_to_string(p.join("type")).map(|t| t.trim() == "Mains").unwrap_or(false) {
            saw_mains = true;
            if fs::read_to_string(p.join("online")).map(|t| t.trim() == "1").unwrap_or(false) {
                return true;
            }
        }
    }
    !saw_mains
}

pub fn free_gib(path: &str) -> Res<u64> {
    let out = Command::new("df").args(["--output=avail", "-B1", path]).output().map_err(|e| {
        Problem::new("could not measure free disk space", e.to_string(), "df (coreutils) should always exist; check PATH")
    })?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().nth(1).and_then(|l| l.trim().parse::<u64>().ok()).map(|b| b / (1 << 30)).ok_or_else(|| {
        Problem::new("could not read free disk space", format!("df printed: {text}"), format!("run: df -h {path}"))
    })
}

pub fn pacnew_files() -> Vec<String> {
    let out = Command::new("find").args(["/etc", "-xdev", "-name", "*.pacnew", "-type", "f"]).output();
    let mut v: Vec<String> =
        out.map(|o| String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect()).unwrap_or_default();
    v.sort();
    v
}

/// Programs still running old code after an upgrade (mapped files that were
/// replaced on disk). Returns program name -> number of processes.
pub fn stale_programs() -> BTreeMap<String, usize> {
    let mut found = BTreeMap::new();
    let Ok(procs) = fs::read_dir("/proc") else { return found };
    for e in procs.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().filter(|s| s.bytes().all(|b| b.is_ascii_digit())) else { continue };
        let Ok(maps) = fs::read_to_string(format!("/proc/{pid}/maps")) else { continue };
        let stale = maps.lines().any(|l| l.ends_with("(deleted)") && l.contains(" /usr/"));
        if stale {
            let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_string();
            if !comm.is_empty() {
                *found.entry(comm).or_insert(0) += 1;
            }
        }
    }
    found
}

pub fn notify(user: &str, title: &str, body: &str) {
    if user.is_empty() {
        return;
    }
    let uid = Command::new("id").args(["-u", user]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let Some(uid) = uid.filter(|u| !u.is_empty()) else {
        eprintln!("note: cannot notify: user '{user}' not found (set notify_user in the config)");
        return;
    };
    let bus = format!("unix:path=/run/user/{uid}/bus");
    let ok = Command::new("runuser")
        .args([
            "-u",
            user,
            "--",
            "env",
            &format!("DBUS_SESSION_BUS_ADDRESS={bus}"),
            "notify-send",
            "-a",
            "osm-update",
            title,
            body,
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        eprintln!(
            "note: desktop notification failed (is {user} logged in? is notify-send installed?). The result is still in the status file."
        );
    }
}

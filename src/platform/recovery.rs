//! The recovery path: every package a text-console login (Ctrl+Alt+F3),
//! `sudo` and `pacman` need. osm-update never installs any of them
//! automatically, so an automatic install can never take away the tools you
//! would use to repair anything else.
//!
//! Computed from this machine on every wake (so it follows the system as it
//! changes): the programs below, the PAM modules their login configs load,
//! every shared library all of those load (via ldd), and the owners of
//! /etc/pam.d. If any step fails, the built-in FALLBACK list is still held:
//! a failure can only hold more, never less.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Programs on the path: console login, shell, admin rights, repair tools.
const PROGRAMS: &[&str] = &[
    "/usr/bin/agetty",
    "/usr/bin/login",
    "/usr/bin/bash",
    "/usr/bin/sh",
    "/usr/bin/sudo",
    "/usr/bin/su",
    "/usr/bin/passwd",
    "/usr/bin/pacman",
    "/usr/bin/rm", // to remove a stale pacman lock
];

/// PAM services a console login, sudo, su and passwd go through.
const PAM_SERVICES: &[&str] = &["login", "system-local-login", "system-login", "system-auth", "sudo", "su", "passwd", "other"];

/// Always held, even if computing the list fails.
pub const FALLBACK: &[&str] = &[
    "bash",
    "coreutils",
    "filesystem",
    "glibc",
    "libxcrypt",
    "ncurses",
    "openssl",
    "pacman",
    "pam",
    "pambase",
    "readline",
    "shadow",
    "sudo",
    "systemd",
    "systemd-libs",
    "util-linux",
    "util-linux-libs",
];

pub fn packages() -> Vec<String> {
    let mut files: BTreeSet<PathBuf> = PROGRAMS.iter().map(PathBuf::from).filter(|p| p.exists()).collect();
    for m in pam_modules(Path::new("/etc/pam.d")) {
        files.insert(m);
    }
    let libs: Vec<PathBuf> = files.iter().flat_map(|f| libraries(f)).collect();
    files.extend(libs);
    if let Ok(dir) = std::fs::read_dir("/etc/pam.d") {
        files.extend(dir.flatten().map(|e| e.path()));
    }
    let mut pkgs: BTreeSet<String> = owners(&files.into_iter().collect::<Vec<_>>());
    pkgs.extend(FALLBACK.iter().map(|s| s.to_string()));
    pkgs.into_iter().collect()
}

/// PAM module files (/usr/lib/security/pam_*.so) used by PAM_SERVICES,
/// following include/substack lines to other service files.
pub fn pam_modules(pam_dir: &Path) -> BTreeSet<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut todo: Vec<String> = PAM_SERVICES.iter().map(|s| s.to_string()).collect();
    let mut mods = BTreeSet::new();
    while let Some(svc) = todo.pop() {
        if !seen.insert(svc.clone()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(pam_dir.join(&svc)) else { continue };
        for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            let words: Vec<&str> = line.split_whitespace().collect();
            if words.len() >= 3 && (words[1] == "include" || words[1] == "substack") {
                todo.push(words[2].to_string());
            }
            for w in &words {
                if let Some(name) = w.strip_prefix("pam_").filter(|n| n.ends_with(".so")) {
                    mods.insert(PathBuf::from(format!("/usr/lib/security/pam_{name}")));
                }
            }
        }
    }
    mods
}

/// Shared libraries a program or module loads, from ldd.
fn libraries(file: &Path) -> Vec<PathBuf> {
    let Ok(out) = Command::new("ldd").arg(file).output() else { return vec![] };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().find(|w| w.starts_with('/')).map(PathBuf::from))
        .collect()
}

/// Packages owning these files (pacman -Qqo); files no package owns are skipped.
fn owners(files: &[PathBuf]) -> BTreeSet<String> {
    let existing: Vec<&PathBuf> = files.iter().filter(|f| f.exists()).collect();
    if existing.is_empty() {
        return BTreeSet::new();
    }
    let Ok(out) = Command::new("pacman").arg("-Qqo").args(&existing).output() else { return BTreeSet::new() };
    String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_pam_includes_to_find_modules() {
        let d = std::env::temp_dir().join(format!("osm-pam-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("login"), "auth include system-local-login\n#auth required pam_commented.so\n").unwrap();
        std::fs::write(d.join("system-local-login"), "auth substack system-login\n").unwrap();
        std::fs::write(d.join("system-login"), "auth required pam_unix.so try_first_pass\n-session optional pam_systemd.so\n")
            .unwrap();
        let m: Vec<String> = pam_modules(&d).iter().map(|p| p.display().to_string()).collect();
        assert_eq!(
            m,
            ["/usr/lib/security/pam_systemd.so", "/usr/lib/security/pam_unix.so"],
            "found through two includes; comments ignored"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn on_this_machine_the_login_and_repair_tools_are_covered() {
        if !Path::new("/usr/bin/pacman").exists() {
            return; // not an Arch machine (e.g. a CI runner): nothing to compute
        }
        let p = packages();
        for must in ["pam", "pambase", "shadow", "sudo", "bash", "util-linux", "pacman", "glibc", "openssl", "zstd", "coreutils"]
        {
            assert!(p.iter().any(|x| x == must), "{must} missing from the recovery path: {p:?}");
        }
    }
}

//! osm-update: background Arch update handler. Takes no arguments.
//!
//! As root (the systemd timer): pre-download, then upgrade if every rule allows.
//! As a normal user: preview what the next run would do. Changes nothing.
//!
//! Rules: whole-system upgrades only (Arch has no safe per-package updates);
//! any update touching a `hold` package holds the whole batch for you to run.

mod config;
mod news;
mod pacman;
mod problem;
mod state;
mod system;

use chrono::{Local, Timelike};
use config::Config;
use problem::Res;
use state::{Outcome, Status};
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let res = if is_root() { run() } else { preview() };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(p) => {
            eprintln!("{p}");
            ExitCode::FAILURE
        }
    }
}

fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("Uid:")).map(|l| l.split_whitespace().nth(1) == Some("0")))
        .unwrap_or(false)
}

fn in_window(cfg: &Config) -> Res<bool> {
    let (s, e) = cfg.window()?;
    let t = Local::now();
    let m = t.hour() * 60 + t.minute();
    Ok(if s <= e { m >= s && m < e } else { m >= s || m < e })
}

fn empty_status() -> Status {
    Status {
        time: Local::now().to_rfc3339(),
        outcome: Outcome::UpToDate,
        summary: String::new(),
        pending: vec![],
        held_by: vec![],
        news: vec![],
        restart_needed: vec![],
        new_pacnew: vec![],
        problem: None,
    }
}

/// Decide what should happen. Reads only; changes nothing.
fn evaluate(cfg: &Config) -> Res<(Status, bool)> {
    let mut st = empty_status();

    let pending = pacman::pending()?;
    if pending.is_empty() {
        st.summary = "System is up to date.".into();
        return Ok((st, false));
    }
    for p in &pending {
        if let Some(rule) = cfg.held_by(&p.name) {
            st.held_by.push(format!("{} (rule \"{}\")", p.name, rule));
        }
    }
    st.pending = pending;

    let mut reasons: Vec<String> = vec![];
    if !st.held_by.is_empty() {
        reasons.push(format!(
            "{} protected package(s) in this batch: {}. Run the upgrade yourself: sudo pacman -Syu",
            st.held_by.len(),
            st.held_by.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    if cfg.check_news {
        match news::since(pacman::last_full_upgrade()) {
            Ok(n) if !n.is_empty() => {
                reasons.push(format!(
                    "{} Arch news post(s) since your last full upgrade; read https://archlinux.org/news/ then run sudo pacman -Syu yourself ({})",
                    n.len(),
                    n.iter().map(|p| p.title.as_str()).collect::<Vec<_>>().join("; ")
                ));
                st.news = n;
            }
            Ok(_) => {}
            Err(p) => reasons.push(format!("news could not be checked: {}", p.what)),
        }
    }

    let free = system::free_gib("/var/cache/pacman/pkg")?;
    if free < cfg.min_free_gib {
        return Err(problem::Problem::new(
            format!("only {free} GiB free in /var/cache/pacman, below min_free_gib = {}", cfg.min_free_gib),
            "downloading and unpacking updates needs room; a full disk mid-upgrade is one of the few ways to break pacman",
            "clear old package versions: sudo paccache -rk2   (and see computer-check/reports for other reclaimable space)",
        ));
    }

    let mut deferred = vec![];
    if cfg.require_ac && !system::on_ac() {
        deferred.push("on battery (require_ac = true)".to_string());
    }
    if !in_window(cfg)? {
        deferred.push(format!("outside install_window {}", cfg.install_window));
    }

    let n = st.pending.len();
    let install = reasons.is_empty() && deferred.is_empty();
    if !reasons.is_empty() {
        st.outcome = Outcome::Held;
        st.summary = format!("{n} updates held: {}", reasons.join(" | "));
    } else if !deferred.is_empty() {
        st.outcome = Outcome::Deferred;
        st.summary = format!("{n} updates downloaded, install waits: {}", deferred.join(", "));
    } else {
        st.summary = format!("{n} updates can be installed now.");
    }
    Ok((st, install))
}

/// Normal user: show what the next timer run would do.
fn preview() -> Res<()> {
    let path = Path::new(config::DEFAULT_PATH);
    let (cfg, from_file) = Config::load(path)?;
    println!("preview only, nothing is changed (the timer runs this as root)");
    println!("rules: {}", if from_file { config::DEFAULT_PATH.to_string() } else { format!("built-in defaults ({} not found)", config::DEFAULT_PATH) });

    let (st, _) = evaluate(&cfg)?;
    for p in &st.pending {
        let mark = if cfg.held_by(&p.name).is_some() { "  HOLD" } else { "" };
        println!("  {:<32} {} -> {}{}", p.name, p.from, p.to, mark);
    }
    println!("\nnext run: {}", st.summary);

    let stale = system::stale_programs();
    if !stale.is_empty() {
        println!("running old code from an earlier upgrade (your processes): {}", stale.keys().cloned().collect::<Vec<_>>().join(", "));
    }
    match std::fs::read_to_string(state::STATUS) {
        Ok(t) => println!("\nlast run ({}):\n{t}", state::STATUS),
        Err(_) => println!("\nlast run: none recorded yet ({} missing; the timer has not run)", state::STATUS),
    }
    Ok(())
}

/// Root: pre-download, install if allowed, record, notify.
fn run() -> Res<()> {
    pacman::ensure_unlocked()?;
    let (cfg, _) = Config::load(Path::new(config::DEFAULT_PATH))?;

    let result = (|| -> Res<Status> {
        let (mut st, install) = evaluate(&cfg)?;
        if st.pending.is_empty() {
            return Ok(st);
        }
        println!("pre-downloading {} updates", st.pending.len());
        pacman::predownload()?;
        if !install {
            return Ok(st);
        }
        let before = system::pacnew_files();
        println!("installing {} updates", st.pending.len());
        pacman::upgrade()?;
        st.new_pacnew = system::pacnew_files().into_iter().filter(|f| !before.contains(f)).collect();
        st.restart_needed = system::stale_programs().into_keys().collect();
        st.outcome = Outcome::Installed;
        let mut s = format!("Installed {} updates.", st.pending.len());
        if !st.restart_needed.is_empty() {
            s += &format!(" Restart when convenient: {}.", st.restart_needed.iter().take(8).cloned().collect::<Vec<_>>().join(", "));
        }
        if !st.new_pacnew.is_empty() {
            s += &format!(" New config versions to review (sudo pacdiff): {}.", st.new_pacnew.join(", "));
        }
        st.summary = s;
        Ok(st)
    })();

    let (status, out) = match result {
        Ok(s) => (s, Ok(())),
        Err(p) => {
            let mut s = empty_status();
            s.outcome = Outcome::Failed;
            s.summary = format!("Update run failed: {}", p.what);
            s.problem = Some(p.clone());
            (s, Err(p))
        }
    };
    println!("{}", status.summary);
    state::write(&status);
    let title = match status.outcome {
        Outcome::Installed => Some("Updates installed"),
        Outcome::Held => Some("Updates need you"),
        Outcome::Failed => Some("Update problem"),
        Outcome::UpToDate | Outcome::Deferred => None, // stay quiet
    };
    if let Some(t) = title {
        system::notify(&cfg.notify_user, t, &status.summary);
    }
    out
}

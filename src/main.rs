//! osm-update: background Arch update handler. Takes no arguments.
//!
//! The systemd timer wakes it (as root) every hour the laptop is on. Each wake
//! does one small step of an update cycle and exits:
//!
//!   Done        -> nothing, until `cycle_days` after the last cycle STARTED
//!   Downloading -> download for up to `max_minutes_per_run`, keep what finished;
//!                  once everything is downloaded: install (or hold)
//!   Held        -> nothing, until you upgrade by hand (that ends the cycle)
//!
//! Shutdowns, sleep and bad internet only pause a cycle; the next wake carries
//! on. The install itself blocks shutdown/sleep for its few minutes.
//! You are only notified when something needs you.
//!
//! Run as your normal user, it shows a preview and changes nothing.

mod config;
mod news;
mod pacman;
mod problem;
mod state;
mod system;

use config::Config;
use pacman::{Lock, Pending, Piece};
use problem::{Problem, Res};
use state::{days_since, Cycle, Outcome, Phase, Status};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let res = if is_root() { wake() } else { preview() };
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

fn status(outcome: Outcome, summary: impl Into<String>) -> Status {
    Status {
        time: state::now(),
        outcome,
        summary: summary.into(),
        pending: vec![],
        held_by: vec![],
        news: vec![],
        restart_needed: vec![],
        new_pacnew: vec![],
        problem: None,
    }
}

/// Reasons the batch must wait for you (hold rules, Arch news). Empty = go.
fn hold_reasons(cfg: &Config, pending: &[Pending], st: &mut Status) -> Vec<String> {
    let mut reasons = vec![];
    st.held_by = pending
        .iter()
        .filter_map(|p| cfg.held_by(&p.name).map(|r| format!("{} (rule \"{}\")", p.name, r)))
        .collect();
    if !st.held_by.is_empty() {
        reasons.push(format!(
            "{} protected package(s): {}",
            st.held_by.len(),
            st.held_by.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    if cfg.check_news {
        match news::since(pacman::last_full_upgrade()) {
            Ok(n) if !n.is_empty() => {
                reasons.push(format!(
                    "{} Arch news post(s) since your last upgrade ({})",
                    n.len(),
                    n.iter().map(|p| p.title.as_str()).collect::<Vec<_>>().join("; ")
                ));
                st.news = n;
            }
            Ok(_) => {}
            Err(p) => reasons.push(format!("Arch news could not be read: {}", p.what)),
        }
    }
    reasons
}

/// What the next root wake would do, without doing it.
fn next_step(cfg: &Config, cy: &Cycle) -> String {
    match cy.phase {
        Phase::Done => {
            let left = cfg.cycle_days as f64 - days_since(cy.started_at());
            if left <= 0.0 {
                "start a new update cycle".into()
            } else {
                format!("nothing; next cycle in {left:.1} days ({} days after the last one started)", cfg.cycle_days)
            }
        }
        Phase::Downloading => format!("continue downloading ({}/{} so far), install when complete", cy.downloaded, cy.total),
        Phase::Held => "wait for you: run  sudo pacman -Syu  yourself, which ends this cycle".into(),
    }
}

fn preview() -> Res<()> {
    let (cfg, from_file) = Config::load(Path::new(config::DEFAULT_PATH))?;
    let cy = Cycle::load();
    println!("preview only, nothing is changed (the hourly timer runs this as root)");
    println!(
        "rules: {}",
        if from_file { config::DEFAULT_PATH.to_string() } else { format!("built-in defaults ({} not found)", config::DEFAULT_PATH) }
    );
    println!(
        "cycle: {:?}, started {}, downloaded {}/{}",
        cy.phase,
        cy.started.as_deref().unwrap_or("never"),
        cy.downloaded,
        cy.total
    );
    if let Some(e) = &cy.last_error {
        println!("last problem: {e}");
    }
    println!("next wake will: {}", next_step(&cfg, &cy));

    let pending = pacman::pending()?;
    let mut st = status(Outcome::InProgress, "");
    let reasons = hold_reasons(&cfg, &pending, &mut st);
    println!("\npending now: {} updates, {} already downloaded", pending.len(), pacman::downloaded(&pending));
    for p in &pending {
        let mark = if cfg.held_by(&p.name).is_some() { "  HOLD" } else { "" };
        println!("  {:<32} {} -> {}{}", p.name, p.from, p.to, mark);
    }
    if reasons.is_empty() {
        println!("\nif downloaded and on AC, this batch would install automatically");
    } else {
        println!("\nthis batch would be HELD for you: {}", reasons.join(" | "));
    }
    match std::fs::read_to_string(state::STATUS) {
        Ok(t) => println!("\nlast result ({}):\n{t}", state::STATUS),
        Err(_) => println!("\nlast result: none yet ({} missing)", state::STATUS),
    }
    Ok(())
}

fn notify(cfg: &Config, title: &str, body: &str) {
    system::notify(&cfg.notify_user, title, body);
}

/// One root wake. Errors that the next wake can fix by itself (network,
/// busy pacman) are recorded quietly and never fail the unit.
fn wake() -> Res<()> {
    let (cfg, _) = Config::load(Path::new(config::DEFAULT_PATH))?;
    let mut cy = Cycle::load();

    // An interrupted install is the one thing that must not wait.
    match pacman::lock() {
        Lock::Free => {}
        Lock::Busy => {
            println!("{}", pacman::busy().what);
            return Ok(());
        }
        Lock::Stale => {
            let p = pacman::stale();
            if !cy.notified_failed {
                notify(&cfg, "Update was interrupted", &format!("{} Fix: {}", p.what, p.fix));
                cy.notified_failed = true;
                cy.save();
            }
            let mut st = status(Outcome::Failed, p.what.clone());
            st.problem = Some(p.clone());
            state::write(&st);
            return Err(p);
        }
    }

    match cy.phase {
        Phase::Done => {
            if days_since(cy.started_at()) < cfg.cycle_days as f64 {
                return Ok(()); // not due: the quiet, common case
            }
            println!("starting a new update cycle");
            cy.start_new();
            cy.save();
        }
        Phase::Held => {
            // You upgrading by hand (after the cycle started) ends the cycle.
            let upgraded = pacman::last_full_upgrade().zip(cy.started_at()).is_some_and(|(u, s)| u > s);
            if upgraded {
                println!("you upgraded by hand; cycle finished");
                cy.phase = Phase::Done;
                cy.save();
                state::write(&status(Outcome::UpToDate, "You upgraded by hand; this cycle is finished."));
            }
            return Ok(());
        }
        Phase::Downloading => {}
    }

    let result = step(&cfg, &mut cy);
    if let Err(p) = &result {
        // Quiet by design: record, retry next wake, notify once if stuck.
        println!("{p}");
        cy.last_error = Some(p.what.clone());
    }
    check_stuck(&cfg, &mut cy);
    cy.save();
    Ok(())
}

/// The downloading/installing part of a cycle.
fn step(cfg: &Config, cy: &mut Cycle) -> Res<()> {
    let pending = pacman::pending()?;
    if pending.is_empty() {
        println!("nothing to update; cycle finished");
        cy.phase = Phase::Done;
        state::write(&status(Outcome::UpToDate, "System is up to date."));
        return Ok(());
    }

    let free = system::free_gib(pacman::CACHE)?;
    if free < cfg.min_free_gib {
        return Err(Problem::new(
            format!("only {free} GiB free in {}, below min_free_gib = {}", pacman::CACHE, cfg.min_free_gib),
            "downloading and unpacking updates needs room; a full disk mid-upgrade is one of the few ways to break pacman",
            "clear old package versions: sudo paccache -rk2",
        ));
    }

    let on_ac = system::on_ac();
    let before = pacman::downloaded(&pending);
    let mut complete = before == pending.len();
    if !complete && (on_ac || cfg.download_on_battery) {
        println!("downloading: {before}/{} done, up to {} min this wake", pending.len(), cfg.max_minutes_per_run);
        let piece = pacman::download_piece(Duration::from_secs(cfg.max_minutes_per_run * 60));
        let after = pacman::downloaded(&pending);
        record_progress(cy, after, pending.len());
        match piece? {
            Piece::Complete => complete = after == pending.len(),
            Piece::TimeUp => println!("time is up for this wake; {after}/{} downloaded, continuing next wake", pending.len()),
        }
    } else {
        record_progress(cy, before, pending.len());
    }

    let n = pending.len();
    if !complete {
        let mut st = status(Outcome::InProgress, format!("Downloading updates: {}/{n} done.", cy.downloaded));
        st.pending = pending;
        state::write(&st);
        return Ok(());
    }
    cy.last_error = None;

    let mut st = status(Outcome::InProgress, "");
    let reasons = hold_reasons(cfg, &pending, &mut st);
    st.pending = pending;
    if !reasons.is_empty() {
        cy.phase = Phase::Held;
        st.outcome = Outcome::Held;
        st.summary = format!(
            "{n} updates are downloaded and waiting for you: {}. Install with: sudo pacman -Syu",
            reasons.join(" | ")
        );
        state::write(&st);
        if !cy.notified_held {
            notify(cfg, "Updates need you", &st.summary);
            cy.notified_held = true;
        }
        return Ok(());
    }

    if cfg.require_ac && !on_ac {
        st.summary = format!("{n} updates downloaded; installing when on AC power.");
        state::write(&st);
        return Ok(());
    }

    println!("installing {n} updates");
    let pacnew_before = system::pacnew_files();
    if let Err(p) = pacman::upgrade() {
        st.outcome = Outcome::Failed;
        st.summary = format!("Update install failed: {}", p.what);
        st.problem = Some(p.clone());
        state::write(&st);
        if !cy.notified_failed {
            notify(cfg, "Update problem", &format!("{} Fix: {}", p.what, p.fix));
            cy.notified_failed = true;
        }
        // Stay Held so it does not retry (and fail) every hour; your manual upgrade ends it.
        cy.phase = Phase::Held;
        return Err(p);
    }
    st.new_pacnew = system::pacnew_files().into_iter().filter(|f| !pacnew_before.contains(f)).collect();
    st.restart_needed = system::stale_programs().into_keys().collect();
    st.outcome = Outcome::Installed;
    let mut s = format!("Installed {n} updates.");
    if !st.restart_needed.is_empty() {
        s += &format!(" Restart when convenient: {}.", st.restart_needed.iter().take(8).cloned().collect::<Vec<_>>().join(", "));
    }
    if !st.new_pacnew.is_empty() {
        s += &format!(" New config versions to review (sudo pacdiff): {}.", st.new_pacnew.join(", "));
    }
    st.summary = s;
    println!("{}", st.summary);
    state::write(&st);
    if cfg.notify_on_success {
        notify(cfg, "Updates installed", &st.summary);
    }
    cy.phase = Phase::Done;
    Ok(())
}

fn record_progress(cy: &mut Cycle, downloaded: usize, total: usize) {
    if downloaded > cy.downloaded || cy.last_progress.is_none() {
        cy.last_progress = Some(state::now());
        cy.notified_stuck = false;
    }
    cy.downloaded = downloaded;
    cy.total = total;
}

/// One notification if a cycle makes no progress for stuck_notify_days.
fn check_stuck(cfg: &Config, cy: &mut Cycle) {
    if cy.phase != Phase::Downloading || cy.notified_stuck {
        return;
    }
    let days = days_since(cy.progress_at());
    if days >= cfg.stuck_notify_days as f64 {
        let why = cy.last_error.clone().unwrap_or_else(|| "no download progress".into());
        notify(
            cfg,
            "Updates are stuck",
            &format!(
                "No update progress for {days:.0} days ({}/{} downloaded). Last problem: {why}. Check: osm-update",
                cy.downloaded, cy.total
            ),
        );
        cy.notified_stuck = true;
    }
}

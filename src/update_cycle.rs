//! The weekly update cycle. One call to `wake` = one hourly step:
//!
//!   Done        -> nothing, until `cycle_days` after the last cycle STARTED
//!   Downloading -> download (see download.rs), keep what finished;
//!                  once everything is downloaded: install (or hold)
//!   Held        -> nothing, until you upgrade by hand (that ends the cycle)
//!
//! All state is re-read from disk at the start of every wake, so a power loss
//! at any point only loses the step in progress.
//!
//! This module knows nothing about pacman, the network or the desktop. It
//! only talks to the `Machine` interface below; `platform::RealMachine`
//! implements it for the real laptop, the tests implement it with a fake one.

use crate::config::Config;
use crate::download::Rules;
use crate::problem::{Problem, Res};
use crate::state::{self, CycleState, Outcome, Phase, Status, days_since};
use chrono::{DateTime, FixedOffset};
use std::path::Path;
use std::time::Duration;

pub type Time = DateTime<FixedOffset>;

// ---------------------------------------------------------------- interface

/// An update waiting in the repos: name, installed version, new version.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Pending {
    pub name: String,
    pub from: String,
    pub to: String,
}

/// An Arch news post (manual-intervention announcements).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Post {
    pub title: String,
    pub link: String,
    pub date: String,
}

/// State of pacman's database lock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lock {
    Free,
    /// pacman or yay is running right now.
    Busy,
    /// Lock file exists but no pacman runs: a transaction was interrupted
    /// (power cut, crash). The system may be half-upgraded.
    Stale,
}

/// How a download piece ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Piece {
    /// Every pending package is in the cache.
    Complete,
    /// Hit max_minutes_per_run; the rest continues on the next wake.
    TimeUp,
}

/// Everything the cycle needs from the machine it runs on.
pub trait Machine {
    fn now(&self) -> Time;
    fn state_dir(&self) -> &Path;
    fn lock(&mut self) -> Lock;
    /// The updates waiting right now. This list is what the rest of the
    /// wake works on: download, HOLD check and install.
    fn pending(&mut self) -> Res<Vec<Pending>>;
    fn free_gib(&mut self) -> Res<u64>;
    fn on_ac(&mut self) -> bool;
    fn downloaded(&mut self, pending: &[Pending]) -> usize;
    fn download_piece(&mut self, pending: &[Pending], rules: &Rules) -> Res<Piece>;
    fn news_since(&mut self, since: Option<Time>) -> Res<Vec<Post>>;
    fn last_full_upgrade(&mut self) -> Option<Time>;
    /// Install exactly the updates the last `pending()` returned, nothing
    /// newer: a package published after the check must wait for the next
    /// cycle and its HOLD check.
    fn upgrade(&mut self) -> Res<()>;
    fn pacnew_files(&mut self) -> Vec<String>;
    fn stale_programs(&mut self) -> Vec<String>;
    fn notify(&mut self, title: &str, body: &str);
    /// Packages a text-console login, sudo and pacman need. Never installed
    /// automatically, so you always keep the tools to repair anything else.
    fn recovery_packages(&mut self) -> Vec<String>;
}

// ---------------------------------------------------------------- messages

pub fn busy() -> Problem {
    Problem::new(
        "pacman is busy right now",
        "another pacman/yay is running (maybe you are updating by hand)",
        "nothing to do: the next wake tries again",
    )
}

pub fn interrupted() -> Problem {
    Problem::new(
        "an earlier package install was interrupted",
        "/var/lib/pacman/db.lck exists but no pacman is running: a transaction was cut off (power loss or crash), so some packages may be half-upgraded",
        "finish it by hand: sudo rm /var/lib/pacman/db.lck && sudo pacman -Syu   (if programs fail to start afterwards, reinstall the packages listed in /var/log/pacman.log for that time with: sudo pacman -S <names>)",
    )
}

// ---------------------------------------------------------------- the cycle

pub const TITLE_HELD: &str = "Updates need you";
pub const TITLE_FAILED: &str = "Update problem";
pub const TITLE_STUCK: &str = "Updates are stuck";
pub const TITLE_INTERRUPTED: &str = "Update was interrupted";
pub const TITLE_INSTALLED: &str = "Updates installed";

pub fn status(m: &dyn Machine, outcome: Outcome, summary: impl Into<String>) -> Status {
    Status {
        time: m.now().to_rfc3339(),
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

/// Download loop rules from the config.
pub fn rules(cfg: &Config) -> Rules {
    Rules {
        max: Duration::from_secs(cfg.max_minutes_per_run * 60),
        yield_to_traffic: cfg.yield_to_traffic,
        busy_kbps: cfg.busy_kbps as f64,
        busy_for: Duration::from_secs(cfg.busy_seconds),
        idle: Duration::from_secs(cfg.idle_seconds),
    }
}

/// Reasons the batch must wait for you (hold rules, Arch news). Empty = go.
pub fn hold_reasons(cfg: &Config, m: &mut dyn Machine, pending: &[Pending], st: &mut Status) -> Vec<String> {
    let mut reasons = vec![];
    st.held_by = pending.iter().filter_map(|p| cfg.held_by(&p.name).map(|r| format!("{} (rule \"{}\")", p.name, r))).collect();
    if !st.held_by.is_empty() {
        reasons.push(format!(
            "{} protected package(s): {}",
            st.held_by.len(),
            st.held_by.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let recovery = m.recovery_packages();
    let rescue: Vec<String> = pending.iter().filter(|p| recovery.contains(&p.name)).map(|p| p.name.clone()).collect();
    if !rescue.is_empty() {
        reasons.push(format!(
            "{} package(s) your console login, sudo or pacman need: {}",
            rescue.len(),
            rescue.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
        ));
        st.held_by.extend(rescue.into_iter().map(|n| format!("{n} (recovery path)")));
    }
    if cfg.check_news {
        let since = m.last_full_upgrade();
        match m.news_since(since) {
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

/// What the next wake would do, without doing it (for the preview).
pub fn next_step(cfg: &Config, m: &dyn Machine, cy: &CycleState) -> String {
    match cy.phase {
        Phase::Done => {
            let left = cfg.cycle_days as f64 - days_since(m.now(), cy.started_at());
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

/// One wake. Problems the next wake can fix by itself (network, busy pacman)
/// are recorded quietly and never fail the unit.
pub fn wake(cfg: &Config, m: &mut dyn Machine) -> Res<()> {
    let dir = m.state_dir().to_path_buf();
    let mut cy = CycleState::load(&dir);

    // An interrupted install is the one thing that must not wait.
    match m.lock() {
        Lock::Free => {
            // The interruption (if any) has been dealt with: a future one
            // deserves its own notification.
            if cy.notified_interrupted {
                cy.notified_interrupted = false;
                cy.save(&dir);
            }
        }
        Lock::Busy => {
            println!("{}", busy().what);
            return Ok(());
        }
        Lock::Stale => {
            let p = interrupted();
            if !cy.notified_interrupted {
                m.notify(TITLE_INTERRUPTED, &format!("{} Fix: {}", p.what, p.fix));
                cy.notified_interrupted = true;
                cy.save(&dir);
            }
            let mut st = status(m, Outcome::Failed, p.what.clone());
            st.problem = Some(p.clone());
            state::write(&dir, &st);
            return Err(p);
        }
    }

    // You upgrading by hand after the cycle started does that cycle's job.
    if cy.phase != Phase::Done {
        let upgraded = m.last_full_upgrade().zip(cy.started_at()).is_some_and(|(u, s)| u > s);
        if upgraded {
            println!("you upgraded by hand; cycle finished");
            cy.phase = Phase::Done;
            cy.save(&dir);
            state::write(&dir, &status(m, Outcome::UpToDate, "You upgraded by hand; this cycle is finished."));
            return Ok(());
        }
    }

    match cy.phase {
        Phase::Done => {
            if days_since(m.now(), cy.started_at()) < cfg.cycle_days as f64 {
                return Ok(()); // not due: the quiet, common case
            }
            println!("starting a new update cycle");
            cy.start_new(m.now());
            cy.save(&dir);
        }
        Phase::Held => return Ok(()), // waits for you
        Phase::Downloading => {}
    }

    let result = step(cfg, m, &mut cy);
    if let Err(p) = &result {
        // Quiet by design: record, retry next wake, notify once if stuck.
        println!("{p}");
        cy.last_error = Some(p.what.clone());
    }
    check_stuck(cfg, m, &mut cy);
    cy.save(&dir);
    Ok(())
}

/// The downloading/installing part of a cycle.
fn step(cfg: &Config, m: &mut dyn Machine, cy: &mut CycleState) -> Res<()> {
    let dir = m.state_dir().to_path_buf();
    let pending = m.pending()?;
    if pending.is_empty() {
        println!("nothing to update; cycle finished");
        cy.phase = Phase::Done;
        state::write(&dir, &status(m, Outcome::UpToDate, "System is up to date."));
        return Ok(());
    }

    let free = m.free_gib()?;
    if free < cfg.min_free_gib {
        return Err(Problem::new(
            format!("only {free} GiB free in {}, below min_free_gib = {}", "the package cache", cfg.min_free_gib),
            "downloading and unpacking updates needs room; a full disk mid-upgrade is one of the few ways to break pacman",
            "clear old package versions: sudo paccache -rk2",
        ));
    }

    let on_ac = m.on_ac();
    let before = m.downloaded(&pending);
    let mut complete = before == pending.len();
    if !complete && (on_ac || cfg.download_on_battery) {
        println!("downloading: {before}/{} done, up to {} min this wake", pending.len(), cfg.max_minutes_per_run);
        let piece = m.download_piece(&pending, &rules(cfg));
        let after = m.downloaded(&pending);
        record_progress(m, cy, after, pending.len());
        match piece? {
            Piece::Complete => complete = after == pending.len(),
            Piece::TimeUp => println!("time is up for this wake; {after}/{} downloaded, continuing next wake", pending.len()),
        }
    } else {
        record_progress(m, cy, before, pending.len());
    }

    let n = pending.len();
    if !complete {
        let mut st = status(m, Outcome::InProgress, format!("Downloading updates: {}/{n} done.", cy.downloaded));
        st.pending = pending;
        state::write(&dir, &st);
        return Ok(());
    }
    cy.last_error = None;

    let mut st = status(m, Outcome::InProgress, "");
    let reasons = hold_reasons(cfg, m, &pending, &mut st);
    st.pending = pending;
    if !reasons.is_empty() {
        cy.phase = Phase::Held;
        st.outcome = Outcome::Held;
        st.summary =
            format!("{n} updates are downloaded and waiting for you: {}. Install with: sudo pacman -Syu", reasons.join(" | "));
        state::write(&dir, &st);
        if !cy.notified_held {
            m.notify(TITLE_HELD, &st.summary);
            cy.notified_held = true;
        }
        return Ok(());
    }

    if cfg.require_ac && !on_ac {
        st.summary = format!("{n} updates downloaded; installing when on AC power.");
        state::write(&dir, &st);
        return Ok(());
    }

    println!("installing {n} updates");
    let pacnew_before = m.pacnew_files();
    if let Err(p) = m.upgrade() {
        st.outcome = Outcome::Failed;
        st.summary = format!("Update install failed: {}", p.what);
        st.problem = Some(p.clone());
        state::write(&dir, &st);
        if !cy.notified_failed {
            m.notify(TITLE_FAILED, &format!("{} Fix: {}", p.what, p.fix));
            cy.notified_failed = true;
        }
        // Hold so it does not retry (and fail) every hour; your manual upgrade ends it.
        cy.phase = Phase::Held;
        return Err(p);
    }
    st.new_pacnew = m.pacnew_files().into_iter().filter(|f| !pacnew_before.contains(f)).collect();
    st.restart_needed = m.stale_programs();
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
    state::write(&dir, &st);
    if cfg.notify_on_success {
        m.notify(TITLE_INSTALLED, &st.summary);
    }
    cy.phase = Phase::Done;
    Ok(())
}

fn record_progress(m: &dyn Machine, cy: &mut CycleState, downloaded: usize, total: usize) {
    if downloaded > cy.downloaded || cy.last_progress.is_none() {
        cy.last_progress = Some(m.now().to_rfc3339());
        cy.notified_stuck = false;
    }
    cy.downloaded = downloaded;
    cy.total = total;
}

/// One notification if a cycle makes no progress for stuck_notify_days.
fn check_stuck(cfg: &Config, m: &mut dyn Machine, cy: &mut CycleState) {
    if cy.phase != Phase::Downloading || cy.notified_stuck {
        return;
    }
    let days = days_since(m.now(), cy.progress_at());
    if days >= cfg.stuck_notify_days as f64 {
        let why = cy.last_error.clone().unwrap_or_else(|| "no download progress".into());
        m.notify(
            TITLE_STUCK,
            &format!(
                "No update progress for {days:.0} days ({}/{} downloaded). Last problem: {why}. Check: osm-update",
                cy.downloaded, cy.total
            ),
        );
        cy.notified_stuck = true;
    }
}

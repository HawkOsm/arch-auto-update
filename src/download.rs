//! The download loop: one package per pacman call, yielding to your traffic.
//!
//! Why one package per call: with `DownloadUser = alpm` (pacman 7), pacman
//! downloads into a temporary `download-XXXX` folder and moves files into the
//! cache only when the whole call finishes. Stopping a big multi-package call
//! midway throws all of it away. One package per call means every finished
//! package reaches the cache immediately; an interruption loses at most the
//! one in flight.
//!
//! Network courtesy: before each package, and every 2 s during one, it
//! measures YOUR traffic (all physical network traffic minus what the
//! download itself writes). If you are using the network, the download is
//! frozen in place (SIGSTOP, nothing lost) until the network has been quiet
//! for `idle`, then continues (SIGCONT).
//!
//! It only talks to the `Link` interface; `platform` implements it with real
//! network counters and pacman processes, the tests with a fake network and
//! virtual time. How "your traffic" is judged lives in one place, `Traffic`,
//! so that rule can change without touching the loop.

use std::time::Duration;

pub enum Poll {
    Running,
    /// The package call ended; true = downloaded.
    Done(bool),
}

pub trait Link {
    /// Time since the loop started (virtual in tests).
    fn elapsed(&self) -> Duration;
    fn sleep(&mut self, d: Duration);
    /// Your traffic in KB/s since the previous call (download's own excluded).
    fn user_kbps(&mut self) -> f64;
    fn start(&mut self, pkg: &str) -> bool;
    fn poll(&mut self) -> Poll;
    fn pause(&mut self);
    fn resume(&mut self);
    fn stop(&mut self);
}

#[derive(Debug, Clone)]
pub struct Rules {
    /// Wall-clock budget for this wake (max_minutes_per_run), pauses included.
    pub max: Duration,
    pub yield_to_traffic: bool,
    /// Your traffic above this (KB/s) means "you are using the network".
    pub busy_kbps: f64,
    /// It must stay above busy_kbps this long before the download yields
    /// (ignores short blips like a page load).
    pub busy_for: Duration,
    /// The network must be quiet this long before (re)starting.
    pub idle: Duration,
}

#[derive(Debug, Default)]
pub struct Report {
    pub finished: Vec<String>,
    pub failed: Vec<String>,
    /// How many times the download stepped aside for you.
    pub yields: u32,
    /// Times the meter suspected you, froze the download to check, and found
    /// the network quiet (its own overhead looked like your traffic).
    pub false_alarms: u32,
    pub paused: Duration,
    /// Budget ran out (some packages left for the next wake).
    pub time_up: bool,
}

pub const TICK: Duration = Duration::from_secs(2);

/// Judges your traffic from one measurement per TICK. Measurements are
/// noisy (a page load is a spike), so it keeps two streaks:
///   busy  = how long you have been above busy_kbps without a break
///   quiet = how long since you were last busy for real (>= busy_for)
/// A short spike resets neither.
#[derive(Debug, Default)]
pub struct Traffic {
    busy: Duration,
    quiet: Duration,
}

impl Traffic {
    pub fn observe(&mut self, kbps: f64, r: &Rules) {
        self.busy = if kbps > r.busy_kbps { self.busy + TICK } else { Duration::ZERO };
        self.quiet = if self.busy_traffic(r) { Duration::ZERO } else { self.quiet + TICK };
    }
    pub fn busy_traffic(&self, r: &Rules) -> bool {
        self.busy >= r.busy_for
    }
    pub fn idle_traffic_timer(&self, r: &Rules) -> bool {
        self.quiet >= r.idle
    }
    /// Forget the busy streak (start judging afresh).
    pub fn clear_busy(&mut self) {
        self.busy = Duration::ZERO;
    }
}

/// While downloading, "yours" is the card total minus our own traffic, and
/// our packet overhead jitters with speed, so it can look like you. With the
/// download frozen, everything on the card IS yours: measure for busy_for and
/// decide for real.
fn confirm_busy(link: &mut dyn Link, r: &Rules, t: &mut Traffic) -> bool {
    t.clear_busy();
    let _ = link.user_kbps(); // fresh window, download frozen
    let mut waited = Duration::ZERO;
    while waited < r.busy_for {
        link.sleep(TICK);
        waited += TICK;
        t.observe(link.user_kbps(), r);
    }
    t.busy_traffic(r)
}

/// Wait until the network has been quiet for `idle`.
/// False if the wake's budget runs out first.
fn check_traffic(link: &mut dyn Link, r: &Rules, t: &mut Traffic, rep: &mut Report) -> bool {
    let start = link.elapsed();
    while !t.idle_traffic_timer(r) {
        if link.elapsed() >= r.max {
            rep.paused += link.elapsed() - start;
            return false;
        }
        link.sleep(TICK);
        t.observe(link.user_kbps(), r);
    }
    rep.paused += link.elapsed() - start;
    true
}

pub fn run(link: &mut dyn Link, pkgs: &[String], r: &Rules) -> Report {
    let mut rep = Report::default();
    let mut t = Traffic::default();
    let _ = link.user_kbps(); // start the measuring window

    // Once per wake: make sure you are not in the middle of something.
    if r.yield_to_traffic && !check_traffic(link, r, &mut t, &mut rep) {
        rep.time_up = true;
        return rep;
    }
    for pkg in pkgs {
        if link.elapsed() >= r.max {
            rep.time_up = true;
            return rep;
        }
        if !link.start(pkg) {
            rep.failed.push(pkg.clone());
            continue;
        }
        loop {
            match link.poll() {
                Poll::Done(true) => {
                    rep.finished.push(pkg.clone());
                    break;
                }
                Poll::Done(false) => {
                    rep.failed.push(pkg.clone());
                    break;
                }
                Poll::Running => {}
            }
            if link.elapsed() >= r.max {
                link.stop();
                rep.time_up = true;
                return rep;
            }
            link.sleep(TICK);
            t.observe(link.user_kbps(), r);
            if r.yield_to_traffic && t.busy_traffic(r) {
                // Looks like you need the network: freeze the download where
                // it is, then check with nothing of ours in the way.
                link.pause();
                if !confirm_busy(link, r, &mut t) {
                    rep.false_alarms += 1;
                    link.resume();
                    continue;
                }
                rep.yields += 1;
                let quiet = check_traffic(link, r, &mut t, &mut rep);
                link.resume();
                if !quiet {
                    link.stop();
                    rep.time_up = true;
                    return rep;
                }
            }
        }
    }
    rep
}

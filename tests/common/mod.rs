//! The fake laptop and harness for tests/simulation.rs.
//! See that file for what the simulation checks.
#![allow(dead_code)]

use chrono::{FixedOffset, TimeDelta, TimeZone};
use osm_update::config::{Config, DEFAULT_TOML};
use osm_update::download::Rules;
use osm_update::problem::{Problem, Res};
use osm_update::state::{CycleState, Phase};
use osm_update::update_cycle::{self, Lock, Machine, Pending, Piece, Post, Time};
use std::collections::HashSet;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const POWER_LOSS: &str = "SIMULATED POWER LOSS";

// ---------------------------------------------------------------- fake laptop

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Net {
    /// No connection at all.
    Down,
    /// KB/s: 2 packages per 30-minute piece.
    Slow,
    /// Gets 0-3 packages, then the connection drops mid-piece.
    Flaky,
    Fast,
}

pub struct Fake {
    pub dir: PathBuf,
    pub cfg: Config,
    pub now: Time,
    /// Pending updates relative to what is installed.
    pub mirror: Vec<Pending>,
    /// Finished package files in the pacman cache ("name-version").
    pub cache: HashSet<String>,
    pub net: Net,
    pub ac: bool,
    pub lock: Lock,
    pub news: Vec<(Time, Post)>,
    pub last_upgrade: Option<Time>,
    pub notes: Vec<(String, Time)>,
    pub calls: u64,
    /// Lose power when the system-call counter reaches this number.
    pub crash_at_call: Option<u64>,
    /// Lose power in the middle of the next install (pacman half done).
    pub crash_in_upgrade: bool,
    /// You are using the network heavily this hour (video call, big download).
    pub user_busy: bool,
    /// Published on the mirror right AFTER the next check (name, version):
    /// the race between checking and installing.
    pub release_after_check: Vec<(String, String)>,
    /// The list the last check returned.
    pub checked: Vec<Pending>,
    /// The fake machine's recovery path (console login, sudo, pacman).
    pub recovery: Vec<String>,
    pub installs: u32,
    pub manual_upgrades: u32,
    pub rng: Rng,
}

pub fn key(p: &Pending) -> String {
    format!("{}-{}", p.name, p.to)
}

impl Fake {
    pub fn new(seed: u64) -> Fake {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("osm-sim-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg: Config = toml::from_str(DEFAULT_TOML).unwrap();
        Fake {
            dir,
            cfg,
            now: FixedOffset::east_opt(3 * 3600).unwrap().with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap(),
            mirror: vec![],
            cache: HashSet::new(),
            net: Net::Fast,
            ac: true,
            lock: Lock::Free,
            news: vec![],
            last_upgrade: None,
            notes: vec![],
            calls: 0,
            crash_at_call: None,
            crash_in_upgrade: false,
            user_busy: false,
            release_after_check: vec![],
            checked: vec![],
            recovery: ["pam", "shadow", "sudo", "bash", "util-linux"].map(String::from).to_vec(),
            installs: 0,
            manual_upgrades: 0,
            rng: Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
        }
    }

    /// Every system call may be the one where the power goes out.
    pub fn tick(&mut self) {
        self.calls += 1;
        if self.crash_at_call == Some(self.calls) {
            self.crash_at_call = None;
            panic!("{POWER_LOSS}");
        }
    }

    pub fn release(&mut self, name: &str, ver: &str) {
        self.mirror.retain(|p| p.name != name);
        self.mirror.push(Pending { name: name.into(), from: "0-1".into(), to: ver.into() });
    }

    pub fn release_many(&mut self, n: usize, ver: &str) {
        for i in 0..n {
            self.release(&format!("pkg{i}"), ver);
        }
    }

    /// You, at the keyboard: clear an interrupted install and run pacman -Syu.
    pub fn user_upgrades_by_hand(&mut self) {
        self.lock = Lock::Free;
        self.mirror.clear();
        self.cache.clear();
        self.last_upgrade = Some(self.now);
        self.manual_upgrades += 1;
    }

    pub fn hour(&mut self) {
        self.now += TimeDelta::hours(1);
    }

    pub fn count(&self, title: &str) -> usize {
        self.notes.iter().filter(|(t, _)| t == title).count()
    }

    pub fn phase(&self) -> Phase {
        CycleState::load(&self.dir).phase
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn net_problem() -> Problem {
    Problem::new("network unreachable", "simulated outage", "wait")
}

impl Machine for Fake {
    fn now(&self) -> Time {
        self.now
    }
    fn state_dir(&self) -> &Path {
        &self.dir
    }
    fn lock(&mut self) -> Lock {
        self.tick();
        self.lock
    }
    fn pending(&mut self) -> Res<Vec<Pending>> {
        self.tick();
        if self.net == Net::Down {
            return Err(net_problem());
        }
        let checked = self.mirror.clone();
        self.checked = checked.clone();
        for (name, ver) in std::mem::take(&mut self.release_after_check) {
            self.release(&name, &ver);
        }
        Ok(checked)
    }
    fn free_gib(&mut self) -> Res<u64> {
        self.tick();
        Ok(50)
    }
    fn on_ac(&mut self) -> bool {
        self.tick();
        self.ac
    }
    fn downloaded(&mut self, pending: &[Pending]) -> usize {
        self.tick();
        pending.iter().filter(|p| self.cache.contains(&key(p))).count()
    }
    fn download_piece(&mut self, pending: &[Pending], rules: &Rules) -> Res<Piece> {
        self.tick();
        assert_eq!(
            rules.max,
            Duration::from_secs(self.cfg.max_minutes_per_run * 60),
            "INVARIANT: download piece not time-capped"
        );
        assert_eq!(pending, &self.checked[..], "INVARIANT: asked to download something other than the checked list");
        if self.user_busy && rules.yield_to_traffic {
            // The real loop (download.rs, tested separately) freezes while you
            // use the network; a whole busy hour means nothing gets downloaded.
            return Ok(Piece::TimeUp);
        }
        let capacity = match self.net {
            Net::Down => return Err(net_problem()),
            Net::Slow => 2,
            Net::Flaky => self.rng.range(0, 3) as usize,
            Net::Fast => usize::MAX,
        };
        let missing: Vec<String> = self.mirror.iter().map(key).filter(|k| !self.cache.contains(k)).collect();
        for k in missing.iter().take(capacity) {
            self.cache.insert(k.clone());
            self.tick(); // power can go out between two finished files
        }
        if self.net == Net::Flaky {
            return Err(net_problem());
        }
        Ok(if missing.len() <= capacity { Piece::Complete } else { Piece::TimeUp })
    }
    fn news_since(&mut self, since: Option<Time>) -> Res<Vec<Post>> {
        self.tick();
        if self.net == Net::Down {
            return Err(net_problem());
        }
        Ok(self.news.iter().filter(|(t, _)| since.is_none_or(|s| *t > s)).map(|(_, p)| p.clone()).collect())
    }
    fn last_full_upgrade(&mut self) -> Option<Time> {
        self.tick();
        self.last_upgrade
    }
    fn upgrade(&mut self) -> Res<()> {
        self.tick();
        // Contract: installs exactly the last checked list, nothing newer.
        // The rules, checked at the only moment they matter, on what is
        // actually being installed.
        let batch = self.checked.clone();
        assert_eq!(self.lock, Lock::Free, "INVARIANT: install started while pacman was locked");
        if self.cfg.require_ac {
            assert!(self.ac, "INVARIANT: install started on battery");
        }
        let missing = batch.iter().filter(|p| !self.cache.contains(&key(p))).count();
        assert_eq!(missing, 0, "INVARIANT: install started with {missing} package(s) not downloaded");
        let held: Vec<_> = batch.iter().filter(|p| self.cfg.held_by(&p.name).is_some()).map(|p| p.name.clone()).collect();
        assert!(held.is_empty(), "INVARIANT: protected package(s) installed unattended: {held:?}");
        let rescue: Vec<_> = batch.iter().filter(|p| self.recovery.contains(&p.name)).map(|p| p.name.clone()).collect();
        assert!(rescue.is_empty(), "INVARIANT: recovery-path package(s) installed unattended: {rescue:?}");
        let unread = self.news.iter().filter(|(t, _)| self.last_upgrade.is_none_or(|u| *t > u)).count();
        assert_eq!(unread, 0, "INVARIANT: installed with {unread} unread Arch news post(s)");

        // pacman -Su from the checked lists: every package is already in the
        // cache, so no network is needed.
        let install = |f: &mut Fake, pkgs: &[Pending]| {
            f.mirror.retain(|m| !pkgs.contains(m));
            for p in pkgs {
                f.cache.remove(&key(p));
            }
        };
        if self.crash_in_upgrade {
            // Power cut halfway through the transaction.
            self.crash_in_upgrade = false;
            self.lock = Lock::Stale;
            install(self, &batch[..batch.len() / 2]);
            panic!("{POWER_LOSS}");
        }
        install(self, &batch);
        self.installs += 1;
        self.last_upgrade = Some(self.now);
        Ok(())
    }
    fn pacnew_files(&mut self) -> Vec<String> {
        self.tick();
        vec![]
    }
    fn stale_programs(&mut self) -> Vec<String> {
        self.tick();
        vec![]
    }
    fn recovery_packages(&mut self) -> Vec<String> {
        self.tick();
        self.recovery.clone()
    }
    fn notify(&mut self, title: &str, _body: &str) {
        self.notes.push((title.to_string(), self.now));
    }
}

// ---------------------------------------------------------------- harness

pub struct Rng(u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn chance(&mut self, p: f64) -> bool {
        (self.next() % 1_000_000) as f64 / 1_000_000.0 < p
    }
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }
}

/// Keep the expected power-loss panics out of the test output.
pub fn quiet_power_loss_panics() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let default = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let msg =
                info.payload().downcast_ref::<String>().map(String::as_str).or(info.payload().downcast_ref::<&str>().copied());
            if !msg.is_some_and(|m| m.contains(POWER_LOSS)) {
                default(info);
            }
        }));
    });
}

/// One timer wake. Returns true if the power went out during it.
/// Any other panic (a broken INVARIANT) fails the test.
pub fn wake(f: &mut Fake) -> bool {
    quiet_power_loss_panics();
    let cfg = f.cfg.clone();
    match panic::catch_unwind(AssertUnwindSafe(|| update_cycle::wake(&cfg, f))) {
        Ok(_) => false,
        Err(e) => {
            let msg = e.downcast_ref::<String>().cloned().or(e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            if msg.contains(POWER_LOSS) { true } else { panic::resume_unwind(e) }
        }
    }
}

/// No notification may repeat within 24 hours.
pub fn assert_no_spam(f: &Fake) {
    for (i, (t1, at1)) in f.notes.iter().enumerate() {
        for (t2, at2) in &f.notes[i + 1..] {
            if t1 == t2 {
                assert!(*at2 - *at1 >= TimeDelta::hours(24), "SPAM: '{t1}' at {at1} and again at {at2}");
            }
        }
    }
}

/// Starts of consecutive cycles must be at least cycle_days apart.
pub struct Starts(pub Vec<String>);
impl Starts {
    pub fn observe(&mut self, f: &Fake) {
        if let Some(s) = CycleState::load(&f.dir).started
            && self.0.last() != Some(&s)
        {
            self.0.push(s);
        }
    }
    pub fn assert_spacing(&self, cycle_days: u64) {
        for w in self.0.windows(2) {
            let a = chrono::DateTime::parse_from_rfc3339(&w[0]).unwrap();
            let b = chrono::DateTime::parse_from_rfc3339(&w[1]).unwrap();
            assert!(b - a >= TimeDelta::days(cycle_days as i64), "CADENCE: cycle started {a}, next already {b}");
        }
    }
}

//! Harsh simulation of real update cycles (fake laptop: tests/common).
//!
//! A fake laptop (`Fake`) stands in for pacman, the network and the clock.
//! Time is simulated, so weeks run in milliseconds, but the state files are
//! real files in a temp directory, and a "power loss" is a panic at a random
//! system call that throws away everything the engine held in memory. The
//! next wake has to recover from disk alone, exactly as after a real shutdown.
//!
//! The fake checks the engine's rules at the moment of every install:
//!   - never install with pacman locked
//!   - never install on battery (require_ac)
//!   - never install unless EVERY pending package is downloaded
//!   - never install a batch containing a protected package
//!   - never install with Arch news newer than the last upgrade
//!
//! The scenarios check, from the outside:
//!   - a new cycle starts no sooner than cycle_days after the previous start
//!   - the same notification is never repeated within a day (no spam)
//!   - once conditions are good again, everything gets installed (liveness)

mod common;

use chrono::TimeDelta;
use common::*;
use osm_update::state::{CycleState, Phase};
use osm_update::update_cycle::{Lock, Post, TITLE_FAILED, TITLE_HELD, TITLE_INTERRUPTED, TITLE_STUCK, Time};

// ---------------------------------------------------------------- scenarios

#[test]
fn slow_internet_and_daily_shutdowns_still_finish() {
    // 60 packages at KB/s speed (2 per wake), laptop only on 19:00-22:00.
    let mut f = Fake::new(1);
    f.release_many(60, "2-1");
    f.net = Net::Slow;
    let mut starts = Starts(vec![]);
    for _ in 0..24 * 20 {
        if (19..22).contains(&f.now.format("%H").to_string().parse::<u32>().unwrap()) {
            wake(&mut f);
            starts.observe(&f);
        }
        f.hour();
        if f.installs > 0 {
            break;
        }
    }
    assert_eq!(f.installs, 1, "60 packages at 2 per wake, 3 wakes a day, should finish within 20 days");
    assert!(f.mirror.is_empty());
    assert!(f.notes.is_empty(), "nothing needed the user, so nothing may be shown: {:?}", f.notes);
    starts.assert_spacing(f.cfg.cycle_days);
}

#[test]
fn heavy_network_use_every_evening_still_updates_in_the_quiet_hours() {
    // Laptop on 18:00-24:00; you use the network heavily 18:00-22:00 every day.
    let mut f = Fake::new(11);
    f.release_many(30, "2-1");
    f.net = Net::Slow;
    for _ in 0..24 * 14 {
        let h: u32 = f.now.format("%H").to_string().parse().unwrap();
        if h >= 18 {
            f.user_busy = h < 22;
            wake(&mut f);
        }
        f.hour();
        if f.installs > 0 {
            break;
        }
    }
    assert_eq!(f.installs, 1, "uses only your quiet hours, but still finishes");
    assert!(f.notes.is_empty(), "progress every day, so no 'stuck' notice: {:?}", f.notes);
}

#[test]
fn always_busy_network_notifies_stuck_but_never_downloads() {
    let mut f = Fake::new(12);
    f.release_many(5, "2-1");
    f.user_busy = true;
    for _ in 0..24 * 4 {
        wake(&mut f);
        f.hour();
    }
    assert!(f.cache.is_empty(), "never downloads while you are using the network");
    assert_eq!(f.count(TITLE_STUCK), 1, "after 3 days you are told once why nothing moves");
    f.user_busy = false;
    wake(&mut f);
    assert_eq!(f.installs, 1);
}

#[test]
fn internet_down_for_days_notifies_stuck_once_then_recovers() {
    let mut f = Fake::new(2);
    f.release_many(20, "2-1");
    f.net = Net::Down;
    for _ in 0..24 * 5 {
        wake(&mut f);
        f.hour();
    }
    assert_eq!(f.count(TITLE_STUCK), 1, "5 days without internet: exactly one 'stuck' notification");
    assert_eq!(f.installs, 0);
    f.net = Net::Fast;
    for _ in 0..3 {
        wake(&mut f);
        f.hour();
    }
    assert_eq!(f.installs, 1, "back online: installs on the next wakes");
    assert_eq!(f.notes.len(), 1);
}

#[test]
fn protected_package_is_held_once_until_manual_upgrade() {
    let mut f = Fake::new(3);
    f.release_many(10, "2-1");
    f.release("linux", "7.4-1");
    for _ in 0..24 * 3 {
        wake(&mut f);
        f.hour();
    }
    assert_eq!(f.installs, 0, "a batch with the kernel must never install unattended");
    assert_eq!(f.count(TITLE_HELD), 1);
    assert_eq!(f.phase(), Phase::Held);
    f.user_upgrades_by_hand();
    f.hour();
    wake(&mut f);
    assert_eq!(f.phase(), Phase::Done, "your manual upgrade ends the held cycle");
}

#[test]
fn kernel_published_between_check_and_install_is_not_installed() {
    // 5 ordinary updates are checked; a new kernel lands on the mirror right
    // after the check, in the same wake that installs.
    let mut f = Fake::new(14);
    f.release_many(5, "2-1");
    f.release_after_check = vec![("linux".into(), "7.4-1".into())];
    wake(&mut f);
    assert_eq!(f.installs, 1, "the checked batch installs");
    assert!(f.mirror.iter().any(|p| p.name == "linux"), "the unchecked kernel is still pending, not installed");
    // Next cycle: now it is checked, and held for you.
    f.now += TimeDelta::days(7);
    wake(&mut f);
    assert_eq!(f.count(TITLE_HELD), 1);
    assert_eq!(f.installs, 1);
}

#[test]
fn recovery_path_package_is_never_installed_automatically() {
    // A batch with `shadow` (passwords) in it, like today's real updates.
    let mut f = Fake::new(15);
    f.release_many(5, "2-1");
    f.release("shadow", "4.19-1");
    for _ in 0..24 * 2 {
        wake(&mut f);
        f.hour();
    }
    assert_eq!(f.installs, 0, "a batch touching the console-login/sudo/pacman path waits for you");
    assert_eq!(f.count(TITLE_HELD), 1);
}

#[test]
fn arch_news_holds_the_batch() {
    let mut f = Fake::new(4);
    f.release_many(5, "2-1");
    f.news
        .push((f.now - TimeDelta::hours(2), Post { title: "manual intervention".into(), link: "x".into(), date: String::new() }));
    for _ in 0..10 {
        wake(&mut f);
        f.hour();
    }
    assert_eq!(f.installs, 0);
    assert_eq!(f.count(TITLE_HELD), 1);
}

#[test]
fn on_battery_downloads_but_never_installs() {
    let mut f = Fake::new(5);
    f.release_many(8, "2-1");
    f.ac = false;
    for _ in 0..24 {
        wake(&mut f);
        f.hour();
    }
    assert_eq!(f.cache.len(), 8, "download_on_battery = true: everything downloaded");
    assert_eq!(f.installs, 0);
    f.ac = true;
    wake(&mut f);
    assert_eq!(f.installs, 1, "plugged in: installs on the next wake");
}

#[test]
fn power_loss_mid_install_is_reported_once_and_never_retried_blindly() {
    let mut f = Fake::new(6);
    f.release_many(10, "2-1");
    f.crash_in_upgrade = true;
    let mut crashed = false;
    for _ in 0..5 {
        crashed |= wake(&mut f);
        f.hour();
    }
    assert!(crashed, "the install should have been cut off");
    assert_eq!(f.lock, Lock::Stale);
    for _ in 0..48 {
        wake(&mut f); // upgrade() itself asserts the lock is free, so a blind retry would fail here
        f.hour();
    }
    assert_eq!(f.count(TITLE_INTERRUPTED), 1, "one notification, not one per hour");
    assert_eq!(f.installs, 0);
    f.user_upgrades_by_hand();
    wake(&mut f);
    assert_eq!(f.phase(), Phase::Done);
}

#[test]
fn second_interruption_after_lock_cleared_is_reported_again() {
    // You only remove the stale lock (no upgrade), then the power fails
    // during the next install too: that second interruption must be reported.
    let mut f = Fake::new(10);
    f.release_many(10, "2-1");
    f.crash_in_upgrade = true;
    for _ in 0..3 {
        wake(&mut f);
        f.hour();
    }
    assert_eq!(f.count(TITLE_INTERRUPTED), 1);
    f.lock = Lock::Free; // sudo rm /var/lib/pacman/db.lck, nothing else
    f.crash_in_upgrade = true;
    for _ in 0..6 {
        wake(&mut f);
        f.hour();
    }
    assert_eq!(f.lock, Lock::Stale, "second install should also have been cut off");
    assert_eq!(f.count(TITLE_INTERRUPTED), 2, "each interruption gets its own notification");
}

#[test]
fn power_loss_at_every_possible_point_of_a_cycle() {
    // Run the same cycle once per possible crash position: the power goes out
    // at system call 1, then 2, then 3 ... until a cycle completes untouched.
    for crash_at in 1..200 {
        let mut f = Fake::new(100 + crash_at);
        f.release_many(6, "2-1");
        f.net = Net::Slow;
        f.crash_at_call = Some(crash_at);
        let mut crashed_any = false;
        for _ in 0..24 * 3 {
            crashed_any |= wake(&mut f);
            f.hour();
            if f.installs > 0 {
                break;
            }
        }
        assert_eq!(f.installs, 1, "crash at call {crash_at}: the cycle must still complete");
        assert!(f.mirror.is_empty());
        assert_no_spam(&f);
        if !crashed_any {
            return; // the crash point is now past the whole cycle: every point covered
        }
    }
    panic!("never reached a crash-free run; cycle uses more than 200 calls");
}

#[test]
fn next_cycle_waits_for_cycle_days_after_last_start() {
    let mut f = Fake::new(7);
    let mut starts = Starts(vec![]);
    for day in 0..60 {
        f.release(&format!("daily{}", day % 5), &format!("{day}-1"));
        for h in 0..24 {
            if h == 20 {
                wake(&mut f);
                starts.observe(&f);
            }
            f.hour();
        }
    }
    starts.assert_spacing(f.cfg.cycle_days);
    assert!(starts.0.len() >= 8, "60 days should hold at least 8 weekly cycles, saw {}", starts.0.len());
}

#[test]
fn laptop_off_for_two_weeks_starts_right_after_boot() {
    let mut f = Fake::new(8);
    f.release_many(3, "2-1");
    wake(&mut f);
    assert_eq!(f.installs, 1);
    f.release_many(3, "3-1");
    f.now += TimeDelta::days(14); // off for two weeks
    wake(&mut f);
    assert_eq!(f.installs, 2, "first wake after a long break starts and finishes the overdue cycle");
}

#[test]
fn corrupt_or_half_written_state_files_are_safe() {
    let mut f = Fake::new(9);
    f.release_many(3, "2-1");
    std::fs::create_dir_all(&f.dir).unwrap();
    std::fs::write(f.dir.join("cycle.json"), b"{\"phase\": \"downl").unwrap(); // torn write
    std::fs::write(f.dir.join("cycle.json.tmp"), b"\x00\x01garbage").unwrap();
    wake(&mut f);
    assert_eq!(f.installs, 1, "unreadable state falls back to a fresh cycle, which is safe");
}

#[test]
fn harsh_random_chaos() {
    // 100 random laptops, 45 days of chaos each, then 14 calm days.
    for seed in 1..=100u64 {
        let mut f = Fake::new(seed);
        let mut starts = Starts(vec![]);
        let mut on = true;
        let mut on_hours_left = 0u64;
        let mut user_acts_at: Option<Time> = None;
        let mut seen_notes = 0;

        for hour in 0..24 * (45 + 14) {
            let calm = hour >= 24 * 45;
            if hour % 24 == 0 && !calm {
                if f.rng.chance(0.4) {
                    let n = f.rng.range(0, 30);
                    let held = f.rng.chance(0.05);
                    let name = if held { "mesa".to_string() } else { format!("pkg{n}") };
                    let ver = format!("{}-1", hour / 24);
                    f.release(&name, &ver);
                }
                if f.rng.chance(0.02) {
                    let t = f.now;
                    f.news.push((t, Post { title: "news".into(), link: format!("n{hour}"), date: String::new() }));
                }
            }
            // Laptop on/off: sessions of 1-10 h, breaks of 1-60 h.
            if calm {
                on = true;
            } else if on_hours_left == 0 {
                on = !on;
                on_hours_left = if on { f.rng.range(1, 10) } else { f.rng.range(1, 60) };
            }
            on_hours_left = on_hours_left.saturating_sub(1);

            f.user_busy = !calm && f.rng.chance(0.3);
            if calm {
                f.net = Net::Fast;
                f.ac = true;
            } else if f.rng.chance(0.3) {
                f.net = [Net::Down, Net::Slow, Net::Flaky, Net::Fast][f.rng.range(0, 3) as usize];
                f.ac = f.rng.chance(0.7);
            }

            if on {
                // Something gets published between this wake's check and its install.
                if !calm && f.rng.chance(0.05) {
                    let held = f.rng.chance(0.5);
                    let name = if held { "linux".to_string() } else { format!("late{}", f.rng.range(0, 9)) };
                    f.release_after_check = vec![(name, format!("{hour}-1"))];
                }
                if !calm && f.rng.chance(0.15) {
                    let at = f.calls + f.rng.range(1, 12);
                    f.crash_at_call = Some(at);
                }
                if !calm && f.rng.chance(0.1) {
                    f.crash_in_upgrade = true;
                }
                wake(&mut f);
                f.crash_at_call = None;
                starts.observe(&f);

                // You react to anything that needs you, within a day.
                for (t, _) in &f.notes[seen_notes..] {
                    if [TITLE_HELD, TITLE_FAILED, TITLE_INTERRUPTED].contains(&t.as_str()) && user_acts_at.is_none() {
                        user_acts_at = Some(f.now + TimeDelta::hours(f.rng.range(1, 24) as i64));
                    }
                }
                seen_notes = f.notes.len();
                if user_acts_at.is_some_and(|t| f.now >= t) {
                    f.crash_in_upgrade = false;
                    f.user_upgrades_by_hand();
                    user_acts_at = None;
                }
            }
            f.hour();
        }

        assert_no_spam(&f);
        starts.assert_spacing(f.cfg.cycle_days);
        assert_eq!(
            f.lock,
            Lock::Free,
            "seed {seed}: pacman left locked after the calm period. notes: {:?} cycle: {:?}",
            f.notes,
            CycleState::load(&f.dir)
        );
        assert!(f.mirror.is_empty(), "seed {seed}: {} update(s) never installed after 14 calm days", f.mirror.len());
        assert!(f.installs + f.manual_upgrades > 0, "seed {seed}: nothing was ever installed");
    }
}

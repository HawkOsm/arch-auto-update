//! The download loop against a fake network with virtual time:
//! does it really step aside for your traffic?

use osm_update::download::*;
use std::time::Duration;

/// Fake network with virtual time. `user` gives your traffic (KB/s) at a
/// given second; packages take `secs_per_pkg` of unpaused download time.
/// `own_noise` is the real meter's flaw: while the download runs, part of its
/// own packet overhead is miscounted as yours (KB/s; 0 = perfect meter).
struct FakeLink {
    t: Duration,
    user: Box<dyn Fn(u64) -> f64>,
    secs_per_pkg: u64,
    running: Option<(String, u64)>, // package, seconds downloaded so far
    paused: bool,
    window_start: Duration,
    /// Invariant: whenever you were busy for long, were we paused?
    busy_while_downloading: u64,
    stops: u32,
    own_noise: f64,
    noise_acc: f64,
}

impl FakeLink {
    fn new(secs_per_pkg: u64, user: impl Fn(u64) -> f64 + 'static) -> Self {
        FakeLink {
            t: Duration::ZERO,
            user: Box::new(user),
            secs_per_pkg,
            running: None,
            paused: false,
            window_start: Duration::ZERO,
            busy_while_downloading: 0,
            stops: 0,
            own_noise: 0.0,
            noise_acc: 0.0,
        }
    }
}

impl Link for FakeLink {
    fn elapsed(&self) -> Duration {
        self.t
    }
    fn sleep(&mut self, d: Duration) {
        for _ in 0..d.as_secs() {
            let sec = self.t.as_secs();
            if let Some((_, done)) = &mut self.running
                && !self.paused
            {
                *done += 1;
                self.noise_acc += self.own_noise;
                if (self.user)(sec) > 250.0 {
                    self.busy_while_downloading += 1;
                }
            }
            self.t += Duration::from_secs(1);
        }
    }
    fn user_kbps(&mut self) -> f64 {
        let (a, b) = (self.window_start.as_secs(), self.t.as_secs());
        self.window_start = self.t;
        let noise = std::mem::take(&mut self.noise_acc);
        if b <= a {
            return (self.user)(a);
        }
        ((a..b).map(|s| (self.user)(s)).sum::<f64>() + noise) / (b - a) as f64
    }
    fn start(&mut self, pkg: &str) -> bool {
        self.running = Some((pkg.to_string(), 0));
        true
    }
    fn poll(&mut self) -> Poll {
        match &self.running {
            Some((_, done)) if *done >= self.secs_per_pkg => {
                self.running = None;
                Poll::Done(true)
            }
            _ => Poll::Running,
        }
    }
    fn pause(&mut self) {
        self.paused = true;
    }
    fn resume(&mut self) {
        self.paused = false;
    }
    fn stop(&mut self) {
        self.running = None;
        self.stops += 1;
    }
}

fn rules() -> Rules {
    Rules {
        max: Duration::from_secs(30 * 60),
        yield_to_traffic: true,
        busy_kbps: 250.0,
        busy_for: Duration::from_secs(6),
        idle: Duration::from_secs(60),
    }
}

fn pkgs(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("p{i}")).collect()
}

#[test]
fn quiet_network_downloads_everything() {
    let mut l = FakeLink::new(30, |_| 5.0);
    let rep = run(&mut l, &pkgs(10), &rules());
    assert_eq!(rep.finished.len(), 10);
    assert_eq!(rep.yields, 0);
    assert!(!rep.time_up);
    // One 60 s quiet check per wake, not one per package.
    assert!(l.elapsed() <= Duration::from_secs(60 + 10 * 32), "took {:?}", l.elapsed());
}

#[test]
fn steps_aside_while_you_use_the_network_and_continues_after() {
    // You stream/download from minute 2 to minute 10 (downloads already running).
    let mut l = FakeLink::new(60, |s| if (120..600).contains(&s) { 2000.0 } else { 5.0 });
    let rep = run(&mut l, &pkgs(8), &rules());
    assert_eq!(rep.finished.len(), 8, "everything still finishes after you stop");
    assert!(rep.yields >= 1);
    // Allowed overlap: busy_for (6 s) + one tick per yield, nothing more.
    assert!(l.busy_while_downloading <= 8 * rep.yields as u64, "downloaded {} s while you were busy", l.busy_while_downloading);
}

#[test]
fn short_blips_do_not_pause() {
    // 2-second spikes every minute (a page load): below busy_for.
    let mut l = FakeLink::new(30, |s| if s % 60 < 2 { 3000.0 } else { 5.0 });
    let rep = run(&mut l, &pkgs(5), &rules());
    assert_eq!(rep.finished.len(), 5);
    assert_eq!(rep.yields, 0, "blips shorter than busy_for must be ignored");
}

#[test]
fn busy_the_whole_wake_downloads_nothing_and_stops_on_time() {
    let mut l = FakeLink::new(30, |_| 5000.0);
    let rep = run(&mut l, &pkgs(5), &rules());
    assert!(rep.finished.is_empty());
    assert!(rep.time_up);
    assert_eq!(l.busy_while_downloading, 0, "never downloads while you are busy");
    assert!(l.elapsed() <= rules().max + TICK, "respects the wake budget");
}

#[test]
fn busy_until_budget_ends_mid_package_stops_cleanly() {
    let mut l = FakeLink::new(600, |s| if s > 100 { 5000.0 } else { 5.0 });
    let rep = run(&mut l, &pkgs(3), &rules());
    assert!(rep.time_up);
    assert_eq!(l.stops, 1, "the frozen package is stopped when the budget ends");
    assert!(l.running.is_none());
}

#[test]
fn courtesy_off_ignores_traffic() {
    let mut l = FakeLink::new(30, |_| 5000.0);
    let r = Rules { yield_to_traffic: false, ..rules() };
    let rep = run(&mut l, &pkgs(4), &r);
    assert_eq!(rep.finished.len(), 4);
    assert_eq!(rep.yields, 0);
}

#[test]
fn own_overhead_looking_like_you_is_a_false_alarm_not_a_pause() {
    // Measured live: at 3.5 MB/s the miscounted overhead reached 249 KB/s.
    // Here it is 300 KB/s, above the threshold, all the time.
    let mut l = FakeLink::new(60, |_| 5.0);
    l.own_noise = 300.0;
    let rep = run(&mut l, &pkgs(5), &rules());
    assert_eq!(rep.finished.len(), 5, "still finishes");
    assert_eq!(rep.yields, 0, "never gives way to its own overhead");
    assert!(rep.false_alarms > 0, "it did suspect, and checked");
    // Each false alarm costs one 6 s freeze, not a 60 s quiet wait.
    let budget = 60 + 5 * 60 + (rep.false_alarms as u64) * (6 + 6 + 2);
    assert!(l.elapsed().as_secs() <= budget, "took {:?}, budget {budget} s", l.elapsed());
}

#[test]
fn you_are_still_detected_through_the_overhead() {
    // Same noisy meter, and you really start a big download at minute 3.
    let mut l = FakeLink::new(60, |s| if (180..500).contains(&s) { 2000.0 } else { 5.0 });
    l.own_noise = 300.0;
    let rep = run(&mut l, &pkgs(8), &rules());
    assert_eq!(rep.finished.len(), 8);
    assert!(rep.yields >= 1, "your real traffic is confirmed while frozen");
    assert!(l.busy_while_downloading <= 16, "downloaded {} s while you were busy", l.busy_while_downloading);
}

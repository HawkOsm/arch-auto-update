//! The download loop's `Link`, for real: network-card byte counters, and
//! pacman processes that can be frozen, woken and stopped as a whole tree.

use super::CACHE;
use super::netlink;
use crate::download::{self, Poll};
use std::collections::HashMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// A package call running in its own process group, so pausing or stopping
/// reaches pacman's helper processes too.
pub struct Proc {
    child: std::process::Child,
}

impl Proc {
    pub fn spawn(cmd: &mut Command) -> std::io::Result<Proc> {
        Ok(Proc { child: cmd.process_group(0).spawn()? })
    }
    fn signal(&self, sig: &str) {
        let _ = Command::new("kill").args([sig, "--", &format!("-{}", self.child.id())]).status();
    }
    pub fn pause(&self) {
        self.signal("-STOP");
    }
    pub fn resume(&self) {
        self.signal("-CONT");
    }
    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }
    /// Stop gently; a frozen process is woken so it can act on the signal.
    pub fn stop(mut self) {
        self.signal("-TERM");
        self.signal("-CONT");
        let _ = self.child.wait();
    }
    pub fn id(&self) -> u32 {
        self.child.id()
    }
}

/// Bytes moved by physical network cards (Wi-Fi, Ethernet). Docker bridges,
/// loopback and VPN tunnels are skipped: their traffic is either local or
/// already counted on the physical card.
fn nic_bytes() -> u64 {
    let Ok(dir) = std::fs::read_dir("/sys/class/net") else { return 0 };
    dir.flatten()
        .filter(|e| e.path().join("device").exists())
        .map(|e| {
            let read = |f: &str| {
                std::fs::read_to_string(e.path().join("statistics").join(f)).ok().and_then(|s| s.trim().parse::<u64>().ok())
            };
            read("rx_bytes").unwrap_or(0) + read("tx_bytes").unwrap_or(0)
        })
        .sum()
}

/// Bytes currently in the pacman cache, including pacman's temporary
/// download folders. Only used as a fallback estimate of our own traffic
/// when netlink is unavailable.
fn cache_bytes() -> u64 {
    fn walk(p: &Path, depth: u8) -> u64 {
        let Ok(dir) = std::fs::read_dir(p) else { return 0 };
        dir.flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() && depth > 0 => walk(&e.path(), depth - 1),
                Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => 0,
            })
            .sum()
    }
    walk(Path::new(CACHE), 1)
}

/// What our own download moved, exactly: the growth of the TCP connections
/// held by our pacman process group (netlink sock_diag). Connections that
/// close between two checks lose their last moment, so this can only
/// undercount ours, which makes the meter yield a little earlier, never later.
#[derive(Default)]
struct Ours {
    /// inode -> bytes seen at the previous check
    seen: HashMap<u64, u64>,
    /// Set once netlink has failed: fall back to cache growth from here on.
    fallback_cache: Option<u64>,
}

impl Ours {
    fn bytes_since_last(&mut self, pgid: Option<u32>) -> u64 {
        if let Some(prev) = self.fallback_cache {
            let now = cache_bytes();
            self.fallback_cache = Some(now);
            return now.saturating_sub(prev);
        }
        match netlink::tcp_bytes() {
            Ok(all) => {
                let mut now = HashMap::new();
                let mut moved = 0;
                for inode in pgid.map(netlink::inodes_of_group).unwrap_or_default() {
                    if let Some(&b) = all.get(&inode) {
                        moved += b.saturating_sub(self.seen.get(&inode).copied().unwrap_or(0));
                        now.insert(inode, b);
                    }
                }
                self.seen = now; // closed connections drop out
                moved
            }
            Err(e) => {
                eprintln!(
                    "note: netlink socket statistics unavailable ({e}); estimating the download's own traffic from cache growth"
                );
                self.fallback_cache = Some(cache_bytes());
                0
            }
        }
    }
}

pub struct RealLink {
    t0: Instant,
    last: Instant,
    nic: u64,
    ours: Ours,
    proc: Option<Proc>,
    db: PathBuf,
    conf: Option<PathBuf>,
}

impl RealLink {
    pub fn new(db: PathBuf, conf: Option<PathBuf>) -> Self {
        let now = Instant::now();
        RealLink { t0: now, last: now, nic: nic_bytes(), ours: Ours::default(), proc: None, db, conf }
    }
}

impl download::Link for RealLink {
    fn elapsed(&self) -> Duration {
        self.t0.elapsed()
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
    fn user_kbps(&mut self) -> f64 {
        let (nic, now) = (nic_bytes(), Instant::now());
        let dt = now.duration_since(self.last).as_secs_f64().max(0.001);
        let pgid = self.proc.as_ref().map(Proc::id);
        // TCP counts payload; the card also carries packet headers and ACKs.
        // Measured on this laptop's Wi-Fi: 7-11% more. Remaining jitter is
        // handled by download.rs freezing the download to confirm.
        let ours = self.ours.bytes_since_last(pgid) * 110 / 100;
        let yours = nic.saturating_sub(self.nic).saturating_sub(ours);
        (self.nic, self.last) = (nic, now);
        yours as f64 / 1024.0 / dt
    }
    fn start(&mut self, pkg: &str) -> bool {
        let mut cmd = Command::new("pacman");
        if let Some(c) = &self.conf {
            cmd.arg("--config").arg(c);
        }
        cmd.args(["-Sw", "--noconfirm", "--logfile", "/dev/null", "--dbpath"]).arg(&self.db).arg(pkg);
        cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
        match Proc::spawn(&mut cmd) {
            Ok(p) => {
                self.proc = Some(p);
                true
            }
            Err(e) => {
                eprintln!("could not start pacman for {pkg}: {e}");
                false
            }
        }
    }
    fn poll(&mut self) -> Poll {
        let Some(p) = &mut self.proc else { return Poll::Done(false) };
        match p.try_wait() {
            Ok(None) => Poll::Running,
            Ok(Some(st)) => {
                self.proc = None;
                Poll::Done(st.success())
            }
            Err(_) => {
                self.proc = None;
                Poll::Done(false)
            }
        }
    }
    fn pause(&mut self) {
        if let Some(p) = &self.proc {
            p.pause();
        }
    }
    fn resume(&mut self) {
        if let Some(p) = &self.proc {
            p.resume();
        }
    }
    fn stop(&mut self) {
        if let Some(p) = self.proc.take() {
            p.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(pid: u32) -> char {
        let st = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        st.rsplit(')').next().and_then(|r| r.trim().chars().next()).unwrap_or('?')
    }

    fn children(pid: u32) -> Vec<u32> {
        std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|s| s.parse().ok())
            .collect()
    }

    #[test]
    fn freeze_unfreeze_and_stop_reach_the_whole_process_tree() {
        // A shell with a child, like pacman with its download helper.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 37 & sleep 37; wait"]);
        let p = Proc::spawn(&mut cmd).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let kids = children(p.id());
        assert!(!kids.is_empty(), "test setup: shell should have children");

        p.pause();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(state(p.id()), 'T', "parent frozen");
        for k in &kids {
            assert_eq!(state(*k), 'T', "child {k} frozen too");
        }

        p.resume();
        std::thread::sleep(Duration::from_millis(200));
        assert_ne!(state(p.id()), 'T', "parent running again");

        p.pause(); // stop must work even on a frozen tree
        let t = Instant::now();
        p.stop();
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(200));
        for k in &kids {
            assert!(!Path::new(&format!("/proc/{k}")).exists() || state(*k) == 'Z', "child {k} left running");
        }
    }

    /// Live check against the real network (manual: needs internet and an
    /// otherwise idle connection):
    ///   cargo test --lib live_download_is_counted_as_ours -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_download_is_counted_as_ours() {
        let conf = std::fs::read_to_string("/etc/pacman.d/mirrorlist").unwrap();
        let mirror =
            conf.lines().find_map(|l| l.strip_prefix("Server = ")).unwrap().replace("$repo", "extra").replace("$arch", "x86_64");
        let mut cmd = Command::new("curl");
        let rate = std::env::var("OSM_LIVE_RATE").unwrap_or_else(|_| "300K".into());
        cmd.args([
            "-s",
            "--limit-rate",
            &rate,
            "-o",
            "/dev/null",
            &std::env::var("OSM_LIVE_URL").unwrap_or(format!("{mirror}/extra.db")),
        ])
        .stdin(std::process::Stdio::null());
        let p = Proc::spawn(&mut cmd).unwrap();
        let mut ours = Ours::default();
        let (mut nic0, mut total_ours, mut total_nic) = (nic_bytes(), 0u64, 0u64);
        ours.bytes_since_last(Some(p.id()));
        for i in 1..=5 {
            std::thread::sleep(Duration::from_secs(2));
            let (o, n) = (ours.bytes_since_last(Some(p.id())), nic_bytes());
            let nd = n - nic0;
            nic0 = n;
            println!(
                "{:>2}s  ours {:>4} KB/s   card {:>4} KB/s   yours {:>4} KB/s",
                i * 2,
                o / 2048,
                nd / 2048,
                nd.saturating_sub(o * 110 / 100) / 2048
            );
            total_ours += o;
            total_nic += nd;
        }
        p.stop();
        println!(
            "total: ours {} KB, card {} KB, ours/card = {:.2}",
            total_ours / 1024,
            total_nic / 1024,
            total_ours as f64 / total_nic as f64
        );
        assert!(total_ours > 500 * 1024, "the download should have moved >500 KB");
        assert!(total_ours as f64 / total_nic as f64 > 0.8, "nearly all card traffic should be identified as ours");
    }
}

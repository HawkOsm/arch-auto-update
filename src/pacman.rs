//! Talking to pacman: pending updates (via checkupdates' private database),
//! pre-downloading, and the full upgrade.

use crate::problem::{Problem, Res};
use std::path::Path;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, serde::Serialize)]
pub struct Pending {
    pub name: String,
    pub from: String,
    pub to: String,
}

pub const LOCK: &str = "/var/lib/pacman/db.lck";

pub enum Lock {
    Free,
    /// pacman or yay is running right now.
    Busy,
    /// Lock file exists but no pacman runs: a transaction was interrupted
    /// (power cut, crash). The system may be half-upgraded.
    Stale,
}

pub fn lock() -> Lock {
    if !Path::new(LOCK).exists() {
        return Lock::Free;
    }
    let running = Command::new("pgrep").args(["-x", "pacman|yay|paru"]).output().map(|o| o.status.success()).unwrap_or(true);
    if running { Lock::Busy } else { Lock::Stale }
}

pub fn busy() -> Problem {
    Problem::new(
        "pacman is busy right now",
        "another pacman/yay is running (maybe you are updating by hand)",
        "nothing to do: the next wake tries again",
    )
}

pub fn stale() -> Problem {
    Problem::new(
        "an earlier package install was interrupted",
        format!("{LOCK} exists but no pacman is running: a transaction was cut off (power loss or crash), so some packages may be half-upgraded"),
        "finish it by hand: sudo rm /var/lib/pacman/db.lck && sudo pacman -Syu   (if programs fail to start afterwards, see computer-check/fixes/rescue-notes.md)",
    )
}

fn need_checkupdates() -> Res<()> {
    if !Path::new("/usr/bin/checkupdates").exists() {
        return Err(Problem::new(
            "checkupdates is not installed",
            "osm-update uses it to list updates without syncing your real package database (which would risk a partial upgrade)",
            "install it with your next full upgrade: sudo pacman -Syu pacman-contrib",
        ));
    }
    Ok(())
}

/// Pending repo updates. Never touches the real sync database.
pub fn pending() -> Res<Vec<Pending>> {
    need_checkupdates()?;
    let out = Command::new("checkupdates").output().map_err(|e| {
        Problem::new("could not start checkupdates", e.to_string(), "check that /usr/bin/checkupdates is executable")
    })?;
    match out.status.code() {
        Some(2) => return Ok(vec![]), // documented: no updates
        Some(0) => {}
        _ => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(Problem::new(
                "could not check for updates",
                if err.is_empty() { "checkupdates failed without a message".into() } else { err },
                "usually no network or the mirrors are down. Check: ping -c 3 archlinux.org; if mirrors are stale refresh them (fixes/apply-root-fixes.sh step 4)",
            ));
        }
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text
        .lines()
        .filter_map(|l| {
            // format: "name oldver -> newver"
            let mut it = l.split_whitespace();
            let (name, from, arrow, to) = (it.next()?, it.next()?, it.next()?, it.next()?);
            (arrow == "->").then(|| Pending { name: name.into(), from: from.into(), to: to.into() })
        })
        .collect())
}

pub const CACHE: &str = "/var/cache/pacman/pkg";

/// How a download piece ended.
pub enum Piece {
    /// Every pending package is in the cache.
    Complete,
    /// Hit max_minutes_per_run; the rest continues on the next wake.
    TimeUp,
}

/// Download pending updates into the pacman cache, for at most `max`.
/// Safe at any moment: it never syncs the real database or installs
/// anything. Finished packages stay in the cache; if the laptop shuts down or
/// the connection drops, the next wake simply continues with what is missing.
pub fn download_piece(max: Duration) -> Res<Piece> {
    need_checkupdates()?;
    let mut cmd = Command::new("checkupdates");
    cmd.arg("-d");
    match run_capped(&mut cmd, max) {
        Err(e) => Err(Problem::new("could not run checkupdates -d", e.to_string(), "check that /usr/bin/checkupdates is executable; the next wake retries")),
        Ok(None) => Ok(Piece::TimeUp),
        Ok(Some(st)) => match st.code() {
            Some(0) | Some(2) => Ok(Piece::Complete),
            c => Err(Problem::new(
                "downloading updates failed on this wake",
                format!("checkupdates -d exited with {c:?} (lines above). Usually the connection dropped or a mirror timed out"),
                "nothing to do: packages already downloaded are kept and the next wake (within an hour) continues. \
                 If it keeps failing for days you will get one notification",
            )),
        },
    }
}

/// Run `cmd` in its own process group for at most `max`. Returns its exit
/// status, or None if time ran out (then the whole group, pacman included,
/// is stopped with SIGTERM so it can leave finished files in place).
fn run_capped(cmd: &mut Command, max: Duration) -> std::io::Result<Option<std::process::ExitStatus>> {
    let mut child = cmd.process_group(0).spawn()?;
    let deadline = Instant::now() + max;
    loop {
        if let Some(st) = child.try_wait()? {
            return Ok(Some(st));
        }
        if Instant::now() >= deadline {
            let _ = Command::new("kill").args(["-TERM", &format!("-{}", child.id())]).status();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// How many pending updates already have their package file in the cache.
pub fn downloaded(pending: &[Pending]) -> usize {
    downloaded_in(Path::new(CACHE), pending)
}

fn downloaded_in(dir: &Path, pending: &[Pending]) -> usize {
    let files: Vec<String> = std::fs::read_dir(dir)
        .map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    pending
        .iter()
        .filter(|p| {
            let prefix = format!("{}-{}-", p.name, p.to);
            files.iter().any(|f| f.starts_with(&prefix) && (f.ends_with(".pkg.tar.zst") || f.ends_with(".pkg.tar.xz")))
        })
        .count()
}

/// Full system upgrade. The only way packages are ever installed.
/// Runs under a systemd "block" inhibitor: closing the lid, the power key or
/// a normal shutdown waits until pacman is done (a few minutes, since
/// everything is already downloaded). Only holding the power button or
/// pulling the battery can still interrupt it.
pub fn upgrade() -> Res<()> {
    match lock() {
        Lock::Free => {}
        Lock::Busy => return Err(busy()),
        Lock::Stale => return Err(stale()),
    }
    let mut cmd = if Path::new("/usr/bin/systemd-inhibit").exists() {
        let mut c = Command::new("systemd-inhibit");
        c.args([
            "--what=shutdown:sleep:idle:handle-lid-switch:handle-power-key:handle-suspend-key",
            "--who=osm-update",
            "--why=Installing system updates, please wait a few minutes",
            "--mode=block",
            "pacman",
        ]);
        c
    } else {
        Command::new("pacman")
    };
    let st = cmd.args(["-Syu", "--noconfirm"]).status().map_err(|e| {
        Problem::new("could not start pacman", e.to_string(), "is /usr/bin/pacman present and are you root?")
    })?;
    if st.success() {
        return Ok(());
    }
    Err(Problem::new(
        "the system upgrade did not finish",
        format!(
            "pacman exited with {:?}. With --noconfirm pacman answers 'no' to anything risky \
             (removing a conflicting package, importing a key), so it stopped before changing anything",
            st.code()
        ),
        "run it yourself to see and answer the question: sudo pacman -Syu",
    ))
}

/// Timestamp text of the last completed full upgrade, from pacman.log.
pub fn last_full_upgrade() -> Option<chrono::DateTime<chrono::FixedOffset>> {
    let log = std::fs::read_to_string("/var/log/pacman.log").ok()?;
    let mut last = None;
    let mut in_upgrade = None;
    for line in log.lines() {
        if line.contains("[PACMAN] starting full system upgrade") {
            in_upgrade = line.get(1..25).map(str::to_string);
        } else if line.contains("[ALPM] transaction completed") {
            if let Some(ts) = in_upgrade.take() {
                last = Some(ts);
            }
        }
    }
    chrono::DateTime::parse_from_str(&last?, "%Y-%m-%dT%H:%M:%S%z").ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_only_finished_files_of_the_new_version() {
        let dir = std::env::temp_dir().join(format!("osm-update-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in [
            "discord-1:1.0.171-2-x86_64.pkg.tar.zst",       // new version, done
            "discord-1:1.0.168-1-x86_64.pkg.tar.zst",       // old version: not counted for 'to'
            "ffmpeg-2:9.1-2-x86_64.pkg.tar.zst.part",       // half-downloaded: not counted
            "linux-7.3.6.arch1-1-x86_64.pkg.tar.zst.sig",   // signature only: not counted
        ] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let p = |n: &str, to: &str| Pending { name: n.into(), from: String::new(), to: to.into() };
        let pending = vec![p("discord", "1:1.0.171-2"), p("ffmpeg", "2:9.1-2"), p("linux", "7.3.6.arch1-1")];
        assert_eq!(downloaded_in(&dir, &pending), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn time_cap_stops_the_whole_process_group() {
        // A shell that starts a grandchild, like checkupdates starting pacman.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & sleep 30; wait"]);
        let t = Instant::now();
        assert!(run_capped(&mut cmd, Duration::from_millis(500)).unwrap().is_none());
        assert!(t.elapsed() < Duration::from_secs(5));
        // finished commands report their status
        let mut ok = Command::new("true");
        assert!(run_capped(&mut ok, Duration::from_secs(5)).unwrap().unwrap().success());
    }
}

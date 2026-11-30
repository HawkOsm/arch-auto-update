//! Talking to pacman: pending updates (via checkupdates' private database),
//! per-package downloads (our own sync database), the lock, and the upgrade.

use super::CACHE;
use super::link::RealLink;
use crate::download;
use crate::problem::{Problem, Res};
use crate::update_cycle::{Lock, Pending, Piece};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const LOCK: &str = "/var/lib/pacman/db.lck";

pub fn lock() -> Lock {
    if !Path::new(LOCK).exists() {
        return Lock::Free;
    }
    let running = Command::new("pgrep").args(["-x", "pacman|yay|paru"]).output().map(|o| o.status.success()).unwrap_or(true);
    if running { Lock::Busy } else { Lock::Stale }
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

/// Pending updates for the PREVIEW (works as any user): checkupdates with its
/// own throw-away lists. The root wake uses `pending_pinned()` instead.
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
    Ok(parse_updates(&String::from_utf8_lossy(&out.stdout)))
}

/// Pending updates for the ROOT wake, pinned: refresh OUR private package
/// lists once, then compare them with what is installed. The downloads, the
/// HOLD check and the install of this wake all use these same lists, so a
/// package published after this moment cannot be installed unchecked.
pub fn pending_pinned() -> Res<Vec<Pending>> {
    let db = refresh_syncdb()?;
    let out = Command::new("pacman")
        .args(["-Qu", "--dbpath"])
        .arg(&db)
        .output()
        .map_err(|e| Problem::new("could not start pacman", e.to_string(), "is /usr/bin/pacman present and are you root?"))?;
    // pacman -Qu exits 1 when there is nothing to upgrade
    if !out.status.success() && !out.stdout.is_empty() {
        return Err(Problem::new(
            "could not list pending updates",
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
            format!("try by hand: sudo pacman -Qu --dbpath {SYNCDB}"),
        ));
    }
    Ok(parse_updates(&String::from_utf8_lossy(&out.stdout)))
}

/// "name oldver -> newver" lines (checkupdates and pacman -Qu print the same).
/// Lines pacman marks like "[ignored]" are skipped.
fn parse_updates(text: &str) -> Vec<Pending> {
    text.lines()
        .filter(|l| !l.contains('['))
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let (name, from, arrow, to) = (it.next()?, it.next()?, it.next()?, it.next()?);
            (arrow == "->").then(|| Pending { name: name.into(), from: from.into(), to: to.into() })
        })
        .collect()
}

const SYNCDB: &str = "/var/lib/osm-update/syncdb";
const RESUMABLE_CONF: &str = "/var/lib/osm-update/pacman-resumable.conf";

/// Download the missing pending packages, one pacman call per package,
/// yielding to your network traffic (see download.rs). Safe at any moment:
/// it uses its own copy of the sync database, never the real one, and never
/// installs anything.
pub fn download_piece(pending: &[Pending], rules: &download::Rules, resumable: bool) -> Res<Piece> {
    cleanup_abandoned_download_dirs();
    let missing: Vec<String> = {
        let files = cache_files(Path::new(CACHE));
        pending.iter().filter(|p| !has_package(&files, p)).map(|p| p.name.clone()).collect()
    };
    if missing.is_empty() {
        return Ok(Piece::Complete);
    }
    let db = ensure_syncdb()?; // the lists from this wake's check: no refresh here
    let conf = if resumable { Some(resumable_conf()?) } else { None };
    let mut link = RealLink::new(db, conf);
    let rep = download::run(&mut link, &missing, rules);
    println!(
        "this wake: {} downloaded, {} failed, stepped aside for your traffic {} time(s) ({} false alarm(s)), paused {} s",
        rep.finished.len(),
        rep.failed.len(),
        rep.yields,
        rep.false_alarms,
        rep.paused.as_secs()
    );
    if rep.time_up {
        return Ok(Piece::TimeUp);
    }
    if !rep.failed.is_empty() {
        return Err(Problem::new(
            format!("{} package download(s) failed on this wake", rep.failed.len()),
            format!(
                "pacman could not fetch: {} (lines above). Usually the connection dropped or a mirror timed out",
                rep.failed.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
            ),
            "nothing to do: finished packages are kept and the next wake (within an hour) retries the rest. \
             If it keeps failing for days you will get one notification",
        ));
    }
    Ok(Piece::Complete)
}

/// Our own package lists in /var/lib/osm-update/syncdb, next to a link to
/// the real list of installed packages. Creates them if missing, and clears a
/// lock left in OUR folder by an osm-update that was cut off (only osm-update
/// ever uses this folder, so no running pacman with it = the lock is stale).
fn ensure_syncdb() -> Res<PathBuf> {
    let db = PathBuf::from(SYNCDB);
    std::fs::create_dir_all(&db).map_err(|e| {
        Problem::new("cannot create the download database folder", e.to_string(), format!("check {SYNCDB} (needs root)"))
    })?;
    let local = db.join("local");
    if std::fs::symlink_metadata(&local).is_err() {
        std::os::unix::fs::symlink("/var/lib/pacman/local", &local).map_err(|e| {
            Problem::new(
                "cannot link the installed-package list",
                e.to_string(),
                format!("remove {SYNCDB} and let the next wake recreate it"),
            )
        })?;
    }
    let own_lock = db.join("db.lck");
    let in_use =
        Command::new("pgrep").args(["-f", "--", &format!("--dbpath {SYNCDB}")]).status().map(|s| s.success()).unwrap_or(true);
    if own_lock.exists() && !in_use {
        let _ = std::fs::remove_file(&own_lock);
    }
    Ok(db)
}

/// Refresh our private package lists (pacman -Sy on OUR folder, never the
/// real one: no partial-upgrade risk). Called once per wake, by the check.
fn refresh_syncdb() -> Res<PathBuf> {
    let db = ensure_syncdb()?;
    let st = Command::new("pacman")
        .args(["-Sy", "--dbpath", SYNCDB, "--logfile", "/dev/null"])
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|e| Problem::new("could not start pacman", e.to_string(), "is /usr/bin/pacman present and are you root?"))?;
    if !st.success() {
        return Err(Problem::new(
            "could not refresh the package lists",
            format!("pacman -Sy on {SYNCDB} exited with {:?}; usually no network", st.code()),
            "nothing to do: the next wake retries",
        ));
    }
    Ok(db)
}

/// Make the real package lists exactly the ones this wake checked: copy each
/// file from our folder into pacman's, each one atomically (write a temp file,
/// then rename), so a power cut never leaves a half-written list.
fn adopt_lists(from: &Path, to: &Path) -> std::io::Result<usize> {
    let mut n = 0;
    for e in std::fs::read_dir(from)?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !e.file_type()?.is_file() || name.ends_with(".lck") || name.ends_with(".part") {
            continue;
        }
        let tmp = to.join(format!("{name}.osm-tmp"));
        std::fs::copy(e.path(), &tmp)?;
        std::fs::rename(&tmp, to.join(&name))?;
        n += 1;
    }
    Ok(n)
}

/// A copy of /etc/pacman.conf without DownloadUser, so pacman downloads
/// straight into the cache and a stopped download resumes from its .part
/// file. Trade-off: downloads then run as root instead of the unprivileged
/// `alpm` user. Packages are still signature-checked before installing.
fn resumable_conf() -> Res<PathBuf> {
    let text = std::fs::read_to_string("/etc/pacman.conf")
        .map_err(|e| Problem::new("cannot read /etc/pacman.conf", e.to_string(), "check that the file exists"))?;
    let out: String = text
        .lines()
        .map(|l| {
            if l.trim_start().starts_with("DownloadUser") {
                format!("#{l}  # disabled by osm-update\n")
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    std::fs::write(RESUMABLE_CONF, out).map_err(|e| {
        Problem::new("cannot write the resumable pacman config", e.to_string(), format!("check {RESUMABLE_CONF}"))
    })?;
    Ok(PathBuf::from(RESUMABLE_CONF))
}

/// pacman leaves a `download-XXXXXX` folder behind whenever a sandboxed
/// download is cut off. Ones older than a day are abandoned: remove them.
fn cleanup_abandoned_download_dirs() {
    let Ok(dir) = std::fs::read_dir(CACHE) else { return };
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let old = e
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 86400);
        if name.starts_with("download-") && name.len() == 15 && e.path().is_dir() && old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// How many pending updates already have their finished package file in a
/// folder: `None` = pacman's real cache, `Some(dir)` = another folder (tests).
pub fn downloaded(pending: &[Pending], dir: Option<&Path>) -> usize {
    let files = cache_files(dir.unwrap_or(Path::new(CACHE)));
    pending.iter().filter(|p| has_package(&files, p)).count()
}

fn cache_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir).map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect()).unwrap_or_default()
}

fn has_package(files: &[String], p: &Pending) -> bool {
    let prefix = format!("{}-{}-", p.name, p.to);
    files.iter().any(|f| f.starts_with(&prefix) && (f.ends_with(".pkg.tar.zst") || f.ends_with(".pkg.tar.xz")))
}

/// Full system upgrade. The only way packages are ever installed.
/// Runs under a systemd "block" inhibitor: closing the lid, the power key or
/// a normal shutdown waits until pacman is done (a few minutes, since
/// everything is already downloaded). Only holding the power button or
/// pulling the battery can still interrupt it.
pub fn upgrade() -> Res<()> {
    match lock() {
        Lock::Free => {}
        Lock::Busy => return Err(crate::update_cycle::busy()),
        Lock::Stale => return Err(crate::update_cycle::interrupted()),
    }
    // Install from the lists this wake checked, not fresh ones: anything
    // published since the check waits for the next cycle (and its HOLD check).
    adopt_lists(&Path::new(SYNCDB).join("sync"), Path::new("/var/lib/pacman/sync")).map_err(|e| {
        Problem::new(
            "could not prepare the package lists for installing",
            e.to_string(),
            "nothing was installed. Run the upgrade yourself: sudo pacman -Syu",
        )
    })?;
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
    let st = cmd
        .args(["-Su", "--noconfirm"])
        .status()
        .map_err(|e| Problem::new("could not start pacman", e.to_string(), "is /usr/bin/pacman present and are you root?"))?;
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
        } else if line.contains("[ALPM] transaction completed")
            && let Some(ts) = in_upgrade.take()
        {
            last = Some(ts);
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
            "discord-1:1.0.171-2-x86_64.pkg.tar.zst",     // new version, done
            "discord-1:1.0.168-1-x86_64.pkg.tar.zst",     // old version: not counted for 'to'
            "ffmpeg-2:9.1-2-x86_64.pkg.tar.zst.part",     // half-downloaded: not counted
            "linux-7.3.6.arch1-1-x86_64.pkg.tar.zst.sig", // signature only: not counted
        ] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let p = |n: &str, to: &str| Pending { name: n.into(), from: String::new(), to: to.into() };
        let pending = vec![p("discord", "1:1.0.171-2"), p("ffmpeg", "2:9.1-2"), p("linux", "7.3.6.arch1-1")];
        assert_eq!(downloaded(&pending, Some(&dir)), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_update_lines_and_skips_ignored() {
        let out = "discord 1:1.0.170-1 -> 1:1.0.171-2\nlinux 7.3.4.arch1-2 -> 7.3.6.arch1-1 [ignored]\n\nnot an update line\n";
        let p = parse_updates(out);
        assert_eq!(p, vec![Pending { name: "discord".into(), from: "1:1.0.170-1".into(), to: "1:1.0.171-2".into() }]);
    }

    #[test]
    fn adopt_lists_copies_every_list_and_nothing_else() {
        let base = std::env::temp_dir().join(format!("osm-adopt-{}", std::process::id()));
        let (from, to) = (base.join("from"), base.join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("core.db"), b"new core").unwrap();
        std::fs::write(from.join("extra.db"), b"new extra").unwrap();
        std::fs::write(from.join("db.lck"), b"").unwrap();
        std::fs::write(from.join("extra.db.part"), b"half").unwrap();
        std::fs::write(to.join("core.db"), b"old core").unwrap();
        assert_eq!(adopt_lists(&from, &to).unwrap(), 2);
        assert_eq!(std::fs::read(to.join("core.db")).unwrap(), b"new core", "replaced");
        assert_eq!(std::fs::read(to.join("extra.db")).unwrap(), b"new extra");
        let mut left: Vec<_> = std::fs::read_dir(&to).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["core.db", "extra.db"], "no lock, no half file, no temp file left behind");
        std::fs::remove_dir_all(&base).unwrap();
    }
}

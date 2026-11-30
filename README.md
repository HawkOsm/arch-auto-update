# osm-update

**[github.com/HawkOsm/arch-auto-update](https://github.com/HawkOsm/arch-auto-update)**,
version 0.0.1, GPL-3.0-or-later.

Background Arch update handler. A ~700 KB Rust binary, no arguments, nothing
running between wakes.

## How it works

The systemd timer wakes it **every hour the laptop is on** (a wake missed while
off or asleep runs right after boot/resume). Each wake does one small step of
an **update cycle** and exits:

| CycleState phase | What a wake does |
|---|---|
| **Done** | Nothing, until `cycle_days` (7) after the last cycle **started**. Not tied to a clock time, so it works however rarely the laptop is on at night |
| **Downloading** | Downloads for at most `max_minutes_per_run` (30), keeping every finished package. Shutdown, sleep or a dead connection only pause it: the next wake continues with what's missing. When everything is downloaded: install, or hold |
| **Held** | Nothing. The batch contains a protected package (kernel, NVIDIA, tuxedo, firmware, mesa, Hyprland, Qt, systemd, glibc…), a **recovery-path** package (see below), or there's new Arch news. You get **one** notification; running `sudo pacman -Syu` yourself ends the cycle |

**Downloading is one package per pacman call.** With `DownloadUser = alpm`
(pacman 7), pacman downloads into a temporary `download-XXXX` folder and
only moves files into the cache once the whole call finishes, so cutting off
one big call throws all of it away. One package per call means every finished
package reaches the cache at once; an interruption loses at most the package
in progress. Folders pacman left behind from interrupted downloads are cleaned
up once they're a day old.

**Your network traffic always wins.** Before downloading, and every 2 s
while it runs, osm-update measures *your* traffic: Wi-Fi and Ethernet bytes
minus the download's own bytes. Its own bytes are counted **exactly** from the
kernel through netlink socket statistics (`NETLINK_SOCK_DIAG`, what `ss`
uses), for the TCP connections of its own pacman process tree, plus 10% for
packet headers and ACKs. Docker bridges and VPN tunnels aren't counted, because
they would double-count. If netlink is unavailable, it falls back to
estimating its own traffic from cache growth and says so in the log.

If you use more than `busy_kbps` (250 KB/s) for `busy_seconds` (6 s) in a
row (a call, video, a big download), the download is **frozen in place**
(SIGSTOP, nothing lost). Then it **checks again while frozen**, when
everything on the card really is yours: a false alarm from its own overhead
resumes after 6 s, and real use keeps it frozen until the network has been
quiet for `idle_seconds` (60 s). Short blips like loading a page are ignored.

Measured on this laptop's Wi-Fi:

| | ours (netlink) | card | left over as "yours" |
|---|---|---|---|
| throttled to 300 KiB/s | 305 KB/s | ~340 KB/s | 0–30 KB/s |
| full speed, 123 MB package | ~3,400 KB/s | ~3,700 KB/s | 0–199 KB/s (with 5% overhead it reached 249) |
| idle, Spotify running | n/a | 2 KB/s avg, 14 KB/s peak | n/a |

Deja Dup's backup upload counts as your traffic, so updates wait for it.
Re-run the live measurement with
`cargo test --lib live_download_is_counted_as_ours -- --ignored --nocapture`
(set `OSM_LIVE_RATE` / `OSM_LIVE_URL` to change speed or file).

`resumable_downloads` (default `false`): with `true`, osm-update's
downloads skip `DownloadUser`, so a package cut off mid-download resumes from
its `.part` file instead of starting over (tested: 20 MB → 33 MB on the next
run, not from zero). This helps a lot on slow, dropping internet with big
packages, but those downloads then run as root instead of the `alpm` user.
Packages are signature-checked before install either way.

**The recovery path is never installed automatically.** Every package a
text-console login (Ctrl+Alt+F3), `sudo` and `pacman` need is held,
whatever the HOLD list says. The list is **computed on every wake from this
machine** (`platform/recovery.rs`): the console-login, shell, `sudo`, `su`,
`passwd`, `pacman` and `rm` programs, the PAM modules their login configs
load (following `include` lines), every shared library all of those load
(`ldd`), and the owners of `/etc/pam.d`, mapped to packages with
`pacman -Qqo`. On this laptop that's 51 packages. A built-in fallback list is
always held too, so a failure to compute can only hold *more*. So an
automatic install can't take away the tools you'd use to repair anything
else.

**Installing** happens only when everything is downloaded, nothing is held,
and the laptop is on AC. It installs **exactly the list that was checked**:
each wake refreshes osm-update's private package lists once (`pacman -Qu` on
`/var/lib/osm-update/syncdb`); the downloads, the HOLD check and the install
all use those same lists. Before installing, they are copied into pacman's
normal location (atomically, file by file), and the install is `pacman -Su`,
**without** `-y`, so pacman can't fetch newer lists. A package published after
the check, say a new kernel, can't slip in unchecked: it waits for the next
cycle and its HOLD check.

Measured on this laptop, the automatic install takes about 10–15 s for a
typical week (unpacking runs at about 10 packages/s). The slow parts, rebuilding
the NVIDIA module (3½ min per kernel) and the boot image, only happen in held
batches, which you run yourself. The install runs under a systemd *block*
inhibitor: closing the lid, the power key or a normal shutdown wait until
it's done. Only holding the power button can still interrupt it.

**You hear nothing** unless something needs you:
- a held batch (once per cycle)
- a failed install (once per cycle; it then waits instead of retrying hourly)
- no download progress for `stuck_notify_days` (3), e.g. internet down for days
- an interrupted earlier install (stale pacman lock after a power cut)

Slow or dropped internet is not an error. That wake stops, logs it quietly,
and the next one continues.

## See what it's doing

```bash
osm-update                 # as your user: cycle state, next step, pending list, last result
journalctl -u osm-update   # what each wake did
```

State lives in `/var/lib/osm-update/` (`cycle.json`, `status.json`), written
atomically so a power cut can't corrupt it.

Every error says **what** happened, **why**, and the **fix**:

```
error: an earlier package install was interrupted
  why: /var/lib/pacman/db.lck exists but no pacman is running: a transaction was cut off (power loss or crash), so some packages may be half-upgraded
  fix: finish it by hand: sudo rm /var/lib/pacman/db.lck && sudo pacman -Syu
```

## Install

```bash
cargo build --release
sudo bash deploy/install.sh
```

Rules: `/etc/osm-update/config.toml`, copied from `deploy/config.toml` on
first install (your edits are kept on reinstall). The undo steps are at the top of
`deploy/install.sh`.

## Code layout

```
src/
  main.rs         entry point only: root → one wake, your user → preview
  lib.rs          module list
  config.rs       the rules file
  problem.rs      explanatory errors (what / why / fix)
  state.rs        cycle.json and status.json, written atomically
  update_cycle.rs the weekly cycle, plus the `Machine` interface it needs
  download.rs     the download loop, plus the `Traffic` meter and the `Link` interface it needs
  platform/       the real laptop, implementing those interfaces
    mod.rs        RealMachine
    pacman.rs     checkupdates, per-package pacman -Sw, the lock, pacman -Syu
    link.rs       network-card counters; freeze/wake/stop a pacman process tree
    netlink.rs    exact per-connection TCP bytes from the kernel (the only unsafe code)
    news.rs       Arch news feed
    host.rs       power, disk space, .pacnew files, notifications
tests/
  common/mod.rs   the fake laptop
  simulation.rs   harsh cycle scenarios
  download.rs     download loop against a fake network
```

**One rule:** `cycle` and `download` are the logic, and each defines the
interface it needs (`Machine`, `Link`). They import nothing from `platform`.
`platform` implements those interfaces for the real laptop, and `tests/`
implements them with fakes. So swapping pacman, changing how "your traffic" is
judged (only `Traffic` in download.rs), or changing notifications touches one
file and never the cycle logic.

## CI

`./ci.sh` runs four checks: format, clippy (warnings are errors), tests, release build.
It runs **before every commit** through `.githooks/pre-commit`, and a failure
blocks the commit. Enable it once per clone:

```bash
git config core.hooksPath .githooks
```

`.github/workflows/ci.yml` runs the same script on GitHub, if the repo is
ever pushed there. The hook checks the working tree, so files you changed but
didn't stage are tested too.

## Tests

**Harsh update simulation** (`src/sim.rs`). A fake laptop replaces pacman,
the network and the clock (weeks run in about a second), with real state files on
disk. A "power loss" throws away everything the engine held in memory at a
random system call, so the next wake must recover from disk alone. The fake
checks the rules **at every install**: never locked, never on battery, never
with a package missing, never with a protected package, never with unread
news. Scenarios:

| Test | What it throws at the engine |
|---|---|
| slow internet + daily shutdowns | 60 packages at KB/s, laptop on 3 h a day |
| internet down for days | 5 days offline: exactly one "stuck" notice, then recovery |
| protected package / Arch news | held once, never installed, ended by your manual upgrade |
| on battery | downloads, never installs; installs once plugged in |
| heavy network use every evening | uses only your quiet hours, still finishes, no notices |
| network always busy | never downloads; one "stuck" notice after 3 days |
| power loss mid-install | reported once, never blindly retried |
| kernel published between check and install | not installed; held at the next cycle |
| recovery-path package (`shadow`) in the batch | never installed automatically |
| second interruption | lock removed by hand, then power lost again: reported again |
| power loss at **every** point | the cycle is replayed with the crash at call 1, 2, 3… until crash-free |
| cycle cadence | 60 days: a new cycle never starts sooner than 7 days after the last one |
| off for two weeks | the overdue cycle runs on the first wake after boot |
| corrupt / torn state files | safe fallback to a fresh cycle |
| **random chaos** | 100 laptops × 45 days of random shutdowns, crashes, network drops/flakes, battery, new releases, news; then 14 calm days that must end fully updated, with no notification repeated within a day |

**Network courtesy tests** (`src/download.rs`, fake network, virtual time):
quiet network downloads everything with only one 60 s quiet check per wake;
heavy use mid-download freezes it, and it never downloads while you're busy
beyond the 6 s reaction time; page-load blips are ignored; busy for the
whole wake means nothing is downloaded and it stops on time; turning courtesy
off ignores traffic.

**Unit tests:** wildcard rules, default config, cache detection (`.part` and
`.sig` don't count), and a real process-tree test showing that freeze,
unfreeze and stop reach pacman's child processes too.

The tests were checked by breaking the engine on purpose (mutation testing).
Each of these breakages makes CI fail: installing before downloads finish,
ignoring hold rules or news, installing on battery, starting cycles too
often, retrying after an interrupted install, re-sending "stuck" every hour,
an uncapped download, and not re-arming the interruption notice.

## Known limits (v1)

- AUR packages are not handled yet; update them yourself with `yay -Sua`.
- With the default hold list most weekly batches will be held, because firmware,
  mesa or the kernel change almost every week. They're already downloaded, so
  `sudo pacman -Syu` is quick. Loosen the list once you trust it.
- Pulling the plug or holding the power button during the ~10–15 s
  install can still interrupt pacman. The next wake detects that and tells
  you how to finish.

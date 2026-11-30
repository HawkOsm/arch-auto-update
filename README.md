# osm-update

Background Arch update handler. A ~700 KB Rust binary, no arguments, nothing
running between wakes.

## How it works

The systemd timer wakes it **every hour the laptop is on** (a wake missed while
off or asleep runs right after boot/resume). Each wake does one small step of
an **update cycle** and exits:

| Cycle phase | What a wake does |
|---|---|
| **Done** | Nothing, until `cycle_days` (7) after the last cycle **started**. Not tied to a clock time, so it works however rarely the laptop is on at night |
| **Downloading** | Downloads for at most `max_minutes_per_run` (30), keeping every finished package. Shutdown, sleep or a dead connection only pause it: the next wake continues with what's missing. When everything is downloaded: install, or hold |
| **Held** | Nothing. The batch contains a protected package (kernel, NVIDIA, tuxedo, firmware, mesa, Hyprland, Qt, systemd, glibc…) or there's new Arch news. You get **one** notification; running `sudo pacman -Syu` yourself ends the cycle |

**Installing** happens only when everything is downloaded, nothing is held,
and the laptop is on AC. It takes minutes, because nothing is left to download, and
runs under a systemd *block* inhibitor: closing the lid, the power key or a
normal shutdown wait until it's done. Only holding the power button can
still interrupt it.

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

## Tests

`cargo test`: wildcard rules, default config, cache detection (only finished
files of the new version count; `.part` and `.sig` don't), and the time cap
stopping the whole process group (so pacman stops too, not just its parent).

## Known limits (v1)

- AUR packages are not handled yet; update them yourself with `yay -Sua`.
- With the default hold list most weekly batches will be held, because firmware,
  mesa or the kernel change almost every week. They're already downloaded, so
  `sudo pacman -Syu` is quick. Loosen the list once you trust it.
- Pulling the plug or holding the power button during the few install
  minutes can still interrupt pacman. The next wake detects that and tells
  you how to finish.

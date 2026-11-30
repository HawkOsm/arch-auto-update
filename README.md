# osm-update

Background Arch update handler. A ~700 KB Rust binary started by a systemd
timer; it runs, does its job, and exits. Nothing stays in memory.
It takes **no arguments**:

| Who runs it | What it does |
|---|---|
| root (the timer, or `sudo osm-update`) | pre-download, then install if every rule allows; record and notify |
| you (`osm-update`) | preview of what the next run would do, plus the last run's result. Changes nothing |

## What a run does (nightly ~03:30, or at the next boot if the laptop was off)

1. Lists pending updates through `checkupdates` (a private copy of the package
   database, so your real one is never half-synced).
2. **Pre-downloads** them, so installing takes minutes, not an hour.
3. Decides whether to install:
   - **Held** if any update matches a `hold` rule (kernel, NVIDIA, tuxedo,
     firmware, mesa, Hyprland, Qt, systemd, glibc…) or Arch news was posted
     after your last full upgrade. The whole batch waits for you, because Arch
     has no safe one-app-at-a-time updates. Running `sudo pacman -Syu`
     yourself clears the hold.
   - **Deferred** if on battery or outside `install_window`.
   - Otherwise it **installs** with `pacman -Syu --noconfirm`.
4. After installing, lists programs still running old code ("restart
   Spotify") and new `.pacnew` config files (never merged automatically).
5. Writes `/var/lib/osm-update/status.json` and sends a desktop notification
   for installed / held / failed. Up-to-date and deferred runs stay silent.

Every error says **what** happened, **why**, and the **fix**:

```
error: pacman is busy (its database is locked)
  why: /var/lib/pacman/db.lck exists: another pacman/yay is running, or one crashed and left the lock behind
  fix: if no pacman or yay is running (check: pgrep -a 'pacman|yay'), remove the stale lock with: sudo rm /var/lib/pacman/db.lck
```

## Install

```bash
cargo build --release
sudo bash deploy/install.sh
```

Rules: `/etc/osm-update/config.toml`, copied from `deploy/config.toml` on
first install (your edits are kept on reinstall). The same file is built into
the binary as the fallback. The undo steps are at the top of
`deploy/install.sh`.

## Known limits (v1)

- AUR packages are not handled yet; update them yourself with `yay -Sua`.
- With the default hold list, most batches will be held, because firmware,
  mesa or the kernel change almost every week. Held batches are already
  downloaded, so `sudo pacman -Syu` is quick. Loosen the list once you trust it.
- Between the check and the install, the mirrors could publish one more
  update. A held package slipping through that gap is unlikely but possible.

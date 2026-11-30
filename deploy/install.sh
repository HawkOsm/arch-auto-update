#!/usr/bin/env bash
# Install osm-update: binary, default config (only if none exists), systemd timer.
#   cargo build --release   (as your user, first)
#   sudo bash deploy/install.sh
# Undo: sudo systemctl disable --now osm-update.timer
#       sudo rm /usr/local/bin/osm-update /etc/systemd/system/osm-update.{service,timer}
#       sudo rm -r /etc/osm-update /var/lib/osm-update
set -euo pipefail
[[ $EUID -eq 0 ]] || { echo "error: needs root. fix: sudo bash $0"; exit 1; }
here="$(cd "$(dirname "$0")/.." && pwd)"
bin="$here/target/release/osm-update"
[[ -x "$bin" ]] || { echo "error: $bin not built. fix: run 'cargo build --release' in $here as your user, then this again"; exit 1; }

install -Dm755 "$bin" /usr/local/bin/osm-update
if [[ ! -e /etc/osm-update/config.toml ]]; then
  install -d /etc/osm-update
  install -m644 "$here/deploy/config.toml" /etc/osm-update/config.toml
  if [[ -n "${SUDO_USER:-}" ]]; then
    sed -i "s/^notify_user = \"\"/notify_user = \"$SUDO_USER\"/" /etc/osm-update/config.toml
    echo "notifications will go to: $SUDO_USER"
  fi
  echo "wrote default rules to /etc/osm-update/config.toml"
else
  echo "kept your existing /etc/osm-update/config.toml"
fi
install -Dm644 "$here/deploy/osm-update.service" /etc/systemd/system/osm-update.service
install -Dm644 "$here/deploy/osm-update.timer"   /etc/systemd/system/osm-update.timer
systemctl daemon-reload
systemctl enable --now osm-update.timer
systemctl list-timers osm-update.timer --no-pager
echo
echo "Installed. Preview and last result anytime: run  osm-update  as your user"

#!/usr/bin/env bash
# Installs the HiveWire hub on a Linux server with systemd.
# Usage: sudo bash setup-server.sh /path/to/hivewire
set -euo pipefail
BIN=${1:?path to the hivewire binary}
HERE=$(cd "$(dirname "$0")" && pwd)
# 1) service user (no shell) and data dir
id hivewire-hub &>/dev/null || useradd --system --home-dir /var/lib/hivewire --shell /sbin/nologin hivewire-hub
install -d -o hivewire-hub -g hivewire-hub -m 0700 /var/lib/hivewire
install -o root -g root -m 0755 "$BIN" /usr/local/bin/hivewire
command -v restorecon >/dev/null && restorecon /usr/local/bin/hivewire || true
# 2) tunnel-only user: no shell; its keys can only forward to 127.0.0.1:7700
id hivewire &>/dev/null || useradd --create-home --shell /sbin/nologin hivewire
install -d -o hivewire -g hivewire -m 0700 /home/hivewire/.ssh
touch /home/hivewire/.ssh/authorized_keys
chown hivewire:hivewire /home/hivewire/.ssh/authorized_keys
chmod 0600 /home/hivewire/.ssh/authorized_keys
command -v restorecon >/dev/null && restorecon -R /home/hivewire/.ssh || true
# 3) systemd service
install -o root -g root -m 0644 "$HERE/hivewire.service" /etc/systemd/system/hivewire.service
systemctl daemon-reload
systemctl enable --now hivewire
sleep 1
systemctl is-active hivewire && curl -fsS 127.0.0.1:7700/health && echo "  <- hub OK"

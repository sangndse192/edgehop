#!/bin/bash
# Removes everything install-agent.sh added. Run on the Linux machine with sudo.
set -euo pipefail
[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
systemctl disable --now edgehop-agent.service || true
rm -f /etc/systemd/system/edgehop-agent.service /usr/local/bin/edgehop /etc/udev/rules.d/70-edgehop-uinput.rules
rm -f /etc/edgehop/key
rmdir /etc/edgehop 2>/dev/null || true
systemctl daemon-reload
udevadm control --reload
chown root:root /dev/uinput && chmod 600 /dev/uinput
# The uinput group is left in place because other software may use it.

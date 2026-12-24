#!/bin/bash
# Removes what install-clipboard.sh added. Run on the Linux machine without sudo.
set -euo pipefail
systemctl --user disable --now edgehop-clipboard.service || true
rm -f ~/.config/systemd/user/edgehop-clipboard.service ~/.local/lib/edgehop/edgehop
rmdir ~/.local/lib/edgehop 2>/dev/null || true
systemctl --user daemon-reload

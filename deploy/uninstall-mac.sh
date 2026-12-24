#!/bin/bash
# Stops edgehop on the Mac and removes what install-mac.sh added. Keeps ~/.config/edgehop.
set -euo pipefail
label=com.sangnguyen.edgehop
launchctl bootout "gui/$(id -u)/$label" 2>/dev/null || true
rm -f "$HOME/Library/LaunchAgents/$label.plist" "$HOME/Library/Logs/edgehop.log"
rm -rf "$HOME/Applications/Edgehop.app"
echo "removed; you can also delete Edgehop from Privacy & Security in System Settings"

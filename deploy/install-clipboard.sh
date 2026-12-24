#!/bin/bash
# Installs or updates clipboard sharing for the current desktop user. Run on the Linux machine
# without sudo, using the port after the agent's:
#   ./install-clipboard.sh <listen-address:port>
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"

listen=${1:?usage: ./install-clipboard.sh <listen-address:port>}
# In a bracket expression "]" is literal only when it comes first; a backslash does not escape it.
address='^[][0-9A-Fa-f.:]+:[0-9]+$'
[[ $listen =~ $address ]] || { echo "invalid address: $listen" >&2; exit 1; }
[[ $EUID -ne 0 ]] || { echo "run without sudo, as the user who logs in to the desktop" >&2; exit 1; }
command -v xclip >/dev/null || { echo "xclip is missing; run: sudo apt install xclip" >&2; exit 1; }

install -D -m 755 edgehop ~/.local/lib/edgehop/edgehop
mkdir -p ~/.config/systemd/user
sed "s|@LISTEN@|$listen|" edgehop-clipboard.service > ~/.config/systemd/user/edgehop-clipboard.service
systemctl --user daemon-reload
systemctl --user enable edgehop-clipboard.service
systemctl --user restart edgehop-clipboard.service
sleep 1
systemctl --user --no-pager --lines=5 status edgehop-clipboard.service

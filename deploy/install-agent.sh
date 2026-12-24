#!/bin/bash
# Installs or updates the agent as a system service. Run on the Linux machine:
#   sudo ./install-agent.sh <listen-address:port>
# Expects the files edgehop, key and edgehop-agent.service next to this script.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"

listen=${1:?usage: sudo ./install-agent.sh <listen-address:port>}
# In a bracket expression "]" is literal only when it comes first; a backslash does not escape it.
address='^[][0-9A-Fa-f.:]+:[0-9]+$'
[[ $listen =~ $address ]] || { echo "invalid address: $listen" >&2; exit 1; }
[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }

getent group uinput >/dev/null || groupadd --system uinput
echo 'KERNEL=="uinput", GROUP="uinput", MODE="0660", OPTIONS+="static_node=uinput"' \
  > /etc/udev/rules.d/70-edgehop-uinput.rules
modprobe uinput
udevadm control --reload
udevadm trigger --action=change --settle /dev/uinput

install -m 755 edgehop /usr/local/bin/edgehop
install -d -m 700 /etc/edgehop
install -m 600 key /etc/edgehop/key
sed "s|@LISTEN@|$listen|" edgehop-agent.service > /etc/systemd/system/edgehop-agent.service
systemctl daemon-reload
systemctl enable edgehop-agent.service
systemctl restart edgehop-agent.service
sleep 1
systemctl --no-pager --lines=5 status edgehop-agent.service

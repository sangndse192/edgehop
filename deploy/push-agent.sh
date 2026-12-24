#!/bin/bash
# Builds the Linux agent on the Mac and copies it with the installer to ~/edgehop on the target.
#   deploy/push-agent.sh <ssh-host>
set -euo pipefail
cd "$(dirname "$0")/.."
host=${1:?usage: deploy/push-agent.sh <ssh-host>}
key=${EDGEHOP_KEY:-$HOME/.config/edgehop/key}
target=x86_64-unknown-linux-musl

cargo build --release --target "$target"
ssh "$host" 'install -d -m 700 ~/edgehop'
scp -q "target/$target/release/edgehop" "$key" deploy/install-agent.sh deploy/uninstall-agent.sh \
  deploy/edgehop-agent.service deploy/install-clipboard.sh deploy/uninstall-clipboard.sh \
  deploy/edgehop-clipboard.service "$host:edgehop/"
ssh "$host" 'chmod 600 ~/edgehop/key; chmod 755 ~/edgehop/edgehop ~/edgehop/*.sh'
echo "copied to $host:~/edgehop"

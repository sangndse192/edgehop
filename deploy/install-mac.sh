#!/bin/bash
# Installs or updates ~/Applications/Edgehop.app and starts `edgehop control` at every login.
#   deploy/install-mac.sh
set -euo pipefail
cd "$(dirname "$0")/.."
label=com.sangnguyen.edgehop
app=$HOME/Applications/Edgehop.app
plist=$HOME/Library/LaunchAgents/$label.plist
domain=gui/$(id -u)

cargo build --release

# macOS ties the permission to control the Mac to the signature. With a certificate the permission
# survives rebuilds; an ad-hoc signature changes with every build.
identity=${EDGEHOP_SIGN_ID:-$(security find-identity -v -p codesigning | awk '/"Apple Development/ {print $2; exit}')}
if [[ -z $identity ]]; then
  echo "no signing certificate found; the permission to control the Mac must be granted again after each update" >&2
  identity=-
fi

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/Edgehop.app/Contents/MacOS"
cp deploy/macos/Info.plist "$stage/Edgehop.app/Contents/"
cp "${CARGO_TARGET_DIR:-target}/release/edgehop" "$stage/Edgehop.app/Contents/MacOS/"
codesign --force --options runtime --timestamp=none --sign "$identity" "$stage/Edgehop.app"
codesign --verify --strict "$stage/Edgehop.app"

if launchctl print "$domain/$label" >/dev/null 2>&1; then
  launchctl bootout "$domain/$label" || true
  # Unloading finishes in the background, and loading again before that fails.
  for _ in {1..50}; do launchctl print "$domain/$label" >/dev/null 2>&1 || break; sleep 0.1; done
fi

mkdir -p "$HOME/Applications" "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"
rm -rf "$app"
mv "$stage/Edgehop.app" "$app"
sed "s|@HOME@|$HOME|g" "deploy/macos/$label.plist" > "$plist"
plutil -lint -s "$plist"
launchctl bootstrap "$domain" "$plist"
echo "installed $app; log: ~/Library/Logs/edgehop.log"

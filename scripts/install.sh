#!/usr/bin/env bash
# Single-shot installer:  curl -fsSL https://forged.example.com/install.sh | sudo bash
#
# Detects OS+arch, downloads the right binary, runs `forged install` to wire
# it into systemd. Linux only. macOS users should use `brew install forged`
# (TODO: tap) or build from source.
#
# Env overrides:
#   FORGED_VERSION   — pin a release; default: latest
#   FORGED_BASE_URL  — where to fetch binaries from; default: GitHub releases
set -euo pipefail

VERSION="${FORGED_VERSION:-latest}"
BASE="${FORGED_BASE_URL:-https://github.com/fengwenxuan/forged/releases}"

OS=$(uname -s | tr '[:upper:]' '[:lower:]')
ARCH=$(uname -m)
case "$ARCH" in
  x86_64|amd64) ARCH=amd64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *) echo "Unsupported arch: $ARCH" >&2; exit 1 ;;
esac
case "$OS" in
  linux|darwin) ;;
  *) echo "Unsupported OS: $OS" >&2; exit 1 ;;
esac

if [ "$VERSION" = "latest" ]; then
  URL="$BASE/latest/download/forged-latest-${OS}-${ARCH}"
else
  URL="$BASE/download/${VERSION}/forged-${VERSION}-${OS}-${ARCH}"
fi

TMP=$(mktemp -d)
trap "rm -rf $TMP" EXIT

echo "Downloading $URL"
if ! curl -fsSL "$URL" -o "$TMP/forged"; then
  echo "Download failed. Check the URL or pin FORGED_VERSION=v0.x.y." >&2
  exit 1
fi
chmod +x "$TMP/forged"

echo "Verifying binary works on this host..."
"$TMP/forged" version
"$TMP/forged" self-test

if [ "$OS" = "linux" ]; then
  if [ "$(id -u)" = "0" ]; then
    echo "Installing as systemd service..."
    "$TMP/forged" install --yes
    echo
    echo "Done. Start with:  systemctl start forged"
    echo "Then open: http://$(hostname -I 2>/dev/null | awk '{print $1}'):8080"
  else
    DEST="${HOME}/.local/bin/forged"
    mkdir -p "$(dirname $DEST)"
    cp "$TMP/forged" "$DEST"
    echo "Installed to $DEST (re-run with sudo to enable systemd service)."
    echo "Start standalone: forged init && forged serve --data-dir=~/.forged"
  fi
else
  DEST="/usr/local/bin/forged"
  if [ -w "$(dirname $DEST)" ]; then
    cp "$TMP/forged" "$DEST"
    echo "Installed to $DEST"
  else
    echo "Re-run with sudo to install to $DEST, or copy $TMP/forged manually."
    exit 1
  fi
fi

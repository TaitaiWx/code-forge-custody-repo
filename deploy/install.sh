#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'HELP'
Usage: bash deploy/install.sh [--help]

Install a Forge release on Linux or macOS (amd64 or arm64).

Environment:
  FORGED_COMPONENT        forged (default), web, forge, forged-runner, forged-agent (Linux)
  FORGED_VERSION          v-prefixed release tag (default: latest)
  FORGED_BASE_URL         Release mirror base URL (default: GitHub releases)
  FORGED_RELEASE_DIR      Directory with the component archive or binary and checksum manifest
  FORGED_INSTALL_WEB_DIR  Directory containing Web releases and the current symlink
  FORGED_INSTALL_BIN_DIR  Install only the binary to this directory (default: ~/.local/bin)

Running as root on Linux installs and enables forged.service by default.
Use FORGED_INSTALL_BIN_DIR to install the server binary without systemd.
For a private GitHub release, download the assets with gh release download first
and set FORGED_RELEASE_DIR, or point FORGED_BASE_URL at an internal mirror.

See docs/deploy-01.md for startup, PostgreSQL, and upgrade instructions.
HELP
}

die() {
  printf 'Forge installer: %s\n' "$*" >&2
  exit 1
}

if [ "$#" -ne 0 ]; then
  if [ "$#" -eq 1 ] && [[ "$1" = -h || "$1" = --help ]]; then
    usage
    exit 0
  fi
  die 'unexpected arguments. Run bash deploy/install.sh --help.'
fi

VERSION="${FORGED_VERSION:-latest}"
BASE="${FORGED_BASE_URL:-https://github.com/TaitaiWx/code-forge-custody-repo/releases}"
BASE="${BASE%/}"
RELEASE_DIR="${FORGED_RELEASE_DIR:-}"
COMPONENT="${FORGED_COMPONENT:-forged}"
case "$COMPONENT" in
  web|forged|forged-runner|forged-agent|forge) ;;
  *) die "unsupported component '$COMPONENT'. Use forged, web, forge, forged-runner or forged-agent." ;;
esac
if [[ "$VERSION" != latest && ! "$VERSION" =~ ^v[0-9][0-9A-Za-z.+_-]*$ ]]; then
  die 'FORGED_VERSION must be latest or a v-prefixed release tag.'
fi

OS=$(uname -s | tr '[:upper:]' '[:lower:]')
if [[ "$COMPONENT" == forged-agent && "$OS" != linux ]]; then
  die 'forged-agent requires a Linux Docker host with systemd.'
fi
ARCH=$(uname -m)
case "$ARCH" in
  x86_64|amd64) ARCH=amd64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *) die "unsupported architecture '$ARCH'." ;;
esac
case "$OS" in
  linux|darwin) ;;
  *) die "unsupported operating system '$OS'." ;;
esac
if command -v sha256sum >/dev/null 2>&1; then
  CHECKSUM=(sha256sum -c -)
elif command -v shasum >/dev/null 2>&1; then
  CHECKSUM=(shasum -a 256 -c -)
else
  die 'install sha256sum or shasum to verify the release binary.'
fi
TMP=$(mktemp -d)
trap 'rm -rf -- "$TMP"' EXIT

MANIFEST=SHA256SUMS-rust
NAME="$COMPONENT-rust"
if [ "$COMPONENT" = web ]; then
  MANIFEST=SHA256SUMS-web
  NAME=forged-web
fi
if [ -n "$RELEASE_DIR" ]; then
  [ -r "$RELEASE_DIR/$MANIFEST" ] || die "cannot read $MANIFEST from FORGED_RELEASE_DIR."
  cp -- "$RELEASE_DIR/$MANIFEST" "$TMP/$MANIFEST"
else
  command -v curl >/dev/null 2>&1 || die 'install curl or provide local assets through FORGED_RELEASE_DIR.'
  if [ "$VERSION" = latest ]; then
    RELEASE_URL="$BASE/latest/download"
  else
    RELEASE_URL="$BASE/download/$VERSION"
  fi
  curl -fsSL -o "$TMP/$MANIFEST" -- "$RELEASE_URL/$MANIFEST" ||
    die "could not download $MANIFEST for '$VERSION'. Check the release tag and mirror access. For a private release, download the assets with gh and set FORGED_RELEASE_DIR."
fi

SUFFIX="-${OS}-${ARCH}"
if [ "$COMPONENT" = web ]; then
  SUFFIX=.tar.gz
fi
ASSET="$(awk -v name="$NAME" -v version="$VERSION" -v suffix="$SUFFIX" '
  { sub(/^\*/, "", $2); sub(/^\.\//, "", $2) }
  $2 == name "-" version suffix && version != "latest" { print $2 }
  version == "latest" && index($2, name "-v") == 1 && substr($2, length($2) - length(suffix) + 1) == suffix { print $2 }
' "$TMP/$MANIFEST")"
if [[ ! "$ASSET" =~ ^[0-9A-Za-z.+_-]+$ ]]; then
  die "expected one $COMPONENT asset and '$VERSION' in $MANIFEST."
fi
DIGEST="$(awk -v asset="$ASSET" '{ sub(/^\*/, "", $2); sub(/^\.\//, "", $2) } $2 == asset { print $1 }' "$TMP/$MANIFEST")"
if [[ ! "$DIGEST" =~ ^[a-fA-F0-9]{64}$ ]]; then
  die "missing or invalid SHA-256 for $ASSET in $MANIFEST."
fi

if [ -n "$RELEASE_DIR" ]; then
  [ -r "$RELEASE_DIR/$ASSET" ] || die "$ASSET is missing or unreadable in FORGED_RELEASE_DIR."
  cp -- "$RELEASE_DIR/$ASSET" "$TMP/$ASSET"
else
  VERSION_WITHOUT_PREFIX="${ASSET#"$NAME-"}"
  ASSET_VERSION="${VERSION_WITHOUT_PREFIX%"$SUFFIX"}"
  printf 'Downloading %s\n' "$ASSET"
  curl -fsSL -o "$TMP/$ASSET" -- "$BASE/download/$ASSET_VERSION/$ASSET" ||
    die "could not download $ASSET. Check that the mirror contains the binary listed in $MANIFEST."
fi
(
  cd "$TMP"
  printf '%s  %s\n' "$DIGEST" "$ASSET" | "${CHECKSUM[@]}"
) || die "SHA-256 verification failed for $ASSET. Download the binary and manifest again from a trusted release source."
if [ "$COMPONENT" = web ]; then
  WEB_ROOT="${FORGED_INSTALL_WEB_DIR:-$HOME/.local/share/forged/web}"
  if [ "$(id -u)" = 0 ] && [ -z "${FORGED_INSTALL_WEB_DIR:-}" ]; then
    WEB_ROOT=/usr/local/share/forged/web
  fi
  umask 022
  mkdir -p "$WEB_ROOT"
  STAGE=$(mktemp -d "$WEB_ROOT/.install.XXXXXXXX")
  trap 'rm -rf -- "$TMP" "$STAGE"' EXIT
  tar -xzf "$TMP/$ASSET" -C "$STAGE" --no-same-owner
  [ -s "$STAGE/index.html" ] && [ -d "$STAGE/assets" ] || die "incomplete Web release"
  if [ -n "$(find "$STAGE" ! -type f ! -type d -print -quit)" ]; then
    die 'unexpected Web archive entry'
  fi
  chmod -R a+rX "$STAGE"
  release="${ASSET%.tar.gz}-$DIGEST"
  if [ ! -d "$WEB_ROOT/$release" ]; then
    mv "$STAGE" "$WEB_ROOT/$release"
    mkdir "$STAGE"
  fi
  ln -s "$release" "$STAGE/next"
  if [ "$OS" = darwin ]; then
    mv -fh "$STAGE/next" "$WEB_ROOT/current"
  else
    mv -Tf "$STAGE/next" "$WEB_ROOT/current"
  fi
  printf 'Installed %s. Serve this directory with a static host or set FORGED_WEB_DIR=%q\n' "$ASSET" "$WEB_ROOT/current"
  exit 0
fi
chmod +x "$TMP/$ASSET"

"$TMP/$ASSET" --version ||
  die "could not run $ASSET. Check the release platform and system dependencies in docs/deploy-01.md."

show_first_run() {
  cat <<'GUIDE'
Check readiness: curl -fsS http://127.0.0.1:8080/readyz
Install the UI separately with FORGED_COMPONENT=web bash deploy/install.sh and set FORGED_WEB_DIR to the printed path.
First run: open http://127.0.0.1:8080 to create the administrator.
If you are on a remote machine, forward port 8080 over SSH before opening the browser.
GUIDE
}

if [ "$COMPONENT" = "forged" ] && [ "$OS" = "linux" ] && [ "$(id -u)" = "0" ] && [ -z "${FORGED_INSTALL_BIN_DIR:-}" ]; then
  "$TMP/$ASSET" install --yes
  echo 'For PostgreSQL, configure /etc/default/forged before starting. See docs/deploy-01.md.'
  echo 'Start: sudo systemctl start forged'
  echo 'Logs:  sudo journalctl -u forged -n 100 --no-pager'
  show_first_run
  exit 0
fi

BIN_DIR="${FORGED_INSTALL_BIN_DIR:-$HOME/.local/bin}"
mkdir -p "$BIN_DIR"
install -m 0755 "$TMP/$ASSET" "$BIN_DIR/$COMPONENT"
INSTALLED="$BIN_DIR/$COMPONENT"
printf 'Installed to %s\n' "$INSTALLED"
case "$COMPONENT" in
  forged)
    echo 'SQLite is the default. For PostgreSQL, set FORGED_DB_DRIVER=postgres and FORGED_DATABASE_URL before starting.'
    printf 'Start: %q serve --migrate --data-dir=%q --http=127.0.0.1:8080 --ssh=127.0.0.1:2222\n' "$INSTALLED" "$HOME/.forged"
    show_first_run
    ;;
  forge)
    echo 'Create a personal access token in Forge under Settings → Tokens.'
    printf 'Log in: %q auth login --host https://forge.example.com\n' "$INSTALLED"
    printf 'Show commands: %q --help\n' "$INSTALLED"
    ;;
  forged-agent)
    echo 'Configure the Docker host and systemd credential before enabling forged-agent.service. See docs/deploy-01.md.'
    ;;
  forged-runner)
    echo 'Register a Runner in Forge first and save its token in a private file. See docs/user-guide-03.md.'
    printf 'Start: %q --server https://forge.example.com --token-file ./runner.token --work-dir %q\n' "$INSTALLED" "$HOME/.forged-runner/work"
    ;;
esac

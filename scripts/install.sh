#!/usr/bin/env bash
# Download and verify the platform-specific release binary.
# A root Linux install of the server provisions a systemd service.
#
# Env overrides:
#   FORGED_VERSION   — pin a release; default: latest
#   FORGED_BASE_URL  — where to fetch binaries from; default: GitHub releases
#   FORGED_COMPONENT — forged (default), forged-runner, or forge (Rust)
#   FORGED_RUNTIME   — rust, go, or auto (default: rust for latest, auto for a pinned tag)
#   FORGED_INSTALL_BIN_DIR — copy the binary to this directory without systemd
set -euo pipefail

VERSION="${FORGED_VERSION:-latest}"
BASE="${FORGED_BASE_URL:-https://github.com/fengwenxuan/forged/releases}"
COMPONENT="${FORGED_COMPONENT:-forged}"
RUNTIME="${FORGED_RUNTIME:-}"
if [ -z "$RUNTIME" ]; then
  if [ "$VERSION" = latest ]; then
    RUNTIME=rust
  else
    RUNTIME=auto
  fi
fi
case "$RUNTIME" in
  auto|rust|go) ;;
  *) echo "Unsupported Forge runtime: $RUNTIME" >&2; exit 1 ;;
esac
case "$COMPONENT:$RUNTIME" in
  forged:*|forged-runner:*|forge:rust|forge:auto) ;;
  *) echo "Unsupported component: $COMPONENT" >&2; exit 1 ;;
esac
if [[ "$VERSION" != latest && ! "$VERSION" =~ ^v[0-9][0-9A-Za-z.+_-]*$ ]]; then
  echo "FORGED_VERSION must be latest or a v-prefixed release tag" >&2
  exit 1
fi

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
TMP=$(mktemp -d)
trap 'rm -rf -- "$TMP"' EXIT

if [ "$VERSION" = "latest" ]; then
  RELEASE_URL="$BASE/latest/download"
else
  RELEASE_URL="$BASE/download/$VERSION"
fi
legacy_linux_rust_manifest() {
  # Early Rust releases contained only Linux. Accept the Go compatibility
  # assets on macOS only when the Rust manifest is a valid Linux-only list.
  awk -v version="$VERSION" '
    NF {
      sub(/^\*/, "", $2)
      sub(/^\.\//, "", $2)
      if (NF != 2 || length($1) != 64 || $1 ~ /[^[:xdigit:]]/ ||
          $2 !~ /^(forged|forged-runner|forge)-rust-v[0-9][0-9A-Za-z.+_-]*-linux-(amd64|arm64)$/ ||
          seen[$2]++)
        exit 1
      tag = $2
      sub(/^(forged|forged-runner|forge)-rust-/, "", tag)
      sub(/-linux-(amd64|arm64)$/, "", tag)
      if ((version != "latest" && tag != version) || (records && tag != release))
        exit 1
      release = tag
      records++
    }
    END { if (records != 6) exit 1 }
  ' "$1"
}

if [ "$RUNTIME" = auto ]; then
  rust_manifest="$TMP/SHA256SUMS-rust"
  if status="$(curl -fsSL -w '%{http_code}' -o "$rust_manifest" -- "$RELEASE_URL/SHA256SUMS-rust")"; then
    RUNTIME=rust
    if [ "$OS" = darwin ] && [ "$COMPONENT" != forge ] && legacy_linux_rust_manifest "$rust_manifest"; then
      RUNTIME=go
    fi
  elif [ "$status" = 404 ] && [ "$COMPONENT" != forge ]; then
    RUNTIME=go
  else
    echo "Cannot download the Rust release manifest from $RELEASE_URL" >&2
    exit 1
  fi
  if [ "$RUNTIME" = go ]; then
    echo 'This release predates Rust packages for this platform. Installing the Go compatibility binary.' >&2
  fi
fi
case "$RUNTIME" in
  rust) MANIFEST=SHA256SUMS-rust; NAME="$COMPONENT-rust" ;;
  go) MANIFEST=SHA256SUMS; NAME="$COMPONENT" ;;
esac
if [ ! -f "$TMP/$MANIFEST" ]; then
  curl -fsSL -o "$TMP/$MANIFEST" -- "$RELEASE_URL/$MANIFEST"
fi

SUFFIX="-${OS}-${ARCH}"
ASSET="$(awk -v name="$NAME" -v version="$VERSION" -v suffix="$SUFFIX" '
  { sub(/^\*/, "", $2); sub(/^\.\//, "", $2) }
  $2 == name "-" version suffix && version != "latest" { print $2 }
  version == "latest" && index($2, name "-v") == 1 && substr($2, length($2) - length(suffix) + 1) == suffix { print $2 }
' "$TMP/$MANIFEST")"
if [[ ! "$ASSET" =~ ^[0-9A-Za-z.+_-]+$ ]]; then
  echo "Cannot identify one $COMPONENT asset for $OS/$ARCH in $MANIFEST" >&2
  exit 1
fi
DIGEST="$(awk -v asset="$ASSET" '{ sub(/^\*/, "", $2); sub(/^\.\//, "", $2) } $2 == asset { print $1 }' "$TMP/$MANIFEST")"
if [[ ! "$DIGEST" =~ ^[a-fA-F0-9]{64}$ ]]; then
  echo "Missing or invalid checksum for $ASSET" >&2
  exit 1
fi
VERSION_WITHOUT_PREFIX="${ASSET#"$NAME-"}"
ASSET_VERSION="${VERSION_WITHOUT_PREFIX%"$SUFFIX"}"
URL="$BASE/download/$ASSET_VERSION/$ASSET"

echo "Downloading $URL"
curl -fsSL -o "$TMP/$ASSET" -- "$URL"
(
  cd "$TMP"
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s  %s\n' "$DIGEST" "$ASSET" | sha256sum -c -
  else
    printf '%s  %s\n' "$DIGEST" "$ASSET" | shasum -a 256 -c -
  fi
)
chmod +x "$TMP/$ASSET"

if [ "$COMPONENT" = "forged" ] && [ "$RUNTIME" = "go" ]; then
  "$TMP/$ASSET" version
  # A release check uses a fresh SQLite store even when the host is configured for Postgres.
  FORGED_DB_DRIVER=sqlite FORGED_DATABASE_URL='' "$TMP/$ASSET" self-test
else
  "$TMP/$ASSET" --version
fi

if [ "$COMPONENT" = "forged" ] && [ "$OS" = "linux" ] && [ "$(id -u)" = "0" ] && [ -z "${FORGED_INSTALL_BIN_DIR:-}" ]; then
  "$TMP/$ASSET" install --yes
  echo 'Start the service with systemctl start forged'
  exit 0
fi

BIN_DIR="${FORGED_INSTALL_BIN_DIR:-$HOME/.local/bin}"
mkdir -p "$BIN_DIR"
install -m 0755 "$TMP/$ASSET" "$BIN_DIR/$COMPONENT"
echo "Installed to $BIN_DIR/$COMPONENT"
if [ "$COMPONENT" = "forged" ]; then
  BOOTSTRAP=""
  if [ "$RUNTIME" = "rust" ]; then
    BOOTSTRAP=" --migrate"
  fi
  printf 'Start standalone with %q serve%s --data-dir=%q --http=127.0.0.1:8080 --ssh=127.0.0.1:2222\n' "$BIN_DIR/forged" "$BOOTSTRAP" "$HOME/.forged"
fi

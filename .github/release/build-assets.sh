#!/usr/bin/env bash
# Build and package the Rust binaries for the current host.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
DIST="${FORGED_RELEASE_OUTPUT_DIR:-$ROOT/dist}"
VERSION="${VERSION:-$(git -C "$ROOT" describe --tags --always --dirty 2>/dev/null || echo dev)}"
if [[ ! "$VERSION" =~ ^[0-9A-Za-z.+_-]+$ ]]; then
  echo "Invalid release version: $VERSION" >&2
  exit 1
fi

OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64) ARCH=amd64 ;;
  arm64|aarch64) ARCH=arm64 ;;
  *) echo "Unsupported release architecture: $ARCH" >&2; exit 1 ;;
esac
TARGET="$(rustc -vV | awk '$1 == "host:" { print $2 }')"
case "$OS:$ARCH:$TARGET" in
  linux:amd64:x86_64-unknown-linux-*|linux:arm64:aarch64-unknown-linux-*|\
  darwin:amd64:x86_64-apple-darwin|darwin:arm64:aarch64-apple-darwin) ;;
  *) echo "Rust toolchain host $TARGET does not match $OS/$ARCH" >&2; exit 1 ;;
esac

if [ "$OS" = darwin ]; then
  PREFIX="${OPENSSL_DIR:-}"
  if [ -z "$PREFIX" ] && command -v brew >/dev/null 2>&1; then
    PREFIX="$(brew --prefix openssl@3 2>/dev/null || true)"
  fi
  if [ -z "$PREFIX" ] || [ ! -f "$PREFIX/lib/libssl.a" ] || [ ! -f "$PREFIX/lib/libcrypto.a" ]; then
    echo 'Set OPENSSL_DIR to an OpenSSL 3 installation with static libraries.' >&2
    exit 1
  fi
  PREFIX="$(cd "$PREFIX" && pwd)"
  export OPENSSL_DIR="$PREFIX" OPENSSL_STATIC=1
fi

mkdir -p "$DIST"
DIST="$(cd "$DIST" && pwd)"
STAGING="$(mktemp -d "$DIST/.forged-release.XXXXXXXX")"
trap 'rm -rf -- "$STAGING"' EXIT

cd "$ROOT"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/backend/target}"
export CARGO_BUILD_TARGET="$TARGET"
export CARGO_PROFILE_RELEASE_STRIP="${CARGO_PROFILE_RELEASE_STRIP:-symbols}"
make rust-build VERSION="$VERSION"

artifacts=()
components=(forged forged-runner forge)
if [ "$OS" = linux ]; then components+=(forged-agent); fi
for component in "${components[@]}"; do
  asset="$component-rust-$VERSION-$OS-$ARCH"
  install -m 0755 "$CARGO_TARGET_DIR/$TARGET/release/$component" "$STAGING/$asset"
  if [ "$OS" = darwin ]; then
    links="$(otool -L "$STAGING/$asset")"
    if grep -Eq '^[[:space:]]+[^[:space:]]*/lib(ssl|crypto)[^[:space:]]*\.dylib[[:space:]]' <<<"$links"; then
      echo "$asset depends on a shared OpenSSL library" >&2
      exit 1
    fi
  fi
  artifacts+=("$asset")
done

cd "$STAGING"
shasum -a 256 "${artifacts[@]}" > SHA256SUMS-rust
mv "${artifacts[@]}" "$DIST/"
mv SHA256SUMS-rust "$DIST/"
echo "Built Rust release binaries for $OS/$ARCH in $DIST"

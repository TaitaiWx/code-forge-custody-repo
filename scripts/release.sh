#!/usr/bin/env bash
# Cross-compile forged for the platforms we publish.
#
# Usage:
#   scripts/release.sh                 # uses VERSION from `git describe`
#   VERSION=v0.1.0 scripts/release.sh  # explicit
#
# Output: dist/forged-<VERSION>-<os>-<arch>(.exe)? + sha256 manifest
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="$ROOT/dist"
VERSION="${VERSION:-$(git -C "$ROOT" describe --tags --always --dirty 2>/dev/null || echo dev)}"

# Build the web bundle once; embed it into every binary.
echo "==> building web bundle ($(node --version 2>/dev/null || echo '(no node)'))"
cd "$ROOT/web"
pnpm install --frozen-lockfile --silent || pnpm install --silent
pnpm build
cd "$ROOT"
rm -rf backend/internal/web/dist/assets backend/internal/web/dist/index.html
mkdir -p backend/internal/web/dist
touch backend/internal/web/dist/.gitkeep
cp -r web/dist/. backend/internal/web/dist/

mkdir -p "$DIST"
rm -f "$DIST"/forged-* "$DIST"/SHA256SUMS

LDFLAGS="-s -w -X github.com/fengwenxuan/forged/internal/version.Version=${VERSION}"

# (os, arch, ext)
PLATFORMS=(
  "linux amd64 ''"
  "linux arm64 ''"
  "darwin amd64 ''"
  "darwin arm64 ''"
)

cd backend
for triple in "${PLATFORMS[@]}"; do
  read -r OS ARCH EXT <<<"$triple"
  OUT="$DIST/forged-${VERSION}-${OS}-${ARCH}${EXT}"
  echo "==> building $OUT"
  CGO_ENABLED=0 GOOS="$OS" GOARCH="$ARCH" \
    go build -trimpath -ldflags="$LDFLAGS" -o "$OUT" ./cmd/forged
done

cd "$DIST"
shasum -a 256 forged-* > SHA256SUMS
echo
echo "==> Built $(ls forged-* | wc -l | tr -d ' ') binaries in $DIST"
ls -lh forged-*
echo
echo "Verify:"
echo "  cd dist && shasum -a 256 -c SHA256SUMS"

#!/usr/bin/env bash
# Concurrent git-push stress test. Spawns N parallel `git push` commands
# against the same repo to exercise the pre-receive hook + SQLite write
# concurrency.
#
# Usage:
#   ./backend/tests/performance/git_push.sh <push-url> <concurrency> <commits-per-worker>
#
# Example:
#   ./backend/tests/performance/git_push.sh \
#     'http://admin:fpat_xxx@localhost:8080/admin/loadtest.git' \
#     10 5
set -euo pipefail

URL=${1:?'usage: git_push.sh <url> <concurrency> <commits>'}
N=${2:-5}
COMMITS=${3:-3}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

echo "==> seeding base repo"
mkdir -p "$TMP/seed"
cd "$TMP/seed"
git init -q -b main
git config user.email loadtest@local
git config user.name loadtest
git config commit.gpgsign false
echo "loadtest" > README.md
git add . && git commit -qm "seed"
git remote add origin "$URL"
if ! git push -q origin main >/dev/null 2>&1; then
  echo "initial push failed; use an empty scratch repository and a writable credential" >&2
  exit 1
fi

cd "$TMP"
echo "==> spawning $N workers, $COMMITS commits each"
START=$(date +%s)

pids=()
for ((i = 1; i <= N; i++)); do
  (
    cd "$TMP"
    git clone -q "$URL" "w$i" 2>/dev/null
    cd "w$i"
    git config user.email "w$i@local"
    git config user.name "w$i"
    git config commit.gpgsign false
    BR="loadtest/w$i-$RANDOM"
    git checkout -qb "$BR"
    for ((c = 1; c <= COMMITS; c++)); do
      printf '%s %s\n' "$i" "$c" > "f$i-$c.txt"
      git add . && git commit -qm "w$i commit $c"
    done
    if git push -q origin "$BR" 2>/dev/null; then
      echo "[w$i] OK"
    else
      echo "[w$i] FAIL"
      exit 1
    fi
  ) &
  pids+=("$!")
done

failures=0
for pid in "${pids[@]}"; do
  if ! wait "$pid"; then
    failures=$((failures + 1))
  fi
done

END=$(date +%s)
DUR=$((END - START))
echo "==> done in ${DUR}s ($N workers, $failures failures, ${COMMITS} commits per worker)"
test "$failures" -eq 0

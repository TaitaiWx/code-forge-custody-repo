#!/usr/bin/env bash
# Concurrent git-push stress test. Spawns N parallel `git push` commands
# against the same repo to exercise the pre-receive hook + SQLite write
# concurrency.
#
# Usage:
#   ./scripts/loadtest/git_push.sh <push-url> <concurrency> <commits-per-worker>
#
# Example:
#   ./scripts/loadtest/git_push.sh \
#     'http://admin:fpat_xxx@localhost:8080/admin/loadtest.git' \
#     10 5
set -euo pipefail

URL=${1:?'usage: git_push.sh <url> <concurrency> <commits>'}
N=${2:-5}
COMMITS=${3:-3}
TMP=$(mktemp -d)
trap "rm -rf $TMP" EXIT

echo "==> seeding base repo"
mkdir -p "$TMP/seed"
cd "$TMP/seed"
git init -q -b main
git config user.email loadtest@local
git config user.name loadtest
echo "loadtest" > README.md
git add . && git commit -qm "seed"
git remote add origin "$URL"
git push -q origin main 2>&1 | tail -1

cd "$TMP"
echo "==> spawning $N workers, $COMMITS commits each"
START=$(date +%s)

for i in $(seq 1 $N); do
  (
    cd "$TMP"
    git clone -q "$URL" "w$i" 2>/dev/null
    cd "w$i"
    git config user.email "w$i@local"
    git config user.name "w$i"
    BR="loadtest/w$i-$RANDOM"
    git checkout -qb "$BR"
    for c in $(seq 1 $COMMITS); do
      echo "$i $c $(date +%s%N)" > "f$i-$c.txt"
      git add . && git commit -qm "w$i commit $c"
    done
    if git push -q origin "$BR" 2>/dev/null; then
      echo "[w$i] OK"
    else
      echo "[w$i] FAIL"
    fi
  ) &
done

wait

END=$(date +%s)
DUR=$((END - START))
echo "==> done in ${DUR}s ($N workers, ${COMMITS} commits each = $((N*COMMITS)) commits)"

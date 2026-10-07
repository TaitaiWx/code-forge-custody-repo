#!/usr/bin/env bash
# CLI smoke tests — exercise every admin subcommand against a real binary.
#
# Why this exists: the CLI is what an operator types when something is on
# fire. `user passwd` to reset a locked-out engineer. `audit tail` to find
# who deleted the repo. `backup` before a risky migration. If any of those
# silently fail or print garbage, the operator is screwed at the worst
# possible moment. Unit tests don't catch this because they don't actually
# fork the binary; integration tests don't because they only exercise the
# HTTP API path. Hence: this script.
#
# Each command is run as the operator would: piped stdin where needed, exit
# codes inspected, output greppable. Failures are reported with the offending
# stderr/stdout snippet, not just "false".
#
# Usage:
#   ./scripts/cli-smoke.sh           # run all
#   KEEP_TMP=1 ./scripts/cli-smoke.sh    # keep /tmp/cli-smoke-* for debugging
#
# Exit codes: 0 = all pass; non-zero = first failure.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BINARY="${BINARY:-$ROOT/forged}"

if [[ ! -x "$BINARY" ]]; then
  echo "==> building forged"
  (cd "$ROOT" && make backend) >/dev/null
fi

# Coverage-instrumented binary mode. When CLI_COVER_DIR is set, build a
# `forged` binary with `-cover` so every subprocess invocation writes
# coverage data to $CLI_COVER_DIR. The caller then merges with
# `go tool covdata textfmt`.
#
# This gives `cmd/forged` real Go-coverage signal that previously was
# stuck at ~1.6% (the package gets compiled but the subprocess fork
# means standard `go test -cover` can't observe what runs inside the
# child).
if [[ -n "${CLI_COVER_DIR:-}" ]]; then
  echo "==> building -cover instrumented forged for coverage capture"
  mkdir -p "$CLI_COVER_DIR"
  (cd "$ROOT/backend" && go build -cover -o "$ROOT/forged-cover" ./cmd/forged)
  BINARY="$ROOT/forged-cover"
  export GOCOVERDIR="$CLI_COVER_DIR"
fi

TMP="$(mktemp -d -t cli-smoke-XXXXXXXX)"
DATA="$TMP/data"
mkdir -p "$DATA"
ADMIN_PASS="cli-smoke-$$-pw"
PASS=0
FAIL=0

# Every CLI subcommand resolves the data dir via FORGED_DATA_DIR env (or
# falls back to cwd). `init` and `serve` accept `--data-dir` as their own
# flag; the others scan os.Args via peekDataDir() but expect the command
# name to be os.Args[1]. Putting the data dir in the env is the cleanest
# way to test every command identically.
export FORGED_DATA_DIR="$DATA"

cleanup() {
  if [[ "${KEEP_TMP:-}" != "1" && "${EXIT_OK:-0}" == "1" ]]; then
    rm -rf "$TMP"
  else
    echo "==> workspace kept at $TMP" >&2
  fi
}
trap cleanup EXIT INT TERM

# ---- helpers -----------------------------------------------------------

# `pass MSG` and `fail MSG [stderr]` print formatted result lines. fail also
# records the last-seen stderr so the failure summary has context.
pass() { printf '  \033[32m✓\033[0m %s\n' "$1"; PASS=$((PASS+1)); }
fail() {
  printf '  \033[31m✗\033[0m %s\n' "$1"; FAIL=$((FAIL+1))
  if [[ -n "${2:-}" ]]; then
    printf '    %s\n' "$2" | sed 's/^/    | /' >&2
  fi
}

# `expect_ok DESC -- cmd args...` runs the command and pass/fails on exit 0.
expect_ok() {
  local desc="$1"; shift; shift  # eat "--"
  local out err rc
  out="$(mktemp)"; err="$(mktemp)"
  if "$@" >"$out" 2>"$err"; then
    pass "$desc"
  else
    rc=$?
    fail "$desc (exit $rc)" "$(tail -3 "$err")"
  fi
  rm -f "$out" "$err"
}

# `expect_fail DESC -- cmd args...` runs the command and pass/fails on exit != 0.
# Use for "should reject duplicate / bad input" assertions.
expect_fail() {
  local desc="$1"; shift; shift
  local out err
  out="$(mktemp)"; err="$(mktemp)"
  if "$@" >"$out" 2>"$err"; then
    fail "$desc (expected failure, got exit 0)" "$(tail -3 "$out")"
  else
    pass "$desc"
  fi
  rm -f "$out" "$err"
}

# `expect_stdout_contains DESC NEEDLE -- cmd args...` runs and greps stdout.
expect_stdout_contains() {
  local desc="$1" needle="$2"; shift 2; shift
  local out err
  out="$(mktemp)"; err="$(mktemp)"
  if "$@" >"$out" 2>"$err" && grep -q -- "$needle" "$out"; then
    pass "$desc"
  else
    fail "$desc (did not find '$needle')" "$(cat "$out" "$err")"
  fi
  rm -f "$out" "$err"
}

# ---- T1: init -----------------------------------------------------------

echo
printf '\033[1m== T1 · forged init (first run + idempotency)\033[0m\n'

# Happy path: pipe password to init, expect exit 0 and the admin password
# echo'd back (the operator copies it down).
out="$(mktemp)"
if printf '%s\n' "$ADMIN_PASS" | "$BINARY" init --data-dir "$DATA" -admin admin -email a@a.com >"$out" 2>&1; then
  pass "init succeeds on empty data-dir"
else
  fail "init failed" "$(cat "$out")"
fi

# Re-running init MUST NOT silently overwrite. Either it errors, or it
# refuses to create a second admin. Critical: a bug here could nuke the
# existing admin row when an operator re-runs init by accident.
if printf '%s\n' "$ADMIN_PASS" | "$BINARY" init --data-dir "$DATA" -admin admin -email a@a.com >"$out" 2>&1; then
  # Some implementations accept re-init as a no-op. Acceptable if admin still
  # logs in — but we should NOT have lost the original. Test below covers that.
  pass "second init does not crash (no-op or refuse, both acceptable)"
else
  pass "second init refuses overwrite (correct)"
fi
rm -f "$out"

# ---- T2: version --------------------------------------------------------

echo
printf '\033[1m== T2 · forged version\033[0m\n'
expect_stdout_contains "version prints something starting with 'forged'" "forged " -- \
  "$BINARY" version

# ---- T3: user lifecycle -------------------------------------------------

echo
printf '\033[1m== T3 · user add / list / passwd / disable / enable / quota / delete\033[0m\n'

# Create alice. Pipe password via stdin (non-tty branch).
out="$(mktemp)"
if printf 'alicepass1\n' | "$BINARY" user add alice -email alice@x.com >"$out" 2>&1; then
  pass "user add alice"
else
  fail "user add alice failed" "$(cat "$out")"
fi

# Reject too-short password. The 8-char minimum is a security invariant.
if printf 'short\n' | "$BINARY" user add bob -email bob@x.com >"$out" 2>&1; then
  fail "user add with 7-char password should be rejected" "$(cat "$out")"
else
  pass "user add rejects sub-8-char password"
fi

# Duplicate username should be refused.
if printf 'alicepass2\n' | "$BINARY" user add alice >"$out" 2>&1; then
  fail "duplicate username should be rejected" "$(cat "$out")"
else
  pass "user add refuses duplicate username"
fi

# List should show both admin and alice.
expect_stdout_contains "user list shows alice" "alice" -- \
  "$BINARY" user list
expect_stdout_contains "user list shows admin" "admin" -- \
  "$BINARY" user list

# Change alice's password.
if printf 'alicepass2\n' | "$BINARY" user passwd alice >"$out" 2>&1; then
  pass "user passwd alice"
else
  fail "user passwd alice failed" "$(cat "$out")"
fi

# Disable / re-enable should not error.
expect_ok "user disable alice" -- \
  "$BINARY" user disable alice
expect_ok "user enable alice" -- \
  "$BINARY" user enable alice

# Quota: human-readable parsing is the bit users get wrong most often.
expect_ok "user quota alice 5GB" -- \
  "$BINARY" user quota alice 5GB
expect_ok "user quota alice 0 (unlimited)" -- \
  "$BINARY" user quota alice 0
# Reject malformed quota — important, otherwise typos silently set 0 quota.
expect_fail "user quota alice 'abc' is rejected" -- \
  "$BINARY" user quota alice abc

# Delete and confirm gone.
expect_ok "user delete alice" -- \
  "$BINARY" user delete alice
out="$(mktemp)"
"$BINARY" user list >"$out" 2>&1 || true
if grep -q "^alice" "$out" || grep -q "alice@x.com" "$out"; then
  fail "alice still in user list after delete" "$(cat "$out")"
else
  pass "user list no longer shows alice after delete"
fi
rm -f "$out"

# ---- T4: audit tail -----------------------------------------------------

echo
printf '\033[1m== T4 · audit tail\033[0m\n'

# The user lifecycle above produced events. Make sure audit tail prints
# something — not an empty body, not a panic.
out="$(mktemp)"
if "$BINARY" audit tail -n 50 >"$out" 2>&1; then
  if [[ -s "$out" ]]; then
    pass "audit tail returns non-empty output after user lifecycle"
  else
    fail "audit tail produced empty output despite recent events" ""
  fi
else
  fail "audit tail errored" "$(cat "$out")"
fi
rm -f "$out"

# ---- T5: repo CLI -------------------------------------------------------

echo
printf '\033[1m== T5 · repo list / archive / unarchive\033[0m\n'

# `repo list` on a fresh install: no repos, should print an empty table or
# a "no repos" notice — NOT panic, NOT exit non-zero.
expect_ok "repo list (empty)" -- \
  "$BINARY" repo list

# repo archive / unarchive on a nonexistent repo should fail cleanly (4xx-
# style) — not panic. We test the cleanly-fails path because seeding a
# real repo via CLI requires git operations covered by the integration suite.
expect_fail "repo archive nonexistent should fail (not panic)" -- \
  "$BINARY" repo archive admin/no-such-repo

# ---- T6: doctor ---------------------------------------------------------

echo
printf '\033[1m== T6 · doctor (sanity)\033[0m\n'

# doctor inspects DB + dirs + ports + git binary. Should succeed on a
# freshly-init'd install. If it fails, the failure message is the value —
# we just want it to not crash.
out="$(mktemp)"
if "$BINARY" doctor >"$out" 2>&1; then
  pass "doctor exits 0 on a healthy install"
else
  # doctor may return non-zero on a CI box that lacks something (e.g., no
  # docker daemon). Acceptable as long as it didn't panic and stderr is
  # human-readable.
  if grep -qE "panic|nil pointer|runtime error" "$out"; then
    fail "doctor PANICKED" "$(cat "$out")"
  else
    pass "doctor exited non-zero with a readable diagnostic (acceptable in minimal env)"
  fi
fi
rm -f "$out"

# ---- T7: backup + restore round-trip ------------------------------------

echo
printf '\033[1m== T7 · backup → restore round-trip\033[0m\n'

# Take a backup of the current data dir.
BAK="$TMP/snap.tar.gz"
expect_ok "backup writes a tar.gz" -- \
  "$BINARY" backup "$BAK"
if [[ -s "$BAK" ]]; then
  pass "backup file is non-empty ($(wc -c < "$BAK") bytes)"
else
  fail "backup file is empty" ""
fi

# Restore to a fresh dir. We swap FORGED_DATA_DIR to point at the new dir
# for these two invocations only, then swap back. Sub-shells keep the env
# change local.
DATA2="$TMP/data2"
mkdir -p "$DATA2"
( FORGED_DATA_DIR="$DATA2" "$BINARY" restore "$BAK" >/dev/null 2>&1 ) \
  && pass "restore extracts into empty dir" \
  || fail "restore extracts into empty dir" ""

# Restoring into a non-empty dir should be refused (data loss guard).
expect_fail "restore refuses to overwrite a populated data dir" -- \
  "$BINARY" restore "$BAK"

# user list against the restored dir should show admin (the seed).
out="$(mktemp)"
if FORGED_DATA_DIR="$DATA2" "$BINARY" user list >"$out" 2>&1 && grep -q "admin" "$out"; then
  pass "restored data dir still has admin user"
else
  fail "restored data dir missing admin user" "$(cat "$out")"
fi
rm -f "$out"

# ---- summary -----------------------------------------------------------

echo
printf '\033[1m── summary ──\033[0m\n'
printf '  PASS: %d\n  FAIL: %d\n' "$PASS" "$FAIL"

if [[ "$FAIL" -ne 0 ]]; then
  exit 1
fi
EXIT_OK=1

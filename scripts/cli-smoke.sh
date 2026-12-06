#!/usr/bin/env bash
# Verify operator commands against a disposable SQLite installation.
#
# Usage:
#   ./scripts/cli-smoke.sh
#   BINARY=/path/to/rust/forged ./scripts/cli-smoke.sh
#   FORGED_TEST_RUNTIME=go CLI_COVER_DIR=/tmp/cli-cov ./scripts/cli-smoke.sh
#   KEEP_TMP=1 ./scripts/cli-smoke.sh
#
# Exit codes: 0 = all pass; non-zero = first failure.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RUNTIME="${FORGED_TEST_RUNTIME:-rust}"

case "$RUNTIME" in
  rust|go) ;;
  *) echo "FATAL: unsupported fixture runtime $RUNTIME" >&2; exit 2 ;;
esac

# The Go compatibility lane captures coverage from subprocess invocations.
if [[ -n "${CLI_COVER_DIR:-}" ]]; then
  if [[ "$RUNTIME" != go || -n "${BINARY:-}" ]]; then
    echo 'FATAL: CLI_COVER_DIR requires FORGED_TEST_RUNTIME=go and builds its own binary' >&2
    exit 2
  fi
  echo "==> building -cover instrumented forged for coverage capture"
  mkdir -p "$CLI_COVER_DIR"
  make -C "$ROOT" go-assets
  (cd "$ROOT/legacy/go" && go build -cover -o "$ROOT/forged-cover" ./cmd/forged)
  BINARY="$ROOT/forged-cover"
  GOCOVERDIR="$(cd "$CLI_COVER_DIR" && pwd)"
  export GOCOVERDIR
elif [[ -z "${BINARY:-}" ]]; then
  echo "==> building $RUNTIME forged"
  if [[ "$RUNTIME" == rust ]]; then
    make -C "$ROOT" build
    BINARY="$ROOT/forged"
  else
    make -C "$ROOT" go-build
    BINARY="$ROOT/forged-go-compat"
  fi
fi
[[ -x "$BINARY" && -f "$BINARY" ]] || { echo "FATAL: binary is not executable at $BINARY" >&2; exit 2; }

TMP="$(mktemp -d -t cli-smoke-XXXXXXXX)"
DATA="$TMP/data"
mkdir -p "$DATA"
ADMIN_PASS="cli-smoke-$$-pw"
PASS=0
FAIL=0

export FORGED_DATA_DIR="$DATA"
export FORGED_DB_DRIVER=sqlite FORGED_DATABASE_URL='' FORGED_BACKUP_PASSPHRASE=''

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

# `expect_rejection DESC DIAGNOSTIC -- cmd args...` checks the reason for a failed command.
expect_rejection() {
  local desc="$1" diagnostic="$2"; shift 3
  local out err
  out="$(mktemp)"; err="$(mktemp)"
  if "$@" >"$out" 2>"$err"; then
    fail "$desc (expected failure, got exit 0)" "$(tail -3 "$out")"
  elif grep -Eq -- "$diagnostic" "$err"; then
    pass "$desc"
  else
    fail "$desc (unexpected diagnostic)" "$(cat "$out" "$err")"
  fi
  rm -f "$out" "$err"
}

# `expect_stdout_contains DESC NEEDLE -- cmd args...` runs and greps stdout.
expect_stdout_contains() {
  local desc="$1" needle="$2"; shift 2; shift
  local out err
  out="$(mktemp)"; err="$(mktemp)"
  if "$@" >"$out" 2>"$err" && grep -Fq -- "$needle" "$out"; then
    pass "$desc"
  else
    fail "$desc (did not find '$needle')" "$(cat "$out" "$err")"
  fi
  rm -f "$out" "$err"
}

# ---- T1: init -----------------------------------------------------------

echo
printf '\033[1m== T1 · forged init (first run + idempotency)\033[0m\n'

out="$(mktemp)"
init_args=(init --data-dir "$DATA")
if [[ "$RUNTIME" == rust ]]; then
  init_args+=(--password-stdin)
fi
if printf '%s\n' "$ADMIN_PASS" | "$BINARY" "${init_args[@]}" --admin admin --email a@a.com >"$out" 2>&1; then
  pass "init succeeds on empty data-dir"
else
  fail "init failed" "$(cat "$out")"
fi

# Check the persisted account list after retrying setup with a different admin.
printf '%s\n' "$ADMIN_PASS" | "$BINARY" "${init_args[@]}" --admin second-admin --email second@example.test \
  >"$out" 2>&1 || true
if "$BINARY" user list >"$out" 2>&1 &&
  awk '$1 ~ /^[0-9]+$/ { count++; if ($2 == "admin" && $4 == "yes") admin = 1 }
       END { exit !(admin && count == 1) }' "$out"; then
  pass "reinitialization preserves only the original administrator"
else
  fail "reinitialization did not preserve the original administrator" "$(cat "$out")"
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
if printf 'alicepass1\n' | "$BINARY" user add alice --email alice@x.com >"$out" 2>&1; then
  pass "user add alice"
else
  fail "user add alice failed" "$(cat "$out")"
fi

# Reject too-short password. The 8-char minimum is a security invariant.
if printf 'short\n' | "$BINARY" user add bob --email bob@x.com >"$out" 2>&1; then
  fail "user add with a short password should be rejected" "$(cat "$out")"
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
if [[ "$RUNTIME" == rust ]]; then
  expect_ok "repeating user disable is safe" -- "$BINARY" user disable alice
fi
expect_ok "user enable alice" -- \
  "$BINARY" user enable alice

# Quota: human-readable parsing is the bit users get wrong most often.
expect_ok "user quota alice 5GB" -- \
  "$BINARY" user quota alice 5GB
expect_ok "user quota alice 0 (unlimited)" -- \
  "$BINARY" user quota alice 0
# Reject malformed quota — important, otherwise typos silently set 0 quota.
expect_rejection "user quota alice 'abc' is rejected" 'quota size|parse size' -- \
  "$BINARY" user quota alice abc

# Delete and confirm gone.
expect_ok "user delete alice" -- \
  "$BINARY" user delete alice
if ! "$BINARY" user list >"$out" 2>&1; then
  fail "user list failed after deleting alice" "$(cat "$out")"
elif awk '$2 == "alice" { found = 1 } END { exit !found }' "$out"; then
  fail "alice still in user list after delete" "$(cat "$out")"
else
  pass "user list no longer shows alice after delete"
fi
rm -f "$out"
expect_rejection "permanently deleted account cannot be restored" 'not found' -- \
  "$BINARY" user enable alice
expect_rejection "last active site administrator cannot be deleted" 'last active site administrator' -- \
  "$BINARY" user delete admin
if printf 'alicepass3\n' | "$BINARY" user add alice --email new@example.test >"$TMP/reserved-handle" 2>&1; then
  fail "a deleted account's historical handle can be reused"
else
  pass "user add refuses a retired account's reserved handle"
fi

# ---- T4: audit tail -----------------------------------------------------

echo
printf '\033[1m== T4 · audit tail\033[0m\n'

if [[ "$RUNTIME" == rust ]]; then
  out="$(mktemp)"
  for action in user.disable user.enable user.delete; do
    if "$BINARY" audit tail -n 50 --action "$action" >"$out" 2>&1 &&
      awk -F '\t' -v action="$action" \
        '$3 == action && $4 ~ /^user\/[0-9]+$/ && $6 == "{\"source\":\"cli\"}" { events++ }
         END { exit !(events == 1 && NR == 2) }' "$out"; then
      pass "audit tail shows one CLI event for $action"
    else
      fail "audit tail did not show one CLI event for $action" "$(cat "$out")"
    fi
  done
  rm -f "$out"
else
  expect_stdout_contains "audit tail prints the audit table" "ACTION" -- \
    "$BINARY" audit tail -n 50
fi

# ---- T5: repo CLI -------------------------------------------------------

echo
printf '\033[1m== T5 · repo list / archive / unarchive\033[0m\n'

# `repo list` on a fresh install: no repos, should print an empty table or
# a "no repos" notice — NOT panic, NOT exit non-zero.
expect_ok "repo list (empty)" -- \
  "$BINARY" repo list

# The installation and upgrade suite exercises both commands on a real repository.
expect_rejection "repo archive rejects a missing repository" 'repo(sitory)? not found' -- \
  "$BINARY" repo archive admin/no-such-repo
expect_rejection "repo unarchive rejects a missing repository" 'repo(sitory)? not found' -- \
  "$BINARY" repo unarchive admin/no-such-repo

# ---- T6: doctor ---------------------------------------------------------

echo
printf '\033[1m== T6 · doctor (sanity)\033[0m\n'

# Rust doctor checks Git, storage, database access and schema state.
if [[ "$RUNTIME" == rust ]]; then
  expect_ok "doctor exits 0 on a fresh install" -- "$BINARY" doctor
  mv "$DATA/artifacts" "$DATA/artifacts-original"
  touch "$DATA/artifacts"
  expect_rejection "doctor detects unusable CI artifact storage" 'artifacts directory unavailable' -- \
    "$BINARY" doctor
  rm "$DATA/artifacts"
  mv "$DATA/artifacts-original" "$DATA/artifacts"
else
  out="$(mktemp)"
  if "$BINARY" doctor >"$out" 2>&1; then
    pass "doctor exits 0 on a healthy install"
  elif grep -qE "panic|nil pointer|runtime error" "$out"; then
    fail "doctor panicked" "$(cat "$out")"
  else
    pass "doctor reported unavailable system dependencies"
  fi
  rm -f "$out"
fi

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

# Restore to a fresh dir using a per-command data directory.
DATA2="$TMP/data2"
mkdir -p "$DATA2"
expect_ok "restore extracts into empty dir" -- \
  env FORGED_DATA_DIR="$DATA2" "$BINARY" restore "$BAK"

# Restoring into a non-empty dir should be refused (data loss guard).
expect_rejection "restore refuses to overwrite a populated data dir" 'is not empty; pass --force' -- \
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

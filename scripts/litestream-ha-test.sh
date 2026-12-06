#!/usr/bin/env bash
# litestream-ha-test.sh — end-to-end verification of Litestream replication
# for forged.db against S3 and SFTP replicas.
#
# Usage:
#   scripts/litestream-ha-test.sh [s3|sftp|file|all]      (default: all)
#
#   LS_TEST_MODE=auto|docker|fake   how to provide the S3/SFTP server
#       docker: MinIO (minio/minio) + atmoz/sftp containers
#       fake:   loopback Rust S3 and SFTP fixtures from backend/tools/litestream-fixtures
#       auto:   docker if `docker ps` works, else fake        (default)
#   FORGED_BIN=/path/to/forged      use a prebuilt Rust binary
#   KEEP_WORK=1                     keep the temp workspace on success
#
# For each backend it proves, using the config `forged replicate` generates:
#   1. `forged replicate <url>` starts litestream and ships LTX files to the
#      replica while `forged serve` is live and taking writes over HTTP.
#   2. A restore taken WHILE the primary is still running already contains
#      the latest write (RPO ≈ seconds).
#   3. After the primary stops, a restore into a fresh dir passes
#      PRAGMA integrity_check and has identical per-table row counts.
#   4. `forged serve` boots on the restored db and paired repository volume.
#      Admin login, issues and the original Git commit remain accessible.
#   5. (s3) the bare-URL restore form shown in docs/DEPLOY.md works too, and
#      litestream's Prometheus metrics used in deploy/prometheus-alerts.yml exist.
#
# Requires: Git, Litestream (>= 0.5), sqlite3, curl, jq and Python 3. The
# source build uses the Rust and web toolchains. SFTP needs ssh-keygen.
# The Docker SFTP backend also needs ssh-keyscan.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BACKENDS="${1:-all}"
MODE="${LS_TEST_MODE:-auto}"
TMPROOT="${TMPDIR:-/tmp}"
WORK="$(mktemp -d "${TMPROOT%/}/forged-litestream-XXXXXX")"
ADMIN_PASS="ha-test-$$-$RANDOM"
ACCESS_KEY="minioadmin"
SECRET_KEY="minioadmin"
BUCKET="forged-backup"
SFTP_USER="backup"
MINIO_NAME="forged-ha-minio-$$"
SFTP_NAME="forged-ha-sftp-$$"

PIDS=""
REPLICATE_PID=""
REPLICATE_LOG=""
CONTAINERS=""
ok=0

litestream_pid() {
  ps -axo pid=,command= | awk -v expected="litestream replicate -config $1" '
    { pid=$1; sub(/^[[:space:]]*[0-9]+[[:space:]]+/, ""); if ($0 == expected) print pid }
  '
}

cleanup() {
  set +e
  if [[ -n "$REPLICATE_PID" ]]; then
    stop_pid "$REPLICATE_PID"
    local config
    config="$(sed -n 's/^ *litestream config: //p' "$REPLICATE_LOG")"
    if [[ "$config" == "$WORK/"* ]]; then
      for p in $(litestream_pid "$config"); do stop_pid "$p"; done
    fi
  fi
  for p in $PIDS; do kill "$p" 2>/dev/null; done
  sleep 1
  for p in $PIDS; do kill -9 "$p" 2>/dev/null; done
  for c in $CONTAINERS; do docker rm -f "$c" >/dev/null 2>&1; done
  if [[ "$ok" == "1" && -z "${KEEP_WORK:-}" ]]; then
    rm -rf "$WORK"
  else
    echo "==> workspace kept at $WORK"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

die() { echo "FAIL: $*" >&2; exit 1; }
step() { echo "==> $*"; }

for bin in git litestream sqlite3 curl jq python3; do
  command -v "$bin" >/dev/null || die "missing required tool: $bin"
done
LS_VER="$(litestream version 2>/dev/null || true)"
case "$LS_VER" in
  0.3.*|v0.3.*) die "litestream $LS_VER found; forged's generated config needs >= 0.5" ;;
esac

case "$MODE" in
  auto) if command -v docker >/dev/null && docker ps >/dev/null 2>&1; then MODE=docker; else MODE=fake; fi ;;
  docker|fake) ;;
  *) die "LS_TEST_MODE must be auto, docker or fake" ;;
esac
step "mode=$MODE litestream=$LS_VER work=$WORK"

free_port() {
  python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'
}

wait_for() { # wait_for <seconds> <cmd...>
  local n="$1"; shift
  for _ in $(seq 1 "$n"); do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 1
  done
  return 1
}

# ---------------------------------------------------------------- binaries --
FORGED="${FORGED_BIN:-}"
if [[ -z "$FORGED" ]]; then
  step "building Rust forged"
  CARGO_TARGET_DIR="$WORK/target" make -C "$ROOT" rust-build
  FORGED="$WORK/target/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}release/forged"
fi
if [[ "$MODE" == "fake" && "$BACKENDS" != "file" ]]; then
  command -v cargo >/dev/null || die "Cargo is required to build the storage fixtures"
  step "building Rust S3/SFTP fixtures"
  CARGO_TARGET_DIR="$WORK/target" cargo build --locked --manifest-path "$ROOT/backend/Cargo.toml" \
    --package forged-litestream-fixtures --features fixtures
  FIXTURES="$WORK/target/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}debug/forged-litestream-fixtures"
fi

# ---------------------------------------------------------- replica servers --
S3_ENDPOINT=""
start_s3() {
  if [[ "$MODE" == "docker" ]]; then
    local port; port="$(free_port)"
    S3_ENDPOINT="http://127.0.0.1:$port"
    docker run -d --name "$MINIO_NAME" -p "127.0.0.1:$port:9000" \
      -e "MINIO_ROOT_USER=$ACCESS_KEY" -e "MINIO_ROOT_PASSWORD=$SECRET_KEY" \
      minio/minio:latest server /data >/dev/null
    CONTAINERS="$CONTAINERS $MINIO_NAME"
    wait_for 60 curl -fs "$S3_ENDPOINT/minio/health/ready" || die "MinIO never became ready"
    docker exec "$MINIO_NAME" mc alias set local http://127.0.0.1:9000 "$ACCESS_KEY" "$SECRET_KEY" >/dev/null
    docker exec "$MINIO_NAME" mc mb --ignore-existing "local/$BUCKET" >/dev/null
  else
    local log="$WORK/fake-s3.log"
    "$FIXTURES" s3 --addr 127.0.0.1:0 --root "$WORK/s3-root" --bucket "$BUCKET" \
      --access-key "$ACCESS_KEY" --secret-key "$SECRET_KEY" >"$log" 2>&1 &
    PIDS="$PIDS $!"
    wait_for 30 grep -q '^READY 127\.0\.0\.1:' "$log" || { cat "$log"; die "S3 fixture never became ready"; }
    S3_ENDPOINT="http://$(awk '/^READY / {print $2; exit}' "$log")"
  fi
  echo "    S3 endpoint $S3_ENDPOINT bucket=$BUCKET"
}

SFTP_PORT=""
SFTP_DIR=""
start_sftp() {
  command -v ssh-keygen >/dev/null || die "SFTP requires ssh-keygen"
  rm -f "$WORK/sftp_key" "$WORK/sftp_key.pub"
  ssh-keygen -q -t ed25519 -N '' -f "$WORK/sftp_key"
  if [[ "$MODE" == "docker" ]]; then
    command -v ssh-keyscan >/dev/null || die "Docker SFTP requires ssh-keyscan"
    SFTP_PORT="$(free_port)"
    docker run -d --name "$SFTP_NAME" -p "127.0.0.1:$SFTP_PORT:22" \
      -v "$WORK/sftp_key.pub:/home/$SFTP_USER/.ssh/keys/id.pub:ro" \
      atmoz/sftp:latest "$SFTP_USER::1001::upload" >/dev/null
    CONTAINERS="$CONTAINERS $SFTP_NAME"
    SFTP_DIR="/upload/forged" # atmoz chroots the user to /home/<user>
    wait_for 60 sh -c "ssh-keyscan -T 2 -t ed25519 -p $SFTP_PORT 127.0.0.1 2>/dev/null | grep -q ssh-ed25519" \
      || die "SFTP server never answered on :$SFTP_PORT"
    ssh-keyscan -T 2 -t ed25519 -p "$SFTP_PORT" 127.0.0.1 2>/dev/null >"$WORK/sftp_hostkey"
  else
    local log="$WORK/fake-sftp.log" address
    "$FIXTURES" sftp --addr 127.0.0.1:0 --root "$WORK/sftp-root" --user "$SFTP_USER" \
      --authorized-key "$WORK/sftp_key.pub" --host-key-out "$WORK/sftp_hostkey" >"$log" 2>&1 &
    PIDS="$PIDS $!"
    wait_for 30 grep -q '^READY 127\.0\.0\.1:' "$log" || { cat "$log"; die "SFTP fixture never became ready"; }
    address="$(awk '/^READY / {print $2; exit}' "$log")"
    SFTP_PORT="${address##*:}"
    SFTP_DIR="/forged"
  fi
  echo "    SFTP 127.0.0.1:$SFTP_PORT dir=$SFTP_DIR (host key pinned)"
}

# ------------------------------------------------------------ forged helpers --
SERVE_PID=""
BASE=""
JAR=""
serve() { # serve <data-dir> <log>
  local http ssh
  http="$(free_port)"; ssh="$(free_port)"
  BASE="http://127.0.0.1:$http"
  FORGED_BACKUP_SCHEDULE_HOURS=0 "$FORGED" serve --data-dir "$1" \
    --http "127.0.0.1:$http" --ssh "127.0.0.1:$ssh" >>"$2" 2>&1 &
  SERVE_PID=$!
  PIDS="$PIDS $SERVE_PID"
  wait_for 60 curl -fs "$BASE/readyz" || { tail -30 "$2"; die "forged serve never ready"; }
}

stop_pid() { # graceful stop + wait
  kill "$1" 2>/dev/null || true
  for _ in $(seq 1 20); do kill -0 "$1" 2>/dev/null || return 0; sleep 0.5; done
  kill -9 "$1" 2>/dev/null || true
}

login() {
  JAR="$WORK/cookies-$RANDOM.txt"
  curl -fsS -c "$JAR" "$BASE/api/health" >/dev/null
  curl -fsS -b "$JAR" -c "$JAR" -H 'Content-Type: application/json' \
    -d "{\"username\":\"admin\",\"password\":\"$ADMIN_PASS\"}" "$BASE/api/auth/login" >/dev/null \
    || die "admin login failed against $BASE"
}

api() { # api METHOD PATH [JSON]
  local csrf
  csrf="$(awk '!/^#/ && NF>=7 && $6=="forged_csrf" {print $7; exit}' "$JAR")"
  if [[ -n "${3:-}" ]]; then
    curl -fsS -X "$1" -b "$JAR" -c "$JAR" -H "X-CSRF-Token: $csrf" \
      -H 'Content-Type: application/json' -d "$3" "$BASE$2"
  else
    curl -fsS -X "$1" -b "$JAR" -c "$JAR" -H "X-CSRF-Token: $csrf" "$BASE$2"
  fi
}

table_counts() { # stable "table|rows" listing for a db
  local db="$1" t
  for t in $(sqlite3 "$db" "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name"); do
    echo "$t|$(sqlite3 "$db" "SELECT count(*) FROM \"$t\"")"
  done
}

# ----------------------------------------------------------- one round-trip --
run_backend() {
  local kind="$1" url="$2"; shift 2
  local dir="$WORK/$kind"
  local data="$dir/data" lslog="$dir/replicate.log" cfg="$dir/litestream.yml"
  local extra=("$@")
  mkdir -p "$data"
  step "[$kind] seed primary + start forged serve"
  printf '%s\n' "$ADMIN_PASS" | "$FORGED" --data-dir "$data" init --admin admin --email admin@ha.test --password-stdin >"$dir/init.log" 2>&1 \
    || { cat "$dir/init.log"; die "forged init"; }
  serve "$data" "$dir/serve.log"
  local primary_pid="$SERVE_PID"
  login
  api POST /api/repos '{"name":"ha-repo","is_private":false}' >/dev/null
  api POST /api/repos/admin/ha-repo/init '{"branch":"main","content":"# HA fixture\n"}' >/dev/null
  local original_ref
  original_ref="$(git ls-remote --exit-code "$BASE/admin/ha-repo.git" refs/heads/main)"
  api POST /api/repos/admin/ha-repo/issues '{"title":"before-replication","description":"written before litestream started"}' >/dev/null

  step "[$kind] forged replicate $url"
  "$FORGED" replicate --data-dir "$data" ${extra[@]+"${extra[@]}"} --config-only "$url" >"$cfg" \
    || die "forged replicate --config-only failed"
  sed 's/^/    | /' "$cfg"
  local metrics_port; metrics_port="$(free_port)"
  REPLICATE_LOG="$lslog"
  TMPDIR="$dir" "$FORGED" replicate --data-dir "$data" ${extra[@]+"${extra[@]}"} \
    --metrics-addr "127.0.0.1:$metrics_port" "$url" >"$lslog" 2>&1 &
  REPLICATE_PID=$!
  wait_for 10 grep -q '^[[:space:]]*litestream config:' "$lslog" || { cat "$lslog"; die "[$kind] Litestream config was not created"; }
  local tmpcfg; tmpcfg="$(sed -n 's/^ *litestream config: //p' "$lslog")"
  [[ "$tmpcfg" == "$dir/"* ]] || die "[$kind] Litestream config escaped the fixture directory"
  wait_for 30 grep -qE 'ltx file uploaded|snapshot complete' "$lslog" || { cat "$lslog"; die "[$kind] nothing replicated in 30s"; }
  echo "    ✓ litestream uploading"

  # Writes made after replication started must ship as incremental LTX.
  for i in 1 2 3; do
    api POST /api/repos/admin/ha-repo/issues "{\"title\":\"after-replication-$i\",\"description\":\"live write\"}" >/dev/null
  done
  printf '%s\n' "carol-password-123" | "$FORGED" user add --data-dir "$data" carol --email carol@ha.test >/dev/null 2>&1 \
    || die "[$kind] user add on live db"

  step "[$kind] restore while primary is live (RPO check)"
  local live="$dir/live-restore.db" got=""
  for _ in $(seq 1 20); do
    rm -f "$live" "$live-shm" "$live-wal"
    if litestream restore -config "$cfg" -o "$live" "$data/forged.db" >"$dir/live-restore.log" 2>&1; then
      got="$(sqlite3 "$live" "SELECT count(*) FROM issues WHERE title LIKE 'after-replication-%'")"
      [[ "$got" == "3" ]] && break
    fi
    sleep 1
  done
  [[ "$got" == "3" ]] || { cat "$dir/live-restore.log" "$lslog" | tail -40; die "[$kind] live restore missing recent writes (got '$got')"; }
  echo "    ✓ live restore already has the latest issue"

  # Metrics the alerts in deploy/prometheus-alerts.yml depend on.
  # (litestream_replica_operation_errors_total only appears after an error.)
  curl -fs "http://127.0.0.1:$metrics_port/metrics" >"$dir/metrics.txt" || die "[$kind] litestream metrics endpoint"
  local metrics="litestream_db_size litestream_txid litestream_sync_error_count"
  # file:// replicas don't report per-operation counters; remote ones must.
  [[ "$kind" == "file" ]] || metrics="$metrics litestream_replica_operation_total{operation=\"PUT\""
  for m in $metrics; do
    grep -qF "$m" "$dir/metrics.txt" || die "[$kind] metric $m missing from --metrics-addr endpoint"
  done
  echo "    ✓ prometheus metrics exposed (--metrics-addr)"

  step "[$kind] stop primary, final sync, restore into fresh dir"
  stop_pid "$primary_pid"
  sleep 3 # > sync-interval (1s)
  stop_pid "$REPLICATE_PID"
  # SIGTERM to `forged replicate` must reach litestream (final sync) and not
  # leave it running as an orphan or leak the temp config.
  [[ -z "$(litestream_pid "$tmpcfg")" ]] || die "[$kind] litestream orphaned after forged replicate stopped"
  REPLICATE_PID=""
  [[ ! -e "$tmpcfg" ]] || die "[$kind] temp config $tmpcfg left behind"
  grep -q 'litestream shut down' "$lslog" || die "[$kind] litestream did not shut down cleanly"
  grep -qi 'level=ERROR' "$lslog" && { grep -i 'level=ERROR' "$lslog" | head; die "[$kind] litestream logged errors"; }

  local rdata="$dir/restored"
  mkdir -p "$rdata"
  litestream restore -config "$cfg" -o "$rdata/forged.db" "$data/forged.db" >"$dir/restore.log" 2>&1 \
    || { cat "$dir/restore.log"; die "[$kind] litestream restore"; }
  [[ "$(sqlite3 "$rdata/forged.db" 'PRAGMA integrity_check')" == "ok" ]] || die "[$kind] integrity_check"
  # Copy the repository volume from the same stopped primary. Litestream ships SQLite only.
  cp -R "$data/repos" "$rdata/repos"
  table_counts "$data/forged.db" >"$dir/counts.primary"
  table_counts "$rdata/forged.db" >"$dir/counts.restored"
  diff -u "$dir/counts.primary" "$dir/counts.restored" || die "[$kind] row counts differ"
  echo "    ✓ integrity ok, $(wc -l <"$dir/counts.primary" | tr -d ' ') tables with identical row counts"

  if [[ "$kind" == "s3" ]]; then
    # Bare-URL form from docs/DEPLOY.md (no config file; creds from env).
    local q="endpoint=$S3_ENDPOINT&region=us-east-1&forcePathStyle=true"
    litestream restore -o "$dir/url-restore.db" "s3://$BUCKET/forged?$q" >"$dir/url-restore.log" 2>&1 \
      || { cat "$dir/url-restore.log"; die "[$kind] URL-form restore"; }
    [[ "$(sqlite3 "$dir/url-restore.db" 'SELECT count(*) FROM issues')" == "4" ]] || die "[$kind] URL-form restore content"
    echo "    ✓ URL-form restore works"
  fi

  step "[$kind] forged serve on restored db"
  serve "$rdata" "$dir/serve-restored.log"
  login
  local titles users restored_ref
  titles="$(api GET /api/repos/admin/ha-repo/issues | jq -r '.[].title' | sort | tr '\n' ' ')"
  [[ "$titles" == "after-replication-1 after-replication-2 after-replication-3 before-replication " ]] \
    || die "[$kind] restored issues via API: '$titles'"
  users="$("$FORGED" user list --data-dir "$rdata" 2>/dev/null | grep -c 'carol' || true)"
  [[ "$users" -ge 1 ]] || die "[$kind] restored db missing user carol"
  restored_ref="$(git ls-remote --exit-code "$BASE/admin/ha-repo.git" refs/heads/main)"
  [[ "$restored_ref" == "$original_ref" ]] || die "[$kind] restored Git main differs from the primary"
  stop_pid "$SERVE_PID"
  echo "    ✓ restored forged serves the original Git commit, 4 issues, admin login and user carol"
}

# --------------------------------------------------------------------- main --
export AWS_ACCESS_KEY_ID="$ACCESS_KEY" AWS_SECRET_ACCESS_KEY="$SECRET_KEY"
export FORGED_DB_DRIVER=sqlite FORGED_REPOSITORY_LAYOUT=id
case "$BACKENDS" in
  all) BACKENDS="file s3 sftp" ;;
  s3|sftp|file) ;;
  *) die "usage: $0 [s3|sftp|file|all]" ;;
esac

for b in $BACKENDS; do
  case "$b" in
    file)
      run_backend file "file://$WORK/file-replica/forged"
      ;;
    s3)
      start_s3
      run_backend s3 "s3://$BUCKET/forged?endpoint=$S3_ENDPOINT&region=us-east-1&forcePathStyle=true"
      ;;
    sftp)
      start_sftp
      run_backend sftp "sftp://$SFTP_USER@127.0.0.1:$SFTP_PORT$SFTP_DIR" \
        --sftp-key "$WORK/sftp_key" --sftp-host-key-file "$WORK/sftp_hostkey"
      ;;
  esac
done

ok=1
echo ""
echo "================================================================"
echo "✓ Litestream round-trip verified ($MODE): $BACKENDS"
echo "================================================================"

#!/usr/bin/env bash
# litestream-ha-test.sh — end-to-end verification of Litestream replication
# for forged.db against S3 and SFTP replicas.
#
# Usage:
#   scripts/litestream-ha-test.sh [s3|sftp|file|all]      (default: all)
#
#   LS_TEST_MODE=auto|docker|fake   how to provide the S3/SFTP server
#       docker: MinIO (minio/minio) + atmoz/sftp containers
#       fake:   in-process gofakes3 / pkg/sftp servers from
#               scripts/litestream-fakes (needs only Go, no Docker)
#       auto:   docker if `docker ps` works, else fake        (default)
#   FORGED_BIN=/path/to/forged      skip building forged
#   KEEP_WORK=1                     keep the temp workspace on success
#
# For each backend it proves, using the config `forged replicate` generates:
#   1. `forged replicate <url>` starts litestream and ships LTX files to the
#      replica while `forged serve` is live and taking writes over HTTP.
#   2. A restore taken WHILE the primary is still running already contains
#      the latest write (RPO ≈ seconds).
#   3. After the primary stops, a restore into a fresh dir passes
#      PRAGMA integrity_check and has identical per-table row counts.
#   4. `forged serve` boots on the restored db, the admin can log in and the
#      repo + issues come back over the API.
#   5. (s3) the bare-URL restore form shown in docs/DEPLOY.md works too, and
#      litestream's Prometheus metrics used in deploy/prometheus-alerts.yml exist.
#
# Requires: go, litestream (>= 0.5), sqlite3, curl, jq, python3, ssh-keygen,
# ssh-keyscan; docker only for LS_TEST_MODE=docker.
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
LS_CFGS=""
CONTAINERS=""
ok=0

cleanup() {
  set +e
  for p in $PIDS; do kill "$p" 2>/dev/null; done
  sleep 1
  for p in $PIDS; do kill -9 "$p" 2>/dev/null; done
  for f in $LS_CFGS; do pkill -f "litestream replicate -config $f" 2>/dev/null; done
  for c in $CONTAINERS; do docker rm -f "$c" >/dev/null 2>&1; done
  if [[ "$ok" == "1" && -z "${KEEP_WORK:-}" ]]; then
    rm -rf "$WORK"
  else
    echo "==> workspace kept at $WORK"
  fi
}
trap cleanup EXIT INT TERM

die() { echo "FAIL: $*" >&2; exit 1; }
step() { echo "==> $*"; }

for bin in go litestream sqlite3 curl jq python3 ssh-keygen ssh-keyscan; do
  command -v "$bin" >/dev/null || die "missing required tool: $bin"
done
LS_VER="$(litestream version 2>/dev/null || true)"
case "$LS_VER" in
  0.3.*|v0.3.*) die "litestream $LS_VER found; forged's generated config needs >= 0.5" ;;
esac

if [[ "$MODE" == "auto" ]]; then
  if command -v docker >/dev/null && docker ps >/dev/null 2>&1; then MODE=docker; else MODE=fake; fi
fi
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
  step "building forged"
  (cd "$ROOT/backend" && go build -o "$WORK/forged" ./cmd/forged)
  FORGED="$WORK/forged"
fi
if [[ "$MODE" == "fake" && "$BACKENDS" != "file" ]]; then
  step "building in-process S3/SFTP fakes"
  (cd "$ROOT/scripts/litestream-fakes" && go build -o "$WORK/litestream-fakes" .)
fi

# ---------------------------------------------------------- replica servers --
S3_ENDPOINT=""
start_s3() {
  local port; port="$(free_port)"
  S3_ENDPOINT="http://127.0.0.1:$port"
  if [[ "$MODE" == "docker" ]]; then
    docker run -d --name "$MINIO_NAME" -p "127.0.0.1:$port:9000" \
      -e "MINIO_ROOT_USER=$ACCESS_KEY" -e "MINIO_ROOT_PASSWORD=$SECRET_KEY" \
      minio/minio:latest server /data >/dev/null
    CONTAINERS="$CONTAINERS $MINIO_NAME"
    wait_for 60 curl -fs "$S3_ENDPOINT/minio/health/ready" || die "MinIO never became ready"
    docker exec "$MINIO_NAME" mc alias set local http://127.0.0.1:9000 "$ACCESS_KEY" "$SECRET_KEY" >/dev/null
    docker exec "$MINIO_NAME" mc mb --ignore-existing "local/$BUCKET" >/dev/null
  else
    "$WORK/litestream-fakes" s3 -addr "127.0.0.1:$port" -bucket "$BUCKET" >"$WORK/fake-s3.log" 2>&1 &
    PIDS="$PIDS $!"
    wait_for 30 grep -q READY "$WORK/fake-s3.log" || die "fake S3 never became ready"
  fi
  echo "    S3 endpoint $S3_ENDPOINT bucket=$BUCKET"
}

SFTP_PORT=""
SFTP_DIR=""
start_sftp() {
  SFTP_PORT="$(free_port)"
  rm -f "$WORK/sftp_key" "$WORK/sftp_key.pub"
  ssh-keygen -q -t ed25519 -N '' -f "$WORK/sftp_key"
  if [[ "$MODE" == "docker" ]]; then
    docker run -d --name "$SFTP_NAME" -p "127.0.0.1:$SFTP_PORT:22" \
      -v "$WORK/sftp_key.pub:/home/$SFTP_USER/.ssh/keys/id.pub:ro" \
      atmoz/sftp:latest "$SFTP_USER::1001::upload" >/dev/null
    CONTAINERS="$CONTAINERS $SFTP_NAME"
    SFTP_DIR="/upload/forged" # atmoz chroots the user to /home/<user>
  else
    "$WORK/litestream-fakes" sftp -addr "127.0.0.1:$SFTP_PORT" -user "$SFTP_USER" \
      -authorized-key "$WORK/sftp_key.pub" >"$WORK/fake-sftp.log" 2>&1 &
    PIDS="$PIDS $!"
    mkdir -p "$WORK/sftp-root"
    SFTP_DIR="$WORK/sftp-root/forged" # fake serves the real filesystem
  fi
  wait_for 60 sh -c "ssh-keyscan -T 2 -t ed25519 -p $SFTP_PORT 127.0.0.1 2>/dev/null | grep -q ssh-ed25519" \
    || die "SFTP server never answered on :$SFTP_PORT"
  ssh-keyscan -T 2 -t ed25519 -p "$SFTP_PORT" 127.0.0.1 2>/dev/null >"$WORK/sftp_hostkey"
  echo "    SFTP 127.0.0.1:$SFTP_PORT dir=$SFTP_DIR (host key pinned via ssh-keyscan)"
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
  wait_for 60 curl -fs "$BASE/api/health" || { tail -30 "$2"; die "forged serve never healthy"; }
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
  printf '%s\n' "$ADMIN_PASS" | "$FORGED" init --data-dir "$data" -admin admin -email admin@ha.test >"$dir/init.log" 2>&1 \
    || { cat "$dir/init.log"; die "forged init"; }
  serve "$data" "$dir/serve.log"
  local primary_pid="$SERVE_PID"
  login
  api POST /api/repos '{"name":"ha-repo","is_private":false}' >/dev/null
  api POST /api/repos/admin/ha-repo/issues '{"title":"before-replication","description":"written before litestream started"}' >/dev/null

  step "[$kind] forged replicate $url"
  "$FORGED" replicate --data-dir "$data" ${extra[@]+"${extra[@]}"} --config-only "$url" >"$cfg" \
    || die "forged replicate --config-only failed"
  sed 's/^/    | /' "$cfg"
  local metrics_port; metrics_port="$(free_port)"
  "$FORGED" replicate --data-dir "$data" ${extra[@]+"${extra[@]}"} --metrics-addr "127.0.0.1:$metrics_port" "$url" >"$lslog" 2>&1 &
  local rep_pid=$!
  PIDS="$PIDS $rep_pid"
  wait_for 30 grep -qE 'ltx file uploaded|snapshot complete' "$lslog" || { cat "$lslog"; die "[$kind] nothing replicated in 30s"; }
  local tmpcfg; tmpcfg="$(sed -n 's/^ *litestream config: //p' "$lslog")"
  LS_CFGS="$LS_CFGS $tmpcfg"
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
  stop_pid "$rep_pid"
  # SIGTERM to `forged replicate` must reach litestream (final sync) and not
  # leave it running as an orphan or leak the temp config.
  if pgrep -f "litestream replicate -config $tmpcfg" >/dev/null; then die "[$kind] litestream orphaned after forged replicate stopped"; fi
  [[ ! -e "$tmpcfg" ]] || die "[$kind] temp config $tmpcfg left behind"
  grep -q 'litestream shut down' "$lslog" || die "[$kind] litestream did not shut down cleanly"
  grep -qi 'level=ERROR' "$lslog" && { grep -i 'level=ERROR' "$lslog" | head; die "[$kind] litestream logged errors"; }

  local rdata="$dir/restored"
  mkdir -p "$rdata"
  litestream restore -config "$cfg" -o "$rdata/forged.db" "$data/forged.db" >"$dir/restore.log" 2>&1 \
    || { cat "$dir/restore.log"; die "[$kind] litestream restore"; }
  [[ "$(sqlite3 "$rdata/forged.db" 'PRAGMA integrity_check')" == "ok" ]] || die "[$kind] integrity_check"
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
  local titles users
  titles="$(api GET /api/repos/admin/ha-repo/issues | jq -r '.[].title' | sort | tr '\n' ' ')"
  [[ "$titles" == "after-replication-1 after-replication-2 after-replication-3 before-replication " ]] \
    || die "[$kind] restored issues via API: '$titles'"
  users="$("$FORGED" user list --data-dir "$rdata" 2>/dev/null | grep -c 'carol' || true)"
  [[ "$users" -ge 1 ]] || die "[$kind] restored db missing user carol"
  stop_pid "$SERVE_PID"
  echo "    ✓ restored forged serves repo, 4 issues, admin login, user carol"
}

# --------------------------------------------------------------------- main --
export AWS_ACCESS_KEY_ID="$ACCESS_KEY" AWS_SECRET_ACCESS_KEY="$SECRET_KEY"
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

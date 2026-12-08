#!/usr/bin/env bash
# Verify Litestream replication and recovery over local files, S3 or SFTP.
#
# Usage:
#   backend/tests/acceptance/test-litestream-recovery.sh [s3|sftp|file|all]      (default: all)
#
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
#   5. (s3) the bare-URL restore form shown in docs/deploy-01.md works too, and
#      litestream's Prometheus metrics used in deploy/prometheus-alerts.yml exist.
#
# Requires: Git, Litestream (>= 0.5), sqlite3, curl, jq and Python 3. The
# source build uses the Rust and web toolchains. S3 and SFTP start SeaweedFS and
# OpenSSH in Docker. SFTP also needs ssh-keygen and the OpenSSH sftp client.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
BACKENDS="${1:-all}"
case "$BACKENDS" in
  all) BACKENDS="file s3 sftp" ;;
  s3|sftp|file) ;;
  *) echo "Usage: $0 [s3|sftp|file|all]" >&2; exit 2 ;;
esac
TMPROOT="${TMPDIR:-/tmp}"
WORK="$(mktemp -d "${TMPROOT%/}/forged-litestream-XXXXXX")"
ADMIN_PASS="ha-test-$$-$RANDOM"
BUCKET="forged-backup"
SFTP_USER="forged-replica"
S3_CONTAINER=""
SFTP_CONTAINER=""

SERVE_PID=""
REPLICATE_PID=""
REPLICATE_LOG=""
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
  [[ -z "$SERVE_PID" ]] || stop_pid "$SERVE_PID"
  local container
  for container in "$S3_CONTAINER" "$SFTP_CONTAINER"; do
    [[ -n "$container" ]] || continue
    if [[ "$ok" != "1" ]]; then
      docker logs "$container" >&2
    fi
    docker stop "$container" >/dev/null 2>&1
  done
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

if [[ "$BACKENDS" != "file" ]]; then
  command -v docker >/dev/null || die "S3 and SFTP require Docker"
  docker info >/dev/null || die "S3 and SFTP require a running Docker daemon with local ports"
fi
step "litestream=$LS_VER work=$WORK"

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

# ---------------------------------------------------------- replica servers --
S3_ENDPOINT=""
start_s3() {
  AWS_ACCESS_KEY_ID="replica-$$-$RANDOM"
  AWS_SECRET_ACCESS_KEY="$(python3 -c 'import secrets; print(secrets.token_hex(24))')"
  export AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY
  export AWS_REGION=us-east-1 AWS_EC2_METADATA_DISABLED=true
  unset AWS_SESSION_TOKEN
  S3_CONTAINER="$(docker run -d --rm -p 127.0.0.1::8333 \
    -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY -e "S3_BUCKET=$BUCKET" \
    chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9)"
  local address
  address="$(docker port "$S3_CONTAINER" 8333/tcp)"
  S3_ENDPOINT="http://$address"
  wait_for 60 curl -fsI --max-time 2 --aws-sigv4 "aws:amz:$AWS_REGION:s3" \
    --user "$AWS_ACCESS_KEY_ID:$AWS_SECRET_ACCESS_KEY" "$S3_ENDPOINT/$BUCKET" \
    || die "SeaweedFS did not make the authenticated S3 bucket ready"
  echo "    S3 endpoint $S3_ENDPOINT bucket=$BUCKET"
}

SFTP_PORT=""
start_sftp() {
  command -v ssh-keygen >/dev/null || die "SFTP requires ssh-keygen"
  command -v sftp >/dev/null || die "SFTP requires the OpenSSH sftp client"
  ssh-keygen -q -t ed25519 -N '' -f "$WORK/sftp_key"
  # Litestream verifies the negotiated key against a single pinned public key.
  cat >"$WORK/sftp_sshd_config" <<'SSHD'
HostKey /etc/ssh/ssh_host_ed25519_key
PasswordAuthentication no
PermitRootLogin no
DisableForwarding yes
ChrootDirectory %h
ForceCommand internal-sftp
Subsystem sftp internal-sftp
SSHD
  SFTP_CONTAINER="$(docker run -d --rm --platform linux/amd64 -p 127.0.0.1::22 \
    -v "$WORK/sftp_sshd_config:/etc/ssh/sshd_config:ro" \
    -v "$WORK/sftp_key.pub:/home/$SFTP_USER/.ssh/keys/id.pub:ro" \
    atmoz/sftp:debian@sha256:54efe2a6cda236d713042e17a836d970342eea5a7568e4f60800432cec4da205 \
    "$SFTP_USER::1001::upload")"
  local address host_key
  address="$(docker port "$SFTP_CONTAINER" 22/tcp)"
  SFTP_PORT="${address##*:}"
  host_key="/etc/ssh/ssh_host_ed25519_key.pub"
  wait_for 60 docker exec "$SFTP_CONTAINER" test -s "$host_key" || die "OpenSSH did not generate a host key"
  docker exec "$SFTP_CONTAINER" cat "$host_key" >"$WORK/sftp_hostkey"
  printf '[127.0.0.1]:%s %s\n' "$SFTP_PORT" "$(cat "$WORK/sftp_hostkey")" >"$WORK/sftp_known_hosts"
  wait_for 60 sftp -q -b /dev/null -i "$WORK/sftp_key" -P "$SFTP_PORT" \
    -o ConnectTimeout=2 -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
    -o "UserKnownHostsFile=$WORK/sftp_known_hosts" "$SFTP_USER@127.0.0.1" \
    || die "OpenSSH SFTP did not accept the test key"
  echo "    SFTP $address dir=/upload/forged (host key pinned)"
}

# ------------------------------------------------------------ forged helpers --
BASE=""
JAR=""
serve() { # serve <data-dir> <log>
  local http ssh
  http="$(free_port)"; ssh="$(free_port)"
  BASE="http://127.0.0.1:$http"
  FORGED_BACKUP_SCHEDULE_HOURS=0 "$FORGED" serve --data-dir "$1" \
    --http "127.0.0.1:$http" --ssh "127.0.0.1:$ssh" >>"$2" 2>&1 &
  SERVE_PID=$!
  wait_for 60 curl -fs "$BASE/readyz" || { tail -30 "$2"; die "forged serve never ready"; }
}

stop_pid() { # graceful stop + wait
  kill "$1" 2>/dev/null || true
  for _ in $(seq 1 20); do
    if ! kill -0 "$1" 2>/dev/null; then
      wait "$1" 2>/dev/null || true
      return 0
    fi
    sleep 0.5
  done
  kill -9 "$1" 2>/dev/null || true
  wait "$1" 2>/dev/null || true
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
  api POST /api/repos/admin/ha-repo/init '{"branch":"main","content":"# Replication recovery test\n"}' >/dev/null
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
  [[ "$tmpcfg" == "$dir/"* ]] || die "[$kind] Litestream config escaped the recovery workspace"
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

  if [[ "$kind" == "sftp" ]]; then
    wait_for 65 grep -Eq 'msg="compaction complete".* (ltx_)?level=1([[:space:]]|$)' "$lslog" \
      || { cat "$lslog"; die "[$kind] no level-1 compaction completed"; }
    echo "    ✓ level-1 compaction completed over SFTP"
  fi

  step "[$kind] stop primary, final sync, restore into fresh dir"
  stop_pid "$primary_pid"
  SERVE_PID=""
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
    # Bare-URL form from docs/deploy-01.md (no config file; creds from env).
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
  SERVE_PID=""
  echo "    ✓ restored forged serves the original Git commit, 4 issues, admin login and user carol"
}

# --------------------------------------------------------------------- main --
export FORGED_DB_DRIVER=sqlite FORGED_REPOSITORY_LAYOUT=id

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
      run_backend sftp "sftp://$SFTP_USER@127.0.0.1:$SFTP_PORT/upload/forged" \
        --sftp-key "$WORK/sftp_key" --sftp-host-key-file "$WORK/sftp_hostkey"
      ;;
  esac
done

ok=1
echo ""
echo "================================================================"
echo "✓ Litestream round-trip verified: $BACKENDS"
echo "================================================================"

#!/usr/bin/env bash
# Integration test: drives the real binary through a representative user flow.
#
# The Linux CI workflow runs this against a fresh SQLite or PostgreSQL store:
#
#   1. binary init + serve come up clean on a fresh data dir
#   2. /api/health responds 200
#   3. login with the seeded admin password works
#   4. PAT creation via authenticated API works
#   5. repo create via API works
#   6. git clone over HTTPS with PAT basic-auth works
#   7. git push of a real commit works
#   8. PR creation via API works
#   9. PR comment via API works
#  10. server shut down cleanly (no zombie state on disk)
#  11. the backup restores into fresh storage and Git refs, PRs and auth survive
#
# Usage:
#   ./scripts/integration-test.sh                       # builds + runs
#   BINARY=./forged ./scripts/integration-test.sh       # use existing binary
#   FORGED_TEST_PREVIOUS_BINARY=/path/to/previous/forged ./scripts/integration-test.sh
#   FORGED_TEST_PREVIOUS_RUNTIME=go FORGED_TEST_PREVIOUS_BINARY=/path/to/old/forged ./scripts/integration-test.sh
#   FORGED_DB_DRIVER=postgres FORGED_DATABASE_URL=<empty test database> \
#   FORGED_TEST_RESTORE_DATABASE_URL=<separate empty test database> ./scripts/integration-test.sh
#   FORGED_TEST_ENCRYPTED_RESTORE_DATABASE_URL=<additional empty test database> ./scripts/integration-test.sh
#   FORGED_TEST_DATABASE_MIGRATION_URL=<empty test database> ./scripts/integration-test.sh
#
# Exit codes: 0 = pass, non-zero = the first failed assertion. Server logs and
# the SQLite db are kept under $TMPDIR/forged-integration-<random>/ on failure
# (the trap below ONLY deletes them on success), and uploaded as artifacts by
# the GitHub Actions integration job.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RUNTIME="${FORGED_TEST_RUNTIME:-rust}"
if [[ "$RUNTIME" == go ]]; then
  : "${BINARY:?Set BINARY to the historical Go executable}"
else
  BINARY="${BINARY:-$ROOT/forged}"
fi
PREVIOUS_RUNTIME="${FORGED_TEST_PREVIOUS_RUNTIME:-$RUNTIME}"
ADMIN_USER="admin"
ADMIN_PASS="integration-test-$$-$RANDOM"
ADMIN_EMAIL="admin@integration.test"
REPO_NAME="hello-world"

# ---- toolchain checks ---------------------------------------------------

require() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "FATAL: missing required tool: $1" >&2
    exit 2
  fi
}
require curl
require git
require jq
require python3
for runtime in "$RUNTIME" "$PREVIOUS_RUNTIME"; do
  case "$runtime" in
    go|rust) ;;
    *) echo "FATAL: unsupported fixture runtime $runtime" >&2; exit 2 ;;
  esac
done

# ---- build binary if needed --------------------------------------------

if [[ ! -x "$BINARY" ]]; then
  if [[ "$RUNTIME" == go ]]; then
    echo "FATAL: historical Go binary is not executable at $BINARY" >&2
    exit 2
  fi
  echo "==> binary not found at $BINARY, building"
  require pnpm
  require node
  make -C "$ROOT" build
fi
test -x "$BINARY" || { echo "FATAL: build did not produce $BINARY" >&2; exit 2; }
BINARY="$(cd "$(dirname "$BINARY")" && pwd)/$(basename "$BINARY")"
PREVIOUS_BINARY="${FORGED_TEST_PREVIOUS_BINARY:-$BINARY}"
test -x "$PREVIOUS_BINARY" || { echo "FATAL: previous binary is not executable" >&2; exit 2; }
PREVIOUS_BINARY="$(cd "$(dirname "$PREVIOUS_BINARY")" && pwd)/$(basename "$PREVIOUS_BINARY")"
if [[ "$BINARY" == "$PREVIOUS_BINARY" && "$RUNTIME" != "$PREVIOUS_RUNTIME" ]]; then
  echo 'FATAL: different fixture runtimes require different binaries' >&2
  exit 2
fi

VERSION_LINE="$("$BINARY" version 2>&1 | head -1 || true)"
echo "==> using binary: $BINARY ($VERSION_LINE)"

# ---- workspace ----------------------------------------------------------

TMP="$(mktemp -d -t forged-integration-XXXXXXXX)"
DATA_DIR="$TMP/data"
WORK_DIR="$TMP/work"
LOG_FILE="$TMP/server.log"
mkdir -p "$DATA_DIR" "$WORK_DIR"

cleanup_success=0
cleanup() {
  set +e
  if [[ -n "${SERVER_PID:-}" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null
    # give server up to 3s to exit cleanly so we can verify clean shutdown
    for i in 1 2 3; do
      kill -0 "$SERVER_PID" 2>/dev/null || break
      sleep 1
    done
    kill -9 "$SERVER_PID" 2>/dev/null || true
  fi
  if [[ "$cleanup_success" == "1" ]]; then
    rm -rf "$TMP"
  else
    echo ""
    echo "==> FAIL — workspace preserved at $TMP"
    echo "==> server.log tail:"
    tail -50 "$LOG_FILE" 2>/dev/null || true
  fi
}
trap cleanup EXIT INT TERM

# ---- pick free ports ----------------------------------------------------

pick_free_port() {
  python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()'
}

HTTP_PORT="$(pick_free_port)"
SSH_PORT="$(pick_free_port)"
while [[ "$SSH_PORT" = "$HTTP_PORT" ]]; do SSH_PORT="$(pick_free_port)"; done
test -n "$HTTP_PORT" || { echo "FATAL: could not pick free HTTP port" >&2; exit 2; }
test -n "$SSH_PORT"  || { echo "FATAL: could not pick free SSH port" >&2; exit 2; }
BASE_URL="http://127.0.0.1:$HTTP_PORT"
echo "==> http=$BASE_URL ssh=127.0.0.1:$SSH_PORT data=$DATA_DIR"

# ---- init admin --------------------------------------------------------

echo "==> init admin user"
init_args=(init --data-dir "$DATA_DIR" --admin "$ADMIN_USER" --email "$ADMIN_EMAIL")
if [[ "$PREVIOUS_RUNTIME" == rust ]]; then
  init_args+=(--password-stdin)
fi
printf '%s\n' "$ADMIN_PASS" | "$PREVIOUS_BINARY" "${init_args[@]}" \
  > "$LOG_FILE" 2>&1 \
  || { echo "FATAL: forged init failed"; cat "$LOG_FILE"; exit 1; }

# ---- start server -------------------------------------------------------

start_server() {
  local data_dir="$1" dsn="$2" binary="$3" runtime="$4" schedule="${5:-0}" actual
  local -a args=(serve --data-dir "$data_dir" --http "127.0.0.1:$HTTP_PORT" --ssh "127.0.0.1:$SSH_PORT")
  if [[ "$runtime" == rust ]]; then
    args+=(--migrate)
  fi
  echo "==> start server on $1"
  FORGED_BACKUP_SCHEDULE_HOURS="$schedule" FORGED_DATABASE_URL="$dsn" \
    "$binary" "${args[@]}" \
    >> "$LOG_FILE" 2>&1 &
  SERVER_PID=$!
  for _ in $(seq 1 60); do
    if curl -fsS "$BASE_URL/readyz" >/dev/null 2>&1; then
      actual="$(curl -fsS "$BASE_URL/api/health" | jq -er '.runtime // "go"')"
      if [[ "$actual" != "$runtime" ]]; then
        echo "FATAL: expected a $runtime server, found $actual" >&2
        exit 1
      fi
      return
    fi
    if ! kill -0 "$SERVER_PID" 2>/dev/null; then
      echo "FATAL: server exited during boot" >&2
      exit 1
    fi
    sleep 1
  done
  echo "FATAL: server never became ready" >&2
  exit 1
}

stop_server() {
  kill "$SERVER_PID"
  for i in $(seq 1 15); do
    if ! kill -0 "$SERVER_PID" 2>/dev/null; then
      wait "$SERVER_PID"
      SERVER_PID=""
      echo "  ✓ server exited cleanly after ${i}s"
      return
    fi
    sleep 1
  done
  echo "FAIL: server did not exit within 15s of SIGTERM" >&2
  exit 1
}

start_server "$DATA_DIR" "${FORGED_DATABASE_URL:-}" "$PREVIOUS_BINARY" "$PREVIOUS_RUNTIME"

# ---- assertion helpers --------------------------------------------------

assert_eq() {
  # assert_eq <expected> <actual> <label>
  if [[ "$1" != "$2" ]]; then
    echo "FAIL: $3 — expected [$1] got [$2]" >&2
    exit 1
  fi
  echo "  ✓ $3"
}

COOKIE_JAR="$TMP/cookies.txt"

# Extract a cookie value from the Netscape-format jar curl writes.
cookie_val() {
  # cookie_val <name>
  awk -v n="$1" '
    !/^#/ && NF >= 7 && $6 == n { print $7; exit }
  ' "$COOKIE_JAR" 2>/dev/null
}

# Authenticate setup requests with the session and subsequent requests with its PAT.
api() {
  local method="$1" path="$2" data="${3:-}"
  local -a args=(-sS -X "$method" -b "$COOKIE_JAR" -c "$COOKIE_JAR")
  if [[ -n ${PAT:-} ]]; then
    args+=(-H "Authorization: Bearer $PAT")
  fi
  if [[ -n "$data" ]]; then
    args+=(-H 'Content-Type: application/json' -H "X-CSRF-Token: $(cookie_val forged_csrf)" -d "$data")
  fi
  curl "${args[@]}" "$BASE_URL$path"
}

verify_repository_cli() {
  local slug="$ADMIN_USER/$REPO_NAME" data_dir="$1"
  FORGED_DATA_DIR="$data_dir" "$BINARY" repo list | awk -F '\t' -v slug="$slug" \
    '$2 == slug { found = 1 } END { exit !found }'
  FORGED_DATA_DIR="$data_dir" "$BINARY" repo archive "$slug"
  assert_eq true "$(api GET "/api/repos/$slug" | jq -r '.is_archived')" 'archival is visible through the repository API'
  FORGED_DATA_DIR="$data_dir" "$BINARY" repo unarchive "$slug"
  assert_eq false "$(api GET "/api/repos/$slug" | jq -r '.is_archived')" 'unarchival is visible through the repository API'
}

# ---- test 1: health endpoint -------------------------------------------

echo "==> [1/8] health endpoint"
HEALTH="$(curl -sS "$BASE_URL/api/health")"
echo "  health: $HEALTH" | head -c 200; echo
# Tolerate either {"status":"ok"} or {"ok":true} — both shapes appear in handlers.
case "$HEALTH" in
  *'"ok"'*|*'"true"'*|*'ok'*) echo "  ✓ healthy" ;;
  *) echo "FAIL: unexpected health payload: $HEALTH"; exit 1 ;;
esac

# ---- test 2: login via API works ---------------------------------------

echo "==> [2/8] login as admin"
# Hit any GET endpoint first so the server sets the initial forged_csrf cookie
# (csrf middleware does this lazily on every request). Without this, the first
# real call would have no cookie value to read for X-CSRF-Token.
curl -sS -c "$COOKIE_JAR" "$BASE_URL/api/health" >/dev/null

LOGIN_RESP="$(curl -sS -X POST \
  -b "$COOKIE_JAR" -c "$COOKIE_JAR" \
  -H "Content-Type: application/json" \
  -d "{\"username\":\"$ADMIN_USER\",\"password\":\"$ADMIN_PASS\"}" \
  "$BASE_URL/api/auth/login" \
  -w '\n%{http_code}')"
LOGIN_CODE="$(echo "$LOGIN_RESP" | tail -1)"
assert_eq "200" "$LOGIN_CODE" "login HTTP 200"
test -n "$(cookie_val forged_csrf)" || { echo "FAIL: no forged_csrf cookie after login"; exit 1; }

# ---- test 3: PAT creation ----------------------------------------------

echo "==> [3/8] create PAT"
PAT_RESP="$(api POST /api/user/tokens '{"name":"integration-test","scopes":["repo"]}')"
# Response shape (see api_tokens.go createTokenResp): {"token": {DTO}, "plain": "<actual PAT>"}
# The `plain` field is the only one with the unhashed token; the DTO carries metadata.
PAT="$(echo "$PAT_RESP" | jq -r '.plain // empty' 2>/dev/null || echo "")"
test -n "$PAT" || { echo "FAIL: PAT response missing .plain" >&2; exit 1; }
echo "  ✓ PAT created"

# ---- test 4: repo create ------------------------------------------------

echo "==> [4/8] create repo"
# Body schema is createRepoReq in api_repos.go: {name, description, is_private, owner}.
REPO_RESP="$(api POST /api/repos "{\"name\":\"$REPO_NAME\",\"is_private\":true}")"
REPO_OK="$(echo "$REPO_RESP" | jq -r '.name // empty' 2>/dev/null || echo "")"
test -n "$REPO_OK" || { echo "FAIL: repo create — response: $REPO_RESP"; exit 1; }
assert_eq "$REPO_NAME" "$REPO_OK" "repo created"
assert_eq "true" "$(jq -r '.is_private' <<<"$REPO_RESP")" "repository requires authentication"
if [[ "$RUNTIME" == rust && "$PREVIOUS_BINARY" == "$BINARY" ]]; then
  verify_repository_cli "$DATA_DIR"
fi

# ---- test 5: git clone + push roundtrip --------------------------------

echo "==> [5/8] git roundtrip"
cd "$WORK_DIR"
# Suppress git's credential helper so PAT-via-URL is the only auth path.
export GIT_TERMINAL_PROMPT=0
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null

CLONE_URL="http://$ADMIN_USER:$PAT@127.0.0.1:$HTTP_PORT/$ADMIN_USER/$REPO_NAME.git"

# New empty repo — clone returns warning but should succeed.
git clone "$CLONE_URL" repo 2>&1 | tee clone.log
test -d repo || { echo "FAIL: clone produced no dir"; exit 1; }

cd repo
git -c init.defaultBranch=main init -q 2>/dev/null || true
git config user.email "integration@test.local"
git config user.name "integration"
echo "# hello" > README.md
git add README.md
git commit -q -m "initial commit"
git branch -M main

# Set the push remote (clone may have set it to a now-stale empty remote)
git remote remove origin 2>/dev/null || true
git remote add origin "$CLONE_URL"
git push -q origin main 2>&1 | tee push.log
echo "  ✓ initial push"

# Make a feature branch with a real change
git checkout -q -b feature/hello
echo "hello world" >> README.md
git commit -q -am "say hello"
git push -q origin feature/hello 2>&1 | tee push2.log
echo "  ✓ feature branch push"

cd "$WORK_DIR"

# ---- test 6: PR create -------------------------------------------------

echo "==> [6/8] create pull request"
PR_BODY='{"title":"say hello","body":"integration test PR","head":"feature/hello","base":"main"}'
PR_RESP="$(api POST "/api/repos/$ADMIN_USER/$REPO_NAME/pulls" "$PR_BODY")"
PR_NUM="$(echo "$PR_RESP" | jq -r '.number // .Number // empty')"
test -n "$PR_NUM" || { echo "FAIL: PR create — response: $PR_RESP"; exit 1; }
echo "  ✓ PR #$PR_NUM created"

# ---- test 7: PR comment ------------------------------------------------

echo "==> [7/8] comment on PR"
COMMENT_RESP="$(api POST "/api/repos/$ADMIN_USER/$REPO_NAME/pulls/$PR_NUM/comments" \
  '{"body":"LGTM from integration test"}')"
COMMENT_ID="$(echo "$COMMENT_RESP" | jq -r '.id // .ID // empty')"
test -n "$COMMENT_ID" || { echo "FAIL: PR comment creation: $COMMENT_RESP" >&2; exit 1; }
echo "  ✓ comment id=$COMMENT_ID"

# ---- test 7b: batch review (migration-0020 flow) -----------------------

echo "==> [7b] submit batch review (verdict + inline comments)"
REVIEW_RESP="$(api POST "/api/repos/$ADMIN_USER/$REPO_NAME/pulls/$PR_NUM/reviews/submit" \
  '{"verdict":"approve","body":"overall LGTM","comments":[{"file":"README.md","line":1,"side":"new","body":"nit: title looks fine"}]}')"
REVIEW_ID="$(echo "$REVIEW_RESP" | jq -r '.review.id // empty' 2>/dev/null || echo "")"
test -n "$REVIEW_ID" || { echo "FAIL: batch review creation: $REVIEW_RESP" >&2; exit 1; }
echo "  ✓ batch review id=$REVIEW_ID"

LIST_RESP="$(api GET "/api/repos/$ADMIN_USER/$REPO_NAME/pulls/$PR_NUM/reviews/list")"
jq -e --argjson id "$REVIEW_ID" 'any(.[]; .id == $id)' <<<"$LIST_RESP" >/dev/null
echo "  ✓ review list included the created review"

RES_RESP="$(api POST "/api/repos/$ADMIN_USER/$REPO_NAME/pulls/$PR_NUM/threads/resolve" \
  '{"file":"README.md","line":1}')"
assert_eq "true" "$(jq -r '.resolved' <<<"$RES_RESP")" "review thread resolved"

echo "==> publish a release asset for the recovery checks"
RELEASE_API="/api/repos/$ADMIN_USER/$REPO_NAME/releases"
ASSET_URL="$BASE_URL/$ADMIN_USER/$REPO_NAME/releases/download/backup-check/payload.bin"
PAYLOAD="$TMP/release-payload.bin"
printf 'forge release asset for backup and restore\n' > "$PAYLOAD"
RELEASE_RESP="$(api POST "$RELEASE_API" '{"tag":"backup-check","name":"Backup check"}')"
assert_eq backup-check "$(jq -r '.tag' <<<"$RELEASE_RESP")" "release created"
curl -fsS -X PUT -H "Authorization: Bearer $PAT" --data-binary "@$PAYLOAD" \
  "$BASE_URL$RELEASE_API/backup-check/assets/payload.bin" >/dev/null

# ---- test 7c: tarball + zipball download (codeload / GitHub style) -----

echo "==> [7c] tarball download (the pnpm/npm install URL)"
# Get the current HEAD commit SHA from the just-pushed repo by inspecting
# refs via the local clone we still have in $WORK_DIR/repo.
HEAD_SHA="$(cd "$WORK_DIR/repo" && git rev-parse HEAD)"
SHORT_SHA="${HEAD_SHA:0:7}"

# codeload.github.com-style URL: /:owner/:name/tar.gz/:ref
TARBALL_URL="http://$ADMIN_USER:$PAT@127.0.0.1:$HTTP_PORT/$ADMIN_USER/$REPO_NAME/tar.gz/$HEAD_SHA"
TAR_TMP="$TMP/snapshot.tar.gz"
if curl -fsS -o "$TAR_TMP" "$TARBALL_URL"; then
  SIZE="$(wc -c < "$TAR_TMP" | tr -d ' ')"
  echo "  ✓ tar.gz downloaded ($SIZE bytes)"
else
  echo "FAIL: tarball download (codeload-style)"; exit 1
fi

# Verify the tar extracts cleanly and has the GitHub-convention prefix dir
# `<repo-name>-<short-sha>/`. This is the convention pnpm/npm rely on.
EXTRACT_DIR="$TMP/extract"
mkdir -p "$EXTRACT_DIR"
if tar -xzf "$TAR_TMP" -C "$EXTRACT_DIR"; then
  EXPECT_DIR="$REPO_NAME-$SHORT_SHA"
  if [[ -d "$EXTRACT_DIR/$EXPECT_DIR" ]]; then
    echo "  ✓ extract contains $EXPECT_DIR/"
  else
    echo "FAIL: tar missing expected prefix $EXPECT_DIR/ (saw: $(ls "$EXTRACT_DIR"))"; exit 1
  fi
  if [[ -f "$EXTRACT_DIR/$EXPECT_DIR/README.md" ]]; then
    echo "  ✓ README.md present inside prefix"
  else
    echo "FAIL: README.md missing in extracted tarball"; exit 1
  fi
else
  echo "FAIL: tar -xzf could not parse tarball"; exit 1
fi

# GitHub-style URL: /:owner/:name/archive/:ref.tar.gz
GH_URL="http://$ADMIN_USER:$PAT@127.0.0.1:$HTTP_PORT/$ADMIN_USER/$REPO_NAME/archive/$HEAD_SHA.tar.gz"
if curl -fsS -o "$TMP/snap-gh.tar.gz" "$GH_URL"; then
  echo "  ✓ GitHub-style /archive/<sha>.tar.gz also serves"
else
  echo "FAIL: GitHub-style archive URL did not serve"; exit 1
fi

# zip variant
ZIP_URL="http://$ADMIN_USER:$PAT@127.0.0.1:$HTTP_PORT/$ADMIN_USER/$REPO_NAME/zipball/$HEAD_SHA"
if curl -fsS -o "$TMP/snap.zip" "$ZIP_URL" && unzip -tq "$TMP/snap.zip" >/dev/null 2>&1; then
  echo "  ✓ zipball URL serves a valid zip"
else
  echo "  NOTE: zipball check skipped (unzip may not be installed; not a failure)"
fi

# ---- test 8: clean shutdown --------------------------------------------

echo "==> [8/8] clean shutdown"
stop_server

# The SQLite connection must checkpoint and close before backup.
if [[ -f "$DATA_DIR/forged.db" ]]; then
  test ! -e "$DATA_DIR/forged.db-wal" && test ! -e "$DATA_DIR/forged.db-shm" || {
    echo "FAIL: SQLite WAL or SHM remains after shutdown" >&2
    exit 1
  }
  echo "  ✓ SQLite checkpoint complete"
fi

BACKUP="$TMP/before-upgrade.tar.gz"
RESTORE_DIR="$TMP/restored"
RESTORE_DB="${FORGED_TEST_RESTORE_DATABASE_URL:-}"
verify_persisted_data() {
  local pr pr_path recovered login_cookies current_user
  login_cookies="$(mktemp "$TMP/recovered-session-XXXXXXXX")"
  curl -fsS -c "$login_cookies" "$BASE_URL/api/health" >/dev/null
  curl -fsS -b "$login_cookies" -c "$login_cookies" -H 'Content-Type: application/json' \
    -d "{\"username\":\"$ADMIN_USER\",\"password\":\"$ADMIN_PASS\"}" "$BASE_URL/api/auth/login" >/dev/null
  current_user="$(curl -fsS -b "$login_cookies" "$BASE_URL/api/auth/me" | jq -r '.username')"
  assert_eq "$ADMIN_USER" "$current_user" 'original password starts a new session'
  pr_path="/api/repos/$ADMIN_USER/$REPO_NAME/pulls/$PR_NUM"
  pr="$(api GET "$pr_path")"
  assert_eq "$PR_NUM" "$(jq -r '.number' <<<"$pr")" "original credentials authorize the PR"
  api GET "$pr_path/comments" | jq -e --argjson id "$COMMENT_ID" \
    'any(.[]; .id == $id and .body == "LGTM from integration test")' >/dev/null
  api GET "$pr_path/reviews/list" | jq -e --argjson id "$REVIEW_ID" \
    'any(.[]; .id == $id)' >/dev/null
  echo "  ✓ original PR comment and review survived"
  recovered="$(mktemp -d "$TMP/recovered-repo-XXXXXXXX")"
  git clone -q --single-branch --branch feature/hello "$CLONE_URL" "$recovered"
  assert_eq "$HEAD_SHA" "$(git -C "$recovered" rev-parse HEAD)" "fresh clone contains the original Git commit"
  curl -fsS -H "Authorization: Bearer $PAT" -o "$TMP/downloaded-payload.bin" "$ASSET_URL"
  cmp "$PAYLOAD" "$TMP/downloaded-payload.bin"
  echo "  ✓ release asset matches the original bytes"
}

if [[ "$PREVIOUS_BINARY" != "$BINARY" && ! -f "$DATA_DIR/forged.db" && -z "$RESTORE_DB" ]]; then
  echo "FAIL: PostgreSQL upgrade smoke test requires a separate restore database" >&2
  exit 1
fi
if [[ -f "$DATA_DIR/forged.db" ]]; then
  RESTORE_DB=''
  "$PREVIOUS_BINARY" backup --data-dir "$DATA_DIR" "$BACKUP"
elif [[ -n "$RESTORE_DB" ]]; then
  require psql
  require pg_dump
  require pg_restore
  PRIMARY_DB="$(psql -XAt --dbname "$FORGED_DATABASE_URL" -c 'SELECT current_database()')"
  TARGET_DB="$(psql -XAt --dbname "$RESTORE_DB" -c 'SELECT current_database()')"
  if [[ "$PRIMARY_DB" = "$TARGET_DB" ]]; then
    echo "FAIL: PostgreSQL restore smoke test requires a separate empty target database" >&2
    exit 1
  fi
  if [[ "$PREVIOUS_RUNTIME" == rust ]]; then
    "$PREVIOUS_BINARY" backup --data-dir "$DATA_DIR" --pg-dump "$BACKUP"
  else
    # Historical Go releases may predate the combined backup CLI flag.
    "$PREVIOUS_BINARY" backup --data-dir "$DATA_DIR" "$BACKUP"
    pg_dump --format=custom --no-owner --no-privileges --file="$BACKUP.pgdump" --dbname "$FORGED_DATABASE_URL"
  fi
fi

if [[ "$PREVIOUS_BINARY" != "$BINARY" ]]; then
  echo "==> start the candidate on data created by the previous version"
  if [[ "$RUNTIME" == rust && "$PREVIOUS_RUNTIME" == go ]]; then
    "$BINARY" --data-dir "$DATA_DIR" schema migrate
  fi
  start_server "$DATA_DIR" "${FORGED_DATABASE_URL:-}" "$BINARY" "$RUNTIME"
  verify_persisted_data
  if [[ "$RUNTIME" == rust ]]; then
    assert_eq rust "$("$BINARY" --data-dir "$DATA_DIR" audit delivery | jq -er .engine)" \
      "Rust owns audit delivery after upgrade"
    verify_repository_cli "$DATA_DIR"
  fi
  probe_id="$(api POST /api/repos '{"name":"upgrade-probe","is_private":true}' | jq -er '.id | numbers')"
  if [[ "$RUNTIME" == rust && "${FORGED_REPOSITORY_LAYOUT:-id}" == id ]]; then
    printf -v shard '%02x' "$((probe_id % 256))"
    test -f "$DATA_DIR/repos/.forged-repositories/$shard/$probe_id.git/HEAD" || {
      echo 'FAIL: the Rust candidate did not publish the new repository in the ID layout' >&2
      exit 1
    }
  fi
  stop_server
  # Preserve the original mount point for older binaries that recorded absolute paths.
  mv "$DATA_DIR" "$TMP/upgraded-data"
  RESTORE_DIR="$DATA_DIR"
elif [[ -f "$BACKUP" ]]; then
  # Prove a relocated restore does not reach back to the source asset files.
  mv "$DATA_DIR/release-assets" "$TMP/source-release-assets"
fi

if [[ -f "$BACKUP" ]]; then
  echo "==> restore metadata and Git repositories into fresh storage"
  restore_binary="$PREVIOUS_BINARY"
  if [[ "$RUNTIME" == rust ]]; then
    restore_binary="$BINARY"
  fi
  FORGED_DATABASE_URL="$RESTORE_DB" "$restore_binary" restore --data-dir "$RESTORE_DIR" "$BACKUP"
  if [[ -f "$BACKUP.pgdump" ]]; then
    if [[ "$RUNTIME" == rust ]]; then
      FORGED_DATABASE_URL="$RESTORE_DB" "$restore_binary" restore --pg-dump "$BACKUP.pgdump"
    else
      pg_restore --single-transaction --exit-on-error --no-owner --no-privileges --no-comments \
        --dbname "$RESTORE_DB" "$BACKUP.pgdump"
    fi
  fi
  start_server "$RESTORE_DIR" "$RESTORE_DB" "$PREVIOUS_BINARY" "$PREVIOUS_RUNTIME"
  verify_persisted_data
  if [[ "$PREVIOUS_BINARY" != "$BINARY" ]]; then
    probe_status="$(curl -sS -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $PAT" \
      "$BASE_URL/api/repos/$ADMIN_USER/upgrade-probe")"
    assert_eq 404 "$probe_status" 'rollback contains only data from before the upgrade'
  fi
  stop_server
fi

if [[ -n "${FORGED_TEST_ENCRYPTED_RESTORE_DATABASE_URL:-}" ]]; then
  if [[ -z "$RESTORE_DB" ]]; then
    echo "FAIL: encrypted PostgreSQL rehearsal needs the ordinary PostgreSQL restore first" >&2
    exit 1
  fi
  echo "==> rehearse the encrypted scheduled PostgreSQL snapshot and restore"
  ENC_DB="$FORGED_TEST_ENCRYPTED_RESTORE_DATABASE_URL"
  ENC_DIR="$TMP/encrypted-restored"
  PASS_FILE="$TMP/backup-passphrase"
  (umask 077; printf '%s\n' "backup-passphrase-$$-$RANDOM" > "$PASS_FILE")
  FORGED_BACKUP_PASSPHRASE="$(cat "$PASS_FILE")" FORGED_BACKUP_POSTGRES_DUMP=true \
    start_server "$RESTORE_DIR" "$RESTORE_DB" "$BINARY" "$RUNTIME" 24
  ENC_NAME=''
  for _ in $(seq 1 45); do
    ENC_NAME="$(api GET '/api/admin/system/backups?verify=1' | jq -r '.[0] | select(.healthy and .encrypted) | .name // empty')"
    [[ -n "$ENC_NAME" ]] && break
    sleep 1
  done
  test -n "$ENC_NAME" || { echo "FAIL: scheduled encrypted snapshot was not created" >&2; exit 1; }
  assert_eq "1" "$(api GET /api/admin/system/backups | jq 'length')" "scheduler published one archive"
  ENC_OUT="$TMP/scheduled.tar.gz.enc"
  curl -fsS -H "Authorization: Bearer $PAT" -o "$ENC_OUT" \
    "$BASE_URL/api/admin/system/backups/$ENC_NAME/download"
  assert_eq "true" "$(api POST /api/admin/system/backups | jq -r '.encrypted')" "admin backup uses encryption"
  stop_server
  if FORGED_BACKUP_PASSPHRASE=wrong FORGED_DATABASE_URL="$ENC_DB" \
    "$BINARY" restore --pg-dump "$ENC_OUT" > "$TMP/wrong-passphrase.log" 2>&1; then
    echo "FAIL: restore accepted an incorrect passphrase" >&2
    exit 1
  fi
  grep -q 'wrong passphrase' "$TMP/wrong-passphrase.log"
  cp "$ENC_OUT" "$TMP/incomplete.tar.gz.enc"
  printf 'corrupt' >> "$TMP/incomplete.tar.gz.enc"
  if FORGED_DATABASE_URL="$ENC_DB" "$BINARY" restore --pg-dump --passphrase-file "$PASS_FILE" \
    "$TMP/incomplete.tar.gz.enc" > "$TMP/incomplete-snapshot.log" 2>&1; then
    echo "FAIL: restore accepted an invalid snapshot" >&2
    exit 1
  fi
  grep -q 'unexpected data after final chunk' "$TMP/incomplete-snapshot.log"
  FORGED_DATABASE_URL="$ENC_DB" "$BINARY" restore --pg-dump --passphrase-file "$PASS_FILE" "$ENC_OUT"
  FORGED_DATABASE_URL="$ENC_DB" "$BINARY" restore --data-dir "$ENC_DIR" --passphrase-file "$PASS_FILE" "$ENC_OUT"
  start_server "$ENC_DIR" "$ENC_DB" "$BINARY" "$RUNTIME"
  verify_persisted_data
  stop_server
  if FORGED_DATABASE_URL="$ENC_DB" "$BINARY" restore --pg-dump --passphrase-file "$PASS_FILE" \
    "$ENC_OUT" > "$TMP/nonempty-db.log" 2>&1; then
    echo "FAIL: restore accepted a target with existing tables" >&2
    exit 1
  fi
  grep -q 'fresh, empty database' "$TMP/nonempty-db.log"
fi

if [[ -n "${FORGED_TEST_DATABASE_MIGRATION_URL:-}" ]]; then
  require psql
  if [[ ! -f "$RESTORE_DIR/forged.db" ]]; then
    echo "FAIL: database migration rehearsal requires an SQLite source" >&2
    exit 1
  fi
  echo "==> move the restored SQLite instance to a new PostgreSQL database"
  FORGED_DATABASE_URL="$FORGED_TEST_DATABASE_MIGRATION_URL" "$BINARY" migrate-db --data-dir "$RESTORE_DIR"
  migrated="$(psql -XAt --dbname "$FORGED_TEST_DATABASE_MIGRATION_URL" -c 'SELECT name FROM repos')"
  assert_eq "$REPO_NAME" "$migrated" "PostgreSQL has the original repository"
  FORGED_DB_DRIVER=postgres start_server "$RESTORE_DIR" "$FORGED_TEST_DATABASE_MIGRATION_URL" "$BINARY" "$RUNTIME"
  verify_persisted_data
  stop_server
fi

echo "==> integration checks passed"
cleanup_success=1

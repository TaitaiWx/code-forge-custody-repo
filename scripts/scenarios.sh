#!/usr/bin/env bash
# Exercise repository access, Git, pull requests, issue boards, nested groups,
# Git LFS and Runner registration on a disposable installation.
#
# Usage:
#   ./scripts/scenarios.sh
#   BINARY=/path/to/rust/forged ./scripts/scenarios.sh
#
# Exit codes: 0 = all pass; non-zero = first failure.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RUNTIME="${FORGED_TEST_RUNTIME:-rust}"

# ---- shared setup ------------------------------------------------------

require() { command -v "$1" >/dev/null || { echo "FATAL: missing $1" >&2; exit 2; }; }
for command in curl git jq python3 shasum; do
  require "$command"
done

case "$RUNTIME" in
  rust|go) ;;
  *) echo "FATAL: unsupported fixture runtime $RUNTIME" >&2; exit 2 ;;
esac
if [[ -z "${BINARY:-}" ]]; then
  if [[ "$RUNTIME" == rust ]]; then
    make -C "$ROOT" build
    BINARY="$ROOT/forged"
  else
    make -C "$ROOT" go-build
    BINARY="$ROOT/forged-go-compat"
  fi
fi
[[ -x "$BINARY" && -f "$BINARY" ]] || { echo "FATAL: binary is not executable at $BINARY" >&2; exit 2; }
BINARY="$(cd "$(dirname "$BINARY")" && pwd)/$(basename "$BINARY")"

TMP="$(mktemp -d -t forge-scenarios-XXXXXXXX)"
DATA="$TMP/data"
WORK="$TMP/work"
LOG="$TMP/server.log"
mkdir -p "$DATA" "$WORK"

PORT_HTTP="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()')"
PORT_SSH="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()')"
BASE="http://127.0.0.1:$PORT_HTTP"
ADMIN_USER="admin"
ADMIN_PASS="scenario-test-$$"
export FORGED_DB_DRIVER=sqlite FORGED_DATABASE_URL=''
export FORGED_S3_BUCKET='' FORGED_S3_PREFIX='' FORGED_S3_ENDPOINT=''

cleanup() {
  # SIGTERM the server first (lets it drain). After 3s, SIGKILL — leaving a
  # stale forged process around between scenario runs has been the #1 source
  # of flakes (port reuse, file locks). Forceful is correct here.
  if [[ -n "${SRV_PID:-}" ]] && kill -0 "$SRV_PID" 2>/dev/null; then
    kill -TERM "$SRV_PID" 2>/dev/null || true
    for _ in 1 2 3; do
      kill -0 "$SRV_PID" 2>/dev/null || break
      sleep 1
    done
    kill -KILL "$SRV_PID" 2>/dev/null || true
    wait "$SRV_PID" 2>/dev/null || true
  fi
  if [[ "${KEEP_TMP:-}" != "1" && "${EXIT_OK:-0}" == "1" ]]; then
    rm -rf "$TMP"
  else
    echo "==> workspace kept at $TMP (server log: $LOG)" >&2
  fi
}
trap cleanup EXIT INT TERM

init_args=(init --data-dir "$DATA" --admin "$ADMIN_USER" --email a@a.com)
serve_args=(serve --data-dir "$DATA" --http "127.0.0.1:$PORT_HTTP" --ssh "127.0.0.1:$PORT_SSH")
if [[ "$RUNTIME" == rust ]]; then
  init_args+=(--password-stdin)
  serve_args+=(--migrate)
fi
printf '%s\n' "$ADMIN_PASS" | "$BINARY" "${init_args[@]}" >"$LOG" 2>&1

FORGED_BACKUP_SCHEDULE_HOURS=0 FORGED_DISABLE_RATE_LIMIT=1 FORGED_PUBLIC_URL="$BASE" \
  FORGED_CI_DOCKER=false FORGED_CI_LOCAL_RUNNER_DIR='' \
  "$BINARY" "${serve_args[@]}" >>"$LOG" 2>&1 &
SRV_PID=$!
for _ in $(seq 60); do
  curl -fsS "$BASE/readyz" >/dev/null 2>&1 && break
  kill -0 "$SRV_PID" 2>/dev/null || break
  sleep 0.5
done
curl -fsS "$BASE/readyz" >/dev/null || { echo "FATAL: server never ready"; tail "$LOG"; exit 1; }
actual_runtime="$(curl -fsS "$BASE/api/health" | jq -er '.runtime // "go"')"
[[ "$actual_runtime" == "$RUNTIME" ]] || { echo "FATAL: expected $RUNTIME, found $actual_runtime" >&2; exit 2; }

# Acquire admin PAT via the same login dance forge CLI does.
JAR="$TMP/c.jar"
curl -fsS -c "$JAR" "$BASE/api/health" >/dev/null
CSRF="$(awk '$6 == "forged_csrf" {print $7; exit}' "$JAR")"
curl -fsS -X POST -c "$JAR" -b "$JAR" -H "X-CSRF-Token: $CSRF" \
  -H 'Content-Type: application/json' \
  "$BASE/api/auth/login" \
  -d "{\"username\":\"$ADMIN_USER\",\"password\":\"$ADMIN_PASS\"}" >/dev/null
CSRF="$(awk '$6 == "forged_csrf" {print $7; exit}' "$JAR")"
PAT="$(curl -fsS -X POST -b "$JAR" -H "X-CSRF-Token: $CSRF" \
  -H 'Content-Type: application/json' \
  "$BASE/api/user/tokens" \
  -d '{"name":"scenarios","scopes":["repo"]}' \
  | jq -er '.plain | strings | select(length > 0)')"

api_admin() {  # api_admin METHOD PATH [DATA]
  local m="$1" p="$2" d="${3:-}"
  if [[ -n "$d" ]]; then
    curl -sS -X "$m" -H "Authorization: Bearer $PAT" \
      -H 'Content-Type: application/json' -d "$d" "$BASE$p"
  else
    curl -sS -X "$m" -H "Authorization: Bearer $PAT" "$BASE$p"
  fi
}
api_anon() {  # api_anon METHOD PATH
  curl -sS -o /dev/null -w '%{http_code}' -X "$1" "$BASE$2"
}

PASS=0
FAIL=0
ok()    { printf "  \033[32m✓\033[0m %s\n" "$*"; PASS=$((PASS+1)); }
bad()   { printf "  \033[31m✗\033[0m %s\n" "$*"; FAIL=$((FAIL+1)); }

run_scenario() {
  printf "\n\033[1m== %s · %s\033[0m\n" "$1" "$2"
}

# ============================================================================
# S1 — anonymous visitor browses a public repo
# ============================================================================
run_scenario S1 "anonymous visitor browses a public repo"
api_admin POST /api/repos '{"name":"public-demo","is_private":false}' >/dev/null
for ep in \
  "/api/repos/$ADMIN_USER/public-demo" \
  "/api/repos/$ADMIN_USER/public-demo/branches" \
  "/api/repos/$ADMIN_USER/public-demo/commits" \
  "/api/repos/$ADMIN_USER/public-demo/topics" \
  "/api/repos/$ADMIN_USER/public-demo/license" \
  "/api/repos/$ADMIN_USER/public-demo/contributors" \
  "/api/repos/$ADMIN_USER/public-demo/labels" \
  "/api/repos/$ADMIN_USER/public-demo/milestones" \
  "/api/repos/$ADMIN_USER/public-demo/pulls" \
  "/api/repos/$ADMIN_USER/public-demo/issues" \
  "/api/repos/$ADMIN_USER/public-demo/tags" \
  "/api/repos/$ADMIN_USER/public-demo/releases" \
  "/api/repos/$ADMIN_USER/public-demo/languages" \
  "/api/repos/$ADMIN_USER/public-demo/activity"; do
  code="$(api_anon GET "$ep")"
  if [[ "$code" =~ ^2[0-9][0-9]$ ]]; then
    ok "anon GET $ep → $code"
  else
    bad "anon GET $ep → $code (expected 2xx — public-repo regression)"
  fi
done

# ============================================================================
# S2 — anonymous visitor is blocked from a private repo
# ============================================================================
run_scenario S2 "private repo stays private to anonymous"
api_admin POST /api/repos '{"name":"secret-demo","is_private":true}' >/dev/null
for ep in \
  "/api/repos/$ADMIN_USER/secret-demo" \
  "/api/repos/$ADMIN_USER/secret-demo/branches" \
  "/api/repos/$ADMIN_USER/secret-demo/pulls"; do
  code="$(api_anon GET "$ep")"
  if [[ "$code" == "401" || "$code" == "404" ]]; then
    ok "anon GET $ep → $code (correctly denied)"
  else
    bad "anon GET $ep → $code (private repo leaked!)"
  fi
done

# ============================================================================
# S3 — contributor: end-to-end git roundtrip + PR open
# ============================================================================
run_scenario S3 "contributor opens a PR end-to-end"
CLONE_URL="http://$ADMIN_USER:$PAT@127.0.0.1:$PORT_HTTP/$ADMIN_USER/public-demo.git"
export GIT_TERMINAL_PROMPT=0
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null
cd "$WORK"
if git clone -q "$CLONE_URL" pd 2>"$TMP/clone.log"; then
  ok "clone empty repo via PAT basic-auth"
else
  bad "clone failed (PAT auth regression?)"
  cat "$TMP/clone.log"
fi
cd pd
git -c init.defaultBranch=main init -q 2>/dev/null || true
git config user.email "c@test"
git config user.name "contributor"
echo "# demo" > README.md
git add README.md
git commit -q -m "init"
git branch -M main
git remote remove origin 2>/dev/null || true
git remote add origin "$CLONE_URL"
if git push -q origin main 2>"$TMP/push.log"; then
  ok "push main"
else
  bad "push main failed"
  cat "$TMP/push.log"
fi
git checkout -q -b feature
echo "hello" >> README.md
git commit -q -am "feat"
if git push -q origin feature 2>"$TMP/push2.log"; then
  ok "push feature branch"
else
  bad "push feature failed"
fi

PR_RESP="$(api_admin POST "/api/repos/$ADMIN_USER/public-demo/pulls" \
  '{"title":"feat","head":"feature","base":"main"}')"
PR_NUM="$(echo "$PR_RESP" | jq -r '.number // empty')"
if [[ -n "$PR_NUM" ]]; then
  ok "PR #$PR_NUM created"
else
  bad "PR create failed: $PR_RESP"
fi

# ============================================================================
# S4 — anonymous reads the PR (public repo)
# ============================================================================
run_scenario S4 "anonymous can read the PR on a public repo"
if [[ -n "${PR_NUM:-}" ]]; then
  code="$(api_anon GET "/api/repos/$ADMIN_USER/public-demo/pulls/$PR_NUM")"
  [[ "$code" == "200" ]] && ok "anon GET pull/$PR_NUM → 200" || bad "anon GET pull/$PR_NUM → $code"
  code="$(api_anon GET "/api/repos/$ADMIN_USER/public-demo/pulls/$PR_NUM/diff")"
  [[ "$code" == "200" ]] && ok "anon GET pull/$PR_NUM/diff → 200" || bad "anon GET pull/$PR_NUM/diff → $code"
  code="$(api_anon GET "/api/repos/$ADMIN_USER/public-demo/pulls/$PR_NUM/reviews/list")"
  [[ "$code" == "200" ]] && ok "anon GET pull/$PR_NUM/reviews/list → 200" || bad "review list → $code"
fi

# ============================================================================
# S5 — batch review + thread resolve
# ============================================================================
run_scenario S5 "reviewer batch-submits review + resolves a thread"
if [[ -n "${PR_NUM:-}" ]]; then
  REVIEW_RESP="$(api_admin POST "/api/repos/$ADMIN_USER/public-demo/pulls/$PR_NUM/reviews/submit" \
    '{"verdict":"approve","body":"lgtm","comments":[{"file":"README.md","line":1,"side":"new","body":"nit"}]}')"
  RID="$(echo "$REVIEW_RESP" | jq -r '.review.id // empty')"
  [[ -n "$RID" ]] && ok "batch review id=$RID submitted" || bad "batch review failed: $REVIEW_RESP"

  RESOLVE="$(api_admin POST "/api/repos/$ADMIN_USER/public-demo/pulls/$PR_NUM/threads/resolve" \
    '{"file":"README.md","line":1}' | jq -r '.affected // 0')"
  [[ "$RESOLVE" -ge 1 ]] && ok "thread resolved (affected=$RESOLVE)" || bad "thread resolve affected=$RESOLVE"
fi

# ============================================================================
# S6 — auto-merge arm + disarm cycle
# ============================================================================
run_scenario S6 "auto-merge arm + disarm round-trip"
if [[ -n "${PR_NUM:-}" ]]; then
  ARM_RESP="$(api_admin PUT "/api/repos/$ADMIN_USER/public-demo/pulls/$PR_NUM/auto-merge" \
    '{"style":"squash","title":"feat: x"}')"
  if echo "$ARM_RESP" | jq -e '.armed == true' >/dev/null; then
    ok "auto-merge armed (style=squash)"
  else
    bad "auto-merge arm failed: $ARM_RESP"
  fi
  DETAIL="$(api_admin GET "/api/repos/$ADMIN_USER/public-demo/pulls/$PR_NUM")"
  STYLE="$(echo "$DETAIL" | jq -r '.auto_merge.style // empty')"
  [[ "$STYLE" == "squash" ]] && ok "PR detail hydrates auto_merge.style=squash" || bad "PR detail missing auto_merge: $DETAIL"

  # Disarm.
  api_admin DELETE "/api/repos/$ADMIN_USER/public-demo/pulls/$PR_NUM/auto-merge" >/dev/null
  DETAIL="$(api_admin GET "/api/repos/$ADMIN_USER/public-demo/pulls/$PR_NUM")"
  if echo "$DETAIL" | jq -e '.auto_merge == null' >/dev/null; then
    ok "auto-merge disarmed cleanly"
  else
    bad "after disarm, auto_merge field still present"
  fi
fi

# ============================================================================
# S7 — issue board create + seed default columns
# ============================================================================
run_scenario S7 "issue board seeded with 3 default columns"
BOARD_RESP="$(api_admin POST "/api/repos/$ADMIN_USER/public-demo/boards" \
  '{"name":"sprint-1","seed_default":true}')"
BOARD_ID="$(echo "$BOARD_RESP" | jq -r '.id // empty')"
[[ -n "$BOARD_ID" ]] && ok "board #$BOARD_ID created" || bad "board create failed: $BOARD_RESP"

DETAIL="$(api_admin GET "/api/repos/$ADMIN_USER/public-demo/boards/$BOARD_ID")"
COL_CT="$(echo "$DETAIL" | jq '.columns | length')"
[[ "$COL_CT" == "3" ]] && ok "seeded 3 default columns (got $COL_CT)" || bad "seeded $COL_CT columns, want 3"

if jq -e 'all(.. | objects | keys_unsorted[]; test("^[a-z][a-z0-9]*(_[a-z0-9]+)*$"))' \
  <<<"$DETAIL" >/dev/null; then
  ok "board JSON keys are all snake_case"
else
  bad "board JSON contains keys outside snake_case: $DETAIL"
fi

# ============================================================================
# S8 — nested group (subgroup) lifecycle
# ============================================================================
run_scenario S8 "subgroup created + resolved by full path"
api_admin POST /api/orgs '{"name":"acme","description":"S8 root"}' >/dev/null
SUB_RESP="$(api_admin POST /api/groups/subgroups \
  '{"parent_path":"acme","name":"frontend","description":"S8 child"}')"
SUB_PATH="$(echo "$SUB_RESP" | jq -r '.path // empty')"
[[ "$SUB_PATH" == "acme/frontend" ]] && ok "subgroup path=acme/frontend" || bad "subgroup create returned path=$SUB_PATH"

# Path round-trip
BY_PATH="$(api_admin GET "/api/groups/by-path?path=acme/frontend" | jq -r '.path // empty')"
[[ "$BY_PATH" == "acme/frontend" ]] && ok "GET /groups/by-path resolves" || bad "by-path resolution returned $BY_PATH"

# Grandchild
GC_RESP="$(api_admin POST /api/groups/subgroups \
  '{"parent_path":"acme/frontend","name":"ui","description":"S8 grandchild"}')"
GC_PATH="$(echo "$GC_RESP" | jq -r '.path // empty')"
[[ "$GC_PATH" == "acme/frontend/ui" ]] && ok "grandchild path=acme/frontend/ui" || bad "grandchild path=$GC_PATH"

# List subgroups of parent
LIST="$(api_admin GET "/api/groups/subgroups?parent_path=acme")"
LIST_CT="$(echo "$LIST" | jq 'length')"
[[ "$LIST_CT" == "1" ]] && ok "list children of 'acme' = 1" || bad "list children = $LIST_CT (want 1)"

# Reject bad name
BAD="$(api_admin POST /api/groups/subgroups \
  '{"parent_path":"acme","name":"has space"}' | jq -r '.error // "no-error"')"
[[ "$BAD" != "no-error" ]] && ok "reject subgroup with space in name" || bad "should have rejected 'has space'"

# ============================================================================
# S9 — Git LFS upload + download round-trip
# ============================================================================
run_scenario S9 "Git LFS object: batch upload → PUT → batch download → GET"

# Compute a real sha256 + size for a tiny payload (simulating `git lfs push`).
LFS_BODY="$TMP/lfs-object"
printf 'hello LFS world\n' >"$LFS_BODY"
LFS_OID="$(shasum -a 256 "$LFS_BODY" | cut -d' ' -f1)"
LFS_SIZE="$(wc -c <"$LFS_BODY" | tr -d ' ')"
LFS_URL="$BASE/$ADMIN_USER/public-demo.git"

# 1. Batch — server must return an upload action.
BATCH_UPLOAD="$(curl -sS -u "$ADMIN_USER:$PAT" \
  -H "Accept: application/vnd.git-lfs+json" \
  -H "Content-Type: application/vnd.git-lfs+json" \
  -X POST "$LFS_URL/info/lfs/objects/batch" \
  -d "{\"operation\":\"upload\",\"objects\":[{\"oid\":\"$LFS_OID\",\"size\":$LFS_SIZE}]}")"
UPLOAD_HREF="$(echo "$BATCH_UPLOAD" | jq -r '.objects[0].actions.upload.href // empty')"
[[ -n "$UPLOAD_HREF" ]] && ok "batch returned upload action" || bad "batch failed: $BATCH_UPLOAD"

# 2. PUT the blob to the returned href.
if [[ "$UPLOAD_HREF" == "$BASE/"* ]]; then
  UP_CODE="$(curl -sS -u "$ADMIN_USER:$PAT" -X PUT --data-binary "@$LFS_BODY" \
    -o /dev/null -w '%{http_code}' "$UPLOAD_HREF")"
  if [[ "$UP_CODE" == "200" ]]; then
    ok "LFS PUT $UP_CODE"
  else
    bad "LFS PUT got $UP_CODE"
  fi
else
  bad "LFS upload action is outside the fixture origin"
fi

# 3. Batch download — must return a download action now.
BATCH_DOWN="$(curl -sS -u "$ADMIN_USER:$PAT" \
  -H "Accept: application/vnd.git-lfs+json" \
  -H "Content-Type: application/vnd.git-lfs+json" \
  -X POST "$LFS_URL/info/lfs/objects/batch" \
  -d "{\"operation\":\"download\",\"objects\":[{\"oid\":\"$LFS_OID\",\"size\":$LFS_SIZE}]}")"
DOWN_HREF="$(echo "$BATCH_DOWN" | jq -r '.objects[0].actions.download.href // empty')"
[[ -n "$DOWN_HREF" ]] && ok "batch returned download action" || bad "download batch failed: $BATCH_DOWN"

# 4. GET the blob + verify content matches.
if [[ "$DOWN_HREF" == "$BASE/"* ]]; then
  if curl -fsS -u "$ADMIN_USER:$PAT" -o "$TMP/lfs-download" "$DOWN_HREF" &&
    cmp -s "$LFS_BODY" "$TMP/lfs-download"; then
    ok "LFS GET returned identical bytes (round-trip verified)"
  else
    bad "LFS GET failed or returned different bytes"
  fi
else
  bad "LFS download action is outside the fixture origin"
fi

# 5. Mismatched OID must be rejected.
WRONG_OID="$(printf "different" | shasum -a 256 | cut -d' ' -f1)"
PUT_BAD="$(echo "{\"operation\":\"upload\",\"objects\":[{\"oid\":\"$WRONG_OID\",\"size\":9}]}" \
  | curl -sS -u "$ADMIN_USER:$PAT" -X POST \
    -H 'Content-Type: application/vnd.git-lfs+json' \
    "$LFS_URL/info/lfs/objects/batch" -d @-)"
WRONG_HREF="$(echo "$PUT_BAD" | jq -r '.objects[0].actions.upload.href // empty')"
if [[ "$WRONG_HREF" == "$BASE/"* ]]; then
  WRONG_CODE="$(curl -sS -u "$ADMIN_USER:$PAT" -X PUT --data-binary 'wrongbody' \
    -o /dev/null -w '%{http_code}' "$WRONG_HREF")"
  if [[ "$WRONG_CODE" == "422" ]]; then
    ok "OID mismatch rejected with 422"
  else
    bad "OID mismatch got $WRONG_CODE (want 422)"
  fi
else
  bad "LFS hash mismatch fixture did not receive a local upload action"
fi

# ============================================================================
# S10 — runner registration, heartbeat and empty-queue claim
# ============================================================================
run_scenario S10 "external runner registration and empty-queue claim"

# Register an instance-scoped runner.
REG_RESP="$(api_admin POST /api/runners \
  '{"name":"test-runner","labels":["self-hosted","linux","x64"],"scope":"instance"}')"
RUNNER_TOK="$(echo "$REG_RESP" | jq -r '.token // empty')"
RUNNER_ID="$(echo "$REG_RESP" | jq -r '.runner.id // empty')"
[[ -n "$RUNNER_TOK" && -n "$RUNNER_ID" ]] && ok "runner registered (id=$RUNNER_ID)" || bad "runner register: $REG_RESP"

# Heartbeat with the bearer token (the public-router path, no CSRF needed).
HB="$(curl -sS -X POST -H "Authorization: Bearer $RUNNER_TOK" -w '%{http_code}' -o "$TMP/hb" "$BASE/api/runners/heartbeat")"
[[ "$HB" == "200" ]] && ok "runner heartbeat OK (HTTP 200)" || bad "heartbeat HTTP $HB"

# Claim with no queued jobs → 204.
CLAIM_CODE="$(curl -sS -X POST -H "Authorization: Bearer $RUNNER_TOK" -o /dev/null -w '%{http_code}' "$BASE/api/runners/claim")"
[[ "$CLAIM_CODE" == "204" ]] && ok "claim on empty queue → 204" || bad "empty-queue claim got $CLAIM_CODE"

# Bad token must 401.
BAD_HB="$(curl -sS -X POST -H "Authorization: Bearer forged_runner_garbage" -o /dev/null -w '%{http_code}' "$BASE/api/runners/heartbeat")"
[[ "$BAD_HB" == "401" ]] && ok "garbage token rejected with 401" || bad "garbage token got $BAD_HB"

# Listing runners shows the one we created.
LIST="$(api_admin GET "/api/runners")"
RUNNER_NAMES="$(echo "$LIST" | jq -r '[.[].name] | join(",")')"
echo "$RUNNER_NAMES" | grep -q test-runner && ok "list includes test-runner" || bad "list missing test-runner: $RUNNER_NAMES"

# ============================================================================
# S11 — preserve an auto-merge request while it waits for CI
# ============================================================================
run_scenario S11 "auto-merge waits for CI and detects source-branch changes"

# Use a pending manual gate so the PR stays open through a reconciliation pass.
cd "$WORK/pd"
git checkout -q -b feat-am
echo "auto-merge" >> README.md
mkdir -p .forge
cat > .forge/workflow.yaml <<'YAML'
on: [pull_request]
jobs:
  verify:
    when: manual
    steps:
      - run: echo approval granted
YAML
git add README.md .forge/workflow.yaml
git commit -q -m "feat: auto-merge"
git push -q origin feat-am 2>/dev/null
AM_PR="$(api_admin POST "/api/repos/$ADMIN_USER/public-demo/pulls" \
  '{"title":"auto-merge waits for CI","head":"feat-am","base":"main"}' | jq -er '.number | numbers')"
ok "PR #$AM_PR opened on feat-am"

wait_for_pr_pipeline() {
  local head="$1"
  for _ in $(seq 20); do
    if api_admin GET "/api/repos/$ADMIN_USER/public-demo/pipelines" | \
        jq -e --arg sha "$head" 'any(.[]; .commit_sha == $sha and .trigger == "pull_request" and
          (.status == "pending" or .status == "running" or .status == "awaiting_approval"))' >/dev/null; then
      return 0
    fi
    sleep 0.5
  done
  return 1
}

if wait_for_pr_pipeline "$(git rev-parse HEAD)"; then
  ok "the open PR has a pending CI pipeline"
else
  bad "no pending CI pipeline for the open PR head"
fi

AM_PATH="/api/repos/$ADMIN_USER/public-demo/pulls/$AM_PR"
ARMED="$(api_admin PUT "$AM_PATH/auto-merge" '{"style":"squash"}' | jq -r '.armed // false')"
[[ "$ARMED" == "true" ]] && ok "armed while waiting for CI" || bad "auto-merge arm failed"

# Let the Rust reconciler make a pass with the original head still in place.
sleep 6
DETAIL="$(api_admin GET "$AM_PATH")"
if jq -e '.state == "open" and .auto_merge.style == "squash"' <<<"$DETAIL" >/dev/null; then
  ok "pull request stays open with its auto-merge request"
else
  bad "pull request state changed while waiting for CI: $DETAIL"
fi

if [[ "$RUNTIME" == rust ]]; then
  echo "extra" >> README.md
  git commit -q -am "extra: head drift"
  git push -q origin feat-am
  if wait_for_pr_pipeline "$(git rev-parse HEAD)"; then
    ok "the push to an open PR scheduled CI for the new head"
  else
    bad "no pending CI pipeline for the new PR head"
  fi
  dismissed=false
  for _ in $(seq 20); do
    DETAIL="$(api_admin GET "$AM_PATH")"
    if jq -e '.state == "open" and .auto_merge == null' <<<"$DETAIL" >/dev/null; then
      dismissed=true
      break
    fi
    sleep 1
  done
  if [[ "$dismissed" == true ]]; then
    ok "Rust dismissed the stale auto-merge request after the source branch advanced"
  else
    bad "stale auto-merge request remained after the source branch advanced: $DETAIL"
  fi
fi

# ============================================================================
# summary
# ============================================================================
printf "\n\033[1m── summary ──\033[0m\n"
printf "  PASS: %d\n" "$PASS"
printf "  FAIL: %d\n" "$FAIL"
if [[ "$FAIL" == "0" ]]; then
  EXIT_OK=1
  exit 0
fi
exit 1

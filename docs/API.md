# forged API quickstart

The full machine-readable spec is at `/api/openapi.json` and an HTML browser at
`/api/docs`. This file is a curated quickstart for the most common automation
tasks (CI scripts, ops dashboards, cross-tooling).

---

## Authentication

Three auth methods, pick whichever fits your client:

### 1. Personal Access Token (PAT) — for scripts / curl

Create one at **Settings → Tokens → New token** (web UI). Send as `Authorization: Bearer <token>`.

```bash
curl -H "Authorization: Bearer fpat_xxx" https://forge.example.com/api/auth/me
```

### 2. Session cookie — for the web UI / browser-based clients

```bash
# Login
curl -c jar.txt -H 'Content-Type: application/json' \
  -d '{"username":"alice","password":"..."}' \
  https://forge.example.com/api/auth/login

# CSRF token is set in cookies; pass it as X-CSRF-Token on writes
CSRF=$(grep csrf jar.txt | awk '{print $7}')

curl -b jar.txt -H "X-CSRF-Token: $CSRF" \
  -H "Content-Type: application/json" \
  -X POST -d '{"name":"new-repo"}' \
  https://forge.example.com/api/repos
```

### 3. Registry token — for `docker login` / `npm publish`

Created at **Packages → Registry tokens**. See `USER_GUIDE.md` § 7.

---

## Common operations

### Create a repo

```bash
curl -b jar.txt -H "X-CSRF-Token: $CSRF" -H "Content-Type: application/json" \
  -d '{"name":"api-server","description":"REST API","is_private":false}' \
  https://forge.example.com/api/repos
```

### Push code to it (with HTTPS auth)

```bash
git remote add origin "https://alice:fpat_xxx@forge.example.com/alice/api-server.git"
git push origin main
```

### List my repos

```bash
curl -b jar.txt https://forge.example.com/api/repos
```

### Open a PR

```bash
curl -b jar.txt -H "X-CSRF-Token: $CSRF" -H "Content-Type: application/json" \
  -d '{
    "title": "Add login endpoint",
    "description": "Implements POST /login",
    "source_branch": "feature/login",
    "target_branch": "main"
  }' \
  https://forge.example.com/api/repos/alice/api-server/prs
```

### Cross-fork PR (head lives in a fork)

```bash
curl -b jar.txt -H "X-CSRF-Token: $CSRF" -H "Content-Type: application/json" \
  -d '{
    "title": "Fix typo in README",
    "source_owner": "bob",
    "source_name": "api-server",
    "source_branch": "fix-typo",
    "target_branch": "main"
  }' \
  https://forge.example.com/api/repos/alice/api-server/cross-fork-prs
```

### Add a CI secret

```bash
curl -b jar.txt -H "X-CSRF-Token: $CSRF" -H "Content-Type: application/json" \
  -d '{"name":"DEPLOY_KEY","value":"-----BEGIN..."}' \
  https://forge.example.com/api/repos/alice/api-server/secrets
```

### Trigger a CI run via workflow_dispatch

```bash
curl -b jar.txt -H "X-CSRF-Token: $CSRF" -X POST \
  https://forge.example.com/api/repos/alice/api-server/dispatch
```

### Get pipeline status

```bash
curl -b jar.txt https://forge.example.com/api/repos/alice/api-server/pipelines | jq '.[0]'
```

### Set repo topics

```bash
curl -b jar.txt -H "X-CSRF-Token: $CSRF" -H "Content-Type: application/json" \
  -X PUT -d '{"topics":["go","cli","tooling"]}' \
  https://forge.example.com/api/repos/alice/api-server/topics
```

### Get repo insights (commits/week, contributors, languages)

```bash
curl -b jar.txt https://forge.example.com/api/repos/alice/api-server/insights
```

### Star a repo / list stars

```bash
curl -b jar.txt -H "X-CSRF-Token: $CSRF" -X POST \
  https://forge.example.com/api/repos/alice/api-server/star
```

### Clone URLs honoring reverse proxy

```bash
curl https://forge.example.com/api/repos/alice/api-server/clone-urls
# {"http_url":"https://forge.example.com/alice/api-server.git",
#  "http_url_authed":"https://alice@forge.example.com/alice/api-server.git",
#  "ssh_url":"ssh://git@forge.example.com:2222/alice/api-server.git",
#  "ssh_host":"forge.example.com:2222"}
```

---

## Webhooks (events your service can subscribe to)

Add at **repo Settings → Webhooks**.

Payload formats:
- `raw` (default) — forged JSON
- `slack` — Slack Incoming Webhook
- `dingtalk` — DingTalk markdown
- `feishu` / `lark` — Feishu interactive card

HMAC signature in `X-Forged-Signature: sha256=<hex>` over the *original raw* payload.

Events:
- `push`
- `pr.opened` / `pr.merged` / `pr.closed` / `pr.review_request` / `pr.comment`
- `issue.opened` / `issue.closed` / `issue.comment`
- `release.created`
- `pipeline.started` / `pipeline.completed`

---

## Audit log streaming

Admin → Audit sinks. Push to `file:`, `udp://syslog:514`, or `https://...` webhook.
HMAC signature in `X-Forged-Audit-Signature: sha256=<hex>`.

Each event:

```json
{
  "id": 42,
  "ts": "2026-04-30T10:11:12Z",
  "actor_id": 1,
  "actor_name": "admin",
  "action": "repo.delete.soft",
  "target_type": "repo",
  "target_id": 7,
  "target_name": "alice/old-thing",
  "ip": "10.0.0.5",
  "user_agent": "curl/8.7.1",
  "detail": "{...JSON blob...}"
}
```

---

## Rate limits

Default: 30 req/s burst 60 per IP. Override with `FORGED_RATE_LIMIT_RPS` /
`FORGED_RATE_LIMIT_BURST` env vars. Smart-HTTP git endpoints + CI artifact
upload + MCP are NOT rate limited (they use their own auth).

---

## Errors

All `4xx`/`5xx` return JSON:

```json
{ "error": "human-readable message" }
```

Common codes:
- `400` — bad request body / missing field
- `401` — not signed in (check cookie / Authorization)
- `403` — forbidden (CSRF mismatch / quota / branch protection / 2FA enforcement / wrong permission)
- `404` — repo / user / resource not found, **or in trash**
- `409` — conflict (repo name taken, version already published)
- `429` — rate limited
- `503` — `/readyz` failing (DB or git CLI down)

---

## Quick scripting recipes

### "Mirror all my repos to S3 nightly"

```bash
TOKEN=fpat_xxx
ACCOUNT=alice
for repo in $(curl -sH "Authorization: Bearer $TOKEN" \
                "https://forge.example.com/api/repos" | jq -r '.[].name'); do
  cd /backup
  if [ -d "$repo" ]; then
    cd "$repo" && git fetch --all && cd ..
  else
    git clone --mirror "https://$ACCOUNT:$TOKEN@forge.example.com/$ACCOUNT/$repo.git"
  fi
done
aws s3 sync /backup s3://my-backup-bucket/forge/
```

### "Block a flaky merge bot via audit log webhook"

Audit sink filter `pr.merge` → your service inspects `actor_name` and POSTs
to forged admin API to disable the offending account.

### "Continuous import from GitHub"

```bash
curl -b jar.txt -H "X-CSRF-Token: $CSRF" -H "Content-Type: application/json" \
  -d '{"url":"https://github.com/upstream/project","name":"project-mirror"}' \
  https://forge.example.com/api/imports
```

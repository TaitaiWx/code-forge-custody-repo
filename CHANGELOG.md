# Changelog

User-visible changes, grouped by milestone (newest first). No release has been
tagged yet; everything below is on the development branch. Detailed history,
test-coverage rounds and per-round notes live in git (`git log`).

## Unreleased — internal import (2026-10)

### Database
- **PostgreSQL backend** as an alternative to SQLite: `FORGED_DB_DRIVER=postgres`
  + `FORGED_DATABASE_URL` (or just a `postgres://` URL). Pure-Go pgx driver, still
  no CGO. One copy of the SQL serves both engines; Postgres twin migrations in
  `store/migrations/postgres/`; full-text search uses tsvector + GIN on Postgres.
  Known gaps: `forged backup` does not include the Postgres DB, Litestream is
  SQLite-only, and SQLite → Postgres data migration is manual.
- Fixed `ListReposByOrg` scan bug.

### High availability
- `forged replicate` now emits **Litestream 0.5** config (0.3 syntax was silently
  ignored), honours `--data-dir`, forwards SIGTERM so the final sync runs, and
  supports S3-compatible endpoints (`?endpoint=&region=&forcePathStyle=&skipVerify=`)
  and SFTP with `--sftp-key` / `--sftp-host-key-file`.
- New `--metrics-addr`; the old `LitestreamLagging` alert used a non-existent
  metric and was replaced by stalled / errors / down rules.
- `scripts/litestream-ha-test.sh [file|s3|sftp|all]` verifies live replicate →
  restore → integrity check → boot on the restored DB; passes on file, S3 and
  SFTP with Litestream 0.5.11.

### Security
- Soft-deleted (trashed) repos are now hidden from Smart-HTTP git, LFS, source
  archives, release downloads, cross-fork PR sources, SSH and MCP.
- pre-receive hook no longer splices ref names into shell-built JSON (field
  injection); uses a safe key=value payload and `mktemp`.
- OIDC: ID token is now verified (JWKS, iss/aud/exp/nonce, no `alg=none`/HS*),
  PKCE + nonce added; auto-linking to an existing account by email only when
  `email_verified=true`, otherwise 409.
- SAML: InResponseTo must match an issued request, assertion replay rejected,
  configured NameID format requested, OID attribute mapping, open-redirect fixes,
  raw SAMLResponse no longer echoed to the browser. Earlier: SP metadata endpoint
  returned an error string, and IdP-initiated logins (Okta/Azure tiles) were rejected.
- LDAP: StartTLS certificate verification fixed (missing ServerName); private CA
  via `FORGED_LDAP_CA_FILE`.
- Config is validated at `serve` start (listen addresses, ports, URLs, backup
  targets, NaN/negative rate limits); `.internal_token` written with mode 0600.

### AI
- The separate Python `ai-service` was removed; its features are native Go:
  stale-PR nudge (`POST .../prs/{n}/ai-nudge`, "Unblock" on the PR page) and
  risk-file analysis (`POST .../ai/risk-files`, panel on Insights). Pipeline
  failure diagnosis uses the existing `ai-diagnose` endpoints.

### Fixes
- `FORGED_CI_WORKERS` was ignored.
- Orphan GC deleted Docker layer/config blobs older than 24h, breaking image pulls.
- Trash purge could escape the repos dir via crafted DB names.
- MCP `open_pr` never worked (branch arguments not decoded); notifications now
  return 202; `ping` added.
- Webhook deliveries were silently skipped at "round" timestamps (non-fixed-width
  RFC3339Nano compared as text); timestamps are now fixed width.
- `/api/repos/{o}/{n}/languages` emitted two JSON documents on soft failure.
- Web: diff rendering (headers shown as code, stray "0", split view), light-theme
  contrast, mobile overflow, inline code rendered as blocks, Alerts page crash on
  empty list, flaky `g r` / `g d` shortcuts.

### Project
- Imported as a private internal project; AGPL LICENSE/COPYING removed.
- Frontend free of `any` types.

## Milestone: customer-journey fixes and anonymous access

- Public repos are readable while logged out (API returned 401 for 14 read
  endpoints; the SPA also bounced anonymous users to `/login`).
- Issue-board and org API responses used Go field names (`ID`) instead of
  snake_case.
- Listing PR reviews as an anonymous user crashed the request.
- Duplicate route registration now panics at startup instead of silently
  overriding.
- `scripts/scenarios.sh` (multi-actor journeys against the real binary) and more
  Playwright specs added to CI.
- `FORGED_DISABLE_RATE_LIMIT` (tests only; logs a warning).

## Milestone: GitLab-CE parity

- **Git LFS** (batch API, upload with SHA-256 verification, download).
- **Issue boards** (label / state / manual columns, default Backlog/Doing/Done).
- **Subgroups** (nested orgs with inherited roles; subgroup repo URL routing not
  yet implemented).
- **`forge` CLI** (`make forge`): `auth`, `repo`, `pr`, `ci`, `import-org`.
- **Auto-merge when the pipeline succeeds**, cancelled by new pushes.
- **`when: manual` jobs** with a trigger button on the pipeline page.

## Milestone: GitHub migration

- Source archives compatible with GitHub and codeload URLs
  (`/archive/<ref>.tar.gz|.zip`, `/tar.gz/<ref>`, `/tarball/<ref>`, `/zipball/<ref>`),
  streamed and deterministic, so `package.json` tarball dependencies work after a
  host rewrite.
- `POST /api/import-from-github`: bulk-import a whole org (filters, dry run,
  idempotent, 4 concurrent clones).

## Milestone: PR review, CI and AI depth

- PR review: batch review submission, suggested changes, thread resolve/unresolve,
  required approvals, CODEOWNERS enforcement, "all threads resolved" gate,
  stale-approval dismissal with audit trail. UI for batch review and resolve.
- CI: `services:` sidecar containers, external runner protocol (register,
  heartbeat, label-based claim, log/status callbacks for `runs-on: self-hosted`),
  `actions/cache`-compatible cache.
- AI: `FORGED_AI_AUTO_REVIEW_PRS`, `FORGED_AI_AUTO_DIAGNOSE_FAILURES`,
  commit message from a server-side diff, semantic code search with reindex.

## Milestone: engineering baseline

- Release workflow: cross-compiled binaries (linux/darwin × amd64/arm64) and a
  signed multi-arch container image on `v*` tags.
- Linux integration test, migration safety tests, golangci-lint and govulncheck
  in CI; `make ci-local` mirrors CI.
- `cli-smoke-cover` surfaces real `cmd/forged` coverage from subprocess runs.

## Milestone: production readiness

- Bare `forged` prints help and exits 0; `--data-dir` honoured by admin CLI
  commands (except `backup` / `restore`, which read `FORGED_DATA_DIR`).
- CI falls back to exec mode when Docker is unreachable; workflow `environment:`
  creates deployments; deployment approval gates block and don't hold a worker slot.
- GitHub-compatible aliases (`/pulls`, `/hooks`, `head`/`base`/`body`, array
  `events` and `scopes`).
- Imports time out after 30 minutes and clean up on failure.
- SSO providers manageable at runtime (`/admin/sso`); threshold alerts with
  Slack/webhook notification (`/admin/alerts`).
- `Secure` cookies and HSTS behind a TLS-terminating proxy; admin route guards.
- Audit events for admin user actions, 2FA, webhooks, branch protection, repo
  transfer and backups.

## Known limitations

- Encrypted backups (`FORGED_BACKUP_PASSPHRASE`) cannot be restored by
  `forged restore`; there is no CLI decrypt command yet.
- `forged backup` / `forged restore` ignore `--data-dir`.
- Some rules in `deploy/prometheus-alerts.yml` reference metrics forged does not
  export (`forged_last_backup_seconds`, `forged_backup_mirror_failed_total`,
  `forged_login_attempts_failed_total`, `forged_audit_sink_last_ok_seconds`).
- Webhooks are not emitted for `release.*` or `pipeline.*` events.
- Litestream verified against fake S3/SFTP servers only; run the drill script
  against real storage before production.

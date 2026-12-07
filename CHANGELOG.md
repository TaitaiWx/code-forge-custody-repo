# Changelog

User-visible changes, grouped by milestone (newest first). No release has been
tagged yet; everything below is on the development branch. Detailed history,
test-coverage rounds and per-round notes live in git (`git log`).

## Unreleased

### Installation and delivery

- Web end-to-end tests use the installed Chrome browser and run from `web/`.
- New installations initialize from a single schema for each database engine.
  Upgrade automation uses published Rust releases.
- SQLite remains the default install. The optional Compose configuration provisions
  PostgreSQL with a dedicated application role and volume. `forged migrate-db`
  copies an existing SQLite instance into an empty PostgreSQL database.
- PostgreSQL dumps and the corresponding data directory can be backed up as
  encrypted files and restored into a fresh database and data directory.
- Scheduled and admin backups bundle PostgreSQL and its data directory in a
  single archive. SQLite backups take a database snapshot before archiving files.
- A shared backup volume coordinates backup creation and scheduled retention
  across replicas. A surviving process cleans interrupted staging files and can
  publish a new encrypted archive. Mirroring skips archives already sent to
  the same destination.
- Forge persists workflow dispatch across restarts. The standalone Docker Runner
  executes repository-scoped jobs, and workspace scheduling applies concurrency limits.
- Top-level organization owners and admins can see current CI capacity and queue
  usage across subgroups. Site admins can set the pipeline and Runner job limits
  from the organization page or API.
- Organization repository access follows current membership and collaborator
  grants across repository listings, search, service catalog and profiles.
- Repository names are unique within their personal or organization namespace,
  including case variants. Account closure preserves shared repositories and
  contribution history while revoking credentials and trashing personal assets.
- Organization repository storage is metered across subgroups. A shared quota
  covers Git, LFS, release assets and CI artifacts. Byte reservations prevent
  concurrent uploads from overspending the available capacity.
- Optional Argo CD integration synchronizes an approved GitOps revision and
  reports application health alongside the deployment record.
- The service catalog reads component ownership from the repository's default
  branch and links to its latest delivery records. Empty repositories can start
  with a service descriptor and CI workflow from a template.
- Git LFS, CI artifacts and release assets can use shared S3-compatible storage.
  Offline object migration supports existing uploads and local cutover. Release
  deletion queues payload cleanup and retries storage failures.
- OCI uploads can resume across instances using a shared POSIX registry volume.
  Expired upload sessions and their staged files are collected in the background.
- Registry garbage collection runs on SQLite and PostgreSQL and follows nested
  OCI manifests. Publishers and storage workers coordinate over the shared
  registry volume, and abandoned temporary upload files are pruned.
- SAML login state and replay protection are stored in the instance database,
  allowing a different replica to complete a pending login.
- Admin-managed OIDC and SAML changes apply across replicas without a restart.
  A pending login cannot issue a session using a superseded provider configuration.
- Webhook dispatchers claim deliveries in the database. A surviving replica
  retries a failed process's in-flight delivery with the same `X-Forged-Delivery` ID.
- Webhook delivery history is scoped to the repository used for authorization.
- Git HTTP and SSH push hooks stage ref updates in a shared journal while Git
  holds its ref locks. A journal write failure rejects the update. Recovery
  after an interrupted push deduplicates pipelines, webhook deliveries and
  activity records. Native installations require Git 2.29 or newer.
- Browser edits, service bootstraps and PR merges stage durable events before
  guarded Git ref updates. A surviving replica can finish PR metadata and
  downstream events after a merge process stops.
- Git hooks are refreshed atomically for both user and organization repositories.
  The container includes curl and CI verifies a real push to a private repository.
- Release verification covers both database installations. Reverse proxies must
  be configured in `FORGED_TRUSTED_PROXY_CIDRS` for forwarded headers to be honored.

### Database
- **PostgreSQL backend** as an alternative to SQLite: `FORGED_DB_DRIVER=postgres`
  + `FORGED_DATABASE_URL` (or just a `postgres://` URL). Pure-Go pgx driver, still
  no CGO. One copy of the SQL serves both engines; Postgres twin migrations in
  `store/migrations/postgres/`; full-text search uses tsvector + GIN on Postgres.
  PostgreSQL backup requires `--pg-dump` or separate database backups.
  Litestream replicates SQLite databases.
- Fixed `ListReposByOrg` scan bug.

### High availability
- PostgreSQL connections select a writable server by default, and readiness
  rejects read-only sessions. CI promotes a streaming PostgreSQL standby and
  checks database writes, private Git, Runner claims and backup creation while
  the original Forge process stays running.
- `forged replicate` now emits **Litestream 0.5** config (0.3 syntax was silently
  ignored), honours `--data-dir`, forwards SIGTERM so the final sync runs, and
  supports S3-compatible endpoints (`?endpoint=&region=&forcePathStyle=&skipVerify=`)
  and SFTP with `--sftp-key` / `--sftp-host-key-file`.
- New `--metrics-addr`; the old `LitestreamLagging` alert used a non-existent
  metric and was replaced by stalled / errors / down rules.
- `backend/tests/acceptance/test-litestream-recovery.sh [file|s3|sftp|all]` verifies live replicate →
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
- CI runs multi-actor scenarios through `backend/tests/acceptance/test-repository-workflows.sh` and browser tests.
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

- Webhooks are not emitted for `release.*` or `pipeline.*` events.
- Litestream verified against fake S3/SFTP servers only; run the drill script
  against real storage before production.

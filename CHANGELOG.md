# Changelog

All notable changes to Forge will be documented in this file.

## Unreleased

Initial pre-release baseline for Forge (`forged`, `forged-runner`, `forge` CLI, and embedded React web UI):

### Code Hosting & Collaboration
- Git over HTTP and SSH, Git LFS, repository browser, web file editor, blame, file history, compare, and codeload-compatible source tarballs.
- Pull requests with inline line-level review comments, batched reviews, code suggestions, thread resolution, cross-fork PRs, CODEOWNERS, branch and tag protection, auto-merge, and merge queue.
- Issues with labels, milestones, reactions, saved replies, and Kanban boards; repository wikis, releases with downloadable assets, topics, stars, watches, and push mirrors.
- Organizations with nested subgroups, team/collaborator access control, GitHub organization bulk import, and full-text / semantic code search.

### CI/CD, Packages & Platform Engineering
- GitHub Actions YAML subset and `.forge/workflow.yaml` support with matrix builds, `needs`, service containers, manual jobs, deployment approvals, schedules, hard timeouts, SSE log streaming, caching, artifacts, and encrypted secrets.
- Standalone Docker/shell runner (`forged-runner`) with organization-level concurrency and workspace queue limits.
- Dependency (OSV) and static analysis (SAST) reports with merge-queue policy gates.
- Built-in OCI (Docker), npm, Maven, and PyPI package registries with shared POSIX upload resumption and garbage collection.
- Service catalog, empty-repository service templates, deployment tracking, and optional Argo CD synchronization.

### Security, Identity & AI
- Argon2id password hashing, WebAuthn passkeys, TOTP 2FA with recovery codes, site-wide 2FA enforcement, SSH keys, PATs, GPG commit signature verification, CSRF protection, and rate limiting.
- OIDC, SAML (with database-backed replay protection), and LDAP authentication plus external identity linking.
- Repository secret push protection and commit-history secret scanning.
- Built-in OpenAI-compatible AI assistant (PR review, stale PR reminders, risk file analysis, pipeline failure diagnosis, code explanation, commit message generation, repository Q&A, semantic search) and JSON-RPC 2.0 MCP server.

### Storage, Operations & High Availability
- Dual database support: SQLite (default, with Litestream replica recovery) and PostgreSQL (with primary failover detection and `forged migrate-db` import tool).
- Shared S3-compatible object storage for LFS, CI artifacts, caches, and release assets with offline migration (`forged migrate-objects`) and organization storage quotas with byte reservations.
- Scheduled and on-demand encrypted backups covering database snapshots/dumps and data directories, multi-replica coordination, trash/retention cleanup, audit log delivery (CSV, file, syslog, webhook), threshold alerts, maintenance mode, Prometheus `/metrics`, and OpenTelemetry tracing.

-- Round 23: OSS-collab + package registry + Actions YAML compat + audit log.
-- Twelve features, one migration. Designed to be additive and safe to re-run.

-- ---------- Repo discoverability ----------

-- Repo topics (multi-tag; lowercase canonical form). Discoverable via /explore.
CREATE TABLE IF NOT EXISTS repo_topics (
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    topic   TEXT    NOT NULL,
    PRIMARY KEY (repo_id, topic)
);
CREATE INDEX IF NOT EXISTS idx_repo_topics_topic ON repo_topics(topic);

-- License: detected SPDX id (best-effort) + path of the LICENSE file we matched.
-- Refreshed on every push by an async detector; null = unknown / no LICENSE.
ALTER TABLE repos ADD COLUMN license_spdx TEXT NOT NULL DEFAULT '';
ALTER TABLE repos ADD COLUMN license_path TEXT NOT NULL DEFAULT '';

-- Cached contributor list per repo: derived from `git log --format='%ae|%an'`.
-- Refreshed on push (best-effort), reads cheaply in repo header.
CREATE TABLE IF NOT EXISTS repo_contributors (
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    email      TEXT    NOT NULL,
    name       TEXT    NOT NULL,
    user_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    commits    INTEGER NOT NULL DEFAULT 0,
    last_seen  TEXT    NOT NULL,
    PRIMARY KEY (repo_id, email)
);
CREATE INDEX IF NOT EXISTS idx_repo_contributors_user ON repo_contributors(user_id);

-- ---------- Cross-fork PR ----------

-- Existing pull_requests table assumes head + base live in the same repo. To
-- accept PRs from forks we record the source repo separately. NULL = same repo
-- (back-compat with all existing rows).
ALTER TABLE pull_requests ADD COLUMN source_repo_id INTEGER REFERENCES repos(id) ON DELETE SET NULL;

-- ---------- Audit log ----------

-- Dedicated append-only audit table — different from `activities` (which is
-- per-repo social feed). audit_events is admin-only, captures every privileged
-- action: login success/fail, role change, repo delete, secret access, install
-- token use, etc. Retention: trimmed by background job.
CREATE TABLE IF NOT EXISTS audit_events (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    ts          TEXT    NOT NULL,
    actor_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    actor_name  TEXT    NOT NULL DEFAULT '',
    action      TEXT    NOT NULL,                  -- 'user.login', 'repo.delete', etc.
    target_type TEXT    NOT NULL DEFAULT '',       -- 'repo' | 'user' | 'secret' | ...
    target_id   INTEGER NOT NULL DEFAULT 0,
    target_name TEXT    NOT NULL DEFAULT '',       -- human-readable (e.g. "alice/api")
    ip          TEXT    NOT NULL DEFAULT '',
    user_agent  TEXT    NOT NULL DEFAULT '',
    detail      TEXT    NOT NULL DEFAULT ''        -- JSON blob, optional
);
CREATE INDEX IF NOT EXISTS idx_audit_ts          ON audit_events(ts DESC);
CREATE INDEX IF NOT EXISTS idx_audit_actor       ON audit_events(actor_id, ts DESC);
CREATE INDEX IF NOT EXISTS idx_audit_target      ON audit_events(target_type, target_id, ts DESC);
CREATE INDEX IF NOT EXISTS idx_audit_action      ON audit_events(action, ts DESC);

-- ---------- Package registry ----------
--
-- One unified `packages` table covers Docker, npm, Maven, PyPI, generic.
-- Each (registry_type, scope, name, version) is a unique package version.
-- Files (manifests, blobs, tarballs) live on disk under data-dir/registry/...
-- The DB only stores metadata + content-addressed pointers.

CREATE TABLE IF NOT EXISTS packages (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    owner_login  TEXT    NOT NULL,                 -- denormalized for path routing
    registry     TEXT    NOT NULL,                 -- 'docker' | 'npm' | 'maven' | 'pypi' | 'generic'
    scope        TEXT    NOT NULL DEFAULT '',      -- npm @scope, Maven groupId, Docker namespace
    name         TEXT    NOT NULL,
    visibility   TEXT    NOT NULL DEFAULT 'private', -- 'public' | 'private'
    description  TEXT    NOT NULL DEFAULT '',
    created_at   TEXT    NOT NULL,
    updated_at   TEXT    NOT NULL,
    UNIQUE (owner_login, registry, scope, name)
);
CREATE INDEX IF NOT EXISTS idx_packages_owner ON packages(owner_id, registry);
CREATE INDEX IF NOT EXISTS idx_packages_lookup ON packages(registry, owner_login, name);

CREATE TABLE IF NOT EXISTS package_versions (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    package_id   INTEGER NOT NULL REFERENCES packages(id) ON DELETE CASCADE,
    version      TEXT    NOT NULL,                 -- npm semver / Docker tag / Maven version / PyPI version
    digest       TEXT    NOT NULL DEFAULT '',      -- sha256:... for Docker manifest, file hash for others
    size         INTEGER NOT NULL DEFAULT 0,
    metadata     TEXT    NOT NULL DEFAULT '',      -- registry-specific JSON (npm package.json, manifest, etc.)
    uploaded_by  INTEGER REFERENCES users(id) ON DELETE SET NULL,
    uploaded_at  TEXT    NOT NULL,
    UNIQUE (package_id, version)
);
CREATE INDEX IF NOT EXISTS idx_package_versions_pkg ON package_versions(package_id, uploaded_at DESC);

-- Content-addressed blob index. For Docker, multiple manifests reference the
-- same layer blob; for npm/Maven, every file lands here once. blob_path is
-- relative to data-dir/registry/blobs/.
CREATE TABLE IF NOT EXISTS package_blobs (
    digest       TEXT    PRIMARY KEY,              -- "sha256:abc..." canonical form
    size         INTEGER NOT NULL,
    media_type   TEXT    NOT NULL DEFAULT '',      -- Docker layer / config media type
    refcount     INTEGER NOT NULL DEFAULT 1,
    created_at   TEXT    NOT NULL
);

-- Docker push protocol uses chunked uploads tracked by UUID until the client
-- finalizes with PUT ?digest=... — clean up rows older than 24h.
CREATE TABLE IF NOT EXISTS package_uploads (
    uuid         TEXT    PRIMARY KEY,
    package_id   INTEGER REFERENCES packages(id) ON DELETE CASCADE,
    registry     TEXT    NOT NULL,
    started_at   TEXT    NOT NULL,
    bytes_written INTEGER NOT NULL DEFAULT 0,
    actor_id     INTEGER REFERENCES users(id) ON DELETE CASCADE
);

-- Registry tokens: scoped tokens for `docker login` / `npm login`. Reuses the
-- existing PAT model conceptually but with a `scope` field to limit blast radius.
CREATE TABLE IF NOT EXISTS registry_tokens (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash   TEXT    NOT NULL UNIQUE,
    name         TEXT    NOT NULL,
    scope        TEXT    NOT NULL DEFAULT 'read:packages,write:packages',
    last_used_at TEXT    NOT NULL DEFAULT '',
    created_at   TEXT    NOT NULL,
    expires_at   TEXT    NOT NULL DEFAULT ''       -- empty = no expiry
);
CREATE INDEX IF NOT EXISTS idx_registry_tokens_user ON registry_tokens(user_id);

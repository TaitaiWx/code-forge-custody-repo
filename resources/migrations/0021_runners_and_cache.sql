-- Migration 0021: External CI runners + actions/cache compatibility.
--
-- Two independent features, bundled into one migration because both are
-- needed for forged's CI to feel like GitHub Actions to users who paste in
-- their existing workflow YAML.
--
-- ## Runners
--
-- An external runner is a process running outside forged (on a beefier host,
-- in a private network, with custom tools installed) that polls forged for
-- jobs to execute. Today every job runs in-process in the forged binary —
-- which works great until you want to scale CI capacity, or build for an
-- architecture forged isn't running on, or install Xcode for an iOS job.
--
-- Authentication: each runner is issued a long-lived token at registration.
-- The token is stored hashed (Argon2id, same as user passwords) — leaking the
-- runners table never leaks the runners themselves.
--
-- ## CI cache
--
-- actions/cache (the most-used GitHub Action) stores compressed tarballs of
-- build directories keyed by a hash of dependency manifests. Restoring an
-- earlier cache cuts cold builds from minutes to seconds. The forged
-- equivalent is a content-addressed blob store keyed by (repo_id, key).
--
-- key is the user-supplied string ("v1-go-modules-${{ hashFiles('go.sum') }}").
-- version_hash is computed by forged from the workflow's environment so two
-- workflows can't accidentally share a cache by colliding on the user key.

-- 1 — runners
CREATE TABLE IF NOT EXISTS runners (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    -- Scope of the runner: NULL repo_id + NULL org_id means "instance-wide".
    -- Non-NULL repo_id means "repo-scoped". Org-scoped runners are a future
    -- extension; the column is here so we don't need a third migration when
    -- that lands.
    repo_id        INTEGER REFERENCES repos(id) ON DELETE CASCADE,
    org_id         INTEGER REFERENCES orgs(id) ON DELETE CASCADE,
    name           TEXT    NOT NULL,
    -- Argon2id hash of the registration token. The plaintext is shown to the
    -- admin exactly once during registration, never stored.
    token_hash     TEXT    NOT NULL,
    -- Comma-separated labels: "linux,x64,arm,macos,gpu". Jobs with
    -- `runs-on: [self-hosted, linux, arm]` match runners whose labels
    -- contain all of (self-hosted, linux, arm).
    labels         TEXT    NOT NULL DEFAULT '',
    -- Status string: "online" (heartbeat within heartbeat_grace), "offline"
    -- (no heartbeat for > heartbeat_grace), "disabled" (admin disabled).
    -- We deliberately don't compute this at write time — the API derives it
    -- from last_seen on read.
    last_seen      TEXT,
    -- Set to NULL when the runner is healthy. Non-NULL means "disabled, with
    -- this reason" — used by admin UI to show why a runner won't be picked.
    disabled_reason TEXT,
    created_at     TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_runners_repo  ON runners(repo_id);
CREATE INDEX IF NOT EXISTS idx_runners_org   ON runners(org_id);
CREATE INDEX IF NOT EXISTS idx_runners_seen  ON runners(last_seen);

-- 2 — Track which runner picked up which job, so an admin can see job
-- placement history and a runner can resume after a brief restart.
ALTER TABLE jobs ADD COLUMN runner_id   INTEGER REFERENCES runners(id) ON DELETE SET NULL;
ALTER TABLE jobs ADD COLUMN claimed_at  TEXT;
CREATE INDEX IF NOT EXISTS idx_jobs_runner ON jobs(runner_id);

-- 3 — ci_cache: actions/cache compatible blob store.
CREATE TABLE IF NOT EXISTS ci_cache (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id       INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    -- User-supplied key: typically a hash-of-deps expression. Length cap is
    -- documented in the API handler, not enforced here.
    cache_key     TEXT    NOT NULL,
    -- Hash forged adds on top of cache_key so workflows on different OS / arch
    -- can't accidentally share a cache. Currently SHA-256 of "os|arch|key".
    version_hash  TEXT    NOT NULL,
    -- Path to the stored blob, relative to the artifacts dir. Format:
    -- ci-cache/<repo_id>/<sha256-of-version_hash>.tar.zst
    blob_path     TEXT    NOT NULL,
    blob_size     INTEGER NOT NULL,
    sha256        TEXT    NOT NULL,
    created_at    TEXT    NOT NULL,
    last_used_at  TEXT    NOT NULL,
    UNIQUE (repo_id, cache_key, version_hash)
);
CREATE INDEX IF NOT EXISTS idx_ci_cache_repo_key ON ci_cache(repo_id, cache_key);
CREATE INDEX IF NOT EXISTS idx_ci_cache_lru      ON ci_cache(last_used_at);

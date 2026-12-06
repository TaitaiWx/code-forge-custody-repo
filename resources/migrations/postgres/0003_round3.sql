-- Round 3: branch protection, PR inline reviews, releases, stars, activity,
-- code search (FTS5), CI matrix/needs/artifacts, repo archive.

-- repo flag (added via column)
ALTER TABLE repos ADD COLUMN is_archived BIGINT NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS branch_protections (
    id              BIGSERIAL PRIMARY KEY,
    repo_id         BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    pattern         TEXT    NOT NULL,             -- glob, e.g. "main", "release/*"
    require_pr      BIGINT NOT NULL DEFAULT 1,
    block_force_push BIGINT NOT NULL DEFAULT 1,
    block_deletion  BIGINT NOT NULL DEFAULT 1,
    created_at      TEXT    NOT NULL,
    UNIQUE (repo_id, pattern)
);
CREATE INDEX IF NOT EXISTS idx_protect_repo ON branch_protections(repo_id);

-- Inline PR review comments anchored to file + line.
-- side: 'old' (left) or 'new' (right) of the diff.
CREATE TABLE IF NOT EXISTS pr_review_comments (
    id         BIGSERIAL PRIMARY KEY,
    pr_id      BIGINT NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    author_id  BIGINT NOT NULL REFERENCES users(id),
    file       TEXT    NOT NULL,
    line       BIGINT NOT NULL,
    side       TEXT    NOT NULL DEFAULT 'new',
    body       TEXT    NOT NULL,
    created_at TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pr_review_pr ON pr_review_comments(pr_id);
CREATE INDEX IF NOT EXISTS idx_pr_review_file ON pr_review_comments(pr_id, file, line);

-- Releases (a release wraps a git tag with notes + downloadable assets).
CREATE TABLE IF NOT EXISTS releases (
    id          BIGSERIAL PRIMARY KEY,
    repo_id     BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    tag         TEXT    NOT NULL,           -- e.g. "v1.0.0"
    name        TEXT    NOT NULL,           -- display title
    body        TEXT    NOT NULL DEFAULT '',
    is_draft    BIGINT NOT NULL DEFAULT 0,
    is_prerelease BIGINT NOT NULL DEFAULT 0,
    author_id   BIGINT NOT NULL REFERENCES users(id),
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    UNIQUE (repo_id, tag)
);
CREATE INDEX IF NOT EXISTS idx_releases_repo ON releases(repo_id);

CREATE TABLE IF NOT EXISTS release_assets (
    id           BIGSERIAL PRIMARY KEY,
    release_id   BIGINT NOT NULL REFERENCES releases(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    size_bytes   BIGINT NOT NULL,
    content_type TEXT    NOT NULL DEFAULT 'application/octet-stream',
    storage_path TEXT    NOT NULL,           -- relative to data dir
    download_count BIGINT NOT NULL DEFAULT 0,
    created_at   TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_assets_release ON release_assets(release_id);

-- Stars
CREATE TABLE IF NOT EXISTS stars (
    user_id    BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    repo_id    BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    created_at TEXT    NOT NULL,
    PRIMARY KEY (user_id, repo_id)
);
CREATE INDEX IF NOT EXISTS idx_stars_repo ON stars(repo_id);

-- Activity log: append-only, used for repo activity feeds + per-user dashboards.
CREATE TABLE IF NOT EXISTS activity_log (
    id         BIGSERIAL PRIMARY KEY,
    repo_id    BIGINT REFERENCES repos(id) ON DELETE CASCADE,
    actor_id   BIGINT REFERENCES users(id) ON DELETE SET NULL,
    kind       TEXT NOT NULL,                -- 'push'|'pr.opened'|'pr.merged'|'issue.opened'|...
    payload    TEXT NOT NULL,                -- JSON
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_activity_repo ON activity_log(repo_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_activity_actor ON activity_log(actor_id, created_at DESC);

-- CI artifacts uploaded by jobs (small files; large blobs go to disk).
CREATE TABLE IF NOT EXISTS ci_artifacts (
    id           BIGSERIAL PRIMARY KEY,
    pipeline_id  BIGINT NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    job_id       BIGINT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    size_bytes   BIGINT NOT NULL,
    storage_path TEXT    NOT NULL,
    created_at   TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_artifacts_pipeline ON ci_artifacts(pipeline_id);

-- CI job dependency + matrix support (added as columns)
ALTER TABLE jobs ADD COLUMN needs TEXT NOT NULL DEFAULT '';   -- comma-separated job names
ALTER TABLE jobs ADD COLUMN matrix_key TEXT NOT NULL DEFAULT ''; -- e.g. "go=1.25 os=ubuntu"

-- Code search. SQLite uses an FTS5 virtual table; on Postgres it is a plain
-- table with a generated tsvector column + GIN index ('simple' config, no
-- stemming, closest to FTS5's unicode61 tokenizer).
CREATE TABLE IF NOT EXISTS file_index (
    repo_id  BIGINT NOT NULL,
    ref      TEXT   NOT NULL,
    path     TEXT   NOT NULL,
    content  TEXT   NOT NULL DEFAULT '',
    fts      tsvector GENERATED ALWAYS AS (
        to_tsvector('simple', coalesce(path, '') || ' ' || coalesce(content, ''))
    ) STORED
);
CREATE INDEX IF NOT EXISTS idx_file_index_fts ON file_index USING gin (fts);
CREATE INDEX IF NOT EXISTS idx_file_index_repo_ref ON file_index(repo_id, ref, path);

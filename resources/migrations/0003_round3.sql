-- Round 3: branch protection, PR inline reviews, releases, stars, activity,
-- code search (FTS5), CI matrix/needs/artifacts, repo archive.

-- repo flag (added via column)
ALTER TABLE repos ADD COLUMN is_archived INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS branch_protections (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id         INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    pattern         TEXT    NOT NULL,             -- glob, e.g. "main", "release/*"
    require_pr      INTEGER NOT NULL DEFAULT 1,
    block_force_push INTEGER NOT NULL DEFAULT 1,
    block_deletion  INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT    NOT NULL,
    UNIQUE (repo_id, pattern)
);
CREATE INDEX IF NOT EXISTS idx_protect_repo ON branch_protections(repo_id);

-- Inline PR review comments anchored to file + line.
-- side: 'old' (left) or 'new' (right) of the diff.
CREATE TABLE IF NOT EXISTS pr_review_comments (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    pr_id      INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    author_id  INTEGER NOT NULL REFERENCES users(id),
    file       TEXT    NOT NULL,
    line       INTEGER NOT NULL,
    side       TEXT    NOT NULL DEFAULT 'new',
    body       TEXT    NOT NULL,
    created_at TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pr_review_pr ON pr_review_comments(pr_id);
CREATE INDEX IF NOT EXISTS idx_pr_review_file ON pr_review_comments(pr_id, file, line);

-- Releases (a release wraps a git tag with notes + downloadable assets).
CREATE TABLE IF NOT EXISTS releases (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    tag         TEXT    NOT NULL,           -- e.g. "v1.0.0"
    name        TEXT    NOT NULL,           -- display title
    body        TEXT    NOT NULL DEFAULT '',
    is_draft    INTEGER NOT NULL DEFAULT 0,
    is_prerelease INTEGER NOT NULL DEFAULT 0,
    author_id   INTEGER NOT NULL REFERENCES users(id),
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    UNIQUE (repo_id, tag)
);
CREATE INDEX IF NOT EXISTS idx_releases_repo ON releases(repo_id);

CREATE TABLE IF NOT EXISTS release_assets (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    release_id   INTEGER NOT NULL REFERENCES releases(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    size_bytes   INTEGER NOT NULL,
    content_type TEXT    NOT NULL DEFAULT 'application/octet-stream',
    storage_path TEXT    NOT NULL,           -- relative to data dir
    download_count INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_assets_release ON release_assets(release_id);

-- Stars
CREATE TABLE IF NOT EXISTS stars (
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    created_at TEXT    NOT NULL,
    PRIMARY KEY (user_id, repo_id)
);
CREATE INDEX IF NOT EXISTS idx_stars_repo ON stars(repo_id);

-- Activity log: append-only, used for repo activity feeds + per-user dashboards.
CREATE TABLE IF NOT EXISTS activity_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id    INTEGER REFERENCES repos(id) ON DELETE CASCADE,
    actor_id   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    kind       TEXT NOT NULL,                -- 'push'|'pr.opened'|'pr.merged'|'issue.opened'|...
    payload    TEXT NOT NULL,                -- JSON
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_activity_repo ON activity_log(repo_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_activity_actor ON activity_log(actor_id, created_at DESC);

-- CI artifacts uploaded by jobs (small files; large blobs go to disk).
CREATE TABLE IF NOT EXISTS ci_artifacts (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    pipeline_id  INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    job_id       INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    size_bytes   INTEGER NOT NULL,
    storage_path TEXT    NOT NULL,
    created_at   TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_artifacts_pipeline ON ci_artifacts(pipeline_id);

-- CI job dependency + matrix support (added as columns)
ALTER TABLE jobs ADD COLUMN needs TEXT NOT NULL DEFAULT '';   -- comma-separated job names
ALTER TABLE jobs ADD COLUMN matrix_key TEXT NOT NULL DEFAULT ''; -- e.g. "go=1.25 os=ubuntu"

-- Code search: FTS5 virtual table (sqlite ships FTS5; modernc/sqlite supports it).
CREATE VIRTUAL TABLE IF NOT EXISTS file_index USING fts5(
    repo_id UNINDEXED,
    ref UNINDEXED,
    path,
    content,
    tokenize = 'unicode61'
);

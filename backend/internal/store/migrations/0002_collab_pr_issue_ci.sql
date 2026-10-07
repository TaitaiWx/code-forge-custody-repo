-- Multi-user collaboration, PR / Issue / Webhook / CI tables.

CREATE TABLE IF NOT EXISTS repo_collaborators (
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    perm       TEXT    NOT NULL DEFAULT 'write', -- 'read' | 'write' | 'admin'
    created_at TEXT    NOT NULL,
    PRIMARY KEY (repo_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_collab_user ON repo_collaborators(user_id);

CREATE TABLE IF NOT EXISTS pull_requests (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id       INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    number        INTEGER NOT NULL,
    title         TEXT    NOT NULL,
    description   TEXT    NOT NULL DEFAULT '',
    source_branch TEXT    NOT NULL,
    target_branch TEXT    NOT NULL,
    state         TEXT    NOT NULL DEFAULT 'open', -- 'open' | 'merged' | 'closed'
    author_id     INTEGER NOT NULL REFERENCES users(id),
    merge_commit  TEXT,
    created_at    TEXT    NOT NULL,
    updated_at    TEXT    NOT NULL,
    closed_at     TEXT,
    UNIQUE (repo_id, number)
);
CREATE INDEX IF NOT EXISTS idx_pr_repo_state ON pull_requests(repo_id, state);

CREATE TABLE IF NOT EXISTS pr_comments (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    pr_id      INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    author_id  INTEGER NOT NULL REFERENCES users(id),
    body       TEXT    NOT NULL,
    created_at TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pr_comments_pr ON pr_comments(pr_id);

CREATE TABLE IF NOT EXISTS issues (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    number      INTEGER NOT NULL,
    title       TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    state       TEXT    NOT NULL DEFAULT 'open', -- 'open' | 'closed'
    author_id   INTEGER NOT NULL REFERENCES users(id),
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    closed_at   TEXT,
    UNIQUE (repo_id, number)
);
CREATE INDEX IF NOT EXISTS idx_issues_repo_state ON issues(repo_id, state);

CREATE TABLE IF NOT EXISTS issue_comments (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    issue_id   INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    author_id  INTEGER NOT NULL REFERENCES users(id),
    body       TEXT    NOT NULL,
    created_at TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_issue_comments_issue ON issue_comments(issue_id);

-- Per-repo running counter so we can assign sequential numbers to PRs and issues
-- without races. We use one row per repo with an integer monotonic counter.
CREATE TABLE IF NOT EXISTS repo_counters (
    repo_id INTEGER PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    next_pr      INTEGER NOT NULL DEFAULT 1,
    next_issue   INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS webhooks (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    url        TEXT    NOT NULL,
    secret     TEXT    NOT NULL DEFAULT '',
    events     TEXT    NOT NULL DEFAULT 'push,pr,issue,pipeline',
    active     INTEGER NOT NULL DEFAULT 1,
    created_at TEXT    NOT NULL,
    last_status INTEGER NOT NULL DEFAULT 0,
    last_at     TEXT
);
CREATE INDEX IF NOT EXISTS idx_webhooks_repo ON webhooks(repo_id);

-- CI: a Pipeline is one run of a workflow.yaml on a specific commit.
CREATE TABLE IF NOT EXISTS pipelines (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id       INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    commit_sha    TEXT    NOT NULL,
    ref           TEXT    NOT NULL,
    workflow      TEXT    NOT NULL DEFAULT 'workflow.yaml',
    status        TEXT    NOT NULL DEFAULT 'pending', -- pending | running | success | failure | canceled
    trigger       TEXT    NOT NULL DEFAULT 'push',    -- push | pr | manual
    created_at    TEXT    NOT NULL,
    started_at    TEXT,
    finished_at   TEXT
);
CREATE INDEX IF NOT EXISTS idx_pipelines_repo ON pipelines(repo_id, created_at DESC);

CREATE TABLE IF NOT EXISTS jobs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    pipeline_id INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    image       TEXT    NOT NULL DEFAULT '',
    status      TEXT    NOT NULL DEFAULT 'pending',
    exit_code   INTEGER NOT NULL DEFAULT 0,
    started_at  TEXT,
    finished_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_jobs_pipeline ON jobs(pipeline_id);

CREATE TABLE IF NOT EXISTS job_logs (
    job_id    INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    seq       INTEGER NOT NULL,
    timestamp TEXT    NOT NULL,
    stream    TEXT    NOT NULL DEFAULT 'stdout', -- stdout | stderr | system
    line      TEXT    NOT NULL,
    PRIMARY KEY (job_id, seq)
);

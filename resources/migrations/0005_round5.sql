-- Round 5: labels, milestones, reviewers, CI secrets, workflow inputs, watches.

CREATE TABLE IF NOT EXISTS labels (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    color       TEXT    NOT NULL DEFAULT '#7aa2ff',
    description TEXT    NOT NULL DEFAULT '',
    created_at  TEXT    NOT NULL,
    UNIQUE (repo_id, name)
);
CREATE INDEX IF NOT EXISTS idx_labels_repo ON labels(repo_id);

CREATE TABLE IF NOT EXISTS issue_labels (
    issue_id INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
    PRIMARY KEY (issue_id, label_id)
);

CREATE TABLE IF NOT EXISTS pr_labels (
    pr_id    INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
    PRIMARY KEY (pr_id, label_id)
);

CREATE TABLE IF NOT EXISTS milestones (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id      INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    title        TEXT    NOT NULL,
    description  TEXT    NOT NULL DEFAULT '',
    state        TEXT    NOT NULL DEFAULT 'open',  -- 'open' | 'closed'
    due_at       TEXT,
    created_at   TEXT    NOT NULL,
    closed_at    TEXT,
    UNIQUE (repo_id, title)
);
CREATE INDEX IF NOT EXISTS idx_milestones_repo ON milestones(repo_id);

ALTER TABLE issues ADD COLUMN milestone_id INTEGER REFERENCES milestones(id) ON DELETE SET NULL;
ALTER TABLE pull_requests ADD COLUMN milestone_id INTEGER REFERENCES milestones(id) ON DELETE SET NULL;

-- Explicit PR reviewers (separate from review *comments*).
CREATE TABLE IF NOT EXISTS pr_reviewers (
    pr_id     INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    state     TEXT    NOT NULL DEFAULT 'pending',  -- 'pending' | 'approved' | 'changes_requested'
    requested_at TEXT NOT NULL,
    decided_at   TEXT,
    PRIMARY KEY (pr_id, user_id)
);

-- CI secrets, encrypted at rest with a key derived from the internal token.
-- Value = base64(nonce || aead_seal(plaintext)). repo-scoped.
CREATE TABLE IF NOT EXISTS ci_secrets (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    name       TEXT    NOT NULL,
    encrypted  TEXT    NOT NULL,
    created_at TEXT    NOT NULL,
    updated_at TEXT    NOT NULL,
    UNIQUE (repo_id, name)
);

-- "Watch" subscription — receive notifications for repo events.
CREATE TABLE IF NOT EXISTS watches (
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    created_at TEXT    NOT NULL,
    PRIMARY KEY (user_id, repo_id)
);

-- Per-user notifications. read_at NULL = unread.
CREATE TABLE IF NOT EXISTS notifications (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    repo_id    INTEGER REFERENCES repos(id) ON DELETE CASCADE,
    kind       TEXT    NOT NULL,
    summary    TEXT    NOT NULL,
    url        TEXT    NOT NULL DEFAULT '',
    created_at TEXT    NOT NULL,
    read_at    TEXT
);
CREATE INDEX IF NOT EXISTS idx_notif_user_unread ON notifications(user_id, read_at);

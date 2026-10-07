-- Round 8: orgs, multi-line review comments, saved replies.

-- Orgs share the namespace with users (URL `/<owner>/<repo>` resolves to whichever).
-- Names use the same COLLATE NOCASE rule and we enforce uniqueness across BOTH
-- tables at the application layer (a name can't be both a user AND an org).
CREATE TABLE IF NOT EXISTS orgs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    description TEXT    NOT NULL DEFAULT '',
    creator_id  INTEGER NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL
);

CREATE TABLE IF NOT EXISTS org_members (
    org_id     INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role       TEXT    NOT NULL DEFAULT 'member', -- 'owner' | 'admin' | 'member'
    created_at TEXT    NOT NULL,
    PRIMARY KEY (org_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_org_members_user ON org_members(user_id);

-- Repos can belong to an org. owner_id remains the creating user.
ALTER TABLE repos ADD COLUMN org_id INTEGER REFERENCES orgs(id) ON DELETE SET NULL;

-- Multi-line review comments.
ALTER TABLE pr_review_comments ADD COLUMN start_line INTEGER NOT NULL DEFAULT 0;

-- Saved review replies (per-user templates).
CREATE TABLE IF NOT EXISTS saved_replies (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title      TEXT    NOT NULL,
    body       TEXT    NOT NULL,
    created_at TEXT    NOT NULL,
    UNIQUE (user_id, title)
);
CREATE INDEX IF NOT EXISTS idx_saved_user ON saved_replies(user_id);

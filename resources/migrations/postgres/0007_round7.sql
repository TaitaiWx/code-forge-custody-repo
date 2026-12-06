-- Round 7: reactions, GitHub imports tracking.

-- Polymorphic reactions: target_kind 'pr_comment' | 'issue_comment' | 'review_comment'.
CREATE TABLE IF NOT EXISTS reactions (
    id          BIGSERIAL PRIMARY KEY,
    target_kind TEXT    NOT NULL,
    target_id   BIGINT NOT NULL,
    user_id     BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    emoji       TEXT    NOT NULL,         -- '+1' | '-1' | 'heart' | 'tada' | 'rocket' | 'eyes' | 'confused' | 'laugh'
    created_at  TEXT    NOT NULL,
    UNIQUE (target_kind, target_id, user_id, emoji)
);
CREATE INDEX IF NOT EXISTS idx_reactions_target ON reactions(target_kind, target_id);

-- GH/GitLab imports — track in-progress operations so the UI can poll.
CREATE TABLE IF NOT EXISTS imports (
    id          BIGSERIAL PRIMARY KEY,
    user_id     BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    source_url  TEXT    NOT NULL,
    target_repo BIGINT REFERENCES repos(id) ON DELETE SET NULL,
    status      TEXT    NOT NULL DEFAULT 'pending', -- pending | running | success | failure
    error       TEXT    NOT NULL DEFAULT '',
    created_at  TEXT    NOT NULL,
    finished_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_imports_user ON imports(user_id, created_at DESC);

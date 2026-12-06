-- Round 26: notification preferences (per-user opt-in/out per event class +
-- digest cadence).

CREATE TABLE IF NOT EXISTS notif_prefs (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    -- Per-event class flags (0=off, 1=on). Defaults match what users expect.
    pr_assigned       INTEGER NOT NULL DEFAULT 1,
    pr_review_request INTEGER NOT NULL DEFAULT 1,
    pr_comment        INTEGER NOT NULL DEFAULT 1,
    pr_merged         INTEGER NOT NULL DEFAULT 1,
    issue_assigned    INTEGER NOT NULL DEFAULT 1,
    issue_comment     INTEGER NOT NULL DEFAULT 1,
    issue_closed      INTEGER NOT NULL DEFAULT 0,  -- noisy by default off
    push              INTEGER NOT NULL DEFAULT 0,  -- only watchers care
    ci_failed         INTEGER NOT NULL DEFAULT 1,
    ci_succeeded      INTEGER NOT NULL DEFAULT 0,  -- noisy
    -- Email digest: 'off' | 'daily' | 'weekly'
    digest_cadence    TEXT NOT NULL DEFAULT 'off',
    updated_at        TEXT NOT NULL
);

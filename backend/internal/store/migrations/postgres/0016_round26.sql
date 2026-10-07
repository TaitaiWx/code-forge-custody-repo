-- Round 26: notification preferences (per-user opt-in/out per event class +
-- digest cadence).

CREATE TABLE IF NOT EXISTS notif_prefs (
    user_id BIGINT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    -- Per-event class flags (0=off, 1=on). Defaults match what users expect.
    pr_assigned       BIGINT NOT NULL DEFAULT 1,
    pr_review_request BIGINT NOT NULL DEFAULT 1,
    pr_comment        BIGINT NOT NULL DEFAULT 1,
    pr_merged         BIGINT NOT NULL DEFAULT 1,
    issue_assigned    BIGINT NOT NULL DEFAULT 1,
    issue_comment     BIGINT NOT NULL DEFAULT 1,
    issue_closed      BIGINT NOT NULL DEFAULT 0,  -- noisy by default off
    push              BIGINT NOT NULL DEFAULT 0,  -- only watchers care
    ci_failed         BIGINT NOT NULL DEFAULT 1,
    ci_succeeded      BIGINT NOT NULL DEFAULT 0,  -- noisy
    -- Email digest: 'off' | 'daily' | 'weekly'
    digest_cadence    TEXT NOT NULL DEFAULT 'off',
    updated_at        TEXT NOT NULL
);

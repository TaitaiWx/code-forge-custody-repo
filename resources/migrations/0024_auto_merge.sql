-- Migration 0024: Auto-merge — the GitLab-CE feature workflow people miss most.
--
-- A reviewer hits "Enable auto-merge" on an approved PR. The PR sits open. As
-- soon as the linked pipeline's status moves to success — and the merge gate
-- still passes — the server performs the configured merge style. No more
-- "review at 5pm, wait for CI, merge at 6pm, log off".
--
-- The pipeline → PR linkage already exists implicitly via commit_sha and ref;
-- the engine's OnPipelineComplete hook (added in this migration's companion
-- code change) walks pull_requests where source_branch matches and looks for
-- the auto_merge_enabled flag.

ALTER TABLE pull_requests ADD COLUMN auto_merge_enabled INTEGER NOT NULL DEFAULT 0;
-- ff | squash | rebase — same enum as the action-merge style.
ALTER TABLE pull_requests ADD COLUMN auto_merge_style TEXT NOT NULL DEFAULT '';
-- Who armed the auto-merge — for the audit log + so the merge commit is
-- attributed to the right person (PR author may not be the one who clicked it).
ALTER TABLE pull_requests ADD COLUMN auto_merge_by INTEGER REFERENCES users(id) ON DELETE SET NULL;
-- Optional squash-commit title + body, captured at arm time. Empty falls back
-- to the PR title.
ALTER TABLE pull_requests ADD COLUMN auto_merge_title TEXT NOT NULL DEFAULT '';
ALTER TABLE pull_requests ADD COLUMN auto_merge_body  TEXT NOT NULL DEFAULT '';
ALTER TABLE pull_requests ADD COLUMN auto_merge_armed_at TEXT;
-- head_sha at arm time. If the PR receives new commits after arming, we
-- compare and either dismiss the arm (safer, default) or proceed (configurable
-- via branch protection later).
ALTER TABLE pull_requests ADD COLUMN auto_merge_armed_head_sha TEXT NOT NULL DEFAULT '';

CREATE INDEX IF NOT EXISTS idx_pull_requests_automerge
    ON pull_requests(auto_merge_enabled, state)
    WHERE auto_merge_enabled = 1 AND state = 'open';

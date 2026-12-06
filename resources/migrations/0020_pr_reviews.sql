-- Migration 0020: GitHub/GitLab-style PR review enhancements.
--
-- Adds the data model required to support:
--   1. Batch reviews  — a single submission groups multiple inline comments
--                       under one overall verdict (approve / request_changes /
--                       comment). Today every comment is its own atomic event;
--                       that destroys the reviewer's narrative and floods the
--                       PR author with N notifications instead of one.
--   2. Thread resolve — pr_review_comments can be marked resolved/unresolved,
--                       letting the discussion close out (similar to GitHub's
--                       "Resolve conversation" button). Merge gates can
--                       optionally require all threads resolved.
--   3. Required count — branch_protections.required_approvals lets a repo
--                       enforce "merge needs N approvals", not just "≥1".
--   4. Codeowners gate — pr_reviewers.required_by_codeowners marks rows that
--                       the assignCodeowners scanner inserted, so the merge
--                       gate can require those specific people to approve
--                       (or be dismissed) before the PR can land.
--   5. Stale-approval — pr_reviewers.head_sha_when_decided captures the head
--                       commit a reviewer saw when they approved. A push that
--                       changes the head SHA can optionally invalidate stale
--                       approvals (configured via branch protection).

-- 1 — pr_reviews: a batch-submission record.
-- One row per "Submit review" click. Inline comments below reference this row
-- via review_id so the UI can group N comments under a single header.
CREATE TABLE IF NOT EXISTS pr_reviews (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    pr_id        INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    author_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- Verdict the reviewer assigned at submission time. NULL is not allowed
    -- — a reviewer must say *something* with their submission, even if it is
    -- the no-op verdict "comment".
    verdict      TEXT    NOT NULL CHECK (verdict IN ('approve', 'request_changes', 'comment')),
    -- Top-level review body. May be empty (only inline comments + verdict).
    body         TEXT    NOT NULL DEFAULT '',
    -- HEAD commit the reviewer saw. Letting the server record this prevents a
    -- malicious client from forging "I saw HEAD=X" claims; we set it from the
    -- PR's current state at submit time.
    head_sha     TEXT    NOT NULL DEFAULT '',
    submitted_at TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pr_reviews_pr ON pr_reviews(pr_id, submitted_at);
CREATE INDEX IF NOT EXISTS idx_pr_reviews_author ON pr_reviews(author_id);

-- 2 — pr_review_comments gains review_id + thread resolution state.
-- review_id is nullable so existing rows from before this migration still
-- read correctly (those were never grouped under a review batch).
ALTER TABLE pr_review_comments ADD COLUMN review_id INTEGER
    REFERENCES pr_reviews(id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS idx_pr_review_comments_review
    ON pr_review_comments(review_id);

-- Thread resolution: a comment may be marked resolved. We resolve the first
-- comment of a thread; downstream code uses (file, line) as the thread key and
-- considers a thread resolved if ANY comment in it has resolved_at != NULL.
-- That matches GitHub's behavior where any thread participant can resolve.
ALTER TABLE pr_review_comments ADD COLUMN resolved_at  TEXT;
ALTER TABLE pr_review_comments ADD COLUMN resolved_by  INTEGER
    REFERENCES users(id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS idx_pr_review_comments_resolved
    ON pr_review_comments(pr_id, resolved_at);

-- 3 — branch_protections gains required_approvals + dismiss_stale_on_push +
-- require_codeowner_review + require_threads_resolved.
ALTER TABLE branch_protections ADD COLUMN required_approvals      INTEGER NOT NULL DEFAULT 0;
ALTER TABLE branch_protections ADD COLUMN dismiss_stale_on_push   INTEGER NOT NULL DEFAULT 0;
ALTER TABLE branch_protections ADD COLUMN require_codeowner_review INTEGER NOT NULL DEFAULT 0;
ALTER TABLE branch_protections ADD COLUMN require_threads_resolved INTEGER NOT NULL DEFAULT 0;

-- 4 — pr_reviewers gains required_by_codeowners + head_sha_when_decided.
ALTER TABLE pr_reviewers ADD COLUMN required_by_codeowners INTEGER NOT NULL DEFAULT 0;
ALTER TABLE pr_reviewers ADD COLUMN head_sha_when_decided  TEXT NOT NULL DEFAULT '';

-- 5 — pr_review_dismissals: audit log of dismissed approvals/change-requests.
-- When an admin or repo owner dismisses a reviewer's verdict (e.g. because
-- the reviewer is on vacation and a PR is urgent), we want an audit trail
-- explaining who dismissed whom and why.
CREATE TABLE IF NOT EXISTS pr_review_dismissals (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    pr_id          INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    reviewer_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- dismissed_by is nullable: NULL means "the system dismissed this" (e.g.
    -- automatic stale-approval purge after a force-push); a real user id means
    -- "this person clicked Dismiss in the UI." Either case has a clear audit
    -- trail row.
    dismissed_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    previous_state TEXT    NOT NULL,
    reason         TEXT    NOT NULL DEFAULT '',
    dismissed_at   TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pr_review_dismissals_pr ON pr_review_dismissals(pr_id);

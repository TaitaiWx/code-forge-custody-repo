package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
)

// PRReviewSummary describes the high-level review state of a PR. Used by the
// merge handler to decide whether reviewer approval gate should block the merge.
type PRReviewSummary struct {
	Total            int
	Approved         int
	ChangesRequested int
	Pending          int

	// Counts restricted to rows where required_by_codeowners = 1. Used by the
	// merge gate when the branch protection has require_codeowner_review set.
	CodeownerTotal    int
	CodeownerApproved int
}

func (s *Store) PRReviewState(ctx context.Context, prID int64) (PRReviewSummary, error) {
	return s.PRReviewStateAtHead(ctx, prID, "")
}

type ReviewApprover struct {
	UserID  int64
	IsAdmin bool
}

// ReviewApproversAtHead returns decisions by active users on the given commit.
func (s *Store) ReviewApproversAtHead(ctx context.Context, prID int64, head string) ([]ReviewApprover, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT r.user_id, u.is_admin FROM pr_reviewers r JOIN users u ON u.id = r.user_id
		WHERE r.pr_id = ? AND r.state = 'approved' AND r.head_sha_when_decided = ? AND u.deleted_at = ''`, prID, head)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []ReviewApprover
	for rows.Next() {
		var reviewer ReviewApprover
		var admin int
		if err := rows.Scan(&reviewer.UserID, &admin); err != nil {
			return nil, err
		}
		reviewer.IsAdmin = admin != 0
		out = append(out, reviewer)
	}
	return out, rows.Err()
}

// PRReviewStateAtHead treats decisions for other commits as pending.
func (s *Store) PRReviewStateAtHead(ctx context.Context, prID int64, head string) (PRReviewSummary, error) {
	var sum PRReviewSummary
	rows, err := s.db.QueryContext(ctx,
		`SELECT state, required_by_codeowners, head_sha_when_decided FROM pr_reviewers WHERE pr_id = ?`, prID)
	if err != nil {
		return sum, err
	}
	defer rows.Close()
	for rows.Next() {
		var st, reviewedHead string
		var rbc int
		if err := rows.Scan(&st, &rbc, &reviewedHead); err != nil {
			return sum, err
		}
		sum.Total++
		isCO := rbc != 0
		if isCO {
			sum.CodeownerTotal++
		}
		if head != "" && reviewedHead != head {
			st = "pending"
		}
		switch st {
		case "approved":
			sum.Approved++
			if isCO {
				sum.CodeownerApproved++
			}
		case "changes_requested":
			sum.ChangesRequested++
		default:
			sum.Pending++
		}
	}
	return sum, rows.Err()
}

// PRReview is one row of the pr_reviews table — a batch submission grouping
// zero or more inline comments under a single verdict.
type PRReview struct {
	ID          int64
	PRID        int64
	AuthorID    int64
	Verdict     string // approve | request_changes | comment
	Body        string
	HeadSHA     string
	SubmittedAt string // RFC3339 UTC
}

// PendingComment is a single inline comment to be persisted as part of a batch
// review submission. (file, line, side, body) must be present; start_line is
// optional and used for multi-line suggestions.
type PendingComment struct {
	File      string
	Line      int
	StartLine int
	Side      string // "old" | "new"
	Body      string
}

// SubmitPRReview persists a batch-review submission atomically: creates one
// pr_reviews row, inserts every PendingComment as a pr_review_comments row
// pointing at it, and (if verdict != "comment") updates the author's
// pr_reviewers row.
//
//   - If the author has no row in pr_reviewers, one is created.
//   - HeadSHA is recorded both on the review and on the reviewer row so the
//     stale-approval scan in DismissStaleApprovals can detect when later
//     commits push past the reviewer's seen SHA.
//
// On any error the entire transaction is rolled back; nothing in the DB
// changes. This is the only safe contract for batch submissions — partial
// success is a UX disaster ("I clicked submit and 3 of my 7 comments showed up,
// did the others get sent?").
func (s *Store) SubmitPRReview(
	ctx context.Context,
	prID, authorID int64,
	verdict, body, headSHA string,
	comments []PendingComment,
) (*PRReview, []*ReviewComment, error) {
	if verdict != "approve" && verdict != "request_changes" && verdict != "comment" {
		return nil, nil, fmt.Errorf("invalid verdict %q (want approve|request_changes|comment)", verdict)
	}

	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, nil, err
	}
	defer func() { _ = tx.Rollback() }()

	now := nowUTC()
	reviewID, err := insertID(ctx, tx,
		`INSERT INTO pr_reviews (pr_id, author_id, verdict, body, head_sha, submitted_at)
		 VALUES (?, ?, ?, ?, ?, ?)`,
		prID, authorID, verdict, body, headSHA, now)
	if err != nil {
		return nil, nil, fmt.Errorf("insert review: %w", err)
	}

	out := make([]*ReviewComment, 0, len(comments))
	for _, c := range comments {
		side := c.Side
		if side != "old" && side != "new" {
			side = "new"
		}
		cid, err := insertID(ctx, tx,
			`INSERT INTO pr_review_comments
			  (pr_id, author_id, file, line, start_line, side, body, review_id, created_at)
			 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
			prID, authorID, c.File, c.Line, c.StartLine, side, c.Body, reviewID, now)
		if err != nil {
			return nil, nil, fmt.Errorf("insert review comment: %w", err)
		}
		out = append(out, &ReviewComment{
			ID:        cid,
			PRID:      prID,
			AuthorID:  authorID,
			File:      c.File,
			Line:      c.Line,
			StartLine: c.StartLine,
			Side:      side,
			Body:      c.Body,
			CreatedAt: parseTime(now),
			ReviewID:  reviewID,
		})
	}

	// Update reviewer state for approve / request_changes. "comment" verdict
	// records the review but does not move the reviewer's approval needle —
	// that's the GitHub behavior and the only thing reviewers expect.
	if verdict == "approve" || verdict == "request_changes" {
		state := "approved"
		if verdict == "request_changes" {
			state = "changes_requested"
		}
		// Upsert: a reviewer who was never explicitly requested can still
		// submit a review; their row appears as if they were a participant.
		if _, err := tx.ExecContext(ctx,
			`INSERT INTO pr_reviewers (pr_id, user_id, state, requested_at, decided_at, head_sha_when_decided)
			 VALUES (?, ?, ?, ?, ?, ?)
			 ON CONFLICT(pr_id, user_id) DO UPDATE SET
			   state                 = excluded.state,
			   decided_at            = excluded.decided_at,
			   head_sha_when_decided = excluded.head_sha_when_decided`,
			prID, authorID, state, now, now, headSHA,
		); err != nil {
			return nil, nil, fmt.Errorf("upsert reviewer state: %w", err)
		}
	}

	if err := tx.Commit(); err != nil {
		return nil, nil, err
	}

	review := &PRReview{
		ID:          reviewID,
		PRID:        prID,
		AuthorID:    authorID,
		Verdict:     verdict,
		Body:        body,
		HeadSHA:     headSHA,
		SubmittedAt: now,
	}
	return review, out, nil
}

// ListPRReviews returns every batch review row for a PR, ordered oldest first.
func (s *Store) ListPRReviews(ctx context.Context, prID int64) ([]*PRReview, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, pr_id, author_id, verdict, body, head_sha, submitted_at
		 FROM pr_reviews WHERE pr_id = ? ORDER BY submitted_at ASC, id ASC`, prID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*PRReview{}
	for rows.Next() {
		var r PRReview
		if err := rows.Scan(&r.ID, &r.PRID, &r.AuthorID, &r.Verdict, &r.Body, &r.HeadSHA, &r.SubmittedAt); err != nil {
			return nil, err
		}
		out = append(out, &r)
	}
	return out, rows.Err()
}

// ResolveReviewThread marks every comment with (pr_id, file, line) as
// resolved by userID. Threads are identified by (file, line) — resolving one
// resolves the whole conversation in that location.
//
// Returns (n, nil) for the number of rows updated. If n == 0 the caller
// probably passed a thread that doesn't exist (or was already resolved); both
// states are reported the same way so the caller can decide whether to treat
// "already resolved" as success or 404.
func (s *Store) ResolveReviewThread(ctx context.Context, prID int64, file string, line int, userID int64) (int, error) {
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`UPDATE pr_review_comments
		    SET resolved_at = ?, resolved_by = ?
		  WHERE pr_id = ? AND file = ? AND line = ? AND resolved_at IS NULL`,
		now, userID, prID, file, line)
	if err != nil {
		return 0, err
	}
	n, _ := res.RowsAffected()
	return int(n), nil
}

// UnresolveReviewThread clears the resolution on every comment matching
// (pr_id, file, line). Used by the UI's "unresolve" button.
func (s *Store) UnresolveReviewThread(ctx context.Context, prID int64, file string, line int) (int, error) {
	res, err := s.db.ExecContext(ctx,
		`UPDATE pr_review_comments
		    SET resolved_at = NULL, resolved_by = NULL
		  WHERE pr_id = ? AND file = ? AND line = ?`,
		prID, file, line)
	if err != nil {
		return 0, err
	}
	n, _ := res.RowsAffected()
	return int(n), nil
}

// UnresolvedThreadCount returns how many distinct (file, line) threads in the
// PR still have at least one comment with resolved_at IS NULL. Used by the
// merge gate when require_threads_resolved is set on the branch protection.
func (s *Store) UnresolvedThreadCount(ctx context.Context, prID int64) (int, error) {
	var n int
	err := s.readDB().QueryRowContext(ctx,
		`SELECT COUNT(DISTINCT file || ':' || CAST(line AS TEXT))
		 FROM pr_review_comments
		 WHERE pr_id = ? AND resolved_at IS NULL`, prID).Scan(&n)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, nil
	}
	return n, err
}

// DismissStaleApprovals clears prior reviewer decisions whose recorded
// head_sha differs from currentHeadSHA. Returns the number of dismissed rows.
// Used after a force-push to a PR branch when the protection has
// dismiss_stale_on_push = 1.
//
// Each dismissal is recorded in pr_review_dismissals for audit. The dismissedBy
// argument is the user who triggered the action (typically the pusher);
// for system-driven dismissals after a push, pass 0 and the audit row will
// record actor_id=0 meaning "the system".
func (s *Store) DismissStaleApprovals(ctx context.Context, prID int64, currentHeadSHA string, dismissedBy int64) (int, error) {
	if currentHeadSHA == "" {
		return 0, fmt.Errorf("DismissStaleApprovals: currentHeadSHA required")
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer func() { _ = tx.Rollback() }()

	type victim struct {
		uid int64
		st  string
	}
	// Closure so `defer rows.Close()` runs before we issue further statements
	// on the same tx. Without it sqlclosecheck rightly warns that the rows
	// handle leaks on every error path between Scan and our manual Close.
	victims, err := func() ([]victim, error) {
		rows, err := tx.QueryContext(ctx,
			`SELECT user_id, state FROM pr_reviewers
			 WHERE pr_id = ?
			   AND state IN ('approved', 'changes_requested')
			   AND head_sha_when_decided != ?`,
			prID, currentHeadSHA)
		if err != nil {
			return nil, err
		}
		defer rows.Close()
		out := []victim{}
		for rows.Next() {
			var v victim
			if err := rows.Scan(&v.uid, &v.st); err != nil {
				return nil, err
			}
			out = append(out, v)
		}
		if err := rows.Err(); err != nil {
			return nil, err
		}
		return out, nil
	}()
	if err != nil {
		return 0, err
	}

	now := nowUTC()
	// dismissed_by is nullable in the schema; pass NULL when the caller passed
	// 0 (the documented "the system did this" sentinel).
	var dismissedByArg any = dismissedBy
	if dismissedBy == 0 {
		dismissedByArg = nil
	}
	for _, v := range victims {
		if _, err := tx.ExecContext(ctx,
			`UPDATE pr_reviewers SET state = 'pending', decided_at = NULL
			 WHERE pr_id = ? AND user_id = ?`,
			prID, v.uid); err != nil {
			return 0, fmt.Errorf("reset reviewer state: %w", err)
		}
		if _, err := tx.ExecContext(ctx,
			`INSERT INTO pr_review_dismissals
			   (pr_id, reviewer_id, dismissed_by, previous_state, reason, dismissed_at)
			 VALUES (?, ?, ?, ?, ?, ?)`,
			prID, v.uid, dismissedByArg, v.st, "stale: head sha changed", now); err != nil {
			return 0, fmt.Errorf("audit dismissal: %w", err)
		}
	}

	if err := tx.Commit(); err != nil {
		return 0, err
	}
	return len(victims), nil
}

// DismissReview clears a single reviewer's verdict (e.g. an admin overriding
// a vacationing reviewer). Records an audit row with the given reason.
// Returns ErrNotFound if the reviewer has no row on this PR.
func (s *Store) DismissReview(ctx context.Context, prID, reviewerID, dismissedBy int64, reason string) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()

	var prev string
	err = tx.QueryRowContext(ctx,
		`SELECT state FROM pr_reviewers WHERE pr_id = ? AND user_id = ?`,
		prID, reviewerID).Scan(&prev)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrNotFound
	}
	if err != nil {
		return err
	}

	if _, err := tx.ExecContext(ctx,
		`UPDATE pr_reviewers SET state = 'pending', decided_at = NULL
		 WHERE pr_id = ? AND user_id = ?`,
		prID, reviewerID); err != nil {
		return err
	}
	var dismissedByArg any = dismissedBy
	if dismissedBy == 0 {
		dismissedByArg = nil
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO pr_review_dismissals
		   (pr_id, reviewer_id, dismissed_by, previous_state, reason, dismissed_at)
		 VALUES (?, ?, ?, ?, ?, ?)`,
		prID, reviewerID, dismissedByArg, prev, reason, nowUTC()); err != nil {
		return err
	}
	return tx.Commit()
}

// MarkReviewerAsCodeowner upserts a pr_reviewers row with required_by_codeowners=1.
// Called from assignCodeowners on PR open / push.
func (s *Store) MarkReviewerAsCodeowner(ctx context.Context, prID, userID int64) error {
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO pr_reviewers (pr_id, user_id, state, requested_at, required_by_codeowners)
		 VALUES (?, ?, 'pending', ?, 1)
		 ON CONFLICT(pr_id, user_id) DO UPDATE SET
		   required_by_codeowners = 1`,
		prID, userID, nowUTC())
	return err
}

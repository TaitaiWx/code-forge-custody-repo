package store

import (
	"context"
	"database/sql"
	"errors"
)

// =============================================================================
// Notification preferences (per-user)
// =============================================================================
//
// Stored as one row per user with N boolean columns + a `digest_cadence` text.
// Defaults applied when a user has no row.

type NotifPrefs struct {
	UserID          int64  `json:"user_id"`
	PRAssigned      bool   `json:"pr_assigned"`
	PRReviewRequest bool   `json:"pr_review_request"`
	PRComment       bool   `json:"pr_comment"`
	PRMerged        bool   `json:"pr_merged"`
	IssueAssigned   bool   `json:"issue_assigned"`
	IssueComment    bool   `json:"issue_comment"`
	IssueClosed     bool   `json:"issue_closed"`
	Push            bool   `json:"push"`
	CIFailed        bool   `json:"ci_failed"`
	CISucceeded     bool   `json:"ci_succeeded"`
	DigestCadence   string `json:"digest_cadence"` // 'off' | 'daily' | 'weekly'
}

// DefaultNotifPrefs returns the prefs we use when no row exists.
func DefaultNotifPrefs(userID int64) NotifPrefs {
	return NotifPrefs{
		UserID:          userID,
		PRAssigned:      true,
		PRReviewRequest: true,
		PRComment:       true,
		PRMerged:        true,
		IssueAssigned:   true,
		IssueComment:    true,
		IssueClosed:     false,
		Push:            false,
		CIFailed:        true,
		CISucceeded:     false,
		DigestCadence:   "off",
	}
}

func (s *Store) GetNotifPrefs(ctx context.Context, userID int64) (NotifPrefs, error) {
	row := s.readDB().QueryRowContext(ctx, `
		SELECT user_id, pr_assigned, pr_review_request, pr_comment, pr_merged,
		       issue_assigned, issue_comment, issue_closed, push,
		       ci_failed, ci_succeeded, digest_cadence
		FROM notif_prefs WHERE user_id = ?`, userID)
	var p NotifPrefs
	var b1, b2, b3, b4, b5, b6, b7, b8, b9, b10 int
	err := row.Scan(&p.UserID, &b1, &b2, &b3, &b4, &b5, &b6, &b7, &b8, &b9, &b10, &p.DigestCadence)
	if errors.Is(err, sql.ErrNoRows) {
		return DefaultNotifPrefs(userID), nil
	}
	if err != nil {
		return NotifPrefs{}, err
	}
	p.PRAssigned = b1 != 0
	p.PRReviewRequest = b2 != 0
	p.PRComment = b3 != 0
	p.PRMerged = b4 != 0
	p.IssueAssigned = b5 != 0
	p.IssueComment = b6 != 0
	p.IssueClosed = b7 != 0
	p.Push = b8 != 0
	p.CIFailed = b9 != 0
	p.CISucceeded = b10 != 0
	return p, nil
}

func (s *Store) SetNotifPrefs(ctx context.Context, p NotifPrefs) error {
	if p.DigestCadence != "off" && p.DigestCadence != "daily" && p.DigestCadence != "weekly" {
		p.DigestCadence = "off"
	}
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO notif_prefs (user_id, pr_assigned, pr_review_request, pr_comment, pr_merged,
		                          issue_assigned, issue_comment, issue_closed, push,
		                          ci_failed, ci_succeeded, digest_cadence, updated_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(user_id) DO UPDATE SET
		    pr_assigned = excluded.pr_assigned,
		    pr_review_request = excluded.pr_review_request,
		    pr_comment = excluded.pr_comment,
		    pr_merged = excluded.pr_merged,
		    issue_assigned = excluded.issue_assigned,
		    issue_comment = excluded.issue_comment,
		    issue_closed = excluded.issue_closed,
		    push = excluded.push,
		    ci_failed = excluded.ci_failed,
		    ci_succeeded = excluded.ci_succeeded,
		    digest_cadence = excluded.digest_cadence,
		    updated_at = excluded.updated_at`,
		p.UserID,
		boolToInt(p.PRAssigned), boolToInt(p.PRReviewRequest),
		boolToInt(p.PRComment), boolToInt(p.PRMerged),
		boolToInt(p.IssueAssigned), boolToInt(p.IssueComment),
		boolToInt(p.IssueClosed), boolToInt(p.Push),
		boolToInt(p.CIFailed), boolToInt(p.CISucceeded),
		p.DigestCadence, nowUTC())
	return err
}

// AllowsNotification returns whether the user wants to be notified about
// `eventKind`. Used by the notify pipeline to skip per-event delivery.
func (s *Store) AllowsNotification(ctx context.Context, userID int64, eventKind string) bool {
	p, err := s.GetNotifPrefs(ctx, userID)
	if err != nil {
		return true // fail-open: better to over-notify than to silently drop
	}
	switch eventKind {
	case "pr.assigned":
		return p.PRAssigned
	case "pr.review_request":
		return p.PRReviewRequest
	case "pr.comment":
		return p.PRComment
	case "pr.merged":
		return p.PRMerged
	case "issue.assigned":
		return p.IssueAssigned
	case "issue.comment":
		return p.IssueComment
	case "issue.closed":
		return p.IssueClosed
	case "push":
		return p.Push
	case "ci.failed":
		return p.CIFailed
	case "ci.succeeded":
		return p.CISucceeded
	}
	return true
}

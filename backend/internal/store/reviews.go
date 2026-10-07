package store

import (
	"context"
	"fmt"
	"time"
)

type ReviewComment struct {
	ID         int64
	PRID       int64
	AuthorID   int64
	AuthorName string
	File       string
	Line       int
	StartLine  int    // 0 for single-line comments; > 0 for multi-line ranges
	Side       string // "old" | "new"
	Body       string
	CreatedAt  time.Time

	// Set by SubmitPRReview when this row was created as part of a batch.
	// Reads from earlier rows (pre-migration-0020) leave this at 0.
	ReviewID int64

	// Thread resolution. ResolvedAt is the zero Time when unresolved.
	ResolvedAt time.Time
	ResolvedBy int64
}

func (s *Store) AddReviewComment(ctx context.Context, prID, authorID int64, file string, line int, side, body string) (*ReviewComment, error) {
	if file == "" || body == "" {
		return nil, fmt.Errorf("file and body required")
	}
	if side != "old" && side != "new" {
		side = "new"
	}
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO pr_review_comments (pr_id, author_id, file, line, side, body, created_at)
		 VALUES (?, ?, ?, ?, ?, ?, ?)`,
		prID, authorID, file, line, side, body, now)
	if err != nil {
		return nil, err
	}
	id, _ := res.LastInsertId()
	row := s.db.QueryRowContext(ctx, `
		SELECT c.id, c.pr_id, c.author_id, u.username, c.file, c.line, c.side, c.body, c.created_at
		FROM pr_review_comments c JOIN users u ON u.id = c.author_id WHERE c.id = ?`, id)
	var c ReviewComment
	var created string
	if err := row.Scan(&c.ID, &c.PRID, &c.AuthorID, &c.AuthorName, &c.File, &c.Line, &c.Side, &c.Body, &created); err != nil {
		return nil, err
	}
	c.CreatedAt = parseTime(created)
	return &c, nil
}

func (s *Store) ListReviewComments(ctx context.Context, prID int64) ([]*ReviewComment, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT c.id, c.pr_id, c.author_id, u.username, c.file, c.line, c.start_line, c.side, c.body, c.created_at,
		       COALESCE(c.review_id, 0), COALESCE(c.resolved_at, ''), COALESCE(c.resolved_by, 0)
		FROM pr_review_comments c JOIN users u ON u.id = c.author_id
		WHERE c.pr_id = ?
		ORDER BY c.file, c.line, c.created_at`, prID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*ReviewComment
	for rows.Next() {
		var c ReviewComment
		var created, resolvedAt string
		if err := rows.Scan(
			&c.ID, &c.PRID, &c.AuthorID, &c.AuthorName,
			&c.File, &c.Line, &c.StartLine, &c.Side, &c.Body, &created,
			&c.ReviewID, &resolvedAt, &c.ResolvedBy,
		); err != nil {
			return nil, err
		}
		c.CreatedAt = parseTime(created)
		if resolvedAt != "" {
			c.ResolvedAt = parseTime(resolvedAt)
		}
		out = append(out, &c)
	}
	return out, rows.Err()
}

func (s *Store) DeleteReviewComment(ctx context.Context, prID, id, authorID int64) error {
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM pr_review_comments WHERE id = ? AND pr_id = ? AND author_id = ?`,
		id, prID, authorID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

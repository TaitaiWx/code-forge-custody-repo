package store

import (
	"context"
	"errors"
	"fmt"
	"time"
)

// --- Saved replies (per-user reusable comment templates) ---

type SavedReply struct {
	ID        int64
	UserID    int64
	Title     string
	Body      string
	CreatedAt time.Time
}

func (s *Store) CreateSavedReply(ctx context.Context, userID int64, title, body string) (int64, error) {
	if title == "" || body == "" {
		return 0, fmt.Errorf("title and body required")
	}
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO saved_replies (user_id, title, body, created_at) VALUES (?, ?, ?, ?)`,
		userID, title, body, nowUTC())
	if err != nil {
		return 0, err
	}
	return res.LastInsertId()
}

func (s *Store) ListSavedReplies(ctx context.Context, userID int64) ([]*SavedReply, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, user_id, title, body, created_at FROM saved_replies WHERE user_id = ? ORDER BY title`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*SavedReply
	for rows.Next() {
		var sr SavedReply
		var created string
		if err := rows.Scan(&sr.ID, &sr.UserID, &sr.Title, &sr.Body, &created); err != nil {
			return nil, err
		}
		sr.CreatedAt = parseTime(created)
		out = append(out, &sr)
	}
	return out, rows.Err()
}

func (s *Store) DeleteSavedReply(ctx context.Context, userID, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM saved_replies WHERE id = ? AND user_id = ?`, id, userID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// --- Multi-line review comments (extended) ---

// AddReviewCommentRange is like AddReviewComment but supports a line range.
// `endLine` is the inclusive upper bound; if 0 it falls back to single-line behavior.
func (s *Store) AddReviewCommentRange(ctx context.Context, prID, authorID int64, file string, startLine, endLine int, side, body string) (*ReviewComment, error) {
	if file == "" || body == "" {
		return nil, fmt.Errorf("file and body required")
	}
	if side != "old" && side != "new" {
		side = "new"
	}
	if startLine == 0 {
		startLine = endLine
	}
	if endLine == 0 {
		endLine = startLine
	}
	if startLine > endLine {
		startLine, endLine = endLine, startLine
	}
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO pr_review_comments (pr_id, author_id, file, line, start_line, side, body, created_at)
		 VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
		prID, authorID, file, endLine, startLine, side, body, now)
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

// silence unused-import nag if errors gets trimmed
var _ = errors.New

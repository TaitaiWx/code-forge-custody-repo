package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"
)

type Issue struct {
	ID          int64
	RepoID      int64
	Number      int
	Title       string
	Description string
	State       string // 'open' | 'closed'
	AuthorID    int64
	AuthorName  string
	CreatedAt   time.Time
	UpdatedAt   time.Time
	ClosedAt    *time.Time
}

type IssueComment struct {
	ID         int64
	IssueID    int64
	AuthorID   int64
	AuthorName string
	Body       string
	CreatedAt  time.Time
}

func (s *Store) CreateIssue(ctx context.Context, repoID, authorID int64, title, description string) (*Issue, error) {
	if title == "" {
		return nil, fmt.Errorf("title required")
	}
	number, err := s.NextIssueNumber(ctx, repoID)
	if err != nil {
		return nil, err
	}
	now := nowUTC()
	res, err := s.db.ExecContext(ctx, `
		INSERT INTO issues (repo_id, number, title, description, state, author_id, created_at, updated_at)
		VALUES (?, ?, ?, ?, 'open', ?, ?, ?)`,
		repoID, number, title, description, authorID, now, now)
	if err != nil {
		return nil, err
	}
	id, _ := res.LastInsertId()
	return s.GetIssueByID(ctx, id)
}

func (s *Store) GetIssueByID(ctx context.Context, id int64) (*Issue, error) {
	return s.scanIssue(ctx, `WHERE i.id = ?`, id)
}

func (s *Store) GetIssue(ctx context.Context, repoID int64, number int) (*Issue, error) {
	return s.scanIssue(ctx, `WHERE i.repo_id = ? AND i.number = ?`, repoID, number)
}

func (s *Store) ListIssues(ctx context.Context, repoID int64, state string) ([]*Issue, error) {
	q := `SELECT i.id, i.repo_id, i.number, i.title, i.description, i.state,
	             i.author_id, u.username, i.created_at, i.updated_at, i.closed_at
	      FROM issues i JOIN users u ON u.id = i.author_id
	      WHERE i.repo_id = ?`
	args := []any{repoID}
	if state != "" && state != "all" {
		q += ` AND i.state = ?`
		args = append(args, state)
	}
	q += ` ORDER BY i.number DESC`
	rows, err := s.db.QueryContext(ctx, q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*Issue
	for rows.Next() {
		issue, err := scanIssueRow(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, issue)
	}
	return out, rows.Err()
}

func (s *Store) UpdateIssueState(ctx context.Context, issueID int64, state string) error {
	now := nowUTC()
	if state == "closed" {
		_, err := s.db.ExecContext(ctx,
			`UPDATE issues SET state = ?, closed_at = ?, updated_at = ? WHERE id = ?`,
			state, now, now, issueID)
		return err
	}
	_, err := s.db.ExecContext(ctx,
		`UPDATE issues SET state = ?, closed_at = NULL, updated_at = ? WHERE id = ?`,
		state, now, issueID)
	return err
}

func (s *Store) AddIssueComment(ctx context.Context, issueID, authorID int64, body string) (*IssueComment, error) {
	if body == "" {
		return nil, fmt.Errorf("body required")
	}
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO issue_comments (issue_id, author_id, body, created_at) VALUES (?, ?, ?, ?)`,
		issueID, authorID, body, now)
	if err != nil {
		return nil, err
	}
	id, _ := res.LastInsertId()
	_, _ = s.db.ExecContext(ctx, `UPDATE issues SET updated_at = ? WHERE id = ?`, now, issueID)
	row := s.db.QueryRowContext(ctx, `
		SELECT c.id, c.issue_id, c.author_id, u.username, c.body, c.created_at
		FROM issue_comments c JOIN users u ON u.id = c.author_id WHERE c.id = ?`, id)
	var c IssueComment
	var created string
	if err := row.Scan(&c.ID, &c.IssueID, &c.AuthorID, &c.AuthorName, &c.Body, &created); err != nil {
		return nil, err
	}
	c.CreatedAt = parseTime(created)
	return &c, nil
}

func (s *Store) ListIssueComments(ctx context.Context, issueID int64) ([]*IssueComment, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT c.id, c.issue_id, c.author_id, u.username, c.body, c.created_at
		FROM issue_comments c JOIN users u ON u.id = c.author_id
		WHERE c.issue_id = ?
		ORDER BY c.created_at ASC`, issueID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*IssueComment
	for rows.Next() {
		var c IssueComment
		var created string
		if err := rows.Scan(&c.ID, &c.IssueID, &c.AuthorID, &c.AuthorName, &c.Body, &created); err != nil {
			return nil, err
		}
		c.CreatedAt = parseTime(created)
		out = append(out, &c)
	}
	return out, rows.Err()
}

func (s *Store) CountOpenIssues(ctx context.Context, repoID int64) (int, error) {
	row := s.db.QueryRowContext(ctx, `SELECT COUNT(*) FROM issues WHERE repo_id = ? AND state = 'open'`, repoID)
	var n int
	err := row.Scan(&n)
	return n, err
}

// --- internal ---

func (s *Store) scanIssue(ctx context.Context, where string, args ...any) (*Issue, error) {
	row := s.db.QueryRowContext(ctx, `
		SELECT i.id, i.repo_id, i.number, i.title, i.description, i.state,
		       i.author_id, u.username, i.created_at, i.updated_at, i.closed_at
		FROM issues i JOIN users u ON u.id = i.author_id `+where, args...)
	issue, err := scanIssueRow(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return issue, err
}

func scanIssueRow(rs rowScanner) (*Issue, error) {
	var i Issue
	var created, updated string
	var closed sql.NullString
	if err := rs.Scan(&i.ID, &i.RepoID, &i.Number, &i.Title, &i.Description, &i.State,
		&i.AuthorID, &i.AuthorName, &created, &updated, &closed); err != nil {
		return nil, err
	}
	i.CreatedAt = parseTime(created)
	i.UpdatedAt = parseTime(updated)
	if closed.Valid {
		t := parseTime(closed.String)
		i.ClosedAt = &t
	}
	return &i, nil
}

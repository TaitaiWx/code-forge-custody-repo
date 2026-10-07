package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"
)

type PullRequest struct {
	ID           int64
	RepoID       int64
	Number       int
	Title        string
	Description  string
	SourceBranch string
	TargetBranch string
	State        string // 'open' | 'merged' | 'closed'
	IsDraft      bool
	AuthorID     int64
	AuthorName   string
	MergeCommit  string
	CreatedAt    time.Time
	UpdatedAt    time.Time
	ClosedAt     *time.Time
}

type PRComment struct {
	ID         int64
	PRID       int64
	AuthorID   int64
	AuthorName string
	Body       string
	CreatedAt  time.Time
}

func (s *Store) CreatePR(ctx context.Context, repoID int64, authorID int64, title, description, source, target string) (*PullRequest, error) {
	if title == "" {
		return nil, fmt.Errorf("title required")
	}
	if source == "" || target == "" {
		return nil, fmt.Errorf("source and target branches required")
	}
	if source == target {
		return nil, fmt.Errorf("source and target must differ")
	}
	number, err := s.NextPRNumber(ctx, repoID)
	if err != nil {
		return nil, fmt.Errorf("next number: %w", err)
	}
	now := nowUTC()
	res, err := s.db.ExecContext(ctx, `
		INSERT INTO pull_requests
		  (repo_id, number, title, description, source_branch, target_branch, state, author_id, created_at, updated_at)
		VALUES (?, ?, ?, ?, ?, ?, 'open', ?, ?, ?)`,
		repoID, number, title, description, source, target, authorID, now, now)
	if err != nil {
		return nil, fmt.Errorf("insert pr: %w", err)
	}
	id, _ := res.LastInsertId()
	return s.GetPRByID(ctx, id)
}

func (s *Store) GetPRByID(ctx context.Context, id int64) (*PullRequest, error) {
	return s.scanPR(ctx, `WHERE p.id = ?`, id)
}

func (s *Store) GetPR(ctx context.Context, repoID int64, number int) (*PullRequest, error) {
	return s.scanPR(ctx, `WHERE p.repo_id = ? AND p.number = ?`, repoID, number)
}

func (s *Store) ListPRs(ctx context.Context, repoID int64, state string) ([]*PullRequest, error) {
	q := `SELECT p.id, p.repo_id, p.number, p.title, p.description, p.source_branch, p.target_branch,
	             p.state, p.is_draft, p.author_id, u.username, COALESCE(p.merge_commit, ''),
	             p.created_at, p.updated_at, p.closed_at
	      FROM pull_requests p JOIN users u ON u.id = p.author_id
	      WHERE p.repo_id = ?`
	args := []any{repoID}
	if state != "" && state != "all" {
		q += ` AND p.state = ?`
		args = append(args, state)
	}
	q += ` ORDER BY p.created_at DESC`
	rows, err := s.db.QueryContext(ctx, q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*PullRequest
	for rows.Next() {
		pr, err := scanPRRow(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, pr)
	}
	return out, rows.Err()
}

func (s *Store) UpdatePRState(ctx context.Context, prID int64, state string, mergeCommit string) error {
	now := nowUTC()
	var q string
	var args []any
	if state == "merged" || state == "closed" {
		q = `UPDATE pull_requests SET state = ?, merge_commit = ?, closed_at = ?, updated_at = ? WHERE id = ?`
		args = []any{state, mergeCommit, now, now, prID}
	} else {
		q = `UPDATE pull_requests SET state = ?, merge_commit = ?, updated_at = ? WHERE id = ?`
		args = []any{state, mergeCommit, now, prID}
	}
	_, err := s.db.ExecContext(ctx, q, args...)
	return err
}

func (s *Store) AddPRComment(ctx context.Context, prID, authorID int64, body string) (*PRComment, error) {
	if body == "" {
		return nil, fmt.Errorf("body required")
	}
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO pr_comments (pr_id, author_id, body, created_at) VALUES (?, ?, ?, ?)`,
		prID, authorID, body, now)
	if err != nil {
		return nil, err
	}
	id, _ := res.LastInsertId()
	_, _ = s.db.ExecContext(ctx, `UPDATE pull_requests SET updated_at = ? WHERE id = ?`, now, prID)
	return s.GetPRComment(ctx, id)
}

func (s *Store) GetPRComment(ctx context.Context, id int64) (*PRComment, error) {
	row := s.db.QueryRowContext(ctx, `
		SELECT c.id, c.pr_id, c.author_id, u.username, c.body, c.created_at
		FROM pr_comments c JOIN users u ON u.id = c.author_id
		WHERE c.id = ?`, id)
	var c PRComment
	var created string
	err := row.Scan(&c.ID, &c.PRID, &c.AuthorID, &c.AuthorName, &c.Body, &created)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	c.CreatedAt = parseTime(created)
	return &c, nil
}

func (s *Store) ListPRComments(ctx context.Context, prID int64) ([]*PRComment, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT c.id, c.pr_id, c.author_id, u.username, c.body, c.created_at
		FROM pr_comments c JOIN users u ON u.id = c.author_id
		WHERE c.pr_id = ?
		ORDER BY c.created_at ASC`, prID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*PRComment
	for rows.Next() {
		var c PRComment
		var created string
		if err := rows.Scan(&c.ID, &c.PRID, &c.AuthorID, &c.AuthorName, &c.Body, &created); err != nil {
			return nil, err
		}
		c.CreatedAt = parseTime(created)
		out = append(out, &c)
	}
	return out, rows.Err()
}

// CountOpenPRs returns the count of open PRs for a repo (used in repo header badges).
func (s *Store) CountOpenPRs(ctx context.Context, repoID int64) (int, error) {
	row := s.db.QueryRowContext(ctx, `SELECT COUNT(*) FROM pull_requests WHERE repo_id = ? AND state = 'open'`, repoID)
	var n int
	err := row.Scan(&n)
	return n, err
}

// --- internal scanners ---

func (s *Store) scanPR(ctx context.Context, where string, args ...any) (*PullRequest, error) {
	row := s.db.QueryRowContext(ctx, `
		SELECT p.id, p.repo_id, p.number, p.title, p.description, p.source_branch, p.target_branch,
		       p.state, p.is_draft, p.author_id, u.username, COALESCE(p.merge_commit, ''),
		       p.created_at, p.updated_at, p.closed_at
		FROM pull_requests p JOIN users u ON u.id = p.author_id `+where, args...)
	pr, err := scanPRRow(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return pr, err
}

func scanPRRow(rs rowScanner) (*PullRequest, error) {
	var pr PullRequest
	var created, updated string
	var closed sql.NullString
	var draft int
	if err := rs.Scan(&pr.ID, &pr.RepoID, &pr.Number, &pr.Title, &pr.Description,
		&pr.SourceBranch, &pr.TargetBranch, &pr.State, &draft, &pr.AuthorID, &pr.AuthorName,
		&pr.MergeCommit, &created, &updated, &closed); err != nil {
		return nil, err
	}
	pr.IsDraft = draft != 0
	pr.CreatedAt = parseTime(created)
	pr.UpdatedAt = parseTime(updated)
	if closed.Valid {
		t := parseTime(closed.String)
		pr.ClosedAt = &t
	}
	return &pr, nil
}

func (s *Store) SetPRDraft(ctx context.Context, prID int64, draft bool) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE pull_requests SET is_draft = ?, updated_at = ? WHERE id = ?`,
		boolToInt(draft), nowUTC(), prID)
	return err
}

func (s *Store) CreatePRDraft(ctx context.Context, repoID, authorID int64, title, description, source, target string, isDraft bool) (*PullRequest, error) {
	pr, err := s.CreatePR(ctx, repoID, authorID, title, description, source, target)
	if err != nil {
		return nil, err
	}
	if isDraft {
		_ = s.SetPRDraft(ctx, pr.ID, true)
		pr, _ = s.GetPRByID(ctx, pr.ID)
	}
	return pr, nil
}

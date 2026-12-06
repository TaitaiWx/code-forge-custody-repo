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
	SourceRepoID int64 // zero for same-repository requests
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
	return s.createPR(ctx, repoID, authorID, title, description, source, target, nil)
}

func (s *Store) CreateForkPR(ctx context.Context, repoID, authorID int64, title, description, source, target string, sourceRepoID int64) (*PullRequest, error) {
	return s.createPR(ctx, repoID, authorID, title, description, source, target, &sourceRepoID)
}

func (s *Store) createPR(ctx context.Context, repoID, authorID int64, title, description, source, target string, sourceRepoID *int64) (*PullRequest, error) {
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
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer tx.Rollback()
	now := nowUTC()
	id, err := insertID(ctx, tx, `
		INSERT INTO pull_requests
		  (repo_id, number, title, description, source_branch, target_branch, state, author_id, created_at, updated_at, source_repo_id)
		VALUES (?, ?, ?, ?, ?, ?, 'open', ?, ?, ?, ?)`,
		repoID, number, title, description, source, target, authorID, now, now, sourceRepoID)
	if err != nil {
		return nil, fmt.Errorf("insert pr: %w", err)
	}
	pr, err := queryPR(ctx, tx, `WHERE p.id = ?`, id)
	if err != nil {
		return nil, err
	}
	// Keep the PR identity on a commit error so a caller can retain its snapshot
	// if the server committed but could not report the outcome.
	return pr, tx.Commit()
}

func (s *Store) GetPRByID(ctx context.Context, id int64) (*PullRequest, error) {
	return s.scanPR(ctx, `WHERE p.id = ?`, id)
}

func (s *Store) ReplaceForkSnapshot(ctx context.Context, id int64, previous, next string) error {
	updated, err := s.db.ExecContext(ctx, `UPDATE pull_requests SET source_branch = ?
		WHERE id = ? AND state = 'open' AND source_repo_id IS NOT NULL AND source_branch = ?`, next, id, previous)
	if err != nil {
		return err
	}
	count, err := updated.RowsAffected()
	if err != nil {
		return err
	}
	if count != 1 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) GetPR(ctx context.Context, repoID int64, number int) (*PullRequest, error) {
	return s.scanPR(ctx, `WHERE p.repo_id = ? AND p.number = ?`, repoID, number)
}

func (s *Store) ListPRs(ctx context.Context, repoID int64, state string) ([]*PullRequest, error) {
	q := `SELECT p.id, p.repo_id, p.number, p.title, p.description, p.source_branch, p.target_branch,
	             p.state, p.is_draft, p.author_id, u.username, COALESCE(p.merge_commit, ''),
	             p.created_at, p.updated_at, p.closed_at, COALESCE(p.source_repo_id, 0)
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
	out := []*PullRequest{}
	for rows.Next() {
		pr, err := scanPRRow(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, pr)
	}
	return out, rows.Err()
}

// OpenPRTargetsForSource returns the target branches affected by a push.
// Imported fork refs and closed PRs cannot schedule a target repo's CI.
func (s *Store) OpenPRTargetsForSource(ctx context.Context, repoID int64, source string) ([]string, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT DISTINCT target_branch FROM pull_requests
		WHERE repo_id = ? AND source_branch IN (?, ?) AND state = 'open' AND source_repo_id IS NULL
		ORDER BY target_branch`, repoID, source, "refs/heads/"+source)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var targets []string
	for rows.Next() {
		var target string
		if err := rows.Scan(&target); err != nil {
			return nil, err
		}
		targets = append(targets, target)
	}
	return targets, rows.Err()
}

func (s *Store) UpdatePRState(ctx context.Context, prID int64, state string, mergeCommit string) error {
	now := nowUTC()
	var q string
	var args []any
	if state == "merged" || state == "closed" {
		q = `UPDATE pull_requests SET state = ?, merge_commit = ?, closed_at = ?, updated_at = ? WHERE id = ?`
		if state == "closed" {
			q += " AND state = 'open'"
		}
		args = []any{state, mergeCommit, now, now, prID}
	} else {
		q = `UPDATE pull_requests SET state = ?, merge_commit = ?, updated_at = ? WHERE id = ? AND state <> 'merged'`
		args = []any{state, mergeCommit, now, prID}
	}
	_, err := s.db.ExecContext(ctx, q, args...)
	return err
}

// FinalizeRecordedMerge updates PR metadata after Git confirmed the target
// update. Only the journal entry that won the merge emits its lifecycle event.
func (s *Store) FinalizeRecordedMerge(ctx context.Context, repoID, prID int64, eventID, sha string, at time.Time) (bool, error) {
	when := fixedUTC(at)
	result, err := s.db.ExecContext(ctx, `UPDATE pull_requests SET state = 'merged', merge_commit = ?, merge_event_id = ?,
		closed_at = ?, updated_at = ?, auto_merge_enabled = 0, auto_merge_style = '', auto_merge_by = NULL,
		auto_merge_title = '', auto_merge_body = '', auto_merge_armed_at = NULL, auto_merge_armed_head_sha = ''
		WHERE id = ? AND repo_id = ? AND state <> 'merged'`, sha, eventID, when, when, prID, repoID)
	if err != nil {
		return false, err
	}
	rows, err := result.RowsAffected()
	if err != nil || rows > 0 {
		return rows > 0, err
	}
	var existing string
	err = s.db.QueryRowContext(ctx, `SELECT merge_event_id FROM pull_requests WHERE id = ? AND repo_id = ?`, prID, repoID).Scan(&existing)
	if errors.Is(err, sql.ErrNoRows) {
		return false, nil
	}
	return err == nil && existing == eventID, err
}

func (s *Store) AddPRComment(ctx context.Context, prID, authorID int64, body string) (*PRComment, error) {
	if body == "" {
		return nil, fmt.Errorf("body required")
	}
	now := nowUTC()
	id, err := insertID(ctx, s.db,
		`INSERT INTO pr_comments (pr_id, author_id, body, created_at) VALUES (?, ?, ?, ?)`,
		prID, authorID, body, now)
	if err != nil {
		return nil, err
	}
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
	out := []*PRComment{}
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
	return queryPR(ctx, s.db, where, args...)
}

func queryPR(ctx context.Context, q queryRower, where string, args ...any) (*PullRequest, error) {
	row := q.QueryRowContext(ctx, `
		SELECT p.id, p.repo_id, p.number, p.title, p.description, p.source_branch, p.target_branch,
		       p.state, p.is_draft, p.author_id, u.username, COALESCE(p.merge_commit, ''),
	             p.created_at, p.updated_at, p.closed_at, COALESCE(p.source_repo_id, 0)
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
		&pr.MergeCommit, &created, &updated, &closed, &pr.SourceRepoID); err != nil {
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

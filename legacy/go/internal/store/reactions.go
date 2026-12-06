package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"
)

// --- Reactions ---

// Reaction targets.
const (
	ReactionPRComment     = "pr_comment"
	ReactionIssueComment  = "issue_comment"
	ReactionReviewComment = "review_comment"
	ReactionPRBody        = "pr_body"
	ReactionIssueBody     = "issue_body"
)

// Reaction is one user's emoji on a comment.
type Reaction struct {
	ID         int64
	TargetKind string
	TargetID   int64
	UserID     int64
	Username   string
	Emoji      string
	CreatedAt  time.Time
}

// AddReaction inserts (or no-op on conflict). Returns true if inserted, false if it already existed.
func (s *Store) AddReaction(ctx context.Context, kind string, targetID, userID int64, emoji string) (bool, error) {
	if !validEmoji(emoji) {
		return false, fmt.Errorf("unsupported reaction %q", emoji)
	}
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO reactions (target_kind, target_id, user_id, emoji, created_at) VALUES (?, ?, ?, ?, ?)
		 ON CONFLICT (target_kind, target_id, user_id, emoji) DO NOTHING`,
		kind, targetID, userID, emoji, nowUTC())
	if err != nil {
		return false, err
	}
	n, _ := res.RowsAffected()
	return n > 0, nil
}

func (s *Store) RemoveReaction(ctx context.Context, kind string, targetID, userID int64, emoji string) error {
	_, err := s.db.ExecContext(ctx,
		`DELETE FROM reactions WHERE target_kind = ? AND target_id = ? AND user_id = ? AND emoji = ?`,
		kind, targetID, userID, emoji)
	return err
}

// ReactionSummary is what we show on a comment: emoji → count + whether the
// caller has already reacted with it.
type ReactionSummary struct {
	Emoji string `json:"emoji"`
	Count int    `json:"count"`
	Mine  bool   `json:"mine"`
}

func (s *Store) ListReactions(ctx context.Context, kind string, targetID, viewerID int64) ([]ReactionSummary, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT emoji, COUNT(*) AS c,
		       SUM(CASE WHEN user_id = ? THEN 1 ELSE 0 END) AS mine
		FROM reactions WHERE target_kind = ? AND target_id = ?
		GROUP BY emoji ORDER BY c DESC, emoji`, viewerID, kind, targetID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []ReactionSummary{}
	for rows.Next() {
		var r ReactionSummary
		var mine sql.NullInt64
		if err := rows.Scan(&r.Emoji, &r.Count, &mine); err != nil {
			return nil, err
		}
		r.Mine = mine.Valid && mine.Int64 > 0
		out = append(out, r)
	}
	return out, rows.Err()
}

func validEmoji(e string) bool {
	switch e {
	case "+1", "-1", "heart", "tada", "rocket", "eyes", "confused", "laugh":
		return true
	}
	return false
}

// --- Imports ---

type Import struct {
	ID         int64
	UserID     int64
	SourceURL  string
	TargetRepo *int64
	Status     string
	Error      string
	CreatedAt  time.Time
	FinishedAt *time.Time
}

func (s *Store) CreateImport(ctx context.Context, userID int64, sourceURL string) (int64, error) {
	id, err := insertID(ctx, s.db,
		`INSERT INTO imports (user_id, source_url, status, created_at) VALUES (?, ?, 'pending', ?)`,
		userID, sourceURL, nowUTC())
	if err != nil {
		return 0, err
	}
	return id, nil
}

func (s *Store) UpdateImport(ctx context.Context, id int64, status string, errMsg string, repoID *int64) error {
	finished := sql.NullString{}
	if status == "success" || status == "failure" {
		finished = sql.NullString{Valid: true, String: nowUTC()}
	}
	var rid sql.NullInt64
	if repoID != nil {
		rid = sql.NullInt64{Valid: true, Int64: *repoID}
	}
	_, err := s.db.ExecContext(ctx,
		`UPDATE imports SET status = ?, error = ?, target_repo = ?, finished_at = ? WHERE id = ?`,
		status, errMsg, rid, finished, id)
	return err
}

func (s *Store) GetImport(ctx context.Context, id int64) (*Import, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT id, user_id, source_url, target_repo, status, error, created_at, finished_at FROM imports WHERE id = ?`, id)
	var im Import
	var rid sql.NullInt64
	var created string
	var finished sql.NullString
	if err := row.Scan(&im.ID, &im.UserID, &im.SourceURL, &rid, &im.Status, &im.Error, &created, &finished); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	im.CreatedAt = parseTime(created)
	if rid.Valid {
		v := rid.Int64
		im.TargetRepo = &v
	}
	if finished.Valid {
		t := parseTime(finished.String)
		im.FinishedAt = &t
	}
	return &im, nil
}

func (s *Store) ListImports(ctx context.Context, userID int64, limit int) ([]*Import, error) {
	if limit <= 0 || limit > 100 {
		limit = 30
	}
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, user_id, source_url, target_repo, status, error, created_at, finished_at
		 FROM imports WHERE user_id = ? ORDER BY created_at DESC LIMIT ?`, userID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Import{}
	for rows.Next() {
		var im Import
		var rid sql.NullInt64
		var created string
		var finished sql.NullString
		if err := rows.Scan(&im.ID, &im.UserID, &im.SourceURL, &rid, &im.Status, &im.Error, &created, &finished); err != nil {
			return nil, err
		}
		im.CreatedAt = parseTime(created)
		if rid.Valid {
			v := rid.Int64
			im.TargetRepo = &v
		}
		if finished.Valid {
			t := parseTime(finished.String)
			im.FinishedAt = &t
		}
		out = append(out, &im)
	}
	return out, rows.Err()
}

// --- Discover (public repos sorted by stars / recency) ---

// DiscoverRepo is repo + star count for the discover feed.
type DiscoverRepo struct {
	Repo      *Repo
	StarCount int
}

func (s *Store) DiscoverPublicRepos(ctx context.Context, sortBy string, limit int) ([]DiscoverRepo, error) {
	if limit <= 0 || limit > 100 {
		limit = 30
	}
	order := `r.updated_at DESC`
	if sortBy == "stars" {
		order = `stars DESC, r.updated_at DESC`
	}
	q := `SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id, r.name, r.description, r.is_private, r.is_archived,
	             r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at,
	             COALESCE((SELECT COUNT(*) FROM stars s WHERE s.repo_id = r.id), 0) AS stars
	      FROM repos r
	      JOIN users u ON u.id = r.owner_id
	      LEFT JOIN orgs o ON o.id = r.org_id
	      WHERE r.is_private = 0 AND r.is_archived = 0 AND r.deleted_at = ''
	        AND (o.id IS NOT NULL OR (r.org_id IS NULL AND u.deleted_at = '' AND u.retired_at = ''))
	      ORDER BY ` + order + ` LIMIT ?`
	rows, err := s.db.QueryContext(ctx, q, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []DiscoverRepo{}
	for rows.Next() {
		r, stars, err := scanDiscoverRepo(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, DiscoverRepo{Repo: r, StarCount: stars})
	}
	return out, rows.Err()
}

func scanDiscoverRepo(rs rowScanner) (*Repo, int, error) {
	var r Repo
	var isPrivate, isArchived, wikiEnabled, stars int
	var parentID, orgID sql.NullInt64
	var created, updated string
	if err := rs.Scan(&r.ID, &r.OwnerID, &r.OwnerUsername, &orgID, &r.Name, &r.Description,
		&isPrivate, &isArchived, &wikiEnabled, &parentID, &r.DefaultBranch, &created, &updated, &stars); err != nil {
		return nil, 0, err
	}
	r.IsPrivate = isPrivate != 0
	r.IsArchived = isArchived != 0
	r.WikiEnabled = wikiEnabled != 0
	if orgID.Valid {
		v := orgID.Int64
		r.OrgID = &v
	}
	if parentID.Valid {
		v := parentID.Int64
		r.ParentID = &v
	}
	r.CreatedAt = parseTime(created)
	r.UpdatedAt = parseTime(updated)
	return &r, stars, nil
}

// --- Audit log full export (CSV) ---

// ExportActivity returns ALL activity rows in chrono order. Caller streams to CSV.
func (s *Store) ExportActivity(ctx context.Context, since *time.Time) ([]*Activity, error) {
	q := `SELECT a.id, a.repo_id, a.actor_id, COALESCE(u.username, ''), a.kind, a.payload, a.created_at
	      FROM activity_log a LEFT JOIN users u ON u.id = a.actor_id`
	args := []any{}
	if since != nil {
		q += ` WHERE a.created_at >= ?`
		args = append(args, since.UTC().Format(time.RFC3339Nano))
	}
	q += ` ORDER BY a.created_at ASC`
	rows, err := s.db.QueryContext(ctx, q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanActivityRows(rows)
}

// --- Comments lookup (used by reactions handler to validate target exists) ---

func (s *Store) PRCommentExists(ctx context.Context, id int64) bool {
	var n int
	_ = s.db.QueryRowContext(ctx, `SELECT 1 FROM pr_comments WHERE id = ?`, id).Scan(&n)
	return n == 1
}

func (s *Store) IssueCommentExists(ctx context.Context, id int64) bool {
	var n int
	_ = s.db.QueryRowContext(ctx, `SELECT 1 FROM issue_comments WHERE id = ?`, id).Scan(&n)
	return n == 1
}

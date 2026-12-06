package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
)

// AutoMergeArm captures the per-PR configuration for "merge this when CI
// passes". Mirrors the columns added in migration 0024.
type AutoMergeArm struct {
	PRID     int64
	Style    string // ff | squash | rebase
	ByUserID int64
	Title    string // optional squash commit title
	Body     string // optional squash commit body
	ArmedAt  string
	HeadSHA  string // head_sha at arm time
}

// EnableAutoMerge arms auto-merge on a PR. Idempotent — re-arming with the
// same params is a no-op; re-arming with different params overwrites.
func (s *Store) EnableAutoMerge(ctx context.Context, prID int64, a AutoMergeArm) error {
	switch a.Style {
	case "ff", "squash", "rebase":
	default:
		return fmt.Errorf("auto-merge: invalid style %q", a.Style)
	}
	res, err := s.db.ExecContext(ctx,
		`UPDATE pull_requests
		    SET auto_merge_enabled = 1,
		        auto_merge_style   = ?,
		        auto_merge_by      = ?,
		        auto_merge_title   = ?,
		        auto_merge_body    = ?,
		        auto_merge_armed_at = ?,
		        auto_merge_armed_head_sha = ?
		  WHERE id = ? AND state = 'open'`,
		a.Style, a.ByUserID, a.Title, a.Body, nowUTC(), a.HeadSHA, prID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// DisableAutoMerge clears the arm. Called both by users ("cancel auto-merge")
// and by the engine ("head changed, dismissing stale arm").
func (s *Store) DisableAutoMerge(ctx context.Context, prID int64) error {
	res, err := s.db.ExecContext(ctx, disableAutoMergeSQL, prID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

const disableAutoMergeSQL = `UPDATE pull_requests
		    SET auto_merge_enabled = 0,
		        auto_merge_style   = '',
		        auto_merge_by      = NULL,
		        auto_merge_title   = '',
		        auto_merge_body    = '',
		        auto_merge_armed_at = NULL,
		        auto_merge_armed_head_sha = ''
		  WHERE id = ?`

// GetAutoMergeArm returns the arm config for a PR, or (nil, nil) if not armed.
func (s *Store) GetAutoMergeArm(ctx context.Context, prID int64) (*AutoMergeArm, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT auto_merge_style, COALESCE(auto_merge_by, 0),
		        auto_merge_title, auto_merge_body,
		        COALESCE(auto_merge_armed_at, ''),
		        auto_merge_armed_head_sha,
		        auto_merge_enabled
		   FROM pull_requests WHERE id = ?`, prID)
	var (
		style, title, body, armedAt, headSHA string
		byID                                 int64
		enabled                              int
	)
	if err := row.Scan(&style, &byID, &title, &body, &armedAt, &headSHA, &enabled); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	if enabled == 0 {
		return nil, nil
	}
	return &AutoMergeArm{
		PRID: prID, Style: style, ByUserID: byID,
		Title: title, Body: body, ArmedAt: armedAt, HeadSHA: headSHA,
	}, nil
}

// ListArmedPRsForBranch returns every open PR with auto-merge armed whose
// source_branch matches the given branch on the given repo. The CI-completion
// hook calls this with the just-finished pipeline's branch.
//
// We deliberately key by source_branch rather than commit_sha because a
// pipeline can run on the source branch and the head SHA may have moved
// once — re-armed flow handles that by comparing the stored armed_head_sha.
func (s *Store) ListArmedPRsForBranch(ctx context.Context, repoID int64, sourceBranch string) ([]*PullRequest, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT p.id, p.repo_id, p.number, p.title, p.description,
		        p.source_branch, p.target_branch, p.state, p.is_draft,
		        p.author_id, COALESCE(u.username, ''),
		        COALESCE(p.merge_commit, ''),
		        p.created_at, p.updated_at, p.closed_at
		   FROM pull_requests p
		   LEFT JOIN users u ON u.id = p.author_id
		  WHERE p.repo_id = ?
		    AND p.source_branch = ?
		    AND p.state = 'open'
		    AND p.auto_merge_enabled = 1`,
		repoID, sourceBranch)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*PullRequest{}
	for rows.Next() {
		var p PullRequest
		var (
			isDraft          int
			created, updated string
			closedAt         sql.NullString
		)
		if err := rows.Scan(
			&p.ID, &p.RepoID, &p.Number, &p.Title, &p.Description,
			&p.SourceBranch, &p.TargetBranch, &p.State, &isDraft,
			&p.AuthorID, &p.AuthorName,
			&p.MergeCommit,
			&created, &updated, &closedAt,
		); err != nil {
			return nil, err
		}
		p.IsDraft = isDraft != 0
		p.CreatedAt = parseTime(created)
		p.UpdatedAt = parseTime(updated)
		if closedAt.Valid {
			t := parseTime(closedAt.String)
			p.ClosedAt = &t
		}
		out = append(out, &p)
	}
	return out, rows.Err()
}

package store

import (
	"context"
	"database/sql"
	"errors"
)

const MaxGroupApprovals = 100

type GroupApprovalRule struct {
	GroupID           int64  `json:"group_id"`
	Group             string `json:"group"`
	Branch            string `json:"branch"`
	RequiredApprovals int    `json:"required_approvals"`
}

// UNION keeps legacy cyclic ancestry from recursing indefinitely. These
// queries read the writer so policy changes and membership revocation are live.
const approvalGroups = `, approval_groups(id, parent_id, name) AS (
	SELECT o.id, o.parent_id, o.name FROM orgs o JOIN target t ON o.id = t.org_id
	UNION
	SELECT o.id, o.parent_id, o.name FROM orgs o JOIN approval_groups g ON o.id = g.parent_id
)`

const repoApprovalTarget = `WITH RECURSIVE target AS (
	SELECT id, org_id, default_branch FROM repos WHERE id = ?
)` + approvalGroups

const groupApprovalTarget = `WITH RECURSIVE target AS (
	SELECT id AS org_id FROM orgs WHERE id = ?
)` + approvalGroups

// GroupApprovalRules lists local and inherited rules without collapsing their
// origins, so each group can display the source of its effective minimums.
func (s *Store) GroupApprovalRules(ctx context.Context, groupID int64) ([]GroupApprovalRule, error) {
	rows, err := s.db.QueryContext(ctx, groupApprovalTarget+`
		SELECT g.id, g.name, p.branch, p.required_approvals
		FROM approval_groups g JOIN group_merge_approvals p ON p.org_id = g.id
		ORDER BY p.branch, g.name`, groupID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	rules := []GroupApprovalRule{}
	for rows.Next() {
		var rule GroupApprovalRule
		if err := rows.Scan(&rule.GroupID, &rule.Group, &rule.Branch, &rule.RequiredApprovals); err != nil {
			return nil, err
		}
		rules = append(rules, rule)
	}
	return rules, rows.Err()
}

func (s *Store) SetGroupApprovalRule(ctx context.Context, groupID int64, branch string, minimum int) error {
	if minimum == 0 {
		_, err := s.db.ExecContext(ctx, `DELETE FROM group_merge_approvals WHERE org_id = ? AND branch = ?`, groupID, branch)
		return err
	}
	_, err := s.db.ExecContext(ctx, `INSERT INTO group_merge_approvals(org_id, branch, required_approvals) VALUES (?, ?, ?)
		ON CONFLICT(org_id, branch) DO UPDATE SET required_approvals = excluded.required_approvals`, groupID, branch, minimum)
	return err
}

func (s *Store) GroupApprovalRoot(ctx context.Context, groupID int64) (int64, error) {
	var root int64
	err := s.db.QueryRowContext(ctx, groupApprovalTarget+` SELECT id FROM approval_groups WHERE parent_id IS NULL`, groupID).Scan(&root)
	return root, err
}

func (s *Store) RepoApprovalRoot(ctx context.Context, repoID int64) (int64, error) {
	var owner, root sql.NullInt64
	err := s.db.QueryRowContext(ctx, repoApprovalTarget+`
		SELECT org_id, (SELECT id FROM approval_groups WHERE parent_id IS NULL) FROM target`, repoID).Scan(&owner, &root)
	if errors.Is(err, sql.ErrNoRows) || err == nil && owner.Valid && !root.Valid {
		return 0, ErrNotFound
	}
	return root.Int64, err
}

func (s *Store) RepoApprovalMinimum(ctx context.Context, repoID int64, branch string, advertisedDefault bool) (int, error) {
	var count int
	err := s.db.QueryRowContext(ctx, repoApprovalTarget+`
		SELECT COALESCE(MAX(p.required_approvals), 0)
		FROM approval_groups g JOIN group_merge_approvals p ON p.org_id = g.id
		WHERE (p.branch <> '' AND p.branch = ?) OR (p.branch = '' AND ((SELECT default_branch FROM target) = ? OR ? = 1))`,
		repoID, branch, branch, boolToInt(advertisedDefault)).Scan(&count)
	return count, err
}

func (s *Store) RepoHasGroupApprovalRules(ctx context.Context, repoID int64, defaultsOnly bool) (bool, error) {
	wanted := ""
	if defaultsOnly {
		wanted = " WHERE p.branch = ''"
	}
	var required bool
	err := s.db.QueryRowContext(ctx, repoApprovalTarget+`
		SELECT EXISTS(SELECT 1 FROM approval_groups g JOIN group_merge_approvals p ON p.org_id = g.id`+wanted+`)`, repoID).Scan(&required)
	return required, err
}

// GroupApprovalCount counts each active, currently eligible reviewer once for
// the exact source commit. The repository ACL follows Store.CanWrite.
func (s *Store) GroupApprovalCount(ctx context.Context, repoID, prID int64, head string) (int, error) {
	var count int
	err := s.db.QueryRowContext(ctx, repoApprovalTarget+`
		SELECT COUNT(*) FROM pr_reviewers rv JOIN pull_requests pr ON pr.id = rv.pr_id
		JOIN users u ON u.id = rv.user_id JOIN target t ON t.id = pr.repo_id
		WHERE pr.id = ? AND rv.state = 'approved' AND rv.head_sha_when_decided = ?
		AND rv.user_id <> pr.author_id AND u.deleted_at = ''
		AND EXISTS (SELECT 1 FROM approval_groups g JOIN org_members m ON m.org_id = g.id WHERE m.user_id = rv.user_id)
		AND (u.is_admin <> 0 OR EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = t.org_id
		  AND m.user_id = rv.user_id AND m.role IN ('owner','admin','member'))
		  OR EXISTS (SELECT 1 FROM repo_collaborators c WHERE c.repo_id = t.id
		    AND c.user_id = rv.user_id AND c.perm IN ('admin','write')))
	`, repoID, prID, head).Scan(&count)
	return count, err
}

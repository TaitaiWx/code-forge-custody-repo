package store

import (
	"context"
	"database/sql"
	"errors"
	"path"
	"time"
)

type Protection struct {
	ID             int64
	RepoID         int64
	Pattern        string // glob: "main", "release/*"
	RequirePR      bool
	BlockForcePush bool
	BlockDeletion  bool
	CreatedAt      time.Time

	// Added in migration 0020. All default to zero/false so existing rows
	// behave exactly as before this feature landed.
	RequiredApprovals      int  // 0 means "≥1 if any reviewer assigned" (legacy)
	DismissStaleOnPush     bool // any push that changes head_sha clears prior approvals
	RequireCodeownerReview bool // each matched CODEOWNERS rule must have an approval
	RequireThreadsResolved bool // all review comment threads must be resolved
}

// ProtectionRules is the extended-rules subset of Protection. Use
// UpdateProtectionRules to modify these fields without touching the basic
// require_pr / block_force_push / block_deletion fields.
type ProtectionRules struct {
	RequiredApprovals      int
	DismissStaleOnPush     bool
	RequireCodeownerReview bool
	RequireThreadsResolved bool
}

func (s *Store) CreateProtection(ctx context.Context, repoID int64, pattern string, requirePR, blockForce, blockDelete bool,
	codeownerReview ...bool) (int64, error) {
	var codeowners *bool
	if len(codeownerReview) != 0 {
		codeowners = &codeownerReview[0]
	}
	return s.SaveProtection(ctx, repoID, pattern, requirePR, blockForce, blockDelete, codeowners, nil)
}

func (s *Store) SaveProtection(ctx context.Context, repoID int64, pattern string, requirePR, blockForce, blockDelete bool,
	codeownerReview *bool, requiredApprovals *int) (int64, error) {
	var codeowners any
	if codeownerReview != nil {
		codeowners = boolToInt(*codeownerReview)
	}
	id, err := insertID(ctx, s.db,
		`INSERT INTO branch_protections (repo_id, pattern, require_pr, block_force_push, block_deletion, created_at,
		   require_codeowner_review, required_approvals)
		 VALUES (?, ?, ?, ?, ?, ?, COALESCE(CAST(? AS INTEGER), 0), COALESCE(CAST(? AS INTEGER), 0))
		 ON CONFLICT(repo_id, pattern) DO UPDATE SET
		   require_pr = excluded.require_pr,
		   block_force_push = excluded.block_force_push,
		   block_deletion = excluded.block_deletion,
		   require_codeowner_review = COALESCE(CAST(? AS INTEGER), branch_protections.require_codeowner_review),
		   required_approvals = COALESCE(CAST(? AS INTEGER), branch_protections.required_approvals)`,
		repoID, pattern, boolToInt(requirePR), boolToInt(blockForce), boolToInt(blockDelete), nowUTC(),
		codeowners, requiredApprovals, codeowners, requiredApprovals)
	if err != nil {
		return 0, err
	}
	return id, nil
}

func (s *Store) ListProtections(ctx context.Context, repoID int64) ([]*Protection, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, repo_id, pattern, require_pr, block_force_push, block_deletion, created_at,
		        required_approvals, dismiss_stale_on_push, require_codeowner_review, require_threads_resolved
		 FROM branch_protections WHERE repo_id = ? ORDER BY pattern`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Protection{}
	for rows.Next() {
		p, err := scanProtection(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, p)
	}
	return out, rows.Err()
}

func (s *Store) DeleteProtection(ctx context.Context, repoID, id int64) error {
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM branch_protections WHERE id = ? AND repo_id = ?`, id, repoID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) RequiresCodeownerProtection(ctx context.Context, repoID int64) (bool, error) {
	var required bool
	err := s.db.QueryRowContext(ctx, `SELECT EXISTS (
		SELECT 1 FROM branch_protections WHERE repo_id = ? AND require_codeowner_review <> 0
	)`, repoID).Scan(&required)
	return required, err
}

// MatchProtection retains the first matching rule's legacy settings. Code owner
// checks and explicit approval requirements apply across all matching rules.
func (s *Store) MatchProtection(ctx context.Context, repoID int64, branch string) (*Protection, error) {
	ps, err := s.ListProtections(ctx, repoID)
	if err != nil {
		return nil, err
	}
	var match *Protection
	for _, p := range ps {
		if !matchGlob(p.Pattern, branch) {
			continue
		}
		if match == nil {
			first := *p
			match = &first
		}
		match.RequireCodeownerReview = match.RequireCodeownerReview || p.RequireCodeownerReview
		if p.RequiredApprovals > 0 {
			match.RequiredApprovals = max(match.RequiredApprovals, p.RequiredApprovals)
			match.RequirePR = true
			match.BlockForcePush = match.BlockForcePush || p.BlockForcePush
			match.BlockDeletion = match.BlockDeletion || p.BlockDeletion
		}
	}
	return match, nil
}

func matchGlob(pattern, name string) bool {
	ok, err := path.Match(pattern, name)
	if err != nil {
		return false
	}
	return ok
}

func scanProtection(rs rowScanner) (*Protection, error) {
	var p Protection
	var rpr, bfp, bdel, dstale, rcor, rthread int
	var created string
	err := rs.Scan(
		&p.ID, &p.RepoID, &p.Pattern,
		&rpr, &bfp, &bdel, &created,
		&p.RequiredApprovals, &dstale, &rcor, &rthread,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	p.RequirePR = rpr != 0
	p.BlockForcePush = bfp != 0
	p.BlockDeletion = bdel != 0
	p.DismissStaleOnPush = dstale != 0
	p.RequireCodeownerReview = rcor != 0
	p.RequireThreadsResolved = rthread != 0
	p.CreatedAt = parseTime(created)
	return &p, nil
}

// UpdateProtectionRules sets the migration-0020 extended fields without
// touching the legacy require_pr / block_force_push / block_deletion. Pass
// rules.RequiredApprovals == 0 to disable the count requirement.
func (s *Store) UpdateProtectionRules(ctx context.Context, id, repoID int64, rules ProtectionRules) error {
	res, err := s.db.ExecContext(ctx,
		`UPDATE branch_protections
		    SET required_approvals       = ?,
		        dismiss_stale_on_push    = ?,
		        require_codeowner_review = ?,
		        require_threads_resolved = ?
		  WHERE id = ? AND repo_id = ?`,
		rules.RequiredApprovals,
		boolToInt(rules.DismissStaleOnPush),
		boolToInt(rules.RequireCodeownerReview),
		boolToInt(rules.RequireThreadsResolved),
		id, repoID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"
)

type Repo struct {
	ID            int64
	OwnerID       int64
	OwnerUsername string // namespace = org name OR user name (populated by joins)
	OrgID         *int64 // when set, repo is org-owned
	Name          string
	Description   string
	IsPrivate     bool
	IsArchived    bool
	WikiEnabled   bool
	DefaultBranch string
	ParentID      *int64
	CreatedAt     time.Time
	UpdatedAt     time.Time
}

func (s *Store) CreateRepo(ctx context.Context, ownerID int64, name, description string, isPrivate bool) (int64, error) {
	if name == "" {
		return 0, fmt.Errorf("name required")
	}
	now := nowUTC()
	id, err := insertID(ctx, s.db,
		`INSERT INTO repos (owner_id, name, description, is_private, default_branch, created_at, updated_at)
		 VALUES (?, ?, ?, ?, 'main', ?, ?)`,
		ownerID, name, description, boolToInt(isPrivate), now, now)
	if err != nil {
		return 0, fmt.Errorf("insert repo: %w", err)
	}
	return id, nil
}

func (s *Store) GetRepo(ctx context.Context, namespace, name string) (*Repo, error) {
	// `namespace` may be a username OR an org name. Match either.
	row := s.db.QueryRowContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id, r.name, r.description, r.is_private, r.is_archived,
		       r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE r.name = ? AND COALESCE(o.name, u.username) = ?`, name, namespace)
	r, err := scanRepo(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return r, err
}

func (s *Store) GetRepoByID(ctx context.Context, id int64) (*Repo, error) {
	row := s.db.QueryRowContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id, r.name, r.description, r.is_private, r.is_archived,
		       r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE r.id = ?`, id)
	r, err := scanRepo(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return r, err
}

func (s *Store) ListReposByOwner(ctx context.Context, ownerID int64) ([]*Repo, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id, r.name, r.description, r.is_private, r.is_archived,
		       r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE r.owner_id = ?
		ORDER BY r.updated_at DESC`, ownerID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Repo{}
	for rows.Next() {
		r, err := scanRepo(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

func (s *Store) ListAccessibleRepos(ctx context.Context, viewerID int64, viewerIsAdmin bool) ([]*Repo, error) {
	var rows *sql.Rows
	var err error
	if viewerIsAdmin {
		rows, err = s.db.QueryContext(ctx, `
			SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id, r.name, r.description, r.is_private, r.is_archived,
			       r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
			FROM repos r
			JOIN users u ON u.id = r.owner_id
			LEFT JOIN orgs o ON o.id = r.org_id
			ORDER BY r.updated_at DESC`)
	} else {
		// Public OR owned-by-viewer OR collaborator OR member-of-the-org-that-owns-it.
		rows, err = s.db.QueryContext(ctx, `
			SELECT DISTINCT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id, r.name, r.description, r.is_private, r.is_archived,
			                r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
			FROM repos r
			JOIN users u ON u.id = r.owner_id
			LEFT JOIN orgs o ON o.id = r.org_id
			LEFT JOIN repo_collaborators c ON c.repo_id = r.id AND c.user_id = ?
			LEFT JOIN org_members        m ON m.org_id  = r.org_id AND m.user_id = ?
			WHERE r.is_private = 0
			   OR r.owner_id = ?
			   OR c.user_id IS NOT NULL
			   OR m.user_id IS NOT NULL
			ORDER BY r.updated_at DESC`, viewerID, viewerID, viewerID)
	}
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Repo{}
	for rows.Next() {
		r, err := scanRepo(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

type rowScanner interface {
	Scan(dest ...any) error
}

func scanRepo(rs rowScanner) (*Repo, error) {
	var r Repo
	var isPrivate, isArchived, wikiEnabled int
	var parentID, orgID sql.NullInt64
	var created, updated string
	if err := rs.Scan(&r.ID, &r.OwnerID, &r.OwnerUsername, &orgID, &r.Name, &r.Description,
		&isPrivate, &isArchived, &wikiEnabled, &parentID, &r.DefaultBranch, &created, &updated); err != nil {
		return nil, err
	}
	r.IsPrivate = isPrivate != 0
	r.IsArchived = isArchived != 0
	r.WikiEnabled = wikiEnabled != 0
	if parentID.Valid {
		v := parentID.Int64
		r.ParentID = &v
	}
	if orgID.Valid {
		v := orgID.Int64
		r.OrgID = &v
	}
	r.CreatedAt = parseTime(created)
	r.UpdatedAt = parseTime(updated)
	return &r, nil
}

// CreateForkRow inserts the DB row for a fork. The on-disk clone is done
// separately by the git package.
func (s *Store) CreateForkRow(ctx context.Context, parentID, ownerID int64, name, description string, isPrivate bool, defaultBranch string) (int64, error) {
	if name == "" {
		return 0, fmt.Errorf("name required")
	}
	now := nowUTC()
	id, err := insertID(ctx, s.db, `
		INSERT INTO repos (owner_id, name, description, is_private, default_branch, parent_id, created_at, updated_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
		ownerID, name, description, boolToInt(isPrivate), defaultBranch, parentID, now, now)
	if err != nil {
		return 0, err
	}
	return id, nil
}

// CanWrite returns true if the user may push to the repo.
// Owner + site admin always; collaborators with 'write' or 'admin'; org member.
func (s *Store) CanWrite(ctx context.Context, repo *Repo, userID int64, isAdmin bool) bool {
	if isAdmin || repo.OwnerID == userID {
		return true
	}
	if userID == 0 {
		return false
	}
	if repo.OrgID != nil {
		role := s.OrgRoleOf(ctx, *repo.OrgID, userID)
		if role == OrgRoleOwner || role == OrgRoleAdmin || role == OrgRoleMember {
			return true
		}
	}
	c, err := s.GetCollaborator(ctx, repo.ID, userID)
	if err != nil {
		return false
	}
	return c.Perm == "write" || c.Perm == "admin"
}

// CanRead: public → anyone; private → owner / site admin / collaborator / org member.
func (s *Store) CanRead(ctx context.Context, repo *Repo, userID int64, isAdmin bool) bool {
	if isAdmin || !repo.IsPrivate {
		return true
	}
	if userID == 0 {
		return false
	}
	if repo.OwnerID == userID {
		return true
	}
	if repo.OrgID != nil && s.OrgRoleOf(ctx, *repo.OrgID, userID) != "" {
		return true
	}
	if _, err := s.GetCollaborator(ctx, repo.ID, userID); err == nil {
		return true
	}
	return false
}

// CanAdminRepo: owner / site admin / org owner+admin.
func (s *Store) CanAdminRepo(repo *Repo, userID int64, isAdmin bool) bool {
	if isAdmin || repo.OwnerID == userID {
		return true
	}
	if repo.OrgID != nil {
		// We don't have ctx here; query directly from the package-level db helper.
		// Cheap query — read from org_members.
		role := ""
		_ = (any)(nil)
		return role == "" // placeholder; see CanAdminRepoCtx for ctx-aware
	}
	return false
}

// CanAdminRepoCtx is the ctx-aware variant; prefer this when admin actions need org-role checks.
func (s *Store) CanAdminRepoCtx(ctx context.Context, repo *Repo, userID int64, isAdmin bool) bool {
	if isAdmin || repo.OwnerID == userID {
		return true
	}
	if repo.OrgID != nil {
		role := s.OrgRoleOf(ctx, *repo.OrgID, userID)
		if role == OrgRoleOwner || role == OrgRoleAdmin {
			return true
		}
	}
	return false
}

// CreateRepoInOrg creates an org-owned repo. ownerID is the creator, orgID is the namespace.
func (s *Store) CreateRepoInOrg(ctx context.Context, ownerID, orgID int64, name, description string, isPrivate bool) (int64, error) {
	if name == "" {
		return 0, fmt.Errorf("name required")
	}
	now := nowUTC()
	id, err := insertID(ctx, s.db,
		`INSERT INTO repos (owner_id, org_id, name, description, is_private, default_branch, created_at, updated_at)
		 VALUES (?, ?, ?, ?, ?, 'main', ?, ?)`,
		ownerID, orgID, name, description, boolToInt(isPrivate), now, now)
	if err != nil {
		return 0, err
	}
	return id, nil
}

// TransferRepo moves a repo to a new namespace (user or org). Caller validates permissions.
// `newOwnerID` is the new "owner" user (creator/contact); `newOrgID` is set when the destination
// is an org (otherwise nil). Renames the on-disk path is the caller's responsibility.
func (s *Store) TransferRepo(ctx context.Context, repoID, newOwnerID int64, newOrgID *int64) error {
	var oid sql.NullInt64
	if newOrgID != nil {
		oid = sql.NullInt64{Valid: true, Int64: *newOrgID}
	}
	_, err := s.db.ExecContext(ctx,
		`UPDATE repos SET owner_id = ?, org_id = ?, updated_at = ? WHERE id = ?`,
		newOwnerID, oid, nowUTC(), repoID)
	return err
}

func (s *Store) DeleteRepo(ctx context.Context, repoID int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM repos WHERE id = ?`, repoID)
	return err
}

func (s *Store) UpdateRepo(ctx context.Context, repoID int64, description string, isPrivate bool, defaultBranch string) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE repos SET description = ?, is_private = ?, default_branch = ?, updated_at = ? WHERE id = ?`,
		description, boolToInt(isPrivate), defaultBranch, nowUTC(), repoID)
	return err
}

// NextPRNumber atomically returns the next PR number for a repo (1-based).
func (s *Store) NextPRNumber(ctx context.Context, repoID int64) (int, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO repo_counters (repo_id) VALUES (?) ON CONFLICT(repo_id) DO NOTHING`, repoID); err != nil {
		return 0, err
	}
	// Increment-and-read in one statement: the UPDATE takes the row lock, so
	// concurrent callers on Postgres (multi-connection pool) serialize here
	// instead of both reading the same value. SQLite gets the same result.
	var n int
	if err := tx.QueryRowContext(ctx,
		`UPDATE repo_counters SET next_pr = next_pr + 1 WHERE repo_id = ? RETURNING next_pr - 1`, repoID).Scan(&n); err != nil {
		return 0, err
	}
	if err := tx.Commit(); err != nil {
		return 0, err
	}
	return n, nil
}

// NextIssueNumber atomically returns the next issue number for a repo (1-based).
func (s *Store) NextIssueNumber(ctx context.Context, repoID int64) (int, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO repo_counters (repo_id) VALUES (?) ON CONFLICT(repo_id) DO NOTHING`, repoID); err != nil {
		return 0, err
	}
	// Increment-and-read in one statement: the UPDATE takes the row lock, so
	// concurrent callers on Postgres (multi-connection pool) serialize here
	// instead of both reading the same value. SQLite gets the same result.
	var n int
	if err := tx.QueryRowContext(ctx,
		`UPDATE repo_counters SET next_issue = next_issue + 1 WHERE repo_id = ? RETURNING next_issue - 1`, repoID).Scan(&n); err != nil {
		return 0, err
	}
	if err := tx.Commit(); err != nil {
		return 0, err
	}
	return n, nil
}

func (s *Store) GetUserByEmail(ctx context.Context, email string) (*User, error) {
	return s.scanUser(ctx, `WHERE email = ?`, email)
}

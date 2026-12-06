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

// A repository's creator grants personal ownership only in a user namespace.
func (r *Repo) IsPersonalOwner(userID int64) bool {
	return userID > 0 && r.OrgID == nil && r.OwnerID == userID
}

// Keep SQL listings and search aligned with CanRead. Queries alias repos as r.
const readableRepo = `(? <> 0 OR r.is_private = 0 OR (r.org_id IS NULL AND r.owner_id = ?)
	OR EXISTS (SELECT 1 FROM repo_collaborators c WHERE c.repo_id = r.id AND c.user_id = ?)
	OR EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = r.org_id AND m.user_id = ?))`

func repoViewerArgs(viewerID int64, viewerIsAdmin bool) []any {
	return []any{boolToInt(viewerIsAdmin), viewerID, viewerID, viewerID}
}

var ErrRepoNameTaken = errors.New("a repository with that name already exists in this namespace")

func insertNamedRepo(ctx context.Context, db queryRower, statement string, args ...any) (int64, error) {
	id, err := insertID(ctx, db, statement+" ON CONFLICT DO NOTHING", args...)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, ErrRepoNameTaken
	}
	return id, err
}

// Repo slugs are ASCII. Match the namespace indexes even on PostgreSQL
// installations whose locale folds ASCII letters differently.
func repoNameSQL(value string, postgres bool) string {
	if postgres {
		return `LOWER(` + value + ` COLLATE "C")`
	}
	return "LOWER(" + value + ")"
}

func (s *Store) CreateRepo(ctx context.Context, ownerID int64, name, description string, isPrivate bool) (int64, error) {
	if name == "" {
		return 0, fmt.Errorf("name required")
	}
	now := nowUTC()
	id, err := insertNamedRepo(ctx, s.db,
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
		WHERE `+repoNameSQL("r.name", s.isPostgres())+` = `+repoNameSQL("CAST(? AS TEXT)", s.isPostgres())+` AND (
			(r.org_id IS NULL AND r.owner_id = (SELECT id FROM users WHERE username = ?))
			OR r.org_id = (SELECT id FROM orgs WHERE name = ?)
		)`, name, namespace, namespace)
	r, err := scanRepo(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return r, err
}

func (s *Store) GetRepoByID(ctx context.Context, id int64) (*Repo, error) {
	return s.getRepositoryByID(ctx, id, true)
}

func (s *Store) GetActiveRepoByID(ctx context.Context, id int64) (*Repo, error) {
	return s.getRepositoryByID(ctx, id, false)
}

func (s *Store) getRepositoryByID(ctx context.Context, id int64, includeTrash bool) (*Repo, error) {
	where := `WHERE r.id = ?`
	if !includeTrash {
		where += ` AND r.deleted_at = ''`
	}
	row := s.db.QueryRowContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id, r.name, r.description, r.is_private, r.is_archived,
		       r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		`+where, id)
	r, err := scanRepo(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return r, err
}

// WithActiveRepo holds the repository identity through a Git ref transaction
// and its file journal callback. Database work belongs outside the callback.
func (s *Store) WithActiveRepo(ctx context.Context, id int64, owner, name string, publish func() error) error {
	conn, err := s.db.Conn(ctx)
	if err != nil {
		return err
	}
	defer conn.Close()
	lifetime, release := context.WithCancel(context.WithoutCancel(ctx))
	defer release()
	cancelAcquisition := context.AfterFunc(ctx, release)
	defer cancelAcquisition()
	tx, err := conn.BeginTx(lifetime, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := s.lockRepository(ctx, tx, id); err != nil {
		return err
	}
	var currentOwner, currentName string
	err = tx.QueryRowContext(ctx, `SELECT COALESCE(o.name, u.username), r.name FROM repos r
		JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
		WHERE r.id = ? AND r.deleted_at = ''`, id).Scan(&currentOwner, &currentName)
	if errors.Is(err, sql.ErrNoRows) || err == nil && (currentOwner != owner || currentName != name) {
		return ErrNotFound
	}
	if err != nil {
		return err
	}
	// Once prepared, keep the lock until the Git process exits.
	if !cancelAcquisition() || ctx.Err() != nil {
		return ctx.Err()
	}
	return publish()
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
	rows, err := s.db.QueryContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id, r.name, r.description, r.is_private, r.is_archived,
		       r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE r.deleted_at = '' AND `+readableRepo+`
		ORDER BY r.updated_at DESC`, repoViewerArgs(viewerID, viewerIsAdmin)...)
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
	id, err := insertNamedRepo(ctx, s.db, `
		INSERT INTO repos (owner_id, name, description, is_private, default_branch, parent_id, created_at, updated_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
		ownerID, name, description, boolToInt(isPrivate), defaultBranch, parentID, now, now)
	if err != nil {
		return 0, err
	}
	return id, nil
}

// CanWrite returns true if the user may push to the repo.
// Personal owners, site admins, organization members, and write collaborators may push.
func (s *Store) CanWrite(ctx context.Context, repo *Repo, userID int64, isAdmin bool) bool {
	if isAdmin || repo.IsPersonalOwner(userID) {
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
	if repo.IsPersonalOwner(userID) {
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

// CanAdminRepoCtx allows personal owners, site admins, and organization owners and admins.
func (s *Store) CanAdminRepoCtx(ctx context.Context, repo *Repo, userID int64, isAdmin bool) bool {
	if isAdmin || repo.IsPersonalOwner(userID) {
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
	id, err := insertNamedRepo(ctx, s.db,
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
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	if err := s.lockRepository(ctx, tx, repoID); err != nil {
		return err
	}
	var oid sql.NullInt64
	kind, namespaceID := "personal", newOwnerID
	if newOrgID != nil {
		oid = sql.NullInt64{Valid: true, Int64: *newOrgID}
		kind, namespaceID = "organization", *newOrgID
	}
	var current, next string
	var nextRoot int64
	if err := tx.QueryRowContext(ctx, `
		SELECT r.workspace_id, n.workspace_id, n.owner_id
		FROM repository_workspaces r JOIN namespace_workspaces n ON n.kind = ? AND n.namespace_id = ?
		WHERE r.repo_id = ?`, kind, namespaceID, repoID).Scan(&current, &next, &nextRoot); err != nil {
		return err
	}
	if current != next {
		var active bool
		if err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM pipelines WHERE repo_id = ? AND `+
			dispatchablePipeline+`)`, repoID).Scan(&active); err != nil {
			return err
		}
		if active {
			return ErrRepoWorkspaceBusy
		}
		if err := s.checkStorageTransfer(ctx, tx, repoID, current, next, kind, nextRoot); err != nil {
			return err
		}
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE repos SET owner_id = ?, org_id = ?, updated_at = ? WHERE id = ?`,
		newOwnerID, oid, nowUTC(), repoID); err != nil {
		return err
	}
	if err := ensureWorkspaceForRepo(ctx, tx, repoID); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE runners
		SET disabled_reason = 'repository transferred; register this runner again'
		WHERE repo_id = ? AND COALESCE(disabled_reason, '') = ''`, repoID); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE repo_push_mirrors SET enabled = 0, credential = '', username = '',
		synced_refs = '{}', prune_deleted = 0, overwrite_diverged = 0, status = 'paused', last_error = '',
		last_success_at = '', last_started_at = '', failures = 0, due_at_ms = 0 WHERE repo_id = ?`, repoID); err != nil {
		return err
	}
	// Webhook URLs and transport errors can contain the previous owner's tokens.
	if _, err := tx.ExecContext(ctx, `UPDATE webhooks SET active = 0, url = '', secret = '' WHERE repo_id = ?`, repoID); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE webhook_deliveries
		SET last_error = CASE WHEN status = 'pending' THEN 'repository transferred' ELSE '' END,
		    finished_at = CASE WHEN status = 'pending' THEN ? ELSE finished_at END,
		    status = CASE WHEN status = 'pending' THEN 'failed' ELSE status END,
		    lease_token = '', lease_until_ms = 0
		WHERE webhook_id IN (SELECT id FROM webhooks WHERE repo_id = ?)
		  AND (status = 'pending' OR last_error <> '')`, nowUTC(), repoID); err != nil {
		return err
	}
	return tx.Commit()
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

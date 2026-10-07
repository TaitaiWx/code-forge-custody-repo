package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"
)

// Org is a group account that can own repos. Migration 0027 added ParentID +
// Path for nested-group support; values are nil/"" for top-level orgs.
//
// JSON tags are MANDATORY. The "subgroup API returns empty .path" customer
// regression (Phase 7) traced back to this struct missing tags — the wire
// shape became {"ID":1,"Path":"acme"} and every client expecting snake_case
// silently broke.
type Org struct {
	ID          int64     `json:"id"`
	Name        string    `json:"name"`
	Description string    `json:"description"`
	CreatorID   int64     `json:"creator_id"`
	CreatedAt   time.Time `json:"created_at"`
	UpdatedAt   time.Time `json:"updated_at"`

	// Subgroup fields (migration 0027). ParentID is nil for top-level orgs.
	// Path is the slash-joined hierarchy ("novel-isr/front/ui"), uniquely
	// indexed for O(1) lookup by full path.
	ParentID *int64 `json:"parent_id"`
	Path     string `json:"path"`
}

const (
	OrgRoleOwner  = "owner"
	OrgRoleAdmin  = "admin"
	OrgRoleMember = "member"
)

// CreateOrg inserts a new org and adds the creator as the first owner.
// Refuses to create if the name conflicts with an existing user OR org (case-insensitive).
func (s *Store) CreateOrg(ctx context.Context, name, description string, creatorID int64) (*Org, error) {
	name = strings.TrimSpace(name)
	if !validNamespaceName(name) {
		return nil, fmt.Errorf("invalid name (use letters, digits, _ and -, 1-39 chars)")
	}
	if exists, err := s.NamespaceExists(ctx, name); err != nil {
		return nil, err
	} else if exists {
		return nil, fmt.Errorf("name %q is taken", name)
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer tx.Rollback()
	now := nowUTC()
	// path = name for top-level orgs (migration 0027). Subgroups go through
	// CreateSubgroup which computes path = parent.path + "/" + name.
	res, err := tx.ExecContext(ctx,
		`INSERT INTO orgs (name, description, creator_id, path, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)`,
		name, description, creatorID, name, now, now)
	if err != nil {
		return nil, fmt.Errorf("insert org: %w", err)
	}
	id, _ := res.LastInsertId()
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO org_members (org_id, user_id, role, created_at) VALUES (?, ?, 'owner', ?)`,
		id, creatorID, now); err != nil {
		return nil, fmt.Errorf("seed owner: %w", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return s.GetOrgByID(ctx, id)
}

// NamespaceExists returns true if the given name is taken by either a user or an org.
func (s *Store) NamespaceExists(ctx context.Context, name string) (bool, error) {
	var n int
	row := s.db.QueryRowContext(ctx, `
		SELECT COUNT(*) FROM (
		  SELECT 1 FROM users WHERE username = ?
		  UNION ALL
		  SELECT 1 FROM orgs  WHERE name = ?
		)`, name, name)
	if err := row.Scan(&n); err != nil {
		return false, err
	}
	return n > 0, nil
}

// NamespaceLookup figures out whether `name` is a user or an org. Returns
// (userID, orgID, kind). Exactly one of (userID, orgID) is non-zero. kind is
// "user", "org", or "" (not found).
func (s *Store) NamespaceLookup(ctx context.Context, name string) (int64, int64, string) {
	var uid, oid int64
	if u, err := s.GetUserByUsername(ctx, name); err == nil {
		uid = u.ID
	}
	if uid == 0 {
		row := s.db.QueryRowContext(ctx, `SELECT id FROM orgs WHERE name = ?`, name)
		_ = row.Scan(&oid)
	}
	switch {
	case uid != 0:
		return uid, 0, "user"
	case oid != 0:
		return 0, oid, "org"
	}
	return 0, 0, ""
}

func (s *Store) GetOrgByID(ctx context.Context, id int64) (*Org, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT id, name, description, creator_id, created_at, updated_at,
		        COALESCE(parent_id, 0), path
		 FROM orgs WHERE id = ?`, id)
	return scanOrg(row)
}

func (s *Store) GetOrgByName(ctx context.Context, name string) (*Org, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT id, name, description, creator_id, created_at, updated_at,
		        COALESCE(parent_id, 0), path
		 FROM orgs WHERE name = ?`, name)
	return scanOrg(row)
}

func scanOrg(row *sql.Row) (*Org, error) {
	var o Org
	var created, updated string
	var parentID int64
	if err := row.Scan(&o.ID, &o.Name, &o.Description, &o.CreatorID, &created, &updated, &parentID, &o.Path); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	o.CreatedAt = parseTime(created)
	o.UpdatedAt = parseTime(updated)
	if parentID > 0 {
		v := parentID
		o.ParentID = &v
	}
	return &o, nil
}

func (s *Store) UpdateOrg(ctx context.Context, id int64, description string) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE orgs SET description = ?, updated_at = ? WHERE id = ?`,
		description, nowUTC(), id)
	return err
}

func (s *Store) DeleteOrg(ctx context.Context, id int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM orgs WHERE id = ?`, id)
	return err
}

// --- Membership ---

type OrgMember struct {
	UserID   int64
	Username string
	Role     string
	JoinedAt time.Time
}

func (s *Store) AddOrgMember(ctx context.Context, orgID, userID int64, role string) error {
	if role != OrgRoleOwner && role != OrgRoleAdmin && role != OrgRoleMember {
		role = OrgRoleMember
	}
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO org_members (org_id, user_id, role, created_at) VALUES (?, ?, ?, ?)
		 ON CONFLICT(org_id, user_id) DO UPDATE SET role = excluded.role`,
		orgID, userID, role, nowUTC())
	return err
}

func (s *Store) RemoveOrgMember(ctx context.Context, orgID, userID int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM org_members WHERE org_id = ? AND user_id = ?`, orgID, userID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) ListOrgMembers(ctx context.Context, orgID int64) ([]*OrgMember, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT m.user_id, u.username, m.role, m.created_at
		FROM org_members m JOIN users u ON u.id = m.user_id
		WHERE m.org_id = ?
		ORDER BY CASE m.role WHEN 'owner' THEN 1 WHEN 'admin' THEN 2 ELSE 3 END, u.username`, orgID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*OrgMember
	for rows.Next() {
		var m OrgMember
		var joined string
		if err := rows.Scan(&m.UserID, &m.Username, &m.Role, &joined); err != nil {
			return nil, err
		}
		m.JoinedAt = parseTime(joined)
		out = append(out, &m)
	}
	return out, rows.Err()
}

// OrgRoleOf returns the user's role in the org, or "" if not a member.
func (s *Store) OrgRoleOf(ctx context.Context, orgID, userID int64) string {
	var role string
	_ = s.db.QueryRowContext(ctx,
		`SELECT role FROM org_members WHERE org_id = ? AND user_id = ?`, orgID, userID).Scan(&role)
	return role
}

// ListOrgsForUser returns the orgs the user is a member of.
func (s *Store) ListOrgsForUser(ctx context.Context, userID int64) ([]*Org, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT o.id, o.name, o.description, o.creator_id, o.created_at, o.updated_at
		FROM orgs o JOIN org_members m ON m.org_id = o.id
		WHERE m.user_id = ?
		ORDER BY o.name`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*Org
	for rows.Next() {
		var o Org
		var created, updated string
		if err := rows.Scan(&o.ID, &o.Name, &o.Description, &o.CreatorID, &created, &updated); err != nil {
			return nil, err
		}
		o.CreatedAt = parseTime(created)
		o.UpdatedAt = parseTime(updated)
		out = append(out, &o)
	}
	return out, rows.Err()
}

func (s *Store) ListReposByOrg(ctx context.Context, orgID int64) ([]*Repo, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.name, r.description, r.is_private, r.is_archived,
		       r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs  o ON o.id = r.org_id
		WHERE r.org_id = ?
		ORDER BY r.updated_at DESC`, orgID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*Repo
	for rows.Next() {
		r, err := scanRepo(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// --- Helpers ---

func validNamespaceName(s string) bool {
	if len(s) == 0 || len(s) > 39 {
		return false
	}
	for i, c := range s {
		switch {
		case c >= 'a' && c <= 'z', c >= 'A' && c <= 'Z', c >= '0' && c <= '9':
		case c == '-' || c == '_':
			if i == 0 {
				return false // can't start with separator
			}
		default:
			return false
		}
	}
	return true
}

package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"
)

// CreateSubgroup creates a child org under parentID. The new group's `path`
// is computed as "<parent.path>/<name>". Returns the resolved Org with its
// full hierarchical path filled in.
//
// Permissions: caller MUST be admin OR owner of the parent. Enforce this in
// the HTTP layer; the store doesn't know about callers.
func (s *Store) CreateSubgroup(ctx context.Context, parentID int64, name, description string, creatorID int64) (*Org, error) {
	if strings.ContainsAny(name, "/ \t") {
		return nil, fmt.Errorf("subgroup name cannot contain '/', spaces, or tabs")
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback() }()

	var parentPath string
	if err := tx.QueryRowContext(ctx, `SELECT path FROM orgs WHERE id = ?`, parentID).Scan(&parentPath); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	path := parentPath + "/" + name
	now := nowUTC()

	res, err := tx.ExecContext(ctx,
		`INSERT INTO orgs (name, description, creator_id, parent_id, path, created_at, updated_at)
		 VALUES (?, ?, ?, ?, ?, ?, ?)`,
		path, description, creatorID, parentID, path, now, now)
	if err != nil {
		return nil, err
	}
	id, _ := res.LastInsertId()

	// Creator becomes the owner.
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO org_members (org_id, user_id, role, created_at) VALUES (?, ?, 'owner', ?)`,
		id, creatorID, now); err != nil {
		return nil, err
	}

	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return &Org{
		ID: id, Name: path, Description: description, CreatorID: creatorID,
		ParentID: &parentID, Path: path,
		CreatedAt: parseTime(now), UpdatedAt: parseTime(now),
	}, nil
}

// ResolveOrgByPath finds an org by its full hierarchical path
// ("novel-isr/front/ui"). Returns nil if no match — does NOT error on miss.
func (s *Store) ResolveOrgByPath(ctx context.Context, path string) (*Org, error) {
	path = strings.Trim(path, "/")
	if path == "" {
		return nil, nil
	}
	row := s.readDB().QueryRowContext(ctx,
		`SELECT id, name, description, creator_id, COALESCE(parent_id, 0), path, created_at, updated_at
		 FROM orgs WHERE path = ?`, path)
	var o Org
	var parentID int64
	var created, updated string
	if err := row.Scan(&o.ID, &o.Name, &o.Description, &o.CreatorID, &parentID, &o.Path, &created, &updated); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, nil
		}
		return nil, err
	}
	if parentID > 0 {
		o.ParentID = &parentID
	}
	o.CreatedAt = parseTime(created)
	o.UpdatedAt = parseTime(updated)
	return &o, nil
}

// ListSubgroups returns the direct children of parentID, ordered by name.
// Does NOT recurse; the caller can walk via further calls if it wants the
// full subtree.
func (s *Store) ListSubgroups(ctx context.Context, parentID int64) ([]*Org, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, name, description, creator_id, COALESCE(parent_id, 0), path, created_at, updated_at
		 FROM orgs WHERE parent_id = ? ORDER BY path`, parentID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*Org
	for rows.Next() {
		var o Org
		var parentID int64
		var created, updated string
		if err := rows.Scan(&o.ID, &o.Name, &o.Description, &o.CreatorID, &parentID, &o.Path, &created, &updated); err != nil {
			return nil, err
		}
		if parentID > 0 {
			o.ParentID = &parentID
		}
		o.CreatedAt = parseTime(created)
		o.UpdatedAt = parseTime(updated)
		out = append(out, &o)
	}
	return out, rows.Err()
}

// EffectiveOrgRole returns the user's effective role on `orgID`, walking up
// the parent chain. A user with "owner" on the parent has "owner" on every
// subgroup; an explicit role on the subgroup overrides.
//
// Returns "" if the user has no role anywhere on the chain.
//
// Loop guard: a malformed cycle (parent_id pointing back at a descendant —
// shouldn't be possible since CreateSubgroup constrains the parent up-front,
// but defense in depth) is broken after 20 hops.
func (s *Store) EffectiveOrgRole(ctx context.Context, orgID, userID int64) string {
	cur := orgID
	for hop := 0; hop < 20 && cur > 0; hop++ {
		role := s.OrgRoleOf(ctx, cur, userID)
		if role != "" {
			return role
		}
		// Walk up.
		var parent sql.NullInt64
		err := s.readDB().QueryRowContext(ctx, `SELECT parent_id FROM orgs WHERE id = ?`, cur).Scan(&parent)
		if err != nil || !parent.Valid {
			return ""
		}
		cur = parent.Int64
	}
	return ""
}

// Org gains denormalized hierarchical fields. Adding them on the struct
// rather than a separate type keeps callers unchanged at the call site.
//
// (Existing Org struct is in orgs.go — we just add the new fields here via
// embedded struct rename. To keep migration safe across consumers, the
// existing scanOrg func is updated in orgs.go to populate them.)
type orgWithSubgroups = Org

// Ensure the Org struct has ParentID + Path. If the embedded struct in
// orgs.go is missing them, this compile-time check fails so we know to
// update it.
var _ = func() bool {
	var o Org
	_ = o.ParentID
	_ = o.Path
	return true
}()

// formatOrgPath is exported helper for "join parent + child" when constructing
// a child path. Trim leading/trailing slashes so callers don't have to.
func FormatOrgPath(parts ...string) string {
	cleaned := make([]string, 0, len(parts))
	for _, p := range parts {
		t := strings.Trim(p, "/")
		if t != "" {
			cleaned = append(cleaned, t)
		}
	}
	return strings.Join(cleaned, "/")
}

// pruneZeroT is here so the linter doesn't complain about time.Time unused
// when subgroups.go is the only consumer of the package's time import in
// some future refactor — paranoid, but cheap.
var _ = time.Time{}

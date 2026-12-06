package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"strings"
	"time"
)

// =============================================================================
// Repo topics
// =============================================================================

// SetRepoTopics replaces the topic set for a repo. Topics are lowercased and
// trimmed; empty strings drop. Caps at 20 to keep things sane.
func (s *Store) SetRepoTopics(ctx context.Context, repoID int64, topics []string) error {
	clean := make(map[string]struct{}, len(topics))
	for _, t := range topics {
		t = strings.ToLower(strings.TrimSpace(t))
		if t == "" {
			continue
		}
		// Allow letters, digits, dash, dot. Strip everything else.
		var b strings.Builder
		for _, r := range t {
			if (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') || r == '-' || r == '.' {
				b.WriteRune(r)
			}
		}
		t = b.String()
		if t == "" || len(t) > 50 {
			continue
		}
		clean[t] = struct{}{}
		if len(clean) >= 20 {
			break
		}
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `DELETE FROM repo_topics WHERE repo_id = ?`, repoID); err != nil {
		return err
	}
	for t := range clean {
		if _, err := tx.ExecContext(ctx, `INSERT INTO repo_topics (repo_id, topic) VALUES (?, ?)`, repoID, t); err != nil {
			return err
		}
	}
	return tx.Commit()
}

func (s *Store) ListRepoTopics(ctx context.Context, repoID int64) ([]string, error) {
	rows, err := s.readDB().QueryContext(ctx, `SELECT topic FROM repo_topics WHERE repo_id = ? ORDER BY topic`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var t string
		if err := rows.Scan(&t); err != nil {
			return nil, err
		}
		out = append(out, t)
	}
	return out, rows.Err()
}

// ListReposByTopic returns public repos tagged with the given topic, newest first.
func (s *Store) ListReposByTopic(ctx context.Context, topic string, limit int) ([]*Repo, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username), r.org_id, r.name, r.description,
		       r.is_private, r.is_archived, r.wiki_enabled, r.parent_id, r.default_branch,
		       r.created_at, r.updated_at
		FROM repo_topics t
		JOIN repos r ON r.id = t.repo_id
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE t.topic = ? AND r.is_private = 0
		ORDER BY r.updated_at DESC
		LIMIT ?`, strings.ToLower(strings.TrimSpace(topic)), limit)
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

// PopularTopics returns the most-used topics across public repos.
func (s *Store) PopularTopics(ctx context.Context, limit int) ([]TopicCount, error) {
	if limit <= 0 || limit > 200 {
		limit = 30
	}
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT t.topic, COUNT(*) AS n
		FROM repo_topics t
		JOIN repos r ON r.id = t.repo_id
		WHERE r.is_private = 0
		GROUP BY t.topic
		ORDER BY n DESC, t.topic
		LIMIT ?`, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []TopicCount{}
	for rows.Next() {
		var tc TopicCount
		if err := rows.Scan(&tc.Topic, &tc.Count); err != nil {
			return nil, err
		}
		out = append(out, tc)
	}
	return out, rows.Err()
}

type TopicCount struct {
	Topic string `json:"topic"`
	Count int    `json:"count"`
}

// =============================================================================
// License
// =============================================================================

// SetRepoLicense records the detected SPDX id + path. Empty spdx clears it.
func (s *Store) SetRepoLicense(ctx context.Context, repoID int64, spdx, path string) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE repos SET license_spdx = ?, license_path = ? WHERE id = ?`,
		spdx, path, repoID)
	return err
}

func (s *Store) GetRepoLicense(ctx context.Context, repoID int64) (string, string, error) {
	var spdx, path string
	err := s.readDB().QueryRowContext(ctx,
		`SELECT license_spdx, license_path FROM repos WHERE id = ?`, repoID).Scan(&spdx, &path)
	if errors.Is(err, sql.ErrNoRows) {
		return "", "", ErrNotFound
	}
	return spdx, path, err
}

// =============================================================================
// Contributors (cached aggregate from git log)
// =============================================================================

type Contributor struct {
	Email    string    `json:"email"`
	Name     string    `json:"name"`
	UserID   int64     `json:"user_id,omitempty"`
	Login    string    `json:"login,omitempty"`
	Commits  int       `json:"commits"`
	LastSeen time.Time `json:"last_seen"`
}

// ReplaceContributors swaps the cached contributor table for a repo. Linker
// tries to map email → user; falls back to name-only display.
func (s *Store) ReplaceContributors(ctx context.Context, repoID int64, list []Contributor) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `DELETE FROM repo_contributors WHERE repo_id = ?`, repoID); err != nil {
		return err
	}
	for _, c := range list {
		var uid sql.NullInt64
		if c.UserID > 0 {
			uid.Int64 = c.UserID
			uid.Valid = true
		} else {
			// Best-effort email match
			var u int64
			if err := tx.QueryRowContext(ctx, `SELECT id FROM users WHERE email = ?`, c.Email).Scan(&u); err == nil {
				uid.Int64 = u
				uid.Valid = true
			}
		}
		if _, err := tx.ExecContext(ctx,
			`INSERT INTO repo_contributors (repo_id, email, name, user_id, commits, last_seen)
			 VALUES (?, ?, ?, ?, ?, ?)`,
			repoID, c.Email, c.Name, uid, c.Commits, c.LastSeen.UTC().Format(time.RFC3339)); err != nil {
			return err
		}
	}
	return tx.Commit()
}

func (s *Store) ListContributors(ctx context.Context, repoID int64, limit int) ([]Contributor, error) {
	if limit <= 0 || limit > 500 {
		limit = 100
	}
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT c.email, c.name, COALESCE(c.user_id, 0), COALESCE(u.username, ''),
		       c.commits, c.last_seen
		FROM repo_contributors c
		LEFT JOIN users u ON u.id = c.user_id
		WHERE c.repo_id = ?
		ORDER BY c.commits DESC
		LIMIT ?`, repoID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Contributor{}
	for rows.Next() {
		var c Contributor
		var ts string
		if err := rows.Scan(&c.Email, &c.Name, &c.UserID, &c.Login, &c.Commits, &ts); err != nil {
			return nil, err
		}
		c.LastSeen, _ = time.Parse(time.RFC3339, ts)
		out = append(out, c)
	}
	return out, rows.Err()
}

// =============================================================================
// Audit log
// =============================================================================

type AuditEvent struct {
	ID         int64     `json:"id"`
	TS         time.Time `json:"ts"`
	ActorID    int64     `json:"actor_id"`
	ActorName  string    `json:"actor_name"`
	Action     string    `json:"action"`
	TargetType string    `json:"target_type"`
	TargetID   int64     `json:"target_id"`
	TargetName string    `json:"target_name"`
	IP         string    `json:"ip"`
	UserAgent  string    `json:"user_agent"`
	Detail     string    `json:"detail"`
}

// RecordAudit appends one event. Best-effort — never returns an error to the caller.
func (s *Store) RecordAudit(ctx context.Context, ev AuditEvent) {
	_, _ = insertAuditEvent(ctx, s.db, ev)
}

func insertAuditEvent(ctx context.Context, q queryRower, ev AuditEvent) (int64, error) {
	if ev.TS.IsZero() {
		ev.TS = time.Now().UTC()
	}
	var actor sql.NullInt64
	if ev.ActorID > 0 {
		actor.Int64 = ev.ActorID
		actor.Valid = true
	}
	return insertID(ctx, q,
		`INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
		 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
		ev.TS.UTC().Format(time.RFC3339Nano), actor, ev.ActorName, ev.Action,
		ev.TargetType, ev.TargetID, ev.TargetName, ev.IP, ev.UserAgent, ev.Detail)
}

type AuditFilter struct {
	Action     string
	ActorID    int64
	TargetType string
	TargetID   int64
	Since      time.Time
	Until      time.Time
	Limit      int
	Cursor     int64 // last seen id, exclusive
}

func (s *Store) ListAuditEvents(ctx context.Context, f AuditFilter) ([]AuditEvent, error) {
	if f.Limit <= 0 || f.Limit > 500 {
		f.Limit = 100
	}
	q := `SELECT id, ts, COALESCE(actor_id, 0), actor_name, action, target_type, target_id, target_name, ip, user_agent, detail
	      FROM audit_events WHERE 1=1`
	args := []any{}
	if f.Action != "" {
		q += ` AND action = ?`
		args = append(args, f.Action)
	}
	if f.ActorID > 0 {
		q += ` AND actor_id = ?`
		args = append(args, f.ActorID)
	}
	if f.TargetType != "" {
		q += ` AND target_type = ?`
		args = append(args, f.TargetType)
	}
	if f.TargetID > 0 {
		q += ` AND target_id = ?`
		args = append(args, f.TargetID)
	}
	if !f.Since.IsZero() {
		second, exact := auditTimeBounds(f.Since)
		q += ` AND ts >= ? AND rtrim(ts, 'Z') >= ?`
		args = append(args, second, exact)
	}
	if !f.Until.IsZero() {
		second, exact := auditTimeBounds(f.Until)
		q += ` AND ts < ? AND rtrim(ts, 'Z') < ?`
		args = append(args, second+"ZZ", exact)
	}
	if f.Cursor > 0 {
		q += ` AND id < ?`
		args = append(args, f.Cursor)
	}
	q += ` ORDER BY id DESC LIMIT ?`
	args = append(args, f.Limit)
	rows, err := s.readDB().QueryContext(ctx, q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []AuditEvent{}
	for rows.Next() {
		var ev AuditEvent
		var ts string
		if err := rows.Scan(&ev.ID, &ts, &ev.ActorID, &ev.ActorName, &ev.Action,
			&ev.TargetType, &ev.TargetID, &ev.TargetName, &ev.IP, &ev.UserAgent, &ev.Detail); err != nil {
			return nil, err
		}
		ev.TS, _ = time.Parse(time.RFC3339Nano, ts)
		out = append(out, ev)
	}
	return out, rows.Err()
}

// Compare UTC timestamps without the suffix so seconds and fractional seconds
// sort in time order. The whole-second prefix also bounds the indexed scan.
func auditTimeBounds(t time.Time) (second string, exact string) {
	exact = strings.TrimSuffix(t.UTC().Format(time.RFC3339Nano), "Z")
	return exact[:len("2006-01-02T15:04:05")], exact
}

// PruneAudit deletes events older than `olderThan`.
func (s *Store) PruneAudit(ctx context.Context, olderThan time.Time) (int64, error) {
	second, exact := auditTimeBounds(olderThan)
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM audit_events WHERE ts < ? AND rtrim(ts, 'Z') < ?`, second+"ZZ", exact)
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}

// =============================================================================
// Global activity timeline (already have per-repo + per-user, this is the join)
// =============================================================================

type GlobalActivityRow struct {
	ID         int64     `json:"id"`
	RepoID     int64     `json:"repo_id"`
	RepoOwner  string    `json:"repo_owner"`
	RepoName   string    `json:"repo_name"`
	ActorID    int64     `json:"actor_id"`
	ActorLogin string    `json:"actor_login"`
	Action     string    `json:"action"`
	Detail     string    `json:"detail"`
	CreatedAt  time.Time `json:"created_at"`
}

// ListGlobalActivity returns the most recent activity entries across all
// public repos. Used to render /explore?tab=activity.
func (s *Store) ListGlobalActivity(ctx context.Context, limit int) ([]GlobalActivityRow, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT a.id, a.repo_id, COALESCE(o.name, u.username), r.name,
		       COALESCE(a.actor_id, 0), COALESCE(au.username, ''),
		       a.kind, COALESCE(a.payload, ''), a.created_at
		FROM activity_log a
		JOIN repos r ON r.id = a.repo_id
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o  ON o.id = r.org_id
		LEFT JOIN users au ON au.id = a.actor_id
		WHERE r.is_private = 0
		ORDER BY a.id DESC
		LIMIT ?`, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []GlobalActivityRow{}
	for rows.Next() {
		var g GlobalActivityRow
		var ts string
		if err := rows.Scan(&g.ID, &g.RepoID, &g.RepoOwner, &g.RepoName,
			&g.ActorID, &g.ActorLogin, &g.Action, &g.Detail, &ts); err != nil {
			return nil, err
		}
		g.CreatedAt, _ = time.Parse(time.RFC3339Nano, ts)
		out = append(out, g)
	}
	return out, rows.Err()
}

// =============================================================================
// Cross-fork PR support
// =============================================================================

// ListForksOfRepo returns repos whose parent_id is the given repo. Used by the
// "compare across forks" UI to enumerate PR sources.
func (s *Store) ListForksOfRepo(ctx context.Context, parentID int64) ([]*Repo, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username), r.org_id, r.name, r.description,
		       r.is_private, r.is_archived, r.wiki_enabled, r.parent_id, r.default_branch,
		       r.created_at, r.updated_at
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE r.parent_id = ?
		ORDER BY r.updated_at DESC`, parentID)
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

// =============================================================================
// Package registry
// =============================================================================

type Package struct {
	ID          int64     `json:"id"`
	OwnerID     int64     `json:"owner_id"`
	OrgID       *int64    `json:"org_id,omitempty"`
	OwnerLogin  string    `json:"owner_login"`
	Registry    string    `json:"registry"`
	Scope       string    `json:"scope"`
	Name        string    `json:"name"`
	Visibility  string    `json:"visibility"`
	Description string    `json:"description"`
	CreatedAt   time.Time `json:"created_at"`
	UpdatedAt   time.Time `json:"updated_at"`
}

type PackageVersion struct {
	ID         int64     `json:"id"`
	PackageID  int64     `json:"package_id"`
	Version    string    `json:"version"`
	Digest     string    `json:"digest"`
	Size       int64     `json:"size"`
	Metadata   string    `json:"metadata"`
	UploadedBy int64     `json:"uploaded_by"`
	UploadedAt time.Time `json:"uploaded_at"`
}

const packageColumns = `id, COALESCE(owner_id, 0), org_id, owner_login, registry, scope, name, visibility, description, created_at, updated_at`

func (s *Store) UpsertPackage(ctx context.Context, ownerID int64, ownerLogin, registry, scope, name string) (*Package, error) {
	return s.upsertPackage(ctx, ownerID, nil, ownerLogin, registry, scope, name)
}

func (s *Store) upsertPackage(ctx context.Context, ownerID any, orgID *int64, ownerLogin, registry, scope, name string) (*Package, error) {
	now := nowUTC()
	row := s.db.QueryRowContext(ctx, `
		INSERT INTO packages (owner_id, org_id, owner_login, registry, scope, name, created_at, updated_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(owner_login, registry, scope, name) DO UPDATE SET updated_at = excluded.updated_at
		WHERE packages.deleted_at = ''
		  AND packages.owner_id IS NOT DISTINCT FROM excluded.owner_id
		  AND packages.org_id IS NOT DISTINCT FROM excluded.org_id
		RETURNING `+packageColumns,
		ownerID, orgID, ownerLogin, registry, scope, name, now, now)
	return scanPackage(row)
}

func (s *Store) GetPackage(ctx context.Context, ownerLogin, registry, scope, name string) (*Package, error) {
	return scanPackage(s.db.QueryRowContext(ctx, `SELECT `+packageColumns+`
		FROM packages WHERE owner_login = ? AND registry = ? AND scope = ? AND name = ? AND deleted_at = ''`,
		ownerLogin, registry, scope, name))
}

func (s *Store) ListPackagesByOwner(ctx context.Context, ownerLogin string) ([]*Package, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT `+packageColumns+`
		FROM packages WHERE owner_login = ? AND deleted_at = '' ORDER BY updated_at DESC`, ownerLogin)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Package{}
	for rows.Next() {
		p, err := scanPackage(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, p)
	}
	return out, rows.Err()
}

func scanPackage(row rowScanner) (*Package, error) {
	var p Package
	var created, updated string
	err := row.Scan(&p.ID, &p.OwnerID, &p.OrgID, &p.OwnerLogin, &p.Registry, &p.Scope, &p.Name,
		&p.Visibility, &p.Description, &created, &updated)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	p.CreatedAt = parseTime(created)
	p.UpdatedAt = parseTime(updated)
	return &p, nil
}

func (s *Store) UpsertPackageVersion(ctx context.Context, pkgID int64, version, digest, metadata string, size int64, uploadedBy int64) (*PackageVersion, error) {
	var ub sql.NullInt64
	if uploadedBy > 0 {
		ub.Int64 = uploadedBy
		ub.Valid = true
	}
	now := nowUTC()
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO package_versions (package_id, version, digest, size, metadata, uploaded_by, uploaded_at)
		VALUES (?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(package_id, version) DO UPDATE SET
		    digest = excluded.digest, size = excluded.size,
		    metadata = excluded.metadata, uploaded_by = excluded.uploaded_by, uploaded_at = excluded.uploaded_at`,
		pkgID, version, digest, size, metadata, ub, now)
	if err != nil {
		return nil, err
	}
	return s.GetPackageVersion(ctx, pkgID, version)
}

func (s *Store) GetPackageVersion(ctx context.Context, pkgID int64, version string) (*PackageVersion, error) {
	var v PackageVersion
	var ts string
	var ub sql.NullInt64
	err := s.readDB().QueryRowContext(ctx, `
		SELECT id, package_id, version, digest, size, metadata, uploaded_by, uploaded_at
		FROM package_versions WHERE package_id = ? AND version = ?`,
		pkgID, version).Scan(&v.ID, &v.PackageID, &v.Version, &v.Digest, &v.Size, &v.Metadata, &ub, &ts)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	v.UploadedBy = ub.Int64
	v.UploadedAt, _ = time.Parse(time.RFC3339Nano, ts)
	return &v, nil
}

func (s *Store) ListPackageVersions(ctx context.Context, pkgID int64) ([]*PackageVersion, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT id, package_id, version, digest, size, metadata, COALESCE(uploaded_by, 0), uploaded_at
		FROM package_versions WHERE package_id = ? ORDER BY uploaded_at DESC`, pkgID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*PackageVersion{}
	for rows.Next() {
		var v PackageVersion
		var ts string
		if err := rows.Scan(&v.ID, &v.PackageID, &v.Version, &v.Digest, &v.Size, &v.Metadata, &v.UploadedBy, &ts); err != nil {
			return nil, err
		}
		v.UploadedAt, _ = time.Parse(time.RFC3339Nano, ts)
		out = append(out, &v)
	}
	return out, rows.Err()
}

func (s *Store) DeletePackageVersion(ctx context.Context, pkgID int64, version string) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM package_versions WHERE package_id = ? AND version = ?`, pkgID, version)
	return err
}

const upsertPackageBlobSQL = `
		INSERT INTO package_blobs (digest, size, media_type, refcount, created_at)
		VALUES (?, ?, ?, 1, ?)
	ON CONFLICT(digest) DO UPDATE SET refcount = package_blobs.refcount + 1, created_at = excluded.created_at`

func (s *Store) UpsertBlob(ctx context.Context, digest string, size int64, mediaType string) error {
	_, err := s.db.ExecContext(ctx, upsertPackageBlobSQL, digest, size, mediaType, nowUTC())
	return err
}

func (s *Store) HasBlob(ctx context.Context, digest string) (int64, bool, error) {
	var size int64
	err := s.readDB().QueryRowContext(ctx, `SELECT size FROM package_blobs WHERE digest = ?`, digest).Scan(&size)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, false, nil
	}
	return size, err == nil, err
}

func (s *Store) StartUpload(ctx context.Context, registry string, actorID, packageID int64) (string, error) {
	uuid, err := randomToken(16)
	if err != nil {
		return "", err
	}
	var packageRef any
	if packageID > 0 {
		packageRef = packageID
	}
	_, err = s.db.ExecContext(ctx, `
		INSERT INTO package_uploads (uuid, registry, started_at, actor_id, package_id)
		VALUES (?, ?, ?, ?, ?)`, uuid, registry, nowUTC(), actorID, packageRef)
	return uuid, err
}

func (s *Store) SetUploadSize(ctx context.Context, uuid string, n int64) error {
	_, err := s.db.ExecContext(ctx, `UPDATE package_uploads SET bytes_written = ? WHERE uuid = ?`, n, uuid)
	return err
}

const uploadScope = `uuid = ? AND registry = ? AND actor_id = ?
	AND (package_id = ? OR package_id IS NULL) AND started_at > ?`

func (s *Store) CheckUpload(ctx context.Context, uuid, registry string, actorID, packageID int64, cutoff time.Time) error {
	var found int
	err := s.db.QueryRowContext(ctx, `SELECT 1 FROM package_uploads WHERE `+uploadScope,
		uuid, registry, actorID, packageID, cutoff.UTC().Format(time.RFC3339Nano)).Scan(&found)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrNotFound
	}
	return err
}

// BindUpload rechecks the session under its file lock and binds legacy rows
// that were created before the package ID was recorded on upload creation.
func (s *Store) BindUpload(ctx context.Context, uuid, registry string, actorID, packageID int64, cutoff time.Time) error {
	result, err := s.db.ExecContext(ctx, `UPDATE package_uploads SET package_id = ? WHERE `+uploadScope,
		packageID, uuid, registry, actorID, packageID, cutoff.UTC().Format(time.RFC3339Nano))
	if err != nil {
		return err
	}
	if n, err := result.RowsAffected(); err != nil {
		return err
	} else if n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) FinishUpload(ctx context.Context, uuid string) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM package_uploads WHERE uuid = ?`, uuid)
	return err
}

func (s *Store) DeleteExpiredPackageUploads(ctx context.Context, before time.Time) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM package_uploads WHERE started_at <= ?`, before.UTC().Format(time.RFC3339Nano))
	return err
}

func (s *Store) PackageUploadExists(ctx context.Context, uuid string) (bool, error) {
	var found int
	err := s.db.QueryRowContext(ctx, `SELECT 1 FROM package_uploads WHERE uuid = ?`, uuid).Scan(&found)
	if errors.Is(err, sql.ErrNoRows) {
		return false, nil
	}
	return err == nil, err
}

// =============================================================================
// Registry tokens (for `docker login` / `npm login`)
// =============================================================================

type RegistryToken struct {
	ID         int64
	UserID     int64
	TokenHash  string
	Name       string
	Scope      string
	LastUsedAt string
	CreatedAt  string
	ExpiresAt  string
}

// CreateRegistryToken returns the plaintext token (only chance to see it).
func (s *Store) CreateRegistryToken(ctx context.Context, userID int64, name, scope string) (string, *RegistryToken, error) {
	tok, err := randomToken(24)
	if err != nil {
		return "", nil, err
	}
	plaintext := "fpr_" + tok // forged package registry
	hash := hashToken(plaintext)
	if scope == "" {
		scope = "read:packages,write:packages"
	}
	now := nowUTC()
	id, err := insertID(ctx, s.db, `
		INSERT INTO registry_tokens (user_id, token_hash, name, scope, created_at)
		VALUES (?, ?, ?, ?, ?)`, userID, hash, name, scope, now)
	if err != nil {
		return "", nil, err
	}
	return plaintext, &RegistryToken{
		ID: id, UserID: userID, TokenHash: hash, Name: name, Scope: scope, CreatedAt: now,
	}, nil
}

func (s *Store) FindUserByRegistryToken(ctx context.Context, plaintext string) (*User, *RegistryToken, error) {
	if plaintext == "" {
		return nil, nil, ErrNotFound
	}
	hash := hashToken(plaintext)
	var rt RegistryToken
	row := s.readDB().QueryRowContext(ctx, `
		SELECT id, user_id, token_hash, name, scope, COALESCE(last_used_at, ''), created_at, COALESCE(expires_at, '')
		FROM registry_tokens WHERE token_hash = ?`, hash)
	err := row.Scan(&rt.ID, &rt.UserID, &rt.TokenHash, &rt.Name, &rt.Scope, &rt.LastUsedAt, &rt.CreatedAt, &rt.ExpiresAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil, ErrNotFound
	}
	if err != nil {
		return nil, nil, err
	}
	if rt.ExpiresAt != "" {
		if t, err := time.Parse(time.RFC3339, rt.ExpiresAt); err == nil && t.Before(time.Now()) {
			return nil, nil, errors.New("registry token expired")
		}
	}
	u, err := s.GetActiveUserByID(ctx, rt.UserID)
	if err != nil {
		return nil, nil, err
	}
	// Best-effort touch
	_, _ = s.db.ExecContext(ctx, `UPDATE registry_tokens SET last_used_at = ? WHERE id = ?`, nowUTC(), rt.ID)
	return u, &rt, nil
}

func (s *Store) ListRegistryTokens(ctx context.Context, userID int64) ([]RegistryToken, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT id, user_id, token_hash, name, scope, COALESCE(last_used_at, ''), created_at, COALESCE(expires_at, '')
		FROM registry_tokens WHERE user_id = ? ORDER BY created_at DESC`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []RegistryToken{}
	for rows.Next() {
		var rt RegistryToken
		if err := rows.Scan(&rt.ID, &rt.UserID, &rt.TokenHash, &rt.Name, &rt.Scope, &rt.LastUsedAt, &rt.CreatedAt, &rt.ExpiresAt); err != nil {
			return nil, err
		}
		out = append(out, rt)
	}
	return out, rows.Err()
}

func (s *Store) DeleteRegistryToken(ctx context.Context, userID, tokenID int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM registry_tokens WHERE id = ? AND user_id = ?`, tokenID, userID)
	if err != nil {
		return err
	}
	n, _ := res.RowsAffected()
	if n == 0 {
		return ErrNotFound
	}
	return nil
}

// =============================================================================
// helpers
// =============================================================================

func randomToken(n int) (string, error) {
	buf := make([]byte, n)
	if _, err := rand.Read(buf); err != nil {
		return "", fmt.Errorf("rand: %w", err)
	}
	return hex.EncodeToString(buf), nil
}

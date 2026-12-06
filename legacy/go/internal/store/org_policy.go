package store

import (
	"context"
	"database/sql"
	"errors"
	"strings"
	"time"
)

// =============================================================================
// Org policies
// =============================================================================

type OrgPolicy struct {
	OrgID                 int64  `json:"org_id"`
	Require2FA            bool   `json:"require_2fa"`
	RequireSSO            bool   `json:"require_sso"`
	AllowPublicRepos      bool   `json:"allow_public_repos"`
	AllowRepoCreation     bool   `json:"allow_repo_creation"`
	DefaultRepoVisibility string `json:"default_repo_visibility"` // 'private' | 'public'
	AllowOutsideCollabs   bool   `json:"allow_outside_collabs"`
}

func (s *Store) GetOrgPolicy(ctx context.Context, orgID int64) (*OrgPolicy, error) {
	row := s.readDB().QueryRowContext(ctx, `
		SELECT id, require_2fa, require_sso, allow_public_repos, allow_repo_creation,
		       default_repo_visibility, allow_outside_collabs
		FROM orgs WHERE id = ?`, orgID)
	var p OrgPolicy
	var r2fa, rsso, pub, create, outside int
	if err := row.Scan(&p.OrgID, &r2fa, &rsso, &pub, &create, &p.DefaultRepoVisibility, &outside); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	p.Require2FA = r2fa != 0
	p.RequireSSO = rsso != 0
	p.AllowPublicRepos = pub != 0
	p.AllowRepoCreation = create != 0
	p.AllowOutsideCollabs = outside != 0
	return &p, nil
}

func (s *Store) UpdateOrgPolicy(ctx context.Context, p OrgPolicy) error {
	if p.DefaultRepoVisibility != "private" && p.DefaultRepoVisibility != "public" {
		p.DefaultRepoVisibility = "private"
	}
	_, err := s.db.ExecContext(ctx, `
		UPDATE orgs SET
		    require_2fa = ?, require_sso = ?, allow_public_repos = ?,
		    allow_repo_creation = ?, default_repo_visibility = ?, allow_outside_collabs = ?
		WHERE id = ?`,
		boolToInt(p.Require2FA), boolToInt(p.RequireSSO), boolToInt(p.AllowPublicRepos),
		boolToInt(p.AllowRepoCreation), p.DefaultRepoVisibility, boolToInt(p.AllowOutsideCollabs),
		p.OrgID)
	return err
}

// EffectivePoliciesForUser returns the union of all policies that apply to the
// user across all orgs they belong to. Strictest wins (require_2fa=true if ANY
// org requires it; allow_public_repos=false if ANY org forbids).
func (s *Store) EffectivePoliciesForUser(ctx context.Context, userID int64) (*OrgPolicy, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT o.id, o.require_2fa, o.require_sso, o.allow_public_repos,
		       o.allow_repo_creation, o.default_repo_visibility, o.allow_outside_collabs
		FROM orgs o
		JOIN org_members m ON m.org_id = o.id
		WHERE m.user_id = ?`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	any := false
	merged := OrgPolicy{
		AllowPublicRepos:      true,
		AllowRepoCreation:     true,
		AllowOutsideCollabs:   true,
		DefaultRepoVisibility: "private",
	}
	for rows.Next() {
		var p OrgPolicy
		var r2fa, rsso, pub, create, outside int
		if err := rows.Scan(&p.OrgID, &r2fa, &rsso, &pub, &create,
			&p.DefaultRepoVisibility, &outside); err != nil {
			return nil, err
		}
		any = true
		if r2fa != 0 {
			merged.Require2FA = true
		}
		if rsso != 0 {
			merged.RequireSSO = true
		}
		if pub == 0 {
			merged.AllowPublicRepos = false
		}
		if create == 0 {
			merged.AllowRepoCreation = false
		}
		if outside == 0 {
			merged.AllowOutsideCollabs = false
		}
		// Default visibility: most-restrictive wins
		if p.DefaultRepoVisibility == "private" {
			merged.DefaultRepoVisibility = "private"
		}
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	if !any {
		return nil, nil
	}
	return &merged, nil
}

// =============================================================================
// Site-wide 2FA enforcement
// =============================================================================

func (s *Store) GetRequire2FAGlobal(ctx context.Context) (bool, error) {
	var v int
	err := s.readDB().QueryRowContext(ctx,
		`SELECT COALESCE(require_2fa_global, 0) FROM site_settings WHERE id = 1`).Scan(&v)
	if errors.Is(err, sql.ErrNoRows) {
		return false, nil
	}
	return v != 0, err
}

func (s *Store) SetRequire2FAGlobal(ctx context.Context, on bool) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE site_settings SET require_2fa_global = ? WHERE id = 1`, boolToInt(on))
	return err
}

// =============================================================================
// Sessions: list, revoke, last-seen tracking
// =============================================================================

// RevokeSession deletes one session by its token. Returns ErrNotFound if no row.
func (s *Store) RevokeSession(ctx context.Context, userID int64, token string) error {
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM sessions WHERE token = ? AND user_id = ?`, token, userID)
	if err != nil {
		return err
	}
	n, _ := res.RowsAffected()
	if n == 0 {
		return ErrNotFound
	}
	return nil
}

// RevokeOtherSessions deletes every session for the user EXCEPT `keepToken`.
// Returns the number revoked.
func (s *Store) RevokeOtherSessions(ctx context.Context, userID int64, keepToken string) (int64, error) {
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM sessions WHERE user_id = ? AND token <> ?`, userID, keepToken)
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}

// TouchSessionMeta updates ip + user_agent in addition to last_seen_at.
// Existing TouchSession only updates last_seen_at; this is the augmented form.
func (s *Store) TouchSessionMeta(ctx context.Context, token, ip, ua string) {
	if token == "" {
		return
	}
	_, _ = s.db.ExecContext(ctx,
		`UPDATE sessions SET last_seen_at = ?, ip = COALESCE(NULLIF(?, ''), ip), user_agent = COALESCE(NULLIF(?, ''), user_agent) WHERE token = ?`,
		nowUTC(), ip, ua, token)
}

// =============================================================================
// Login history
// =============================================================================

type LoginHistoryRow struct {
	ID         int64     `json:"id"`
	UserID     int64     `json:"user_id"`
	TS         time.Time `json:"ts"`
	IP         string    `json:"ip"`
	UserAgent  string    `json:"user_agent"`
	Method     string    `json:"method"`
	Success    bool      `json:"success"`
	FailReason string    `json:"fail_reason,omitempty"`
}

// RecordLogin appends one row. Best-effort; never errors out.
func (s *Store) RecordLogin(ctx context.Context, userID int64, ip, ua, method string, success bool, failReason string) {
	if userID == 0 && !success {
		// No need to record failed lookups for unknown users — just log noise
		// and lets attackers flood the table. We keep this row only for known users.
		return
	}
	_, _ = s.db.ExecContext(ctx, `
		INSERT INTO login_history (user_id, ts, ip, user_agent, method, success, fail_reason)
		VALUES (?, ?, ?, ?, ?, ?, ?)`,
		userID, nowUTC(), ip, ua, method, boolToInt(success), failReason)
}

func (s *Store) ListLoginHistory(ctx context.Context, userID int64, limit int) ([]LoginHistoryRow, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT id, user_id, ts, ip, user_agent, method, success, COALESCE(fail_reason, '')
		FROM login_history WHERE user_id = ? ORDER BY id DESC LIMIT ?`, userID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []LoginHistoryRow{}
	for rows.Next() {
		var r LoginHistoryRow
		var ts string
		var success int
		if err := rows.Scan(&r.ID, &r.UserID, &ts, &r.IP, &r.UserAgent, &r.Method, &success, &r.FailReason); err != nil {
			return nil, err
		}
		r.TS, _ = time.Parse(time.RFC3339Nano, ts)
		r.Success = success != 0
		out = append(out, r)
	}
	return out, rows.Err()
}

// =============================================================================
// Audit sinks
// =============================================================================

type AuditSink struct {
	ID         int64  `json:"id"`
	Kind       string `json:"kind"` // 'file' | 'syslog' | 'webhook'
	Target     string `json:"target"`
	Enabled    bool   `json:"enabled"`
	Secret     string `json:"-"`      // never returned to API clients
	Filter     string `json:"filter"` // comma-separated action prefixes
	CreatedAt  string `json:"created_at"`
	LastOKAt   string `json:"last_ok_at,omitempty"`
	LastErrAt  string `json:"last_err_at,omitempty"`
	LastErrMsg string `json:"last_err_msg,omitempty"`
}

func (s *Store) AuditDeliveryUsesRust(ctx context.Context) (bool, error) {
	var engine string
	err := s.db.QueryRowContext(ctx, `SELECT engine FROM audit_delivery_control WHERE id = 1`).Scan(&engine)
	return engine == "rust", err
}

func (s *Store) CreateAuditSink(ctx context.Context, sink AuditSink) (int64, error) {
	id, err := insertID(ctx, s.db, `
		INSERT INTO audit_sinks (kind, target, enabled, secret, filter, created_at)
		VALUES (?, ?, ?, ?, ?, ?)`,
		sink.Kind, sink.Target, boolToInt(sink.Enabled), sink.Secret, sink.Filter, nowUTC())
	if err != nil {
		return 0, err
	}
	return id, nil
}

func (s *Store) ListAuditSinks(ctx context.Context) ([]AuditSink, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT id, kind, target, enabled, secret, filter, created_at,
		       COALESCE(last_ok_at,''), COALESCE(last_err_at,''), COALESCE(last_err_msg,'')
		FROM audit_sinks ORDER BY id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []AuditSink{}
	for rows.Next() {
		var s AuditSink
		var enabled int
		if err := rows.Scan(&s.ID, &s.Kind, &s.Target, &enabled, &s.Secret, &s.Filter,
			&s.CreatedAt, &s.LastOKAt, &s.LastErrAt, &s.LastErrMsg); err != nil {
			return nil, err
		}
		s.Enabled = enabled != 0
		out = append(out, s)
	}
	return out, rows.Err()
}

func (s *Store) UpdateAuditSink(ctx context.Context, sink AuditSink) error {
	_, err := s.db.ExecContext(ctx, `
		UPDATE audit_sinks SET kind = ?, target = ?, enabled = ?, secret = ?, filter = ?
		WHERE id = ?`,
		sink.Kind, sink.Target, boolToInt(sink.Enabled), sink.Secret, sink.Filter, sink.ID)
	return err
}

func (s *Store) DeleteAuditSink(ctx context.Context, id int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM audit_sinks WHERE id = ?`, id)
	return err
}

func (s *Store) MarkAuditSinkOK(ctx context.Context, id int64) {
	_, _ = s.db.ExecContext(ctx, `UPDATE audit_sinks SET last_ok_at = ?, last_err_msg = '' WHERE id = ?`,
		nowUTC(), id)
}

func (s *Store) MarkAuditSinkErr(ctx context.Context, id int64, msg string) {
	_, _ = s.db.ExecContext(ctx, `UPDATE audit_sinks SET last_err_at = ?, last_err_msg = ? WHERE id = ?`,
		nowUTC(), msg, id)
}

// AuditSinkMatches returns true if the sink's filter accepts the given action.
// Empty filter = pass all. Filter is comma-separated prefixes; e.g.
// "user.,repo.delete" matches "user.login" + "repo.delete.soft" but not "package.publish".
func AuditSinkMatches(filter, action string) bool {
	filter = strings.TrimSpace(filter)
	if filter == "" {
		return true
	}
	for _, p := range strings.Split(filter, ",") {
		p = strings.TrimSpace(p)
		if p == "" {
			continue
		}
		if strings.HasPrefix(action, p) {
			return true
		}
	}
	return false
}

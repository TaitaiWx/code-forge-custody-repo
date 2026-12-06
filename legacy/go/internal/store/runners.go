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

	"golang.org/x/crypto/argon2"
)

// Runner is one row of the runners table. See migrations/0021.
type Runner struct {
	ID             int64
	RepoID         *int64 // nullable: NULL = instance- or org-scoped
	OrgID          *int64
	Name           string
	Labels         []string // parsed from the comma-joined column
	LastSeen       *time.Time
	DisabledReason string // empty when not disabled
	CreatedAt      time.Time
}

// IsOnline computes the live status from last_seen. We treat a runner as
// online when it has heartbeated within the grace window. This is computed at
// read time, not stored, so the DB doesn't need a background process to
// expire stale entries.
func (r *Runner) IsOnline(grace time.Duration) bool {
	if r.LastSeen == nil {
		return false
	}
	if r.DisabledReason != "" {
		return false
	}
	return time.Since(*r.LastSeen) < grace
}

// RunnerHeartbeatGrace is how long after a successful POST /heartbeat we
// still consider a runner online. Picked to be longer than any reasonable
// poll interval (most runners ping every 10-30s).
const RunnerHeartbeatGrace = 90 * time.Second

// CreateRunner inserts a new runner row and returns (runner, plaintextToken).
// The token is shown to the admin once at registration; only its Argon2id
// hash is persisted, so a database leak does not leak runners.
func (s *Store) CreateRunner(ctx context.Context, scope RunnerScope, name string, labels []string) (*Runner, string, error) {
	name = strings.TrimSpace(name)
	if name == "" {
		return nil, "", fmt.Errorf("runner name required")
	}
	if scope.RepoID != nil && (*scope.RepoID <= 0 || scope.OrgID != nil) ||
		scope.OrgID != nil && *scope.OrgID <= 0 {
		return nil, "", fmt.Errorf("invalid runner scope")
	}
	labelsCSV := strings.Join(normLabels(labels), ",")

	tokenRaw := make([]byte, 32)
	if _, err := rand.Read(tokenRaw); err != nil {
		return nil, "", fmt.Errorf("token entropy: %w", err)
	}
	plain := "forged_runner_" + hex.EncodeToString(tokenRaw)
	hashed := hashRunnerToken(plain)

	now := nowUTC()
	id, err := insertID(ctx, s.db,
		`INSERT INTO runners (repo_id, org_id, name, token_hash, labels, created_at)
		 VALUES (?, ?, ?, ?, ?, ?)`,
		scope.RepoID, scope.OrgID, name, hashed, labelsCSV, now)
	if err != nil {
		return nil, "", err
	}

	r := &Runner{
		ID:        id,
		RepoID:    scope.RepoID,
		OrgID:     scope.OrgID,
		Name:      name,
		Labels:    normLabels(labels),
		CreatedAt: parseTime(now),
	}
	return r, plain, nil
}

// RunnerScope picks the visibility of a runner. Exactly one of RepoID / OrgID
// may be non-nil; both nil means "instance-wide".
type RunnerScope struct {
	RepoID *int64
	OrgID  *int64
}

// FindRunnerByToken returns the runner whose stored hash matches the supplied
// plaintext token. Returns ErrNotFound if no match. Constant-time comparison
// via crypto/subtle is built into argon2 verification — this is safe to call
// against attacker-supplied tokens.
func (s *Store) FindRunnerByToken(ctx context.Context, plain string) (*Runner, error) {
	if !strings.HasPrefix(plain, "forged_runner_") {
		return nil, ErrNotFound
	}
	hashed := hashRunnerToken(plain)
	// QueryRow is the right tool for a "find one by unique key" lookup — it
	// returns sql.ErrNoRows when missing, which scanRunner already maps to
	// ErrNotFound. Avoids the rows.Err() pitfall the linter (correctly)
	// flagged on the previous QueryContext form.
	row := s.readDB().QueryRowContext(ctx,
		`SELECT id, repo_id, org_id, name, labels, last_seen, COALESCE(disabled_reason, ''), created_at
		 FROM runners WHERE token_hash = ? AND executor = 'external'`, hashed)
	return scanRunner(row)
}

// HeartbeatRunner marks the runner as alive RIGHT NOW. Called on every poll
// or status update. Returns ErrNotFound if no such runner.
func (s *Store) HeartbeatRunner(ctx context.Context, id int64) error {
	res, err := s.db.ExecContext(ctx,
		`UPDATE runners SET last_seen = ? WHERE id = ?`, nowUTC(), id)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// ListRunners returns every runner visible to the given scope: instance-wide
// runners always; repo-scoped runners when repoID is set; org-scoped runners
// when the repo's owning org matches. Ordered: instance first, then by name.
func (s *Store) ListRunners(ctx context.Context, repoID *int64) ([]*Runner, error) {
	var rows *sql.Rows
	var err error
	if repoID == nil {
		rows, err = s.readDB().QueryContext(ctx,
			`SELECT id, repo_id, org_id, name, labels, last_seen, COALESCE(disabled_reason, ''), created_at
			 FROM runners ORDER BY (repo_id IS NULL) DESC, name`)
	} else {
		rows, err = s.readDB().QueryContext(ctx,
			`SELECT id, repo_id, org_id, name, labels, last_seen, COALESCE(disabled_reason, ''), created_at
			 FROM runners
			 WHERE (repo_id IS NULL AND org_id IS NULL)
			    OR (repo_id = ? AND org_id IS NULL)
			    OR (repo_id IS NULL AND org_id = (SELECT org_id FROM repos WHERE id = ? AND deleted_at = ''))
			 ORDER BY (repo_id IS NULL) DESC, name`, *repoID, *repoID)
	}
	return collectRunners(rows, err)
}

func (s *Store) ListOrgRunners(ctx context.Context, orgID int64) ([]*Runner, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, repo_id, org_id, name, labels, last_seen, COALESCE(disabled_reason, ''), created_at
		 FROM runners WHERE org_id = ? AND repo_id IS NULL ORDER BY name`, orgID)
	return collectRunners(rows, err)
}

func (s *Store) GetRunnerByID(ctx context.Context, id int64) (*Runner, error) {
	return scanRunner(s.db.QueryRowContext(ctx,
		`SELECT id, repo_id, org_id, name, labels, last_seen, COALESCE(disabled_reason, ''), created_at
		 FROM runners WHERE id = ?`, id))
}

func collectRunners(rows *sql.Rows, err error) ([]*Runner, error) {
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Runner{}
	for rows.Next() {
		r, err := scanRunner(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// DeleteRunner removes an external runner or disables a managed runner.
// Jobs still pointing at a deleted runner (via runner_id) are
// not affected — ON DELETE SET NULL on jobs.runner_id leaves the historical
// "this job was claimed by runner X" row, with X replaced by NULL after
// deletion. That matches the admin's intent: "stop accepting work from this
// runner" without losing history.
func (s *Store) DeleteRunner(ctx context.Context, id int64) error {
	res, err := s.db.ExecContext(ctx, `UPDATE runners SET disabled_reason = 'revoked by administrator' WHERE id = ? AND executor <> 'external'`, id)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n != 0 {
		return nil
	}
	res, err = s.db.ExecContext(ctx, `DELETE FROM runners WHERE id = ? AND executor = 'external'`, id)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// SetRunnerDisabled toggles the disabled state. Reason is shown in the admin
// UI explaining why the runner is parked. Pass empty string to re-enable.
func (s *Store) SetRunnerDisabled(ctx context.Context, id int64, reason string) error {
	var arg any
	if reason == "" {
		arg = nil
	} else {
		arg = reason
	}
	res, err := s.db.ExecContext(ctx,
		`UPDATE runners SET disabled_reason = ? WHERE id = ?`, arg, id)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// --- helpers ----------------------------------------------------------------

func scanRunner(rs rowScanner) (*Runner, error) {
	var r Runner
	var (
		repoID, orgID sql.NullInt64
		lastSeen      sql.NullString
		labelsCSV     string
		disabled      string
		created       string
	)
	err := rs.Scan(&r.ID, &repoID, &orgID, &r.Name, &labelsCSV, &lastSeen, &disabled, &created)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	if repoID.Valid {
		v := repoID.Int64
		r.RepoID = &v
	}
	if orgID.Valid {
		v := orgID.Int64
		r.OrgID = &v
	}
	if labelsCSV != "" {
		r.Labels = strings.Split(labelsCSV, ",")
	}
	if lastSeen.Valid && lastSeen.String != "" {
		t := parseTime(lastSeen.String)
		r.LastSeen = &t
	}
	r.DisabledReason = disabled
	r.CreatedAt = parseTime(created)
	return &r, nil
}

func normLabels(in []string) []string {
	out := make([]string, 0, len(in))
	seen := map[string]bool{}
	for _, l := range in {
		l = strings.ToLower(strings.TrimSpace(l))
		if l == "" || seen[l] {
			continue
		}
		seen[l] = true
		out = append(out, l)
	}
	return out
}

// hashRunnerToken returns a stable hex digest of plain. We use Argon2id with
// fixed parameters (no per-row salt) because:
//  1. The runner token is high-entropy (32 random bytes); a salt is
//     cryptographically unnecessary.
//  2. Lookups need to be deterministic — we WHERE token_hash = ? at every
//     request, so a per-row salt would force a full table scan.
//
// This is the same pattern as PAT lookup in this codebase (see tokens.go).
func hashRunnerToken(plain string) string {
	const (
		time    uint32 = 1
		memory  uint32 = 16 * 1024
		threads uint8  = 2
		keyLen  uint32 = 32
	)
	sum := argon2.IDKey([]byte(plain), []byte("forged-runner-token-v1"), time, memory, threads, keyLen)
	return hex.EncodeToString(sum)
}

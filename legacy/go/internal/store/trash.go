package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"
)

// =============================================================================
// Soft delete
// =============================================================================

// SoftDeleteRepo marks a repo as deleted (sets deleted_at). Recoverable until
// the trash purge job runs after FORGED_TRASH_RETAIN_DAYS.
func (s *Store) SoftDeleteRepo(ctx context.Context, id int64) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE repos SET deleted_at = ? WHERE id = ? AND deleted_at = ''`,
		nowUTC(), id)
	return err
}

// RestoreRepo clears deleted_at if the row is still in the trash.
func (s *Store) RestoreRepo(ctx context.Context, id int64) error {
	res, err := s.db.ExecContext(ctx,
		`UPDATE repos SET deleted_at = '' WHERE id = ? AND deleted_at <> ''`, id)
	if err != nil {
		return err
	}
	n, _ := res.RowsAffected()
	if n == 0 {
		return ErrNotFound
	}
	return nil
}

// HardDeleteRepo removes the row outright (cascades to FK children).
func (s *Store) HardDeleteRepo(ctx context.Context, id int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM repos WHERE id = ?`, id)
	return err
}

// SoftDeletePackage / RestorePackage / HardDeletePackage — same semantics.
func (s *Store) SoftDeletePackage(ctx context.Context, id int64) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE packages SET deleted_at = ? WHERE id = ? AND deleted_at = ''`, nowUTC(), id)
	return err
}
func (s *Store) RestorePackage(ctx context.Context, id int64) error {
	res, err := s.db.ExecContext(ctx,
		`UPDATE packages SET deleted_at = '' WHERE id = ? AND deleted_at <> ''`, id)
	if err != nil {
		return err
	}
	n, _ := res.RowsAffected()
	if n == 0 {
		return ErrNotFound
	}
	return nil
}
func (s *Store) HardDeletePackage(ctx context.Context, id int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM packages WHERE id = ?`, id)
	return err
}

// SoftDeleteUser moves a user to the trash and locks them out. In one
// transaction it:
//   - sets users.deleted_at (every credential lookup — sessions, PATs, SSH
//     keys, registry tokens, SSO identities — filters on it, and the auth
//     service rejects trashed users on the password/LDAP/SSO paths);
//   - revokes bearer credentials outright: sessions, personal access
//     tokens, registry tokens and pending password-reset / email-verify
//     links. These are not restored by RestoreUser — the user signs in
//     again and mints fresh tokens;
//   - moves the user's personal repositories and packages to the trash.
//
// Long-lived identity material (password hash, SSH/GPG keys, SSO links,
// 2FA) is kept so RestoreUser brings the account back intact.
func (s *Store) SoftDeleteUser(ctx context.Context, id int64) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := lockAccountChanges(ctx, tx); err != nil {
		return err
	}
	state, err := loadRemovableAccount(ctx, tx, id)
	if err != nil || state.deletedAt != "" {
		return err
	}
	now := nowUTC()
	if _, err := tx.ExecContext(ctx, `UPDATE users SET deleted_at = ? WHERE id = ?`, now, id); err != nil {
		return err
	}
	if err := revokeAccountCredentials(ctx, tx, id); err != nil {
		return err
	}
	if err := trashPersonalAssets(ctx, tx, id, now); err != nil {
		return err
	}
	return tx.Commit()
}

// RestoreUser takes a user out of the trash. Repos and packages that were
// trashed by the same SoftDeleteUser cascade (identical deleted_at stamp)
// come back with them; ones the user had trashed individually beforehand
// stay in the trash. Revoked sessions/tokens are not resurrected.
func (s *Store) RestoreUser(ctx context.Context, id int64) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := lockAccountChanges(ctx, tx); err != nil {
		return err
	}
	var deletedAt string
	err = tx.QueryRowContext(ctx, `SELECT deleted_at FROM users WHERE id = ? AND retired_at = ''`, id).Scan(&deletedAt)
	if errors.Is(err, sql.ErrNoRows) || (err == nil && deletedAt == "") {
		return ErrNotFound
	}
	if err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE users SET deleted_at = '' WHERE id = ?`, id); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE repos SET deleted_at = '' WHERE owner_id = ? AND org_id IS NULL AND deleted_at = ?`, id, deletedAt); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE packages SET deleted_at = '' WHERE owner_id = ? AND deleted_at = ?`, id, deletedAt); err != nil {
		return err
	}
	return tx.Commit()
}

// TrashItem represents one entry shown in the admin's "Trash" view.
type TrashItem struct {
	Kind      string    `json:"kind"` // 'repo' | 'user' | 'package'
	ID        int64     `json:"id"`
	Owner     string    `json:"owner"`
	Name      string    `json:"name"`
	DeletedAt time.Time `json:"deleted_at"`
	PurgeAt   time.Time `json:"purge_at"`
	SizeBytes int64     `json:"size_bytes"`
}

// ListTrash returns every soft-deleted thing in the system, oldest-deleted first
// so the admin can see what's about to be purged.
func (s *Store) ListTrash(ctx context.Context, retainDays int) ([]TrashItem, error) {
	if retainDays <= 0 {
		retainDays = 30
	}
	out := []TrashItem{}
	// Repos
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT r.id, COALESCE(o.name, u.username), r.name, r.deleted_at, r.size_bytes
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE r.deleted_at <> ''
		ORDER BY r.deleted_at`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var ti TrashItem
		var ts string
		if err := rows.Scan(&ti.ID, &ti.Owner, &ti.Name, &ts, &ti.SizeBytes); err != nil {
			return nil, err
		}
		ti.DeletedAt, _ = time.Parse(time.RFC3339Nano, ts)
		ti.PurgeAt = ti.DeletedAt.AddDate(0, 0, retainDays)
		ti.Kind = "repo"
		out = append(out, ti)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	// Users
	urows, err := s.readDB().QueryContext(ctx, `
		SELECT id, username, deleted_at FROM users WHERE deleted_at <> '' AND retired_at = '' ORDER BY deleted_at`)
	if err != nil {
		return nil, err
	}
	defer urows.Close()
	for urows.Next() {
		var ti TrashItem
		var ts string
		if err := urows.Scan(&ti.ID, &ti.Name, &ts); err != nil {
			return nil, err
		}
		ti.DeletedAt, _ = time.Parse(time.RFC3339Nano, ts)
		ti.PurgeAt = ti.DeletedAt.AddDate(0, 0, retainDays)
		ti.Kind = "user"
		out = append(out, ti)
	}
	if err := urows.Err(); err != nil {
		return nil, err
	}
	// Packages
	prows, err := s.readDB().QueryContext(ctx, `
		SELECT id, owner_login, name, deleted_at FROM packages WHERE deleted_at <> '' ORDER BY deleted_at`)
	if err != nil {
		return nil, err
	}
	defer prows.Close()
	for prows.Next() {
		var ti TrashItem
		var ts string
		if err := prows.Scan(&ti.ID, &ti.Owner, &ti.Name, &ts); err != nil {
			return nil, err
		}
		ti.DeletedAt, _ = time.Parse(time.RFC3339Nano, ts)
		ti.PurgeAt = ti.DeletedAt.AddDate(0, 0, retainDays)
		ti.Kind = "package"
		out = append(out, ti)
	}
	return out, prows.Err()
}

// PurgeTrash removes expired repositories and packages and permanently closes
// expired accounts while keeping their organization history.
func (s *Store) PurgeTrash(ctx context.Context, cutoff time.Time) (map[string]int, error) {
	return s.purgeTrash(ctx, cutoff, []string{"repos", "packages"})
}

// PurgeTrashAfterRepositories handles the records that do not own a Git directory.
func (s *Store) PurgeTrashAfterRepositories(ctx context.Context, cutoff time.Time) (map[string]int, error) {
	return s.purgeTrash(ctx, cutoff, []string{"packages"})
}

// DeleteRepositoryWithFiles holds the namespace reservation until park moves
// its files aside. A cutoff limits deletion to items still expired in trash.
func (s *Store) DeleteRepositoryWithFiles(ctx context.Context, id int64, owner, name string, cutoff *time.Time, park func(includeWiki bool) error) (bool, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return false, err
	}
	defer tx.Rollback()
	if err := s.lockRepository(ctx, tx, id); err != nil {
		if errors.Is(err, ErrNotFound) {
			return false, nil
		}
		return false, err
	}
	var currentOwner, currentName, deletedAt string
	err = tx.QueryRowContext(ctx, `SELECT COALESCE(o.name, u.username), r.name, r.deleted_at FROM repos r
		JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
		WHERE r.id = ?`, id).Scan(&currentOwner, &currentName, &deletedAt)
	if errors.Is(err, sql.ErrNoRows) || (err == nil && (currentOwner != owner || currentName != name)) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	if cutoff != nil {
		if deletedAt == "" {
			return false, nil
		}
		deleted, err := time.Parse(time.RFC3339Nano, deletedAt)
		if err != nil {
			return false, fmt.Errorf("invalid deletion time for repository %d: %w", id, err)
		}
		if !deleted.Before(*cutoff) {
			return false, nil
		}
	}
	claimed, err := s.isWikiPathClaimed(ctx, tx, owner, name)
	if err != nil {
		return false, err
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM repos WHERE id = ?`, id); err != nil {
		return false, err
	}
	if err := park(!claimed); err != nil {
		return false, err
	}
	if err := tx.Commit(); err != nil {
		return false, err
	}
	return true, nil
}

func (s *Store) purgeTrash(ctx context.Context, cutoff time.Time, tables []string) (map[string]int, error) {
	cutoffStr := fixedUTC(cutoff)
	out := map[string]int{}
	for _, t := range tables {
		res, err := s.db.ExecContext(ctx,
			fmt.Sprintf(`DELETE FROM %s WHERE deleted_at <> '' AND deleted_at < ?`, t), cutoffStr)
		if err != nil {
			return out, err
		}
		n, _ := res.RowsAffected()
		out[t] = int(n)
	}
	rows, err := s.db.QueryContext(ctx, `SELECT id FROM users WHERE deleted_at <> '' AND deleted_at < ? AND retired_at = ''`, cutoffStr)
	if err != nil {
		return out, err
	}
	defer rows.Close()
	var expired []int64
	for rows.Next() {
		var id int64
		if err := rows.Scan(&id); err != nil {
			return out, err
		}
		expired = append(expired, id)
	}
	if err := rows.Err(); err != nil {
		return out, err
	}
	if err := rows.Close(); err != nil {
		return out, err
	}
	for _, id := range expired {
		err := s.retireAccount(ctx, id, cutoffStr)
		if errors.Is(err, ErrNotFound) {
			continue
		}
		if err != nil {
			return out, err
		}
		out["users"]++
	}
	return out, nil
}

// IsRepoDeleted is a fast point check used by handlers that want to enforce
// "404 on deleted repo" without rewriting the loadRepo chain.
func (s *Store) IsRepoDeleted(ctx context.Context, id int64) bool {
	var del string
	err := s.readDB().QueryRowContext(ctx, `SELECT deleted_at FROM repos WHERE id = ?`, id).Scan(&del)
	if err != nil {
		return false
	}
	return del != ""
}

// =============================================================================
// Storage quotas + size tracking
// =============================================================================

func (s *Store) UpdateRepoSize(ctx context.Context, repoID, sizeBytes int64) error {
	_, err := s.db.ExecContext(ctx, `UPDATE repos SET size_bytes = ? WHERE id = ?`, sizeBytes, repoID)
	return err
}

func (s *Store) GetRepoSize(ctx context.Context, repoID int64) (int64, error) {
	var sz int64
	err := s.readDB().QueryRowContext(ctx, `SELECT size_bytes FROM repos WHERE id = ?`, repoID).Scan(&sz)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, ErrNotFound
	}
	return sz, err
}

func (s *Store) SetUserQuota(ctx context.Context, userID int64, quotaBytes int64) error {
	_, err := s.db.ExecContext(ctx, `UPDATE users SET quota_bytes = ? WHERE id = ?`, quotaBytes, userID)
	return err
}
func (s *Store) SetRepoQuota(ctx context.Context, repoID int64, quotaBytes int64) error {
	_, err := s.db.ExecContext(ctx, `UPDATE repos SET quota_bytes = ? WHERE id = ?`, quotaBytes, repoID)
	return err
}

// QuotaUsage returns (used, limit) bytes for a user — sum of personal repos'
// size_bytes, vs. the user's quota_bytes. limit=0 means unlimited.
func (s *Store) UserQuotaUsage(ctx context.Context, userID int64) (used, limit int64, err error) {
	row := s.readDB().QueryRowContext(ctx, `
		SELECT COALESCE(SUM(size_bytes), 0) FROM repos WHERE owner_id = ? AND org_id IS NULL AND deleted_at = ''`, userID)
	if err = row.Scan(&used); err != nil {
		return
	}
	err = s.readDB().QueryRowContext(ctx, `SELECT quota_bytes FROM users WHERE id = ?`, userID).Scan(&limit)
	return
}

// =============================================================================
// Storage job history (scrub / GC / fsck / backup mirror)
// =============================================================================

type StorageJob struct {
	ID         int64     `json:"id"`
	Kind       string    `json:"kind"`
	StartedAt  time.Time `json:"started_at"`
	FinishedAt time.Time `json:"finished_at,omitempty"`
	Status     string    `json:"status"`
	ItemsSeen  int64     `json:"items_seen"`
	ItemsActed int64     `json:"items_acted"`
	Notes      string    `json:"notes"`
}

// StartStorageJob inserts a "running" row and returns its ID.
func (s *Store) StartStorageJob(ctx context.Context, kind string) (int64, error) {
	id, err := insertID(ctx, s.db,
		`INSERT INTO storage_jobs (kind, started_at, status) VALUES (?, ?, 'running')`,
		kind, nowUTC())
	if err != nil {
		return 0, err
	}
	return id, nil
}

func (s *Store) FinishStorageJob(ctx context.Context, id int64, status string, seen, acted int64, notes string) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE storage_jobs SET finished_at = ?, status = ?, items_seen = ?, items_acted = ?, notes = ? WHERE id = ?`,
		nowUTC(), status, seen, acted, notes, id)
	return err
}

// LastStorageJob returns the most recent run of the given kind (any status).
func (s *Store) LastStorageJob(ctx context.Context, kind string) (*StorageJob, error) {
	row := s.readDB().QueryRowContext(ctx, `
		SELECT id, kind, started_at, COALESCE(finished_at,''), status, items_seen, items_acted, notes
		FROM storage_jobs WHERE kind = ? ORDER BY id DESC LIMIT 1`, kind)
	var j StorageJob
	var st, fin string
	if err := row.Scan(&j.ID, &j.Kind, &st, &fin, &j.Status, &j.ItemsSeen, &j.ItemsActed, &j.Notes); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	j.StartedAt, _ = time.Parse(time.RFC3339Nano, st)
	if fin != "" {
		j.FinishedAt, _ = time.Parse(time.RFC3339Nano, fin)
	}
	return &j, nil
}

func (s *Store) ListStorageJobs(ctx context.Context, limit int) ([]StorageJob, error) {
	if limit <= 0 || limit > 500 {
		limit = 50
	}
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT id, kind, started_at, COALESCE(finished_at,''), status, items_seen, items_acted, notes
		FROM storage_jobs ORDER BY id DESC LIMIT ?`, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []StorageJob{}
	for rows.Next() {
		var j StorageJob
		var st, fin string
		if err := rows.Scan(&j.ID, &j.Kind, &st, &fin, &j.Status, &j.ItemsSeen, &j.ItemsActed, &j.Notes); err != nil {
			return nil, err
		}
		j.StartedAt, _ = time.Parse(time.RFC3339Nano, st)
		if fin != "" {
			j.FinishedAt, _ = time.Parse(time.RFC3339Nano, fin)
		}
		out = append(out, j)
	}
	return out, rows.Err()
}

func (s *Store) PruneStorageJobs(ctx context.Context, keepLast int) error {
	if keepLast <= 0 {
		keepLast = 200
	}
	_, err := s.db.ExecContext(ctx,
		`DELETE FROM storage_jobs WHERE id NOT IN (SELECT id FROM storage_jobs ORDER BY id DESC LIMIT ?)`, keepLast)
	return err
}

// =============================================================================
// Repo health flags (set by post-push fsck + scrubber)
// =============================================================================

type RepoHealth struct {
	RepoID         int64     `json:"repo_id"`
	LastFsckAt     time.Time `json:"last_fsck_at,omitempty"`
	LastFsckOK     bool      `json:"last_fsck_ok"`
	LastFsckMsg    string    `json:"last_fsck_msg,omitempty"`
	LastScrubAt    time.Time `json:"last_scrub_at,omitempty"`
	NeedsAttention bool      `json:"needs_attention"`
}

func (s *Store) SetRepoFsck(ctx context.Context, repoID int64, ok bool, msg string) error {
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO repo_health (repo_id, last_fsck_at, last_fsck_ok, last_fsck_msg, needs_attention)
		VALUES (?, ?, ?, ?, ?)
		ON CONFLICT(repo_id) DO UPDATE SET
		    last_fsck_at = excluded.last_fsck_at,
		    last_fsck_ok = excluded.last_fsck_ok,
		    last_fsck_msg = excluded.last_fsck_msg,
		    needs_attention = excluded.needs_attention`,
		repoID, nowUTC(), boolToInt(ok), msg, boolToInt(!ok))
	return err
}

func (s *Store) SetRepoScrubAt(ctx context.Context, repoID int64) error {
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO repo_health (repo_id, last_scrub_at)
		VALUES (?, ?)
		ON CONFLICT(repo_id) DO UPDATE SET last_scrub_at = excluded.last_scrub_at`,
		repoID, nowUTC())
	return err
}

func (s *Store) ClearRepoHealthFlag(ctx context.Context, repoID int64) error {
	_, err := s.db.ExecContext(ctx, `UPDATE repo_health SET needs_attention = 0 WHERE repo_id = ?`, repoID)
	return err
}

// ListUnhealthyRepos surfaces repos with needs_attention=1 for the admin page.
func (s *Store) ListUnhealthyRepos(ctx context.Context) ([]map[string]any, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT h.repo_id, COALESCE(o.name, u.username), r.name,
		       h.last_fsck_at, h.last_fsck_msg
		FROM repo_health h
		JOIN repos r ON r.id = h.repo_id
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE h.needs_attention = 1`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []map[string]any{}
	for rows.Next() {
		var rid int64
		var owner, name, ts, msg string
		if err := rows.Scan(&rid, &owner, &name, &ts, &msg); err != nil {
			return nil, err
		}
		out = append(out, map[string]any{
			"repo_id": rid, "owner": owner, "name": name,
			"last_fsck_at": ts, "last_fsck_msg": msg,
		})
	}
	return out, rows.Err()
}

// =============================================================================
// Registry blob garbage collection
// =============================================================================
//
// FindOrphanedBlobs returns old digests that are not package version roots.
// Callers must account for OCI manifest dependencies before deleting them.
func (s *Store) FindOrphanedBlobs(ctx context.Context) ([]string, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT digest FROM package_blobs
		WHERE digest NOT IN (SELECT digest FROM package_versions WHERE digest <> '')
		AND created_at < ?`,
		fixedUTC(time.Now().Add(-24*time.Hour)))
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var d string
		if err := rows.Scan(&d); err != nil {
			return nil, err
		}
		out = append(out, d)
	}
	return out, rows.Err()
}

// VisitOCIManifests streams all current OCI package roots from the primary.
// The visitor must finish without issuing other database queries.
func (s *Store) VisitOCIManifests(ctx context.Context, visit func(string, string) error) error {
	rows, err := s.db.QueryContext(ctx, `
		SELECT v.digest, v.metadata FROM package_versions v JOIN packages p ON p.id = v.package_id
		WHERE p.registry = 'docker' AND v.digest <> ''`)
	if err != nil {
		return err
	}
	defer rows.Close()
	for rows.Next() {
		var digest, manifest string
		if err := rows.Scan(&digest, &manifest); err != nil {
			return err
		}
		if err := visit(digest, manifest); err != nil {
			return err
		}
	}
	return rows.Err()
}

func (s *Store) DeleteBlob(ctx context.Context, digest string) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM package_blobs WHERE digest = ?`, digest)
	return err
}

// AllBlobs is used by the integrity scrubber to verify every digest matches its bytes.
func (s *Store) AllBlobs(ctx context.Context) ([]struct {
	Digest string
	Size   int64
}, error) {
	rows, err := s.readDB().QueryContext(ctx, `SELECT digest, size FROM package_blobs ORDER BY digest`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []struct {
		Digest string
		Size   int64
	}
	for rows.Next() {
		var b struct {
			Digest string
			Size   int64
		}
		if err := rows.Scan(&b.Digest, &b.Size); err != nil {
			return nil, err
		}
		out = append(out, b)
	}
	return out, rows.Err()
}

// =============================================================================
// CI retention (job logs + artifacts)
// =============================================================================

// PruneJobLogs deletes log lines older than `olderThan`. Returns count.
// Note: respects which schema we have — `job_logs` is the standard table.
func (s *Store) PruneJobLogs(ctx context.Context, olderThan time.Time) (int64, error) {
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM job_logs WHERE timestamp < ?`,
		olderThan.UTC().Format(time.RFC3339Nano))
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}

type ArtifactPruneCandidate struct {
	ID         int64
	PipelineID int64
	JobID      int64
	Path       string
	KeepFile   bool
}

// ListOldArtifacts reports expired metadata. Prior releases could register
// repeated uploads at the same path, so keep files with a newer reference.
func (s *Store) ListOldArtifacts(ctx context.Context, olderThan time.Time) ([]ArtifactPruneCandidate, error) {
	cutoff := olderThan.UTC().Format(time.RFC3339Nano)
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT a.id, a.pipeline_id, a.job_id, a.storage_path,
		        CASE WHEN EXISTS (
		            SELECT 1 FROM ci_artifacts retained
		            WHERE retained.pipeline_id = a.pipeline_id AND retained.job_id = a.job_id
		              AND retained.storage_path = a.storage_path AND retained.created_at >= ?
		        ) THEN 1 ELSE 0 END
		 FROM ci_artifacts a WHERE a.created_at < ?`, cutoff, cutoff)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []ArtifactPruneCandidate
	for rows.Next() {
		var a ArtifactPruneCandidate
		var keepFile int
		if err := rows.Scan(&a.ID, &a.PipelineID, &a.JobID, &a.Path, &keepFile); err != nil {
			return nil, err
		}
		a.KeepFile = keepFile != 0
		out = append(out, a)
	}
	return out, rows.Err()
}

func (s *Store) DeleteArtifactByID(ctx context.Context, id int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM ci_artifacts WHERE id = ?`, id)
	return err
}

// =============================================================================
// Backup mirror runs
// =============================================================================

// BackupMirrorNeedsAttempt skips immutable archives already sent to this
// destination and limits retries of failures to one per hour.
func (s *Store) BackupMirrorNeedsAttempt(ctx context.Context, target, file string, now time.Time) (bool, error) {
	var found int
	err := s.db.QueryRowContext(ctx, `SELECT 1 FROM backup_mirror_runs WHERE target = ? AND backup_file = ?
		AND (status = 'ok' OR (status = 'failed' AND started_at >= ?)) LIMIT 1`,
		target, file, fixedUTC(now.Add(-time.Hour))).Scan(&found)
	if errors.Is(err, sql.ErrNoRows) {
		return true, nil
	}
	return false, err
}

func (s *Store) StartMirrorRun(ctx context.Context, target, file string) (int64, error) {
	id, err := insertID(ctx, s.db,
		`INSERT INTO backup_mirror_runs (target, backup_file, started_at, status) VALUES (?, ?, ?, 'running')`,
		target, file, nowUTC())
	if err != nil {
		return 0, err
	}
	return id, nil
}

func (s *Store) FinishMirrorRun(ctx context.Context, id int64, status string, bytes int64, notes string) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE backup_mirror_runs SET finished_at = ?, status = ?, bytes_sent = ?, notes = ? WHERE id = ?`,
		nowUTC(), status, bytes, notes, id)
	return err
}

func (s *Store) ListMirrorRuns(ctx context.Context, limit int) ([]map[string]any, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT id, target, backup_file, started_at, COALESCE(finished_at, ''), status, bytes_sent, notes
		FROM backup_mirror_runs ORDER BY id DESC LIMIT ?`, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []map[string]any{}
	for rows.Next() {
		var id, bytes int64
		var target, file, started, finished, status, notes string
		if err := rows.Scan(&id, &target, &file, &started, &finished, &status, &bytes, &notes); err != nil {
			return nil, err
		}
		out = append(out, map[string]any{
			"id": id, "target": target, "backup_file": file,
			"started_at": started, "finished_at": finished,
			"status": status, "bytes_sent": bytes, "notes": notes,
		})
	}
	return out, rows.Err()
}

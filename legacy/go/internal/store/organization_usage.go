package store

import (
	"context"
	"database/sql"
	"errors"
	"time"
)

const (
	maxOrganizationUsageDays = 366
	orgUsageRetentionDays    = 400
	orgUsageDay              = 24 * time.Hour
)

var ErrInvalidUsageRange = errors.New("usage date range must span 1 to 366 UTC days")

type OrganizationUsageHistory struct {
	OrganizationID int64                  `json:"org_id"`
	TrackedSince   time.Time              `json:"tracked_since"`
	From           string                 `json:"from"`
	Until          string                 `json:"until"`
	Days           []OrganizationUsageDay `json:"days"`
}

type OrganizationUsageDay struct {
	Date    string         `json:"date"`
	Storage *StorageSample `json:"storage"`
	CI      *CIUsageTotals `json:"ci"`
}

type StorageSample struct {
	ObservedAt time.Time `json:"observed_at"`
	StorageUsage
}

type CIUsageTotals struct {
	AttemptsStarted  int64 `json:"attempts_started"`
	AttemptsFinished int64 `json:"attempts_finished"`
	Interrupted      int64 `json:"interrupted_attempts"`
	LocalRunMillis   int64 `json:"local_run_ms"`
	RunnerRunMillis  int64 `json:"runner_run_ms"`
}

func (s *Store) RecordOrganizationStorageSamples(ctx context.Context) error {
	day := time.Now().UTC().Truncate(orgUsageDay)
	var after int64
	var failures error
	for {
		candidates, err := s.organizationStorageCandidates(ctx, day.UnixMilli(), after)
		if err != nil || len(candidates) == 0 {
			return errors.Join(failures, err)
		}
		for _, id := range candidates {
			at := time.Now().UTC()
			if at.Truncate(orgUsageDay) != day {
				return failures
			}
			if err := s.recordOrganizationStorageSample(ctx, id, at); err != nil {
				failures = errors.Join(failures, err)
			}
			after = id
		}
	}
}

func (s *Store) organizationStorageCandidates(ctx context.Context, dayMS, after int64) ([]int64, error) {
	rows, err := s.readDB().QueryContext(ctx, `SELECT o.id FROM orgs o
		WHERE o.parent_id IS NULL AND o.id > ? AND NOT EXISTS (
			SELECT 1 FROM organization_storage_samples WHERE org_id = o.id AND day_ms = ?
		) ORDER BY o.id LIMIT 128`, after, dayMS)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var candidates []int64
	for rows.Next() {
		var id int64
		if err := rows.Scan(&id); err != nil {
			return nil, err
		}
		candidates = append(candidates, id)
	}
	return candidates, rows.Err()
}

func (s *Store) recordOrganizationStorageSample(ctx context.Context, orgID int64, at time.Time) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	quota, err := s.lockOrganizationStorage(ctx, tx, orgID)
	if errors.Is(err, sql.ErrNoRows) {
		return nil
	}
	if err != nil {
		return err
	}
	u, err := storageUsageAt(ctx, tx, orgWorkspaceID(orgID), 0, orgID, at)
	if err != nil {
		return err
	}
	_, err = tx.ExecContext(ctx, `INSERT INTO organization_storage_samples
		(org_id, day_ms, observed_ms, quota_bytes, git_bytes, lfs_bytes, release_bytes, artifact_bytes, cache_bytes, package_bytes, reserved_bytes)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (org_id, day_ms) DO NOTHING`,
		orgID, at.UTC().Truncate(orgUsageDay).UnixMilli(), at.UnixMilli(), quota, u.GitBytes, u.LFSBytes, u.ReleaseBytes,
		u.ArtifactBytes, u.CacheBytes, u.PackageBytes, u.ReservedBytes)
	if err != nil {
		return err
	}
	return tx.Commit()
}

func (s *Store) GetOrganizationUsageHistory(ctx context.Context, orgID int64, from, until time.Time) (OrganizationUsageHistory, error) {
	from, until = from.UTC().Truncate(orgUsageDay), until.UTC().Truncate(orgUsageDay)
	if !until.After(from) || until.Sub(from) > maxOrganizationUsageDays*orgUsageDay {
		return OrganizationUsageHistory{}, ErrInvalidUsageRange
	}
	var tracked int64
	var created string
	reader := s.readDB()
	err := reader.QueryRowContext(ctx, `SELECT u.tracked_since_ms, o.created_at FROM organization_usage_state u
		JOIN orgs o ON o.id = ? AND o.parent_id IS NULL WHERE u.id = 1`, orgID).Scan(&tracked, &created)
	if errors.Is(err, sql.ErrNoRows) {
		return OrganizationUsageHistory{}, ErrNotFound
	}
	if err != nil {
		return OrganizationUsageHistory{}, err
	}
	report := OrganizationUsageHistory{
		OrganizationID: orgID,
		TrackedSince:   time.UnixMilli(max(tracked, parseTime(created).UnixMilli())).UTC(),
		From:           from.Format(time.DateOnly),
		Until:          until.Format(time.DateOnly),
		Days:           make([]OrganizationUsageDay, 0, int(until.Sub(from)/orgUsageDay)),
	}
	rows, err := reader.QueryContext(ctx, organizationUsageQuery, from.UnixMilli(), until.UnixMilli(), orgID)
	if err != nil {
		return OrganizationUsageHistory{}, err
	}
	defer rows.Close()
	cutoff := time.Now().UTC().Truncate(orgUsageDay).AddDate(0, 0, -orgUsageRetentionDays+1)
	trackedDay := report.TrackedSince.Truncate(orgUsageDay)
	for rows.Next() {
		var dayMS int64
		var observed sql.NullInt64
		var u StorageSample
		var ci CIUsageTotals
		if err := rows.Scan(&dayMS, &observed, &u.QuotaBytes, &u.GitBytes, &u.LFSBytes, &u.ReleaseBytes, &u.ArtifactBytes,
			&u.CacheBytes, &u.PackageBytes, &u.ReservedBytes, &ci.AttemptsStarted, &ci.AttemptsFinished,
			&ci.Interrupted, &ci.LocalRunMillis, &ci.RunnerRunMillis); err != nil {
			return OrganizationUsageHistory{}, err
		}
		day := time.UnixMilli(dayMS).UTC()
		d := OrganizationUsageDay{Date: day.Format(time.DateOnly)}
		if observed.Valid && !day.Before(cutoff) {
			u.ObservedAt = time.UnixMilli(observed.Int64).UTC()
			u.sumBytes()
			d.Storage = &u
		}
		if !day.Before(trackedDay) && !day.Before(cutoff) {
			d.CI = &ci
		}
		report.Days = append(report.Days, d)
	}
	return report, rows.Err()
}

// Runtime is attributed to the days that overlap a finalized attempt. A job
// that starts before midnight and ends after it contributes to both days.
const organizationUsageQuery = `WITH RECURSIVE bounds(from_ms, until_ms, org_id) AS (
	SELECT CAST(? AS BIGINT), CAST(? AS BIGINT), CAST(? AS BIGINT)
), days(day_ms) AS (
	SELECT from_ms FROM bounds
	UNION ALL SELECT day_ms + 86400000 FROM days, bounds WHERE day_ms + 86400000 < until_ms
), slices(day_ms, executor, started_ms, finished_ms, outcome) AS (
	SELECT CASE WHEN started_ms < from_ms THEN from_ms ELSE started_ms - (started_ms % 86400000) END,
	       executor, started_ms, finished_ms, outcome
	FROM organization_ci_attempts a JOIN bounds b ON a.org_id = b.org_id
	WHERE started_ms < until_ms AND (finished_ms >= from_ms OR (finished_ms IS NULL AND started_ms >= from_ms))
	UNION ALL
	SELECT day_ms + 86400000, executor, started_ms, finished_ms, outcome
	FROM slices, bounds WHERE day_ms + 86400000 < until_ms AND finished_ms >= day_ms + 86400000
), clipped AS (
	SELECT day_ms, executor, outcome,
		CASE WHEN started_ms >= day_ms THEN 1 ELSE 0 END AS started,
		CASE WHEN finished_ms < day_ms + 86400000 THEN 1 ELSE 0 END AS finished,
		CASE WHEN finished_ms IS NULL THEN 0 ELSE
			(CASE WHEN finished_ms < day_ms + 86400000 THEN finished_ms ELSE day_ms + 86400000 END) -
			(CASE WHEN started_ms > day_ms THEN started_ms ELSE day_ms END) END AS duration
	FROM slices
), ci AS (
	SELECT day_ms, SUM(started) AS starts, SUM(finished) AS finishes,
		SUM(CASE WHEN finished = 1 AND outcome IN ('interrupted', 'lease_expired', 'deleted') THEN 1 ELSE 0 END) AS interrupted,
		SUM(CASE WHEN executor = 'local' THEN duration ELSE 0 END) AS local_ms,
		SUM(CASE WHEN executor = 'runner' THEN duration ELSE 0 END) AS runner_ms
	FROM clipped GROUP BY day_ms
)
SELECT d.day_ms, s.observed_ms, COALESCE(s.quota_bytes, 0), COALESCE(s.git_bytes, 0), COALESCE(s.lfs_bytes, 0),
	COALESCE(s.release_bytes, 0), COALESCE(s.artifact_bytes, 0), COALESCE(s.cache_bytes, 0), COALESCE(s.package_bytes, 0),
	COALESCE(s.reserved_bytes, 0), COALESCE(ci.starts, 0), COALESCE(ci.finishes, 0),
	COALESCE(ci.interrupted, 0), COALESCE(ci.local_ms, 0), COALESCE(ci.runner_ms, 0)
FROM days d CROSS JOIN bounds b LEFT JOIN ci ON ci.day_ms = d.day_ms
	LEFT JOIN organization_storage_samples s ON s.org_id = b.org_id AND s.day_ms = d.day_ms
ORDER BY d.day_ms`

func (s *Store) PruneOrganizationUsage(ctx context.Context, now time.Time) error {
	cutoff := now.UTC().Truncate(orgUsageDay).AddDate(0, 0, -orgUsageRetentionDays+1).UnixMilli()
	for _, query := range []string{
		`DELETE FROM organization_storage_samples WHERE (org_id, day_ms) IN (
			SELECT org_id, day_ms FROM organization_storage_samples WHERE day_ms < ? ORDER BY day_ms LIMIT 1000)`,
		`DELETE FROM organization_ci_attempts WHERE id IN (
			SELECT id FROM organization_ci_attempts WHERE finished_ms < ? ORDER BY finished_ms LIMIT 1000)`,
	} {
		for {
			result, err := s.db.ExecContext(ctx, query, cutoff)
			if err != nil {
				return err
			}
			n, err := result.RowsAffected()
			if err != nil {
				return err
			}
			if n < 1000 {
				break
			}
		}
	}
	return nil
}

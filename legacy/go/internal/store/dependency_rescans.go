package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/json"
	"errors"
	"time"

	"github.com/fengwenxuan/forged/internal/depreport"
)

const DependencyRescanTimeout = 3 * time.Minute
const dependencyRescanLease = DependencyRescanTimeout + 30*time.Second
const dependencyRescanQueuePriority = 30 * time.Second

type DependencyRescanClaim struct {
	JobID     int64
	Token     string
	Inventory string
}

type DependencyRescanSummary struct {
	Status       string `json:"status"`
	CheckedAt    string `json:"checked_at,omitempty"`
	FindingCount int    `json:"finding_count"`
}

// ClaimDependencyRescan gives due merge candidates a short head start while
// older schedules continue to advance across repositories.
func (s *Store) ClaimDependencyRescan(ctx context.Context, source string, now time.Time, interval time.Duration) (*DependencyRescanClaim, error) {
	claim := DependencyRescanClaim{Token: rand.Text()}
	staleAt := fixedUTC(now.Add(-interval))
	err := s.db.QueryRowContext(ctx, `UPDATE dependency_rescans SET lease_token = ?, lease_until = ?
		WHERE job_id = (
		    SELECT a.job_id FROM dependency_rescans a
		    JOIN dependency_reports d ON d.job_id = a.job_id
		    JOIN jobs j ON j.id = d.job_id AND j.runner_token_hash = d.attempt_token_hash
		    JOIN pipelines p ON p.id = j.pipeline_id
		    JOIN repos r ON r.id = p.repo_id
		    WHERE (a.due_at <= ? OR a.source <> ? OR (a.status = 'complete' AND a.checked_at <= ?)) AND a.lease_until <= ?
		        AND j.status IN ('success','failure') AND p.status IN ('success','failure')
		        AND r.deleted_at = ''
		    ORDER BY (CASE WHEN a.due_at > ? THEN ? ELSE a.due_at END) - CASE WHEN EXISTS (
		        SELECT 1 FROM merge_queue_entries q WHERE q.pipeline_id = p.id AND q.`+activeMergeQueueEntry+`
		    ) THEN ? ELSE 0 END, a.job_id
		    LIMIT 1
		) AND (due_at <= ? OR source <> ? OR (status = 'complete' AND checked_at <= ?)) AND lease_until <= ?
		RETURNING job_id, inventory`, claim.Token, now.Add(dependencyRescanLease).UnixMilli(),
		now.UnixMilli(), source, staleAt, now.UnixMilli(), now.UnixMilli(), now.UnixMilli(), dependencyRescanQueuePriority.Milliseconds(),
		now.UnixMilli(), source, staleAt, now.UnixMilli()).Scan(&claim.JobID, &claim.Inventory)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return &claim, nil
}

func (s *Store) ReleaseDependencyRescan(ctx context.Context, claim *DependencyRescanClaim) error {
	_, err := s.db.ExecContext(ctx, `UPDATE dependency_rescans SET lease_until = 0, lease_token = ''
		WHERE job_id = ? AND lease_token = ?`, claim.JobID, claim.Token)
	return err
}

func (s *Store) CompleteDependencyRescan(ctx context.Context, claim *DependencyRescanClaim, source string, now, next time.Time, report depreport.RecheckResult) error {
	findings, err := json.Marshal(report.Findings)
	if err != nil {
		return err
	}
	_, err = s.db.ExecContext(ctx, `UPDATE dependency_rescans SET source = ?, status = 'complete',
		checked_at = ?, finding_count = ?, findings = ?, due_at = ?, lease_until = 0, lease_token = ''
		WHERE job_id = ? AND lease_token = ? AND lease_until > ?`, source, fixedUTC(now), report.FindingCount,
		string(findings), next.UnixMilli(), claim.JobID, claim.Token, now.UnixMilli())
	return err
}

// FailDependencyRescan preserves the previous successful result from the same
// mirror for display. An unavailable check never satisfies the merge gate.
func (s *Store) FailDependencyRescan(ctx context.Context, claim *DependencyRescanClaim, source string, now, retry time.Time) error {
	_, err := s.db.ExecContext(ctx, `UPDATE dependency_rescans SET status = 'unavailable',
		checked_at = CASE WHEN source = ? THEN checked_at ELSE '' END,
		finding_count = CASE WHEN source = ? THEN finding_count ELSE 0 END,
		findings = CASE WHEN source = ? THEN findings ELSE '[]' END,
		source = ?, due_at = ?, lease_until = 0, lease_token = ''
		WHERE job_id = ? AND lease_token = ? AND lease_until > ?`,
		source, source, source, source, retry.UnixMilli(), claim.JobID, claim.Token, now.UnixMilli())
	return err
}

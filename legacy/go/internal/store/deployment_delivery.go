package store

import (
	"context"
	"database/sql"
	"errors"
)

// DeploymentDelivery records executor observations separately from CI state.
type DeploymentDelivery struct {
	SyncRequest    string `json:"sync_request,omitempty"`
	RequestedAt    string `json:"requested_at,omitempty"`
	ObservedAt     string `json:"observed_at,omitempty"`
	SyncStatus     string `json:"sync_status,omitempty"`
	HealthStatus   string `json:"health_status,omitempty"`
	Revision       string `json:"observed_revision,omitempty"`
	OperationPhase string `json:"operation_phase,omitempty"`
}

func (s *Store) GetDeploymentDelivery(ctx context.Context, id int64) (DeploymentDelivery, error) {
	var d DeploymentDelivery
	err := s.db.QueryRowContext(ctx, `
		SELECT sync_state, requested_at, observed_at, sync_status, health_status, revision, operation_phase
		FROM deployment_deliveries WHERE deployment_id = ?`, id).
		Scan(&d.SyncRequest, &d.RequestedAt, &d.ObservedAt, &d.SyncStatus, &d.HealthStatus, &d.Revision, &d.OperationPhase)
	if errors.Is(err, sql.ErrNoRows) {
		return d, nil
	}
	return d, err
}

func (s *Store) RecordDeploymentObservation(ctx context.Context, id int64, observation DeploymentDelivery) error {
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO deployment_deliveries (deployment_id, observed_at, sync_status, health_status, revision, operation_phase)
		VALUES (?, ?, ?, ?, ?, ?)
		ON CONFLICT (deployment_id) DO UPDATE SET observed_at = excluded.observed_at,
			sync_status = excluded.sync_status, health_status = excluded.health_status,
			revision = excluded.revision, operation_phase = excluded.operation_phase`,
		id, nowUTC(), observation.SyncStatus, observation.HealthStatus, observation.Revision, observation.OperationPhase)
	return err
}

// BeginDeploymentSync reserves a single sync for the approved pinned release.
// A destroyed process can leave it dispatching, which prevents resubmission
// when the executor may already have accepted the command.
func (s *Store) BeginDeploymentSync(ctx context.Context, repoID, id int64, revision string) error {
	var env Environment
	var branch string
	err := s.db.QueryRowContext(ctx, `
		SELECT d.branch, e.branch_pattern FROM deployments d JOIN environments e ON e.id = d.environment_id AND e.repo_id = d.repo_id
		WHERE d.repo_id = ? AND d.id = ?`, repoID, id).Scan(&branch, &env.BranchPattern)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrNotFound
	}
	if err != nil {
		return err
	}
	if !env.AllowsBranch(branch) {
		return ErrDeploymentBranchRestricted
	}
	res, err := s.db.ExecContext(ctx, `
		INSERT INTO deployment_deliveries (deployment_id, sync_state, requested_at)
		SELECT d.id, 'dispatching', ? FROM deployments d
		JOIN environments e ON e.id = d.environment_id AND e.repo_id = d.repo_id
		WHERE d.repo_id = ? AND d.id = ? AND d.state = 'in_progress' AND d.approved_by IS NOT NULL
		  AND d.gitops_revision = ? AND d.argo_application <> '' AND e.branch_pattern = ?
		ON CONFLICT (deployment_id) DO UPDATE SET sync_state = excluded.sync_state, requested_at = excluded.requested_at
		WHERE deployment_deliveries.sync_state = ''`, nowUTC(), repoID, id, revision, env.BranchPattern)
	if err != nil {
		return err
	}
	n, err := res.RowsAffected()
	if err == nil && n == 0 {
		return ErrNotFound
	}
	return err
}

func (s *Store) FinishDeploymentSync(ctx context.Context, id int64, accepted bool) error {
	state := "unknown"
	if accepted {
		state = "submitted"
	}
	_, err := s.db.ExecContext(ctx, `
		UPDATE deployment_deliveries SET sync_state = ? WHERE deployment_id = ? AND sync_state = 'dispatching'`,
		state, id)
	return err
}

package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"path"
	"strings"
	"time"
)

// =============================================================================
// Environments
// =============================================================================

type Environment struct {
	ID              int64     `json:"id"`
	RepoID          int64     `json:"repo_id"`
	Name            string    `json:"name"`
	URL             string    `json:"url,omitempty"`
	Description     string    `json:"description,omitempty"`
	RequireApproval bool      `json:"require_approval"`
	BranchPattern   string    `json:"branch_pattern,omitempty"`
	CreatedAt       time.Time `json:"created_at"`
	UpdatedAt       time.Time `json:"updated_at"`
}

// AllowsBranch applies the environment's glob to a branch name or full branch ref.
func (env *Environment) AllowsBranch(branch string) bool {
	if env.BranchPattern == "" {
		return true
	}
	if strings.HasPrefix(branch, "refs/") && !strings.HasPrefix(branch, "refs/heads/") {
		return false
	}
	branch = strings.TrimPrefix(branch, "refs/heads/")
	return branch != "" && matchGlob(env.BranchPattern, branch)
}

var (
	ErrInvalidEnvironmentBranchPattern = errors.New("invalid environment branch pattern")
	ErrDeploymentBranchRestricted      = errors.New("branch is not allowed for this environment")
)

func (s *Store) UpsertEnvironment(ctx context.Context, env Environment) (*Environment, error) {
	if _, err := path.Match(env.BranchPattern, ""); err != nil {
		return nil, ErrInvalidEnvironmentBranchPattern
	}
	now := nowUTC()
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO environments (repo_id, name, url, description, require_approval, branch_pattern, created_at, updated_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(repo_id, name) DO UPDATE SET
		    url = excluded.url,
		    description = excluded.description,
		    require_approval = excluded.require_approval,
		    branch_pattern = excluded.branch_pattern,
		    updated_at = excluded.updated_at`,
		env.RepoID, env.Name, env.URL, env.Description,
		boolToInt(env.RequireApproval), env.BranchPattern, now, now)
	if err != nil {
		return nil, err
	}
	return s.GetEnvironment(ctx, env.RepoID, env.Name)
}

func (s *Store) GetEnvironment(ctx context.Context, repoID int64, name string) (*Environment, error) {
	row := s.readDB().QueryRowContext(ctx, `
		SELECT id, repo_id, name, url, description, require_approval, branch_pattern, created_at, updated_at
		FROM environments WHERE repo_id = ? AND name = ?`, repoID, name)
	var e Environment
	var ra int
	var created, updated string
	err := row.Scan(&e.ID, &e.RepoID, &e.Name, &e.URL, &e.Description, &ra, &e.BranchPattern, &created, &updated)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	e.RequireApproval = ra != 0
	e.CreatedAt, _ = time.Parse(time.RFC3339Nano, created)
	e.UpdatedAt, _ = time.Parse(time.RFC3339Nano, updated)
	return &e, nil
}

func (s *Store) ListEnvironments(ctx context.Context, repoID int64) ([]Environment, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT id, repo_id, name, url, description, require_approval, branch_pattern, created_at, updated_at
		FROM environments WHERE repo_id = ? ORDER BY name`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Environment{}
	for rows.Next() {
		var e Environment
		var ra int
		var created, updated string
		if err := rows.Scan(&e.ID, &e.RepoID, &e.Name, &e.URL, &e.Description, &ra, &e.BranchPattern, &created, &updated); err != nil {
			return nil, err
		}
		e.RequireApproval = ra != 0
		e.CreatedAt, _ = time.Parse(time.RFC3339Nano, created)
		e.UpdatedAt, _ = time.Parse(time.RFC3339Nano, updated)
		out = append(out, e)
	}
	return out, rows.Err()
}

func (s *Store) DeleteEnvironment(ctx context.Context, id int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM environments WHERE id = ?`, id)
	return err
}

// =============================================================================
// Deployments
// =============================================================================

type Deployment struct {
	ID              int64     `json:"id"`
	RepoID          int64     `json:"repo_id"`
	EnvironmentID   int64     `json:"environment_id"`
	EnvironmentName string    `json:"environment_name"`
	CommitSHA       string    `json:"commit_sha"`
	Branch          string    `json:"branch,omitempty"`
	State           string    `json:"state"`
	PipelineID      int64     `json:"pipeline_id,omitempty"`
	TriggeredBy     int64     `json:"triggered_by,omitempty"`
	TriggeredByName string    `json:"triggered_by_name,omitempty"`
	ApprovedBy      int64     `json:"approved_by,omitempty"`
	ApprovedByName  string    `json:"approved_by_name,omitempty"`
	LogURL          string    `json:"log_url,omitempty"`
	Description     string    `json:"description,omitempty"`
	GitOpsRevision  string    `json:"gitops_revision,omitempty"`
	ArgoApplication string    `json:"-"`
	ArgoNamespace   string    `json:"-"`
	ArgoProject     string    `json:"-"`
	CreatedAt       time.Time `json:"created_at"`
	UpdatedAt       time.Time `json:"updated_at"`
	FinishedAt      time.Time `json:"finished_at,omitempty"`
}

func (s *Store) CreateDeployment(ctx context.Context, d Deployment) (*Deployment, error) {
	var env Environment
	err := s.readDB().QueryRowContext(ctx,
		`SELECT branch_pattern FROM environments WHERE repo_id = ? AND id = ?`,
		d.RepoID, d.EnvironmentID).Scan(&env.BranchPattern)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	if d.PipelineID > 0 {
		pipeline, err := s.GetRepoPipeline(ctx, d.RepoID, d.PipelineID)
		if err != nil {
			return nil, err
		}
		d.Branch, d.CommitSHA = pipeline.Ref, pipeline.CommitSHA
	}
	if !env.AllowsBranch(d.Branch) {
		return nil, ErrDeploymentBranchRestricted
	}
	d.Branch = strings.TrimPrefix(d.Branch, "refs/heads/")
	if d.State == "" {
		d.State = "pending"
	}
	now := nowUTC()
	var trig, app, pipe sql.NullInt64
	if d.TriggeredBy > 0 {
		trig.Int64 = d.TriggeredBy
		trig.Valid = true
	}
	if d.ApprovedBy > 0 {
		app.Int64 = d.ApprovedBy
		app.Valid = true
	}
	if d.PipelineID > 0 {
		pipe.Int64 = d.PipelineID
		pipe.Valid = true
	}
	id, err := insertID(ctx, s.db, `
		INSERT INTO deployments (repo_id, environment_id, environment_name, commit_sha, branch, state,
		                          pipeline_id, triggered_by, triggered_by_name, approved_by, approved_by_name,
		                          log_url, description, created_at, updated_at,
		                          gitops_revision, argo_application, argo_namespace, argo_project)
		SELECT repo_id, id, name, ?, ?, CASE WHEN require_approval <> 0 THEN 'pending' ELSE ? END,
		       ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?
		FROM environments WHERE repo_id = ? AND id = ? AND branch_pattern = ?`,
		d.CommitSHA, d.Branch, d.State,
		pipe, trig, d.TriggeredByName, app, d.ApprovedByName,
		d.LogURL, d.Description, now, now, d.GitOpsRevision, d.ArgoApplication, d.ArgoNamespace, d.ArgoProject,
		d.RepoID, d.EnvironmentID, env.BranchPattern)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	return s.GetDeployment(ctx, id)
}

const deploymentProjection = `SELECT d.id, d.repo_id, d.environment_id, d.environment_name, d.commit_sha, d.branch, d.state,
	COALESCE(d.pipeline_id, 0), COALESCE(d.triggered_by, 0), d.triggered_by_name,
	COALESCE(d.approved_by, 0), d.approved_by_name, d.log_url, d.description,
	d.created_at, d.updated_at, COALESCE(d.finished_at, ''),
	d.gitops_revision, d.argo_application, d.argo_namespace, d.argo_project
	FROM deployments d`

func (s *Store) GetDeployment(ctx context.Context, id int64) (*Deployment, error) {
	row := s.readDB().QueryRowContext(ctx, deploymentProjection+` WHERE d.id = ?`, id)
	return scanDeploymentRow(row)
}

// GetRepoDeployment resolves a deployment within the requested repository.
func (s *Store) GetRepoDeployment(ctx context.Context, repoID, id int64) (*Deployment, error) {
	deployment, err := s.GetDeployment(ctx, id)
	if errors.Is(err, sql.ErrNoRows) || err == nil && deployment.RepoID != repoID {
		return nil, ErrNotFound
	}
	return deployment, err
}

func scanDeploymentRow(row interface{ Scan(...any) error }) (*Deployment, error) {
	var d Deployment
	var created, updated, finished string
	err := row.Scan(&d.ID, &d.RepoID, &d.EnvironmentID, &d.EnvironmentName, &d.CommitSHA, &d.Branch, &d.State,
		&d.PipelineID, &d.TriggeredBy, &d.TriggeredByName, &d.ApprovedBy, &d.ApprovedByName,
		&d.LogURL, &d.Description, &created, &updated, &finished,
		&d.GitOpsRevision, &d.ArgoApplication, &d.ArgoNamespace, &d.ArgoProject)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	d.CreatedAt, _ = time.Parse(time.RFC3339Nano, created)
	d.UpdatedAt, _ = time.Parse(time.RFC3339Nano, updated)
	if finished != "" {
		d.FinishedAt, _ = time.Parse(time.RFC3339Nano, finished)
	}
	return &d, nil
}

func (s *Store) ListDeployments(ctx context.Context, repoID int64, envName string, limit int) ([]Deployment, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	q := deploymentProjection + ` WHERE d.repo_id = ?`
	args := []any{repoID}
	if envName != "" {
		q += ` AND environment_name = ?`
		args = append(args, envName)
	}
	q += ` ORDER BY id DESC LIMIT ?`
	args = append(args, limit)
	rows, err := s.readDB().QueryContext(ctx, q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Deployment{}
	for rows.Next() {
		d, err := scanDeploymentRow(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *d)
	}
	return out, rows.Err()
}

// ListDeploymentsByPipeline returns the (small) set of deployments created by
// the given pipeline. Used by the CI engine to re-attach to an existing
// deployment row when a parked job resumes after approval.
func (s *Store) ListDeploymentsByPipeline(ctx context.Context, pipelineID int64) ([]*Deployment, error) {
	rows, err := s.readDB().QueryContext(ctx, deploymentProjection+` WHERE d.pipeline_id = ? ORDER BY d.id`, pipelineID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Deployment{}
	for rows.Next() {
		d, err := scanDeploymentRow(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, d)
	}
	return out, rows.Err()
}

// UpdateDeploymentState moves a deployment through its lifecycle. Sets
// finished_at when state is success/failed/rejected.
func (s *Store) UpdateDeploymentState(ctx context.Context, id int64, state, logURL string) error {
	now := nowUTC()
	finished := ""
	if state == "success" || state == "failed" || state == "rejected" {
		finished = now
	}
	_, err := s.db.ExecContext(ctx, `
		UPDATE deployments SET state = ?, log_url = COALESCE(NULLIF(?, ''), log_url),
		                       updated_at = ?, finished_at = COALESCE(NULLIF(?, ''), finished_at)
		WHERE id = ?`,
		state, logURL, now, finished, id)
	return err
}

// ReportDeploymentState accepts executor observations after approval. Terminal
// observations may be repeated without changing the recorded completion time.
func (s *Store) ReportDeploymentState(ctx context.Context, repoID, id int64, state, logURL string) error {
	now := nowUTC()
	var finished string
	switch state {
	case "in_progress":
	case "success", "failed":
		finished = now
	default:
		return fmt.Errorf("invalid executor state %q", state)
	}
	res, err := s.db.ExecContext(ctx, `
		UPDATE deployments SET state = ?, log_url = COALESCE(NULLIF(?, ''), log_url),
		                       updated_at = ?, finished_at = COALESCE(NULLIF(finished_at, ''), ?)
		WHERE repo_id = ? AND id = ? AND (state = 'in_progress' OR state = ?)`,
		state, logURL, now, finished, repoID, id, state)
	if err != nil {
		return err
	}
	n, err := res.RowsAffected()
	if err == nil && n == 0 {
		return ErrNotFound
	}
	return err
}

// ApproveDeployment moves pending → in_progress, recording the approver.
func (s *Store) ApproveDeployment(ctx context.Context, repoID, id, approverID int64, approverName string) error {
	return s.resolveDeploymentApproval(ctx, repoID, id, approverID, approverName, "in_progress")
}

func (s *Store) RejectDeployment(ctx context.Context, repoID, id, approverID int64, approverName string) error {
	return s.resolveDeploymentApproval(ctx, repoID, id, approverID, approverName, "rejected")
}

func (s *Store) resolveDeploymentApproval(ctx context.Context, repoID, id, approverID int64, approverName, state string) error {
	now := nowUTC()
	var finished string
	if state == "rejected" {
		finished = now
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()

	var pipelineID int64
	err = tx.QueryRowContext(ctx, `
		UPDATE deployments SET state = ?, approved_by = ?, approved_by_name = ?,
		                       updated_at = ?, finished_at = ?
		WHERE repo_id = ? AND id = ? AND state = 'pending'
		RETURNING COALESCE(pipeline_id, 0)`,
		state, approverID, approverName, now, finished, repoID, id).Scan(&pipelineID)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrNotFound
	}
	if err != nil {
		return err
	}
	if pipelineID > 0 {
		if err := markPipelineDispatch(ctx, tx, pipelineID); err != nil {
			return err
		}
	}
	return tx.Commit()
}

// LatestDeploymentByEnv returns the most recent deployment for each environment.
func (s *Store) LatestDeploymentByEnv(ctx context.Context, repoID int64) (map[string]*Deployment, error) {
	rows, err := s.readDB().QueryContext(ctx, deploymentProjection+`
		INNER JOIN (
		    SELECT environment_id, MAX(id) AS max_id
		    FROM deployments
		    WHERE repo_id = ?
		    GROUP BY environment_id
		) latest ON d.id = latest.max_id
		WHERE d.repo_id = ?`, repoID, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]*Deployment{}
	for rows.Next() {
		d, err := scanDeploymentRow(rows)
		if err != nil {
			return nil, err
		}
		out[d.EnvironmentName] = d
	}
	return out, rows.Err()
}

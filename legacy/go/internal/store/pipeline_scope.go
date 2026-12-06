package store

import (
	"context"
	"database/sql"
	"errors"
)

// GetRepoPipeline returns a pipeline within the requested repository.
func (s *Store) GetRepoPipeline(ctx context.Context, repoID, id int64) (*Pipeline, error) {
	pipeline, err := s.GetPipeline(ctx, id)
	if errors.Is(err, sql.ErrNoRows) || err == nil && pipeline.RepoID != repoID {
		return nil, ErrNotFound
	}
	return pipeline, err
}

// GetRepoJob returns a CI job only if the job's pipeline belongs to the repository.
func (s *Store) GetRepoJob(ctx context.Context, repoID, id int64) (*Job, error) {
	row := s.readDB().QueryRowContext(ctx,
		`SELECT j.id, j.pipeline_id, j.name, j.image, j.status, j.exit_code, j.needs, j.matrix_key,
		        j.manual_triggered, j.started_at, j.finished_at
		 FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
		 WHERE j.id = ? AND p.repo_id = ?`, id, repoID)
	job, err := scanJob(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return job, err
}

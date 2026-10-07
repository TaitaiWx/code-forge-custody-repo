package store

import (
	"context"
	"time"
)

// PipelineDiagnosis is one row of AI-generated root-cause analysis for a
// failed pipeline/job, persisted so the UI can render it without re-running
// the model on every page load.
type PipelineDiagnosis struct {
	ID         int64
	PipelineID int64
	JobID      *int64 // nullable: future "whole pipeline" diagnoses
	Body       string
	Model      string
	CreatedAt  time.Time
}

// AddPipelineDiagnosis appends a diagnosis row. Multiple diagnoses per
// pipeline are allowed — the UI shows the most recent.
func (s *Store) AddPipelineDiagnosis(ctx context.Context, pipelineID int64, jobID *int64, body, model string) (*PipelineDiagnosis, error) {
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO pipeline_diagnoses (pipeline_id, job_id, body, model, created_at)
		 VALUES (?, ?, ?, ?, ?)`,
		pipelineID, jobID, body, model, now)
	if err != nil {
		return nil, err
	}
	id, _ := res.LastInsertId()
	return &PipelineDiagnosis{
		ID:         id,
		PipelineID: pipelineID,
		JobID:      jobID,
		Body:       body,
		Model:      model,
		CreatedAt:  parseTime(now),
	}, nil
}

// ListPipelineDiagnoses returns all diagnoses for a pipeline, newest first.
// Most callers want only the latest; we return all so the UI can render an
// "older diagnoses" disclosure if the operator re-ran the analysis.
func (s *Store) ListPipelineDiagnoses(ctx context.Context, pipelineID int64) ([]*PipelineDiagnosis, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, pipeline_id, COALESCE(job_id, 0), body, model, created_at
		 FROM pipeline_diagnoses
		 WHERE pipeline_id = ?
		 ORDER BY created_at DESC, id DESC`, pipelineID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*PipelineDiagnosis
	for rows.Next() {
		var d PipelineDiagnosis
		var jobID int64
		var created string
		if err := rows.Scan(&d.ID, &d.PipelineID, &jobID, &d.Body, &d.Model, &created); err != nil {
			return nil, err
		}
		if jobID > 0 {
			d.JobID = &jobID
		}
		d.CreatedAt = parseTime(created)
		out = append(out, &d)
	}
	return out, rows.Err()
}

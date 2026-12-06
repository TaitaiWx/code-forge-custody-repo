package store

import (
	"context"
	"errors"
	"testing"
	"time"
)

func TestRunnerCompletionWaitsForPipelineBeforeLockingJob(t *testing.T) {
	if testPostgresURL() == "" {
		t.Skip("checks PostgreSQL row lock order")
	}
	st := newTestStore(t)
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	jobID, pipelineID := seedJobWithLabels(t, st, ctx, "self-hosted")
	runner, _, err := st.CreateRunner(ctx, RunnerScope{}, "cancel-runner", []string{"self-hosted"})
	if err != nil {
		t.Fatal(err)
	}
	claim, err := st.ClaimNextJobForRunner(ctx, runner.ID)
	if err != nil || claim == nil {
		t.Fatalf("claim: %v", err)
	}
	// Stop cancellation after its first write. While the callback is waiting
	// on that transaction, cancellation must still be able to lock the job.
	tx, err := st.DB().BeginTx(ctx, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.ExecContext(ctx, `UPDATE pipelines SET status = 'canceled' WHERE id = ?`, pipelineID); err != nil {
		t.Fatal(err)
	}
	var blocker int
	if err := tx.QueryRowContext(ctx, `SELECT pg_backend_pid()`).Scan(&blocker); err != nil {
		t.Fatal(err)
	}
	result := make(chan error, 1)
	go func() { result <- st.CompleteExternalJob(ctx, runner.ID, jobID, claim.JobToken, "success", 0) }()
	ticker := time.NewTicker(5 * time.Millisecond)
	defer ticker.Stop()
	for {
		var waiting bool
		if err := st.DB().QueryRowContext(ctx, `SELECT EXISTS (
			SELECT 1 FROM pg_stat_activity WHERE ? = ANY(pg_blocking_pids(pid))
		)`, blocker).Scan(&waiting); err != nil {
			t.Fatal(err)
		}
		if waiting {
			break
		}
		select {
		case err := <-result:
			t.Fatalf("completion returned before cancellation committed: %v", err)
		case <-ctx.Done():
			t.Fatal(ctx.Err())
		case <-ticker.C:
		}
	}
	var id int64
	if err := tx.QueryRowContext(ctx, `SELECT id FROM jobs WHERE id = ? FOR UPDATE NOWAIT`, jobID).Scan(&id); err != nil {
		t.Fatalf("cancellation cannot lock its job: %v", err)
	}
	if _, err := tx.ExecContext(ctx, `UPDATE jobs SET status = 'canceled' WHERE id = ?`, jobID); err != nil {
		t.Fatal(err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	if err := <-result; !errors.Is(err, ErrNotFound) {
		t.Fatalf("completion after cancellation = %v, want inactive lease", err)
	}
}

func TestRunnerReaperSkipsLockedPipeline(t *testing.T) {
	if testPostgresURL() == "" {
		t.Skip("checks PostgreSQL row lock order")
	}
	st := newTestStore(t)
	ctx := t.Context()
	jobID, pipelineID := seedJobWithLabels(t, st, ctx, "self-hosted")
	runner, _, err := st.CreateRunner(ctx, RunnerScope{}, "reap-runner", []string{"self-hosted"})
	if err != nil {
		t.Fatal(err)
	}
	claim, err := st.ClaimNextJobForRunner(ctx, runner.ID)
	if err != nil || claim == nil {
		t.Fatalf("claim: %v", err)
	}
	tx, err := st.DB().BeginTx(ctx, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Rollback() }()
	var id int64
	if err := tx.QueryRowContext(ctx, `SELECT id FROM pipelines WHERE id = ? FOR UPDATE`, pipelineID).Scan(&id); err != nil {
		t.Fatal(err)
	}
	future := time.Now().Add(2 * RunnerJobLease)
	reapCtx, cancel := context.WithTimeout(ctx, time.Second)
	defer cancel()
	if err := st.ExpireRunnerLeases(reapCtx, future); err != nil {
		t.Fatalf("expiry waited on a locked pipeline: %v", err)
	}
	job, err := st.GetJob(ctx, jobID)
	if err != nil || job.Status != "running" {
		t.Fatalf("skipped job = %+v, %v", job, err)
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	if err := st.ExpireRunnerLeases(ctx, future); err != nil {
		t.Fatal(err)
	}
	job, err = st.GetJob(ctx, jobID)
	if err != nil || job.Status != "failure" {
		t.Fatalf("expired job = %+v, %v", job, err)
	}
}

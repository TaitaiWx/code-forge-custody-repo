package store

import (
	"context"
	"strings"
	"testing"
)

// End-to-end store-layer flow for runner dispatch:
//   1. seed a queued-external job with labels
//   2. claim it from a runner with a matching label set
//   3. mismatched runner gets nil
//   4. completing the job clears the running state

func seedJobWithLabels(t *testing.T, st *Store, ctx context.Context, labels string) (jobID, pipelineID int64) {
	t.Helper()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	pipelineID, _ = insertID(ctx, st.DB(),
		`INSERT INTO pipelines (repo_id, ref, commit_sha, status, trigger, created_at)
		 VALUES (?, 'refs/heads/main', 'abc123', 'running', 'push', ?)`,
		repoID, nowUTC())
	jid, err := st.CreateJobFull(ctx, pipelineID, "build", "alpine:3.20", "", "", labels)
	if err != nil {
		t.Fatalf("CreateJobFull: %v", err)
	}
	if err := st.QueueJobForExternalRunner(ctx, jid); err != nil {
		t.Fatalf("QueueJobForExternalRunner: %v", err)
	}
	return jid, pipelineID
}

func TestClaimNextJobForRunner_MatchingLabelsWins(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	_, _ = seedJobWithLabels(t, st, ctx, "self-hosted,linux,x64")

	runner, _, _ := st.CreateRunner(ctx, RunnerScope{}, "r1", []string{"self-hosted", "linux", "x64", "extra-tag"})
	got, err := st.ClaimNextJobForRunner(ctx, runner.ID, runner.Labels)
	if err != nil {
		t.Fatalf("Claim: %v", err)
	}
	if got == nil {
		t.Fatal("expected a claim, got nil")
	}
	if got.Name != "build" || got.Image != "alpine:3.20" {
		t.Errorf("wrong job: %+v", got)
	}
	if got.JobToken == "" || !strings.HasPrefix(got.JobToken, "forged_job_") {
		t.Errorf("expected forged_job_ token, got %q", got.JobToken)
	}
	if got.RepoOwner != "u" || got.RepoName != "r" {
		t.Errorf("wrong repo: %s/%s", got.RepoOwner, got.RepoName)
	}
	// Status should now be 'running' with runner_id set.
	job, _ := st.GetJobByID(ctx, got.JobID)
	if job.Status != "running" {
		t.Errorf("status = %q, want running", job.Status)
	}
	rid, _ := st.JobRunnerID(ctx, got.JobID)
	if rid != runner.ID {
		t.Errorf("runner_id = %d, want %d", rid, runner.ID)
	}
}

func TestClaimNextJobForRunner_RejectsMissingLabel(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	_, _ = seedJobWithLabels(t, st, ctx, "self-hosted,linux,arm64")

	// Runner is missing "arm64" — must NOT receive this job.
	runner, _, _ := st.CreateRunner(ctx, RunnerScope{}, "r1", []string{"self-hosted", "linux", "amd64"})
	got, err := st.ClaimNextJobForRunner(ctx, runner.ID, runner.Labels)
	if err != nil {
		t.Fatalf("Claim: %v", err)
	}
	if got != nil {
		t.Errorf("expected no claim (label mismatch), got %+v", got)
	}
}

func TestClaimNextJobForRunner_OnlyOneRunnerWinsRace(t *testing.T) {
	t.Parallel()
	// Two runners with identical labels race for the same job. Exactly one
	// should win; the other should get nil (no error).
	st := newTestStore(t)
	ctx := context.Background()
	_, _ = seedJobWithLabels(t, st, ctx, "self-hosted")

	rA, _, _ := st.CreateRunner(ctx, RunnerScope{}, "a", []string{"self-hosted"})
	rB, _, _ := st.CreateRunner(ctx, RunnerScope{}, "b", []string{"self-hosted"})

	// Sequential calls — the second must observe the claim and return nil.
	got1, err := st.ClaimNextJobForRunner(ctx, rA.ID, rA.Labels)
	if err != nil {
		t.Fatalf("Claim 1: %v", err)
	}
	if got1 == nil {
		t.Fatal("runner A should have claimed the only queued job")
	}

	got2, err := st.ClaimNextJobForRunner(ctx, rB.ID, rB.Labels)
	if err != nil {
		t.Fatalf("Claim 2: %v", err)
	}
	if got2 != nil {
		t.Errorf("runner B should NOT have claimed — got %+v", got2)
	}
}

func TestCompleteExternalJob(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	jid, _ := seedJobWithLabels(t, st, ctx, "self-hosted")
	runner, _, _ := st.CreateRunner(ctx, RunnerScope{}, "r1", []string{"self-hosted"})
	if _, err := st.ClaimNextJobForRunner(ctx, runner.ID, runner.Labels); err != nil {
		t.Fatalf("Claim: %v", err)
	}

	if err := st.CompleteExternalJob(ctx, jid, "success", 0); err != nil {
		t.Fatalf("Complete: %v", err)
	}
	job, _ := st.GetJobByID(ctx, jid)
	if job.Status != "success" || job.ExitCode != 0 {
		t.Errorf("after complete: status=%q exit=%d", job.Status, job.ExitCode)
	}

	// Idempotency: completing a non-running job should return ErrNotFound.
	if err := st.CompleteExternalJob(ctx, jid, "success", 0); err != ErrNotFound {
		t.Errorf("second complete: expected ErrNotFound, got %v", err)
	}
}

func TestCompleteExternalJob_RejectsInvalidStatus(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	jid, _ := seedJobWithLabels(t, st, ctx, "self-hosted")
	runner, _, _ := st.CreateRunner(ctx, RunnerScope{}, "r1", []string{"self-hosted"})
	_, _ = st.ClaimNextJobForRunner(ctx, runner.ID, runner.Labels)

	if err := st.CompleteExternalJob(ctx, jid, "weird", 0); err == nil {
		t.Error("expected error for invalid status")
	}
}

func TestQueueJobForExternalRunner_OnlyFromPending(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	jid, _ := seedJobWithLabels(t, st, ctx, "self-hosted")
	// First call moves pending → queued-external; second call is a no-op
	// because the status is no longer 'pending'.
	// (seedJobWithLabels already called QueueJobForExternalRunner once.)
	err := st.QueueJobForExternalRunner(ctx, jid)
	if err != ErrNotFound {
		t.Errorf("second queue should return ErrNotFound, got %v", err)
	}
}

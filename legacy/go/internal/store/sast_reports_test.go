package store

import (
	"crypto/sha256"
	"errors"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/sastreport"
)

func TestSASTReportsFollowRunnerLease(t *testing.T) {
	ctx := t.Context()
	st := newTestStore(t)
	jobID, pipelineID := seedJobWithLabels(t, st, ctx, "self-hosted")
	runner, _, err := st.CreateRunner(ctx, RunnerScope{}, "sast-runner", []string{"self-hosted"})
	if err != nil {
		t.Fatal(err)
	}
	claim := func() *ClaimedJob {
		t.Helper()
		job, err := st.ClaimNextJobForRunner(ctx, runner.ID)
		if err != nil || job == nil || job.JobID != jobID {
			t.Fatalf("failed to claim job %d: %v", jobID, err)
		}
		return job
	}
	first := claim()
	clean := sastreport.Report{Scanner: "Fixture", ScannedFiles: 1, Complete: true, Findings: []sastreport.Finding{}}
	firstHash := sha256.Sum256([]byte("first report"))
	if created, err := st.AddSASTReport(ctx, jobID, first.JobToken, firstHash, clean); err != nil || !created {
		t.Fatalf("first report: %v", err)
	}
	if err := st.ExpireRunnerLeases(ctx, time.Now().Add(2*RunnerJobLease)); err != nil {
		t.Fatal(err)
	}
	if _, err := st.GetSASTReport(ctx, pipelineID, jobID); !errors.Is(err, ErrNotFound) {
		t.Fatalf("expired attempt's report was exposed: %v", err)
	}
	if _, err := st.AddSASTReport(ctx, jobID, first.JobToken, firstHash, clean); !errors.Is(err, ErrNotFound) {
		t.Fatalf("expired token could still write SAST reports: %v", err)
	}

	// Force a new claim on the same job to exercise report isolation from a prior lease.
	// The normal pipeline retry creates a different job ID.
	if err := st.UpdateJobStatus(ctx, jobID, "pending", 0); err != nil {
		t.Fatal(err)
	}
	if err := st.QueueJobForExternalRunner(ctx, jobID); err != nil {
		t.Fatal(err)
	}
	second := claim()
	if second.JobToken == first.JobToken {
		t.Fatal("new lease reused the old job token")
	}
	if reason, err := st.SASTScanGate(ctx, pipelineID, "build"); err != nil || reason != "required SAST report is missing" {
		t.Fatalf("prior lease was considered in the gate: %q %v", reason, err)
	}
	clean.ScannedFiles = 2
	secondHash := sha256.Sum256([]byte("second report"))
	if created, err := st.AddSASTReport(ctx, jobID, second.JobToken, secondHash, clean); err != nil || !created {
		t.Fatalf("new lease could not save its own report: %v", err)
	}
	if err := st.CompleteExternalJob(ctx, runner.ID, jobID, second.JobToken, "success", 0); err != nil {
		t.Fatal(err)
	}
	if got, err := st.GetSASTReport(ctx, pipelineID, jobID); err != nil || got.ScannedFiles != 2 || !got.Complete {
		t.Fatalf("current lease did not retain its report: %+v %v", got, err)
	}
	if reason, err := st.SASTScanGate(ctx, pipelineID, "build"); err != nil || reason != "" {
		t.Fatalf("valid report failed the gate: %q %v", reason, err)
	}
}

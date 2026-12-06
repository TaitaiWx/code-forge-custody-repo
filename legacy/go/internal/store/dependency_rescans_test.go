package store

import (
	"crypto/sha256"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/depreport"
)

func TestDependencyRescanRejectsExpiredWorkerResult(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	jobID, pipelineID := seedJobWithLabels(t, st, ctx, "self-hosted")
	runner, _, err := st.CreateRunner(ctx, RunnerScope{}, "advisory-fixture", []string{"self-hosted"})
	if err != nil {
		t.Fatal(err)
	}
	job, err := st.ClaimNextJobForRunner(ctx, runner.ID)
	if err != nil || job == nil || job.JobID != jobID {
		t.Fatalf("claim runner job: %v %v", job, err)
	}
	raw := []byte(`{"results":[{"packages":[{"package":{"name":"fixture","version":"1.0.0","ecosystem":"npm"}}]}]}`)
	parsed, err := depreport.ParseOSV(raw)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.AddDependencyReport(ctx, jobID, job.JobToken, sha256.Sum256(raw), parsed); err != nil {
		t.Fatal(err)
	}
	if err := st.CompleteExternalJob(ctx, runner.ID, jobID, job.JobToken, "success", 0); err != nil {
		t.Fatal(err)
	}
	if err := st.UpdatePipelineStatus(ctx, pipelineID, "success"); err != nil {
		t.Fatal(err)
	}
	const source = "fixture"
	now := time.Now()
	first, err := st.ClaimDependencyRescan(ctx, source, now, time.Hour)
	if err != nil || first == nil {
		t.Fatalf("first lease: %v %v", first, err)
	}
	if other, err := st.ClaimDependencyRescan(ctx, source, now, time.Hour); err != nil || other != nil {
		t.Fatal("another worker acquired the active lease")
	}

	later := now.Add(dependencyRescanLease + time.Second)
	second, err := st.ClaimDependencyRescan(ctx, source, later, time.Hour)
	if err != nil || second == nil || first.Token == second.Token {
		t.Fatalf("reclaimed lease: %v %v", second, err)
	}
	found := depreport.RecheckResult{FindingCount: 1, Findings: []depreport.Finding{
		{ID: "TEST-RECLAIMED", Ecosystem: "npm", Package: "fixture", Version: "1.0.0"},
	}}
	if err := st.CompleteDependencyRescan(ctx, second, source, later, later.Add(time.Hour), found); err != nil {
		t.Fatal(err)
	}
	if err := st.CompleteDependencyRescan(ctx, first, source, later, later.Add(time.Hour), depreport.RecheckResult{}); err != nil {
		t.Fatal(err)
	}
	got, err := st.GetDependencyReport(ctx, pipelineID, jobID, source)
	if err != nil || got.Rescan == nil || got.Rescan.FindingCount != 1 || len(got.RescanFindings) != 1 {
		t.Fatalf("expired worker changed latest result: %+v %v", got.Rescan, err)
	}
	// A shorter interval takes effect even when the stored schedule is later.
	newDue, err := st.ClaimDependencyRescan(ctx, source, later.Add(time.Minute), 30*time.Second)
	if err != nil || newDue == nil || newDue.JobID != jobID {
		t.Fatalf("a shorter rescan interval did not take effect: %v %v", newDue, err)
	}
}

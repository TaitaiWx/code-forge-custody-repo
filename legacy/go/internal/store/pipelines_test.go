package store

import (
	"context"
	"testing"
)

// Pipeline + Job CRUD covers the spine of the CI surface. Before these
// tests, the store layer had ZERO unit tests for the pipeline tables —
// every code path was exercised only through the engine end-to-end, which
// meant a store-layer bug (wrong column index in scanPipeline, swapped
// status enum, lost commit SHA on retry) shipped silently if the engine
// tests happened to pass.

func TestCreatePipeline_DefaultsAndShape(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	// Seed user + repo as FK targets.
	uid, _ := st.CreateUser(ctx, "alice", "a@a", "alicepass1234", false)
	repoID, err := st.CreateRepo(ctx, uid, "myrepo", "", false)
	if err != nil {
		t.Fatalf("seed repo: %v", err)
	}
	repo := struct{ ID int64 }{ID: repoID}

	p, err := st.CreatePipeline(ctx, repo.ID, "abc123", "main", "", "push")
	if err != nil {
		t.Fatalf("create pipeline: %v", err)
	}
	if p.ID == 0 {
		t.Error("CreatePipeline returned zero ID")
	}
	// Workflow defaults to workflow.yaml when empty.
	if p.Workflow != "workflow.yaml" {
		t.Errorf("Workflow default: want 'workflow.yaml', got %q", p.Workflow)
	}
	if p.Status != "pending" {
		t.Errorf("Status: want 'pending', got %q", p.Status)
	}
	if p.RepoID != repo.ID {
		t.Errorf("RepoID lost: want %d, got %d", repo.ID, p.RepoID)
	}
	if p.CommitSHA != "abc123" {
		t.Errorf("CommitSHA lost: %q", p.CommitSHA)
	}
	if p.Trigger != "push" {
		t.Errorf("Trigger lost: %q", p.Trigger)
	}
}

func TestCreatePipeline_NonDefaultWorkflow(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "wfrepo", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	p, _ := st.CreatePipeline(ctx, repo.ID, "abc", "main", ".github/workflows/build.yml", "push")
	if p.Workflow != ".github/workflows/build.yml" {
		t.Errorf("custom workflow not retained: %q", p.Workflow)
	}
}

func TestGetPipeline_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	p, _ := st.CreatePipeline(ctx, repo.ID, "sha", "main", "", "push")

	got, err := st.GetPipeline(ctx, p.ID)
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if got.ID != p.ID || got.CommitSHA != "sha" {
		t.Errorf("round-trip mismatch: %+v vs %+v", got, p)
	}
}

func TestGetPipeline_UnknownReturnsError(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, err := st.GetPipeline(context.Background(), 99999)
	if err == nil {
		t.Error("GetPipeline(unknown) returned nil error")
	}
}

func TestUpdatePipelineStatus_PersistsAndRetrievable(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	p, _ := st.CreatePipeline(ctx, repo.ID, "sha", "main", "", "push")

	if err := st.UpdatePipelineStatus(ctx, p.ID, "running"); err != nil {
		t.Fatalf("update: %v", err)
	}
	got, _ := st.GetPipeline(ctx, p.ID)
	if got.Status != "running" {
		t.Errorf("status: want 'running', got %q", got.Status)
	}
}

func TestListPipelines_RecentFirst(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}

	// Create 3 pipelines.
	p1, _ := st.CreatePipeline(ctx, repo.ID, "sha1", "main", "", "push")
	p2, _ := st.CreatePipeline(ctx, repo.ID, "sha2", "main", "", "push")
	p3, _ := st.CreatePipeline(ctx, repo.ID, "sha3", "main", "", "push")

	got, err := st.ListPipelines(ctx, repo.ID, 10)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(got) != 3 {
		t.Fatalf("expected 3, got %d", len(got))
	}
	// Listing should be reverse-chronological (most recent first).
	if got[0].ID != p3.ID || got[2].ID != p1.ID {
		t.Errorf("ordering wrong: ids=%d,%d,%d (expected %d,%d,%d)",
			got[0].ID, got[1].ID, got[2].ID, p3.ID, p2.ID, p1.ID)
	}
}

func TestListPipelines_LimitRespected(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	for i := 0; i < 5; i++ {
		st.CreatePipeline(ctx, repo.ID, "sha", "main", "", "push")
	}
	got, _ := st.ListPipelines(ctx, repo.ID, 2)
	if len(got) != 2 {
		t.Errorf("limit=2 returned %d", len(got))
	}
}

func TestListPipelinesForCommit_FiltersBySHA(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	st.CreatePipeline(ctx, repo.ID, "sha_A", "main", "", "push")
	st.CreatePipeline(ctx, repo.ID, "sha_A", "main", "", "manual") // same sha
	st.CreatePipeline(ctx, repo.ID, "sha_B", "main", "", "push")

	got, err := st.ListPipelinesForCommit(ctx, repo.ID, "sha_A")
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(got) != 2 {
		t.Errorf("expected 2 pipelines for sha_A, got %d", len(got))
	}
	for _, p := range got {
		if p.CommitSHA != "sha_A" {
			t.Errorf("leaked pipeline for sha=%s", p.CommitSHA)
		}
	}
}

// --- Job CRUD ---

func TestCreateJobFull_Defaults(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	p, _ := st.CreatePipeline(ctx, repo.ID, "sha", "main", "", "push")

	id, err := st.CreateJobFull(ctx, p.ID, "build", "alpine", "", "", "")
	if err != nil {
		t.Fatalf("create job: %v", err)
	}
	job, err := st.GetJob(ctx, id)
	if err != nil {
		t.Fatalf("get job: %v", err)
	}
	if job.Name != "build" || job.Image != "alpine" || job.Status != "pending" {
		t.Errorf("job: %+v", job)
	}
}

func TestListJobs_OrderedAndScoped(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	pA, _ := st.CreatePipeline(ctx, repo.ID, "shaA", "main", "", "push")
	pB, _ := st.CreatePipeline(ctx, repo.ID, "shaB", "main", "", "push")

	jA1, _ := st.CreateJobFull(ctx, pA.ID, "build", "alp", "", "", "")
	jA2, _ := st.CreateJobFull(ctx, pA.ID, "test", "alp", "build", "", "")
	st.CreateJobFull(ctx, pB.ID, "lint", "alp", "", "", "")

	gotA, _ := st.ListJobs(ctx, pA.ID)
	if len(gotA) != 2 {
		t.Errorf("pipeline A: expected 2 jobs, got %d", len(gotA))
	}
	// Jobs scoped to pipelineID — no cross-pipeline leak.
	for _, j := range gotA {
		if j.ID != jA1 && j.ID != jA2 {
			t.Errorf("leaked job %d from another pipeline", j.ID)
		}
	}
}

func TestSetJobStatus_AndUpdateJobStatus(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	p, _ := st.CreatePipeline(ctx, repo.ID, "sha", "main", "", "push")
	id, _ := st.CreateJobFull(ctx, p.ID, "build", "alp", "", "", "")

	if err := st.SetJobStatus(ctx, id, "running"); err != nil {
		t.Fatalf("SetJobStatus: %v", err)
	}
	got, _ := st.GetJob(ctx, id)
	if got.Status != "running" {
		t.Errorf("after SetJobStatus: want 'running', got %q", got.Status)
	}

	if err := st.UpdateJobStatus(ctx, id, "failure", 42); err != nil {
		t.Fatalf("UpdateJobStatus: %v", err)
	}
	got, _ = st.GetJob(ctx, id)
	if got.Status != "failure" {
		t.Errorf("UpdateJobStatus status: %q", got.Status)
	}
	if got.ExitCode != 42 {
		t.Errorf("UpdateJobStatus exit code: %d", got.ExitCode)
	}
}

func TestCountJobsByStatus_GroupsCorrectly(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	p, _ := st.CreatePipeline(ctx, repo.ID, "sha", "main", "", "push")
	j1, _ := st.CreateJobFull(ctx, p.ID, "a", "alp", "", "", "")
	j2, _ := st.CreateJobFull(ctx, p.ID, "b", "alp", "", "", "")
	j3, _ := st.CreateJobFull(ctx, p.ID, "c", "alp", "", "", "")
	st.UpdateJobStatus(ctx, j1, "success", 0)
	st.UpdateJobStatus(ctx, j2, "success", 0)
	st.UpdateJobStatus(ctx, j3, "failure", 1)

	got, err := st.CountJobsByStatus(ctx, p.ID)
	if err != nil {
		t.Fatalf("count: %v", err)
	}
	if got["success"] != 2 {
		t.Errorf("success count: want 2, got %d", got["success"])
	}
	if got["failure"] != 1 {
		t.Errorf("failure count: want 1, got %d", got["failure"])
	}
}

// --- Job logs ---

func TestAppendAndListJobLogs(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	p, _ := st.CreatePipeline(ctx, repo.ID, "sha", "main", "", "push")
	jid, _ := st.CreateJobFull(ctx, p.ID, "build", "alp", "", "", "")

	if err := st.AppendJobLog(ctx, jid, 0, "stdout", "hello"); err != nil {
		t.Fatalf("append seq 0: %v", err)
	}
	if err := st.AppendJobLog(ctx, jid, 1, "stdout", "world"); err != nil {
		t.Fatalf("append seq 1: %v", err)
	}

	logs, err := st.ListJobLogs(ctx, jid, 0)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(logs) != 2 {
		t.Fatalf("expected 2 logs, got %d", len(logs))
	}
	if logs[0].Line != "hello" || logs[1].Line != "world" {
		t.Errorf("ordering wrong: %v %v", logs[0].Line, logs[1].Line)
	}
}

func TestAppendJobLogAutoSeq_AssignsMonotonicSeq(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	p, _ := st.CreatePipeline(ctx, repo.ID, "sha", "main", "", "push")
	jid, _ := st.CreateJobFull(ctx, p.ID, "build", "alp", "", "", "")

	for i := 0; i < 5; i++ {
		if err := st.AppendJobLogAutoSeq(ctx, jid, "stdout", "line"); err != nil {
			t.Fatalf("auto seq %d: %v", i, err)
		}
	}
	logs, _ := st.ListJobLogs(ctx, jid, 0)
	if len(logs) != 5 {
		t.Errorf("expected 5, got %d", len(logs))
	}
	for i, l := range logs {
		if l.Seq != int64(i) {
			t.Errorf("seq %d: expected %d, got %d", i, i, l.Seq)
		}
	}
}

// --- Artifacts ---

func TestAddAndListArtifacts(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	repo := struct{ ID int64 }{ID: repoID}
	p, _ := st.CreatePipeline(ctx, repo.ID, "sha", "main", "", "push")
	jid, _ := st.CreateJobFull(ctx, p.ID, "build", "alp", "", "", "")

	id, err := st.AddArtifact(ctx, p.ID, jid, "dist.tar.gz", "/data/artifacts/1/dist.tar.gz", 1024)
	if err != nil {
		t.Fatalf("add: %v", err)
	}
	if id == 0 {
		t.Error("artifact ID is zero")
	}

	got, err := st.ListArtifacts(ctx, p.ID)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(got) != 1 || got[0].Name != "dist.tar.gz" || got[0].SizeBytes != 1024 {
		t.Errorf("artifact: %+v", got)
	}
}
